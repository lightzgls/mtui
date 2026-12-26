//! Audio playback, owned by a single dedicated thread.
//!
//! The UI never touches rodio or the decoder. It sends [`Command`]s down a
//! channel and reads an atomically-published [`Snapshot`]; the player thread
//! owns everything else. That keeps the audio path free of locks the UI could
//! contend on, and keeps redraws from ever blocking on I/O.

pub mod backend;
pub mod chunked;
mod decoder;
mod hls;
mod output;
mod pcm;

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use mtui_resolver::AudioFormat;
use rodio::Source;
use rodio::cpal::traits::{DeviceTrait, HostTrait};

use chunked::{StreamFault, StreamLink};

/// How short of the end a drained source is still a finished track.
///
/// The container's duration and what the decoder actually yields never agree to
/// the sample: AAC's encoder delay and the final partial frame cost a fraction
/// of a second, and a livestream's duration is a guess. Anything inside this is
/// the track ending, not the stream dying.
const END_GRACE: Duration = Duration::from_secs(3);
/// A seek must release the command worker even when the stream cannot supply bytes.
const SEEK_TIMEOUT: Duration = Duration::from_secs(5);

/// Keeps the currently opened download reachable by Stop and Shutdown while
/// synchronous decoder reads are running on the command worker.
struct PlaybackRuntime {
    runtime: tokio::runtime::Runtime,
    active_stream: Arc<Mutex<Option<StreamLink>>>,
    /// Shared by every song, so that a seek reuses an open connection.
    client: reqwest::Client,
    /// The song that plays next and its first segment.
    next: Arc<Mutex<Option<(String, bytes::Bytes)>>>,
}

impl std::ops::Deref for PlaybackRuntime {
    type Target = tokio::runtime::Runtime;
    fn deref(&self) -> &Self::Target { &self.runtime }
}

impl PlaybackRuntime {
    fn new(runtime: tokio::runtime::Runtime, active_stream: Arc<Mutex<Option<StreamLink>>>) -> Self {
        Self { runtime, active_stream, client: chunked::build_client(), next: Arc::default() }
    }

    fn prepare(&self, url: String) {
        let (client, next) = (self.client.clone(), self.next.clone());
        self.runtime.spawn(async move {
            // Not reported: the song is opened normally when it plays.
            if let Ok(first) = hls::beginning(&client, &url).await
                && let Ok(mut next) = next.lock()
            {
                *next = Some((url, first));
            }
        });
    }

    fn take_prepared(&self, url: &str) -> Option<bytes::Bytes> {
        Some(self.next.lock().ok()?.take_if(|(prepared, _)| prepared == url)?.1)
    }

    fn activate(&self, link: &StreamLink) {
        if let Ok(mut active) = self.active_stream.lock() {
            *active = Some(link.clone());
        }
    }
}

/// Rebuilds allowed before a track is given up on.
///
/// Spent only on stalls that produce no playback: [`Track::note_progress`]
/// returns the budget once a rebuilt stream has played for [`PROGRESS`], so a
/// long track that hiccups every few minutes never runs out, while a stream
/// that dies the moment it opens stops after three attempts instead of
/// spinning on the network forever.
const MAX_REBUILDS: u8 = 3;

/// Playback from a rebuilt stream that counts as recovered.
const PROGRESS: Duration = Duration::from_secs(5);

/// Instructions from the UI to the player thread.
#[derive(Debug, Clone)]
pub enum Command {
    /// A different track is being loaded: stop, and say so.
    ///
    /// Sent the moment the user chooses something, which is up to seconds before
    /// the [`Self::Play`] that follows it, once the song was looked up. Without
    /// this the previous song keeps playing under the new one's title and
    /// progress bar for the whole of that wait, which is the player telling the
    /// user two different things about what they are listening to.
    Load {
        title: String,
    },
    /// Fetch the beginning of the song that plays next, so that it can follow
    /// without a pause. Changes nothing about what is playing.
    Prepare { url: String },
    /// Stream and play a resolved URL, replacing whatever is playing.
    ///
    /// `id` is carried so that a stream which dies mid-track can be recovered
    /// against a freshly resolved URL rather than the one that just failed --
    /// see [`PlayerEvent::NeedsUrl`].
    Play {
        url: String,
        format: AudioFormat,
        title: String,
        id: String,
    },
    /// Carry on the current track from `from`, against a newly resolved URL.
    ///
    /// The answer to [`PlayerEvent::NeedsUrl`]. Unlike [`Self::Play`] this does
    /// not reset the title, the position, or the rebuild budget: it is the same
    /// track continuing, not a new one starting.
    Resume {
        url: String,
        format: AudioFormat,
        from: Duration,
    },
    /// A requested URL could not be produced, so the track cannot go on.
    ///
    /// Sent instead of leaving the player parked in `Buffering` forever, which
    /// is what a silent failure to answer [`PlayerEvent::NeedsUrl`] would mean.
    ResumeFailed {
        why: String,
    },
    TogglePause,
    /// An explicit system Play/Pause request must be idempotent even when
    /// several requests arrive before the worker publishes its next snapshot.
    SetPaused(bool),
    Stop,
    Seek(Duration),
    /// The progress bar endpoint is explicit: no unread audio is needed to finish.
    SeekToEnd(Duration),
    /// Clamped to 0.0..=1.0 by the player thread.
    SetVolume(f32),
    /// `None` follows the operating-system default; `Some` names a CPAL device id.
    SetOutput(Option<String>),
    Shutdown,
}

/// Something the player needs from the app, which owns the source worker.
///
/// The player thread deliberately cannot resolve a URL itself -- that means a
/// cache and a network client, neither of which belongs next to the audio
/// callback. So it asks, the same way the UI asks it to play.
#[derive(Debug, Clone)]
pub enum PlayerEvent {
    /// How long the track that just started really is.
    Length { id: String, duration: Duration },
    /// The stream stopped being served and a fresh URL is needed to carry on
    /// from `from`.
    ///
    /// The URL the track was started with is not reusable here, and reusing it
    /// is what the recovery path used to do: three rebuilds against the very
    /// URL that had just refused, all failing at the same byte within seconds
    /// of each other, and the track given up on.
    ///
    /// Answering this is the app's job because resolving properly means the
    /// whole cascade, cap check included -- a cheaper answer can hand back a URL
    /// with the same ceiling as the one being recovered from.
    NeedsUrl { id: String, from: Duration },
    /// A requested speaker change was committed and is safe to persist.
    OutputChanged { id: Option<String>, name: String },
    /// The old speaker is still active because the requested one could not open.
    OutputChangeFailed { why: String },
}

/// Decodes a song that arrived as bare AAC frames, to save it in another format.
pub(crate) fn decode_aac(file: std::fs::File) -> Result<impl Source<Item = f32>> {
    decoder::AacDecoder::frames(file)
}

/// Decodes a saved song the way playback does, for tests of the files.
#[cfg(test)]
pub(crate) fn decode_saved(file: std::fs::File) -> Result<impl Source<Item = f32>> {
    decoder::AacDecoder::local(file)
}

/// A selectable audio output exposed to the settings UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputDevice {
    pub id: String,
    pub name: String,
}

/// Lists the output devices currently advertised by the operating system.
pub fn available_output_devices() -> Result<Vec<OutputDevice>> {
    let host = rodio::cpal::default_host();
    let devices = host
        .output_devices()
        .context("could not list audio output devices")?;
    let mut outputs = devices
        .filter_map(|device| {
            let id = device.id().ok()?.to_string();
            let name = device.description().ok()?.name().to_string();
            Some(OutputDevice { id, name })
        })
        .collect::<Vec<_>>();
    outputs.sort_by_cached_key(|output| output.name.to_lowercase());
    outputs.dedup_by(|left, right| left.id == right.id);
    Ok(outputs)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayState {
    #[default]
    Idle,
    /// Between `Play` and the first decoded sample: connecting and filling the
    /// ring buffer. Worth showing, since it is the one user-visible latency.
    Buffering,
    Playing,
    Paused,
}

/// What the UI renders. Cheap to clone; replaced wholesale on each change.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub state: PlayState,
    pub title: String,
    pub position: Duration,
    pub volume: f32,
    /// Last playback error, shown as a transient message. Cleared on next play.
    pub error: Option<String>,
    /// A live stream: `position` only says how long it has been playing.
    pub live: bool,
}

/// Handle to the player thread. Dropping it stops playback and joins the thread.
pub struct Player {
    tx: Sender<Command>,
    /// Requests from the player thread back to the app. See [`PlayerEvent`].
    events: Receiver<PlayerEvent>,
    snapshot: Arc<Mutex<Snapshot>>,
    active_stream: Arc<Mutex<Option<StreamLink>>>,
    handle: Option<thread::JoinHandle<()>>,
}

/// Drives app scenarios without opening a speaker, decoder, or runtime.
#[cfg(test)]
pub(crate) struct TestDriver {
    pub commands: Receiver<Command>,
    pub snapshot: Arc<Mutex<Snapshot>>,
    pub events: Sender<PlayerEvent>,
}

impl Player {
    #[cfg(test)]
    pub(crate) fn for_test() -> (Self, TestDriver) {
        let (tx, commands) = channel();
        let (events_tx, events) = channel();
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let driver = TestDriver { commands, snapshot: snapshot.clone(), events: events_tx };
        (Self { tx, events, snapshot, active_stream: Arc::default(), handle: None }, driver)
    }

    /// Spawns the player thread and its private tokio runtime.
    pub fn spawn(initial_volume: f32, output_device: Option<String>) -> Result<Self> {
        let (tx, rx) = channel();
        let (events_tx, events) = channel();
        let initial_volume = normalized_volume(initial_volume);
        let snapshot = Arc::new(Mutex::new(Snapshot {
            volume: initial_volume,
            ..Default::default()
        }));

        let thread_snapshot = Arc::clone(&snapshot);
        let active_stream = Arc::new(Mutex::new(None));
        let thread_active_stream = active_stream.clone();
        let handle = thread::Builder::new()
            .name("mtui-player".to_string())
            .spawn(move || {
                run(
                    rx,
                    events_tx,
                    thread_snapshot,
                    initial_volume,
                    output_device,
                    thread_active_stream,
                )
            })
            .context("failed to spawn player thread")?;

        Ok(Self {
            tx,
            events,
            snapshot,
            active_stream,
            handle: Some(handle),
        })
    }

    /// Sends a command. Fails only if the player thread has died.
    pub fn send(&self, cmd: Command) -> Result<()> {
        let active = self.active_stream.lock().ok().and_then(|active| active.clone());
        let interrupt = active
            .filter(|link| matches!(cmd, Command::Load { .. } | Command::Play { .. } | Command::Stop | Command::Shutdown)
                || (link.seeking() && matches!(cmd, Command::Seek(_) | Command::SeekToEnd(_) | Command::SetOutput(_))));
        self.tx.send(cmd).context("player thread is gone")?;
        if let Some(link) = interrupt {
            link.cancel();
        }
        Ok(())
    }

    /// Takes the next thing the player is waiting on, if there is one.
    ///
    /// Never blocks: called from the app's event loop beside the source
    /// worker's own responses.
    pub fn poll_event(&self) -> Option<PlayerEvent> {
        self.events.try_recv().ok()
    }

    /// Current state for rendering. Never blocks meaningfully -- the lock is
    /// only ever held for a struct copy.
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot
            .lock()
            .expect("snapshot mutex poisoned")
            .clone()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.send(Command::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// The track the player thread is on, and everything needed to rebuild its
/// stream from a given point.
///
/// This exists because rodio cannot tell us *why* a source stopped. A decoder
/// whose next read fails is dropped exactly like one that reached the end of
/// the file, so a network stall, a seek the ring buffer could not serve, and a
/// finished song all arrive as the same silent empty queue. Knowing how long
/// the track is, and how far it got, is what separates them.
struct Track {
    url: String,
    /// Representation behind `url`. Byte offsets are interchangeable only when
    /// this identity matches a refreshed URL.
    format: AudioFormat,
    /// The video this is, so a dead stream can be re-resolved rather than
    /// reopened at the URL that just refused us.
    id: String,
    /// What the current stream's downloader hit, if anything. This is the one
    /// piece of hard evidence in the whole decision below -- everything else is
    /// inference from the clock. It is also how a fresh URL is handed down to a
    /// download that has been refused. See [`chunked::StreamLink`].
    link: StreamLink,
    /// Length according to the container. `None` for a livestream, which has no
    /// end to fall short of -- so a drained source is taken at its word unless
    /// the downloader recorded a reason not to.
    total: Option<Duration>,
    /// Track time the current rodio source begins at. Non-zero once a stream
    /// has been rebuilt: rodio's clock restarts with every source it is given.
    offset: Duration,
    /// Last position published, and where a rebuild picks up.
    position: Duration,
    /// Where a seek was aimed, until the stream is seen to have played on past
    /// it. `None` the rest of the time.
    ///
    /// A seek is answered before it is carried out, and answered `Ok` either
    /// way: rodio reports the position it was asked for, and the decoder only
    /// discovers whether the stream could follow when it reads the next packet.
    /// If it could not, the source ends the way a finished track does -- so
    /// without this the recovery below would pick up at the position the dead
    /// decoder was left reporting, which is the target it never reached, or
    /// call the track finished and move on to the next song.
    seeking_to: Option<Duration>,
    rebuilds: u8,
}

/// Why the queue went empty, decided before anything is touched so the caller
/// is free to replace the track it was read from.
enum Ending {
    /// The track ran out, which is the ordinary case.
    Finished,
    /// The stream died this far in. Worth another attempt.
    Stalled(Duration),
    /// The stream died and the rebuild budget is spent.
    GaveUp {
        at: Duration,
        /// `None` for a livestream, which never had a length to fall short of.
        total: Option<Duration>,
        /// What the downloader hit, when it recorded anything. Carried so the
        /// message can name a cause instead of only a position.
        fault: Option<StreamFault>,
    },
}

impl Track {
    fn is_live(&self) -> bool {
        self.total.is_none() && mtui_resolver::hls::is_playlist(&self.url)
    }

    /// Device/source clocks can drain to zero while a replacement is opening.
    fn resume_at(&self, clock: Duration) -> Duration {
        self.seeking_to.unwrap_or_else(|| self.position.max(self.offset.saturating_add(clock)))
    }

    fn commit_stream(&mut self, total: Option<Duration>, link: StreamLink, from: Duration) {
        self.link = link;
        if total.is_some() {
            self.total = total;
        }
        self.offset = from;
        self.position = from;
        self.seeking_to = None;
    }

    /// Returns the budget once the current stream has played for [`PROGRESS`].
    ///
    /// Progress is measured from where this stream started rather than from the
    /// start of the track, so it means "this rebuild worked", which is the only
    /// thing the budget is protecting against.
    fn note_progress(&mut self) {
        if self.position >= self.offset + PROGRESS {
            self.rebuilds = 0;
        }
    }

    /// Records a seek to `target` as outstanding.
    ///
    /// Not past the end, where a seek is answered by saturating at it: there is
    /// nothing left for the stream to have failed to reach, and holding a
    /// target it can never play past would answer the last seek of a track with
    /// a stream reopened only to find it over.
    #[cfg(test)]
    fn aim_at(&mut self, target: Duration) {
        self.seeking_to = match self.total {
            Some(total) if target + END_GRACE >= total => None,
            _ => Some(target),
        };
    }

    /// Records where the stream has played to, and with it whether a seek has
    /// been reached.
    ///
    /// A seek is believed once the stream has played on *past* it. Until then
    /// rodio is only repeating the position it was asked to seek to, which a
    /// stream that could not follow it never reached.
    fn played_to(&mut self, position: Duration) {
        self.position = position;
        if self.seeking_to.is_some_and(|target| position > target) {
            self.seeking_to = None;
        }
    }

    fn ending(&self) -> Ending {
        // Where a rebuild picks up. A source that drained with a seek still
        // outstanding never played from where it was sent, so recovery aims at
        // the target rather than at the position it was left reporting.
        let from = self.seeking_to.unwrap_or(self.position);
        let fault = self.link.fault();

        // The end-of-track tests give way while a seek is outstanding: a drain
        // there is the seek having failed, however near the end of the track it
        // landed, and reading it as Finished would answer a rewind by playing
        // the next song.
        if self.seeking_to.is_none() {
            match self.total {
                // The music played. A refusal on the last chunk is real but no
                // longer interesting -- rebuilding here would replay the last
                // few seconds only to arrive at the same end.
                Some(total) if self.position + END_GRACE >= total => return Ending::Finished,
                // Fell short of a stated length: a stall, as it always was.
                Some(_) => {}
                // No stated length, and the downloader recorded nothing wrong.
                // A livestream has no end to have fallen short of, so a drain
                // is taken at its word.
                None if fault.is_none() => return Ending::Finished,
                // No stated length, but the stream died of something nameable.
                // This is the case that used to advance silently to the next
                // song: a fragmented container states no duration, so every
                // mid-track refusal on one was read as a track that ended.
                None => {}
            }
        }

        if self.url.starts_with("local:") || self.rebuilds >= MAX_REBUILDS {
            Ending::GaveUp {
                at: from,
                total: self.total,
                fault,
            }
        } else {
            Ending::Stalled(from)
        }
    }
}

/// `M:SS`, for the one place the player has to name a position itself.
fn clock(d: Duration) -> String {
    let secs = d.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Player thread body. Owns the output device, the decoder, and the runtime.
fn run(
    rx: Receiver<Command>,
    events: Sender<PlayerEvent>,
    snapshot: Arc<Mutex<Snapshot>>,
    initial_volume: f32,
    output_device: Option<String>,
    active_stream: Arc<Mutex<Option<StreamLink>>>,
) {
    // One worker thread, dedicated to stream-download's downloader task.
    //
    // This must be a multi-thread runtime even though there is only ever one
    // task. The decoder reads synchronously from *this* thread while the
    // downloader needs to keep filling the ring buffer; a current-thread
    // runtime only polls spawned tasks inside `block_on`, so the first read
    // after `block_on` returns would block forever with the downloader parked.
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            set_error(&snapshot, format!("could not start async runtime: {e}"));
            return;
        }
    };
    let runtime = PlaybackRuntime::new(runtime, active_stream.clone());

    // Opening the device can fail on a machine with no audio output at all.
    // Report it and idle rather than killing the app.
    let mut follow_default = output::DefaultFollow::new(output_device.is_none());
    let mut device = match output::open(output_device.as_deref()) {
        Ok(device) => device,
        Err(selected_error) if output_device.is_some() => {
            crate::runtime::diagnostics::warn(
                "player",
                &format!("saved audio output is unavailable: {selected_error:#}"),
            );
            update(&snapshot, |s| {
                s.error = Some("saved audio output unavailable; using system default".to_string());
            });
            match output::open(None) {
                Ok(device) => {
                    follow_default.select(true);
                    let _ = events.send(PlayerEvent::OutputChanged { id: None, name: device.name.clone() });
                    device
                }
                Err(default_error) => {
                    set_error(
                        &snapshot,
                        format!("no audio output device: {default_error:#}"),
                    );
                    return;
                }
            }
        }
        Err(e) => {
            set_error(&snapshot, format!("no audio output device: {e:#}"));
            return;
        }
    };
    let mut player = rodio::Player::connect_new(device.sink.mixer());
    let mut volume = initial_volume;
    player.set_volume(volume);

    // Wake at least every TICK even with no commands pending, so the published
    // position stays live and end-of-track is noticed. A purely command-driven
    // loop would freeze the clock the moment the queue went quiet.
    const TICK: Duration = Duration::from_millis(50);
    // Around the end of a song, where every wait is heard as silence.
    const ENDING_TICK: Duration = Duration::from_millis(5);
    const ENDING: Duration = Duration::from_millis(500);

    // Mirrored rather than read back out of the snapshot, so the tick below can
    // branch on the state without taking the lock the UI is reading through.
    let mut state = PlayState::Idle;
    let mut track: Option<Track> = None;
    // Retain an initial refusal until the already-running full resolver answers.
    // A new user choice or Stop cancels it before that answer can start audio.
    let mut failed_start: Option<(String, String)> = None;
    let mut start_retries = 0u8;
    // Commands pulled off the channel ahead of time, which is how opening a
    // stream can notice that it has been superseded. Drained before the channel
    // is read again, so nothing here waits longer than it would have.
    let mut queued: VecDeque<Command> = VecDeque::new();
    // Whether a fresh URL has already been asked for and not yet answered, so a
    // downloader waiting ten seconds is not asked about forty times over.
    let mut asked_for_url = false;

    loop {
        let ending = track.as_ref().is_some_and(|cur| cur.total.is_some_and(|total| cur.position + ENDING >= total));
        let interval = match state {
            PlayState::Playing if ending => ENDING_TICK,
            PlayState::Playing => TICK,
            _ => Duration::from_millis(250),
        };
        let cmd = match queued.pop_front() {
            Some(cmd) => Some(cmd),
            None => match rx.recv_timeout(interval) {
                Ok(cmd) => Some(cmd),
                Err(RecvTimeoutError::Timeout) => None,
                // The Player handle was dropped; nothing can command us again.
                Err(RecvTimeoutError::Disconnected) => break,
            },
        };

        if let Some(cmd) = cmd {
            match cmd {
                Command::Load { title } => {
                    failed_start = None;
                    start_retries = 0;
                    player.stop();
                    track = None;
                    state = PlayState::Buffering;
                    update(&snapshot, |s| {
                        s.state = PlayState::Buffering;
                        s.title = title;
                        s.position = Duration::ZERO;
                        s.error = None;
                        s.live = false;
                    });
                }
                Command::Prepare { url } => runtime.prepare(url),
                Command::Play {
                    url,
                    format,
                    title,
                    id,
                } => {
                    failed_start = None;
                    update(&snapshot, |s| {
                        s.state = PlayState::Buffering;
                        s.title = title.clone();
                        s.position = Duration::ZERO;
                        s.error = None;
                        s.live = false;
                    });
                    // The loop's own copy is left alone until this settles: the
                    // open below blocks, and nothing can read it in the
                    // meantime. What the UI renders is the snapshot above.
                    match open_stream(&runtime, &url, Duration::ZERO, false) {
                        Ok((decoder, total, link)) => {
                            // Opening blocks this thread for a second or more,
                            // and whatever arrived during it is newer than this
                            // track. Starting it now would mean a burst of the
                            // song the user just left before the one they chose
                            // -- so the stream is dropped unheard.
                            if drain(&rx, &mut queued) {
                                continue;
                            }
                            if let Err(error) = play_source(&runtime, &player, decoder, &link, Duration::ZERO, false) {
                                if !link.cancelled() {
                                    player.stop();
                                    track = None;
                                    state = PlayState::Idle;
                                    set_error(&snapshot, format!("{error:#}"));
                                }
                                continue;
                            }
                            if let Some(duration) = total {
                                let _ = events.send(PlayerEvent::Length { id: id.clone(), duration });
                            }
                            track = Some(Track {
                                url,
                                format,
                                id,
                                link,
                                total,
                                offset: Duration::ZERO,
                                position: Duration::ZERO,
                                seeking_to: None,
                                rebuilds: 0,
                            });
                            state = set_state(&snapshot, PlayState::Playing);
                        }
                        Err(e) => {
                            if drain(&rx, &mut queued) {
                                continue;
                            }
                            player.stop();
                            track = None;
                            if start_retries == 0 && !url.starts_with("local:") {
                                start_retries += 1;
                                failed_start = Some((id.clone(), title));
                                state = set_state(&snapshot, PlayState::Buffering);
                                let _ = events.send(PlayerEvent::NeedsUrl { id, from: Duration::ZERO });
                            } else {
                                state = PlayState::Idle;
                                set_error(&snapshot, format!("{e:#}"));
                            }
                        }
                    }
                }
                Command::Resume { url, format, from } => {
                    if let Some((id, title)) = failed_start.take() {
                        queued.push_front(Command::Play { id, title, url, format });
                        continue;
                    }
                    // Nothing to carry on: the track was stopped or replaced
                    // while the app was resolving. The URL just fetched is
                    // simply dropped -- starting it would play a song the user
                    // has already left.
                    let Some(cur) = track.as_mut() else {
                        continue;
                    };

                    // A background replacement may have answered the same
                    // refusal while this resolve was still in flight. Once the
                    // downloader is healthy again, this response carries a
                    // stale `from`; rebuilding from it would replay the start
                    // of the song several seconds into playback.
                    if resume_is_stale(state, cur.link.wants_url().is_some()) {
                        continue;
                    }
                    // Buffered audio may have continued for seconds while the
                    // resolver worked. Resume from where it is now, rather than
                    // replaying the earlier position carried by the request.
                    let from = resume_position(state, from, cur.position);
                    // A seek made while paused may have needed this URL.
                    let paused = state == PlayState::Paused
                        || (state == PlayState::Buffering && player.is_paused());
                    let can_splice = same_representation(cur.format, format)
                        && same_file(&cur.url, &url);

                    // The stream is still running and only wants a signature
                    // that is still honoured. Handing the URL straight down to
                    // the chunk loop is the cheap path: it re-asks for the byte
                    // range it was refused, and the music never stops.
                    //
                    // Rebuilding instead would restart the decoder and wind it
                    // forward from byte zero to get back to where it already
                    // was -- audible, and pointless when the bytes are simply
                    // waiting behind a URL that has been replaced.
                    if can_splice
                        && cur.link.wants_url().is_some()
                        && cur.link.supply_url(&url)
                    {
                        cur.url = url;
                        continue;
                    }

                    // A byte offset in one AAC representation is unrelated to
                    // the same offset in another. End the downloader's wait and
                    // rebuild from track time instead of splicing the files.
                    cur.link.decline();
                    // Buffered audio keeps advancing while a different encoding
                    // opens. Sample the outgoing clock after that network wait.
                    let result = if matches!(state, PlayState::Playing | PlayState::Paused) {
                        replace_running_stream(&runtime, &player, &mut track, url, format, paused)
                    } else {
                        cur.url = url;
                        cur.format = format;
                        start_stream(&runtime, &player, &cur.url, from, paused)
                            .map(|(total, link)| cur.commit_stream(total, link, from))
                    };
                    match result {
                        Ok(()) => {
                            state = set_state(&snapshot, if paused {
                                PlayState::Paused
                            } else {
                                PlayState::Playing
                            });
                        }
                        Err(e) => {
                            player.stop();
                            track = None;
                            state = PlayState::Idle;
                            set_error(
                                &snapshot,
                                format!("stream stopped at {}: {e:#}", clock(from)),
                            );
                        }
                    }
                }
                Command::ResumeFailed { why } => {
                    failed_start = None;
                    // Let a downloader still waiting stop waiting. Without
                    // this it sits out its whole timeout for an answer that
                    // has already come back empty.
                    if let Some(cur) = track.as_ref() {
                        cur.link.decline();
                    }
                    player.stop();
                    track = None;
                    state = PlayState::Idle;
                    set_error(&snapshot, why);
                }
                Command::TogglePause => {
                    if player.is_paused() {
                        player.play();
                        state = set_state(&snapshot, PlayState::Playing);
                    } else {
                        player.pause();
                        state = set_state(&snapshot, PlayState::Paused);
                    }
                }
                Command::SetPaused(paused) => {
                    if track.is_some() {
                        if paused { player.pause(); } else { player.play(); }
                        state = set_state(&snapshot, if paused { PlayState::Paused } else { PlayState::Playing });
                    }
                }
                Command::Stop => {
                    failed_start = None;
                    player.stop();
                    track = None;
                    state = PlayState::Idle;
                    update(&snapshot, |s| {
                        s.state = PlayState::Idle;
                        s.position = Duration::ZERO;
                        s.title.clear();
                    });
                }
                // There is no other place in a live stream to go to.
                Command::Seek(_) | Command::SeekToEnd(_) if track.as_ref().is_some_and(Track::is_live) => {}
                Command::Seek(target) => {
                    // Never wait for rodio's seek feedback on this worker. Its
                    // audio callback can be waiting for a URL that only this
                    // worker can deliver, or end before acknowledging the seek.
                    // Prepare a cancellable decoder in track time instead.
                    if drain(&rx, &mut queued)
                        || queued.iter().any(|cmd| matches!(cmd, Command::Seek(_) | Command::SeekToEnd(_)))
                    {
                        continue;
                    }
                    state = rebuild(&runtime, &player, &events, &snapshot, &mut track, target, &rx, &mut queued);
                    if drain(&rx, &mut queued)
                        || queued.iter().any(|cmd| matches!(cmd, Command::Seek(_) | Command::SeekToEnd(_)))
                    {
                        continue;
                    }
                }
                Command::SeekToEnd(target) => {
                    state = finish_at_end(&player, &snapshot, &mut track, state, target);
                    continue;
                }
                Command::SetVolume(v) => {
                    volume = normalized_volume(v);
                    player.set_volume(volume);
                    update(&snapshot, |s| s.volume = volume);
                }
                Command::SetOutput(id) => {
                    match output::switch(
                        &runtime,
                        &mut device,
                        &mut player,
                        &mut track,
                        state,
                        volume,
                        id.as_deref(),
                    ) {
                        Ok(name) => {
                            follow_default.select(id.is_none());
                            let _ = events.send(PlayerEvent::OutputChanged { id, name });
                        }
                        Err(error) => {
                            let why = format!("could not switch audio output: {error:#}");
                            crate::runtime::diagnostics::warn("player", &why);
                            let _ = events.send(PlayerEvent::OutputChangeFailed { why });
                        }
                    }
                }
                Command::Shutdown => break,
            }
        }

        if let Ok(mut active) = active_stream.lock() {
            *active = track.as_ref().map(|cur| cur.link.clone());
        }
        // Runs on every tick as well as after every command.
        let drained = player.empty();
        if let Some(cur) = track.as_mut() {
            if !drained {
                cur.played_to(cur.offset + cur.link.played());
            }
            if !drained {
                cur.note_progress();
            }
            let (position, live) = (cur.position, cur.is_live());
            update(&snapshot, |s| (s.position, s.live) = (position, live));
        }

        let active = device.id.clone();
        let failed = device.failed();
        if let Some(Err(error)) = follow_default.poll(
            Instant::now(), active.as_deref(), failed, output::default_id,
            || output::switch(&runtime, &mut device, &mut player, &mut track, state, volume, None),
        ) {
            crate::runtime::diagnostics::warn("player", &format!("could not follow the system default audio output; will retry: {error:#}"));
        }

        // A download that has been refused mid-stream, asking for a signature
        // that is still honoured. Answered while the audio keeps
        // playing: the ring buffer holds about thirty seconds and a resolve
        // costs a fraction of that, so the swap is inaudible and nothing above
        // the chunk loop ever learns it happened.
        //
        // Checked before the drain test below, because catching it here is what
        // stops it ever becoming a drain.
        if let Some(cur) = track.as_ref()
            && !asked_for_url
            && cur.link.wants_url().is_some()
        {
            asked_for_url = events
                .send(PlayerEvent::NeedsUrl {
                    id: cur.id.clone(),
                    from: cur.position,
                })
                .is_ok();
            if !asked_for_url {
                // Nobody can answer, so let the downloader stop waiting and
                // fail in the open rather than sitting out its whole timeout.
                cur.link.decline();
            }
        }
        // The request was answered, or the downloader gave up on it. Either way
        // the next refusal is a new question.
        if track
            .as_ref()
            .is_none_or(|cur| cur.link.wants_url().is_none())
        {
            asked_for_url = false;
        }

        // rodio drains its queue when a source ends -- and it ends a source
        // whose next read failed exactly as it ends a finished one, with no
        // error anywhere. `empty()` is also true while idle, so only a state
        // that was actually running can mean anything by it.
        // An armed replacement may have started a new source since the first
        // empty() check. The old queue's drain says nothing about that source.
        if !player.empty() || state != PlayState::Playing {
            continue;
        }
        match track.as_ref().map_or(Ending::Finished, Track::ending) {
            Ending::Finished => {
                track = None;
                state = set_state(&snapshot, PlayState::Idle);
            }
            Ending::Stalled(from) => {
                // Only an automatic retry spends the budget. A rebuild the user
                // asked for by seeking is not the failure it guards against.
                if let Some(cur) = track.as_mut() {
                    cur.rebuilds += 1;
                }
                // Asks the app for a fresh URL rather than reopening the one
                // that just died. Reopening was the whole reason this path
                // could not recover: a URL googlevideo has stopped serving past
                // some byte refuses the same byte every time, so all three
                // attempts died at the same place within a few seconds of each
                // other and the budget was gone before the network was.
                state = request_url(&events, &snapshot, &mut track, from);
            }
            Ending::GaveUp { at, total, fault } => {
                track = None;
                state = PlayState::Idle;
                // Silence with a full progress bar is the worst outcome here:
                // it tells the user their music stopped and nothing else.
                set_error(&snapshot, stopped_message(at, total, fault));
            }
        }
    }

    player.stop();
}

fn normalized_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

fn finish_at_end(
    player: &rodio::Player,
    snapshot: &Arc<Mutex<Snapshot>>,
    track: &mut Option<Track>,
    state: PlayState,
    target: Duration,
) -> PlayState {
    let Some(cur) = track.as_mut() else { return state; };
    cur.link.cancel();
    player.stop();
    cur.position = cur.total.unwrap_or(target);
    cur.offset = cur.position;
    cur.seeking_to = None;
    update(snapshot, |s| s.position = cur.position);
    if state == PlayState::Paused { return state; }
    *track = None;
    set_state(snapshot, PlayState::Idle)
}

/// Whether byte offsets in two resolved URLs name the same media bytes.
/// Unknown identities are rebuilt by track time; guessing here can splice two
/// different AAC encodes at the same numeric byte offset.
fn same_representation(current: AudioFormat, fresh: AudioFormat) -> bool {
    current.itag.is_some() && current == fresh
}

/// An itag identifies a quality, not necessarily the same encoded file. Only
/// splice byte ranges when both signed URLs identify the same size and revision.
///
/// Playlists are spliced by segment, see [`hls`], which compares their contents.
fn same_file(current: &str, fresh: &str) -> bool {
    if let Some(current) = mtui_resolver::hls::playlist_identity(current) {
        return Some(current) == mtui_resolver::hls::playlist_identity(fresh);
    }
    fn identity(url: &str) -> Option<(u64, u64)> {
        let url = reqwest::Url::parse(url).ok()?;
        let mut length = None;
        let mut modified = None;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "clen" => length = value.parse::<u64>().ok(),
                "lmt" => modified = value.parse::<u64>().ok(),
                _ => {}
            }
        }
        Some((length.filter(|length| *length > 0)?, modified?))
    }
    identity(current).is_some_and(|current| Some(current) == identity(fresh))
}

fn resume_is_stale(state: PlayState, downloader_waiting: bool) -> bool {
    state == PlayState::Playing && !downloader_waiting
}

fn resume_position(state: PlayState, requested: Duration, current: Duration) -> Duration {
    match state {
        PlayState::Playing | PlayState::Paused => current,
        _ => requested,
    }
}

/// Opens a different representation while the old buffered source keeps
/// playing, then commits at the position reached after the open completed.
fn replace_running_stream(
    runtime: &PlaybackRuntime,
    player: &rodio::Player,
    track: &mut Option<Track>,
    url: String,
    format: AudioFormat,
    paused: bool,
) -> Result<()> {
    let near = track.as_ref().map(|cur| cur.resume_at(cur.link.played())).unwrap_or_default();
    let (decoder, total, link) = open_stream(runtime, &url, near, true)?;
    let Some(cur) = track.as_mut() else {
        return Ok(());
    };
    let from = cur.resume_at(cur.link.played());
    play_source(runtime, player, decoder, &link, from, paused)?;
    cur.link.cancel();
    cur.url = url;
    cur.format = format;
    cur.commit_stream(total, link, from);
    Ok(())
}

/// Names where playback stopped, and why when the reason was recorded.
///
/// The position alone was all this could ever say before, because by the time
/// the player noticed silence the reason had been discarded three layers down.
/// "stopped at 0:31 of 3:44" tells the user what they can already hear;
/// "(HTTP 403 at 1.0 MiB)" tells them, and a bug report, which of several very
/// different faults it was.
fn stopped_message(at: Duration, total: Option<Duration>, fault: Option<StreamFault>) -> String {
    let mut msg = match total {
        Some(total) => format!("stream stopped at {} of {}", clock(at), clock(total)),
        None => format!("stream stopped at {}", clock(at)),
    };
    if let Some(fault) = fault {
        msg.push_str(&format!(" ({fault})"));
    }
    msg
}

/// Asks the app for a fresh URL for the current track, to carry on from `from`.
///
/// The counterpart to [`rebuild`], and the difference between them is the whole
/// fix for tracks that stopped a few seconds in. A rebuild reopens the URL in
/// hand, which is right when the stream is healthy and the user simply wants to
/// be somewhere else in it. It is exactly wrong when the stream *died*: the
/// commonest cause is googlevideo refusing to serve past some byte on that
/// particular signed URL, and reopening it walks into the same refusal at the
/// same offset every time.
///
/// So this hands the problem to the app, which owns the resolver and the cache,
/// and parks in `Buffering` until [`Command::Resume`] arrives.
fn request_url(
    events: &Sender<PlayerEvent>,
    snapshot: &Arc<Mutex<Snapshot>>,
    track: &mut Option<Track>,
    from: Duration,
) -> PlayState {
    let Some(cur) = track.as_mut() else {
        return PlayState::Idle;
    };
    cur.offset = from;
    cur.position = from;
    // A fresh stream wound forward lands where it was told to by construction,
    // so nothing is left outstanding for the recovery above to aim at.
    cur.seeking_to = None;
    let id = cur.id.clone();

    update(snapshot, |s| {
        s.state = PlayState::Buffering;
        s.position = from;
    });

    if events.send(PlayerEvent::NeedsUrl { id, from }).is_err() {
        // The app is gone, so nothing is ever going to answer. Better to stop
        // than to sit in `Buffering` forever.
        *track = None;
        set_error(snapshot, format!("stream stopped at {}", clock(from)));
        return PlayState::Idle;
    }

    PlayState::Buffering
}

/// Reopens the current track's stream so it plays from `from`, and reports the
/// state to settle in.
///
/// Used for a seek the user asked for, where the URL in hand is known good --
/// the stream was playing a moment ago. A stream that *died* is recovered
/// through [`request_url`] instead, which replaces the URL rather than trusting
/// it. A fresh stream can be wound forward to any point in the track, so that
/// is what a rebuild is.
#[allow(clippy::too_many_arguments)]
fn rebuild(
    runtime: &PlaybackRuntime,
    player: &rodio::Player,
    events: &Sender<PlayerEvent>,
    snapshot: &Arc<Mutex<Snapshot>>,
    track: &mut Option<Track>,
    from: Duration,
    rx: &Receiver<Command>,
    queued: &mut VecDeque<Command>,
) -> PlayState {
    let Some(cur) = track.as_mut() else {
        return PlayState::Idle;
    };
    cur.offset = from;
    cur.position = from;
    // A fresh stream wound forward lands where it was told to by construction,
    // so nothing is left outstanding for the recovery above to aim at.
    cur.seeking_to = None;
    let url = cur.url.clone();
    cur.link.cancel();
    player.stop();

    update(snapshot, |s| {
        s.state = PlayState::Buffering;
        s.position = from;
    });

    let paused = player.is_paused();
    match start_stream(runtime, player, &url, from, paused) {
        Ok((total, link)) => {
            // The old stream's log described a stream that no longer exists.
            // Leaving it in place would let a fault from before the seek decide
            // how the *next* drain is read.
            if let Some(cur) = track.as_mut() {
                cur.commit_stream(total, link, from);
            }
            set_state(snapshot, if paused { PlayState::Paused } else { PlayState::Playing })
        }
        Err(e) => {
            // The newer command owns the next state. Keep the track identity
            // for a replacement seek and do not report cancellation as failure.
            let interrupted = drain(rx, queued) || queued.iter().any(|cmd| {
                matches!(cmd, Command::Seek(_) | Command::SeekToEnd(_) | Command::SetOutput(_))
            });
            if interrupted {
                return set_state(snapshot, if paused { PlayState::Paused } else { PlayState::Buffering });
            }
            player.stop();
            // A song's links expire after some hours, for example during a long
            // pause. Ask for new ones rather than giving the song up.
            if let Some(cur) = track.as_mut()
                && mtui_resolver::hls::is_playlist(&cur.url)
                && cur.rebuilds < MAX_REBUILDS
            {
                cur.rebuilds += 1;
                return request_url(events, snapshot, track, from);
            }
            *track = None;
            set_error(
                snapshot,
                format!("stream stopped at {}: {e:#}", clock(from)),
            );
            PlayState::Idle
        }
    }
}

/// Takes everything waiting on the channel, reporting whether any of it makes
/// the stream just opened not worth starting.
///
/// Only the commands that replace what is playing count. A volume change or a
/// pause arriving during an open says nothing about which track the user wants;
/// they are queued and applied to the track once it starts, as they would have
/// been anyway.
fn drain(rx: &Receiver<Command>, queued: &mut VecDeque<Command>) -> bool {
    let mut superseded = false;
    while let Ok(cmd) = rx.try_recv() {
        superseded |= matches!(
            cmd,
            Command::Load { .. } | Command::Play { .. } | Command::Stop | Command::Shutdown
        );
        queued.push_back(cmd);
    }
    superseded
}

/// Opens the network stream and decodes its header, without touching playback.
///
/// Separate from [`play_source`] because this is the part that blocks -- a
/// second or more of network -- and what the user wants can change inside it.
/// Nothing audible happens until the caller commits.
///
/// Returns the track's length when the container states one, read here because
/// it is the only place it can be had: it is what tells a track that ended from
/// a stream that died.
///
/// How the stream is handed to symphonia -- and why it is left unable to seek
/// backwards in it -- is [`backend::decoder`].
///
/// `at` is where playback will start. A playlist opens at the segment for that
/// time; any other stream still opens at the beginning.
fn open_stream(
    runtime: &PlaybackRuntime,
    url: &str,
    at: Duration,
    seeking: bool,
) -> Result<(
    decoder::AacDecoder,
    Option<Duration>,
    StreamLink,
)> {
    let started = Instant::now();
    let link = StreamLink::default();
    runtime.activate(&link);
    let guard = seeking.then(|| link.begin_seek(runtime, SEEK_TIMEOUT));
    if url.starts_with("local:") {
        let decoder = decoder::AacDecoder::local(crate::source::local::open(url)?)?;
        let total = decoder.total_duration();
        return Ok((decoder, total, link));
    }
    let first = at.is_zero().then(|| runtime.take_prepared(url)).flatten();
    let opened = runtime.block_on(async {
        let mut opening = std::pin::pin!(async {
            if mtui_resolver::hls::is_playlist(url) {
                hls::open(&runtime.client, url, at, first, &link).await.map(Stream::Segments)
            } else {
                backend::open_with_link(url, link.clone()).await.map(|(stream, _)| Stream::File(stream))
            }
        });
        loop {
            if link.cancelled() {
                anyhow::bail!(if link.seek_timed_out() { "seek timed out" } else { "stream opening interrupted" });
            }
            if let Ok(result) = tokio::time::timeout(Duration::from_millis(40), &mut opening).await {
                break result;
            }
        }
    });
    let elapsed = started.elapsed().as_millis();
    crate::runtime::diagnostics::info(
        "player",
        &format!(
            "stream prefetch {} in {elapsed} ms",
            if opened.is_ok() {
                "completed"
            } else {
                "failed"
            }
        ),
    );
    let stream = opened?;

    let started = Instant::now();
    let decoded = match stream {
        Stream::Segments(opened) => decoder::AacDecoder::segments(opened).context("could not decode audio stream"),
        Stream::File(stream) => backend::decoder(stream),
    };
    drop(guard);
    if link.cancelled() {
        anyhow::bail!(if link.seek_timed_out() { "seek timed out" } else { "stream opening interrupted" });
    }
    let elapsed = started.elapsed().as_millis();
    crate::runtime::diagnostics::info(
        "player",
        &format!(
            "decoder initialization {} in {elapsed} ms",
            if decoded.is_ok() {
                "completed"
            } else {
                "failed"
            }
        ),
    );
    let decoder = decoded?;
    let total = decoder.total_duration();
    Ok((decoder, total, link))
}

enum Stream {
    Segments(hls::Opened),
    File(backend::AudioStream),
}

/// Hands an opened stream to rodio, starting `skip` into the track.
fn play_source(
    runtime: &PlaybackRuntime,
    player: &rodio::Player,
    decoder: decoder::AacDecoder,
    link: &StreamLink,
    skip: Duration,
    paused: bool,
) -> Result<()> {
    let skip = skip.saturating_sub(decoder.start());
    let guard = link.begin_seek(runtime, SEEK_TIMEOUT);
    // Winding happens before touching rodio. Waiting for the audio callback's
    // seek acknowledgement can permanently strand the command worker.
    let source: Box<dyn Source<Item = f32> + Send> = if skip.is_zero() {
        Box::new(decoder)
    } else {
        Box::new(decoder.skip_duration(skip))
    };
    drop(guard);
    if link.cancelled() {
        anyhow::bail!(if link.seek_timed_out() { "seek timed out" } else { "seek interrupted" });
    }
    // Replace whatever was playing; rodio queues appended sources otherwise.
    let source = pcm::Pcm::prepare(source, link)?;
    player.stop();
    if paused { player.pause(); }
    player.append(source);
    if !paused { player.play(); }
    Ok(())
}

/// Opens and prepares a replacement for the current track. Its download stays
/// reachable from the UI so a newer command can interrupt synchronous reads.
fn start_stream(
    runtime: &PlaybackRuntime,
    player: &rodio::Player,
    url: &str,
    skip: Duration,
    paused: bool,
) -> Result<(Option<Duration>, StreamLink)> {
    let (decoder, total, link) = open_stream(runtime, url, skip, true)?;
    play_source(runtime, player, decoder, &link, skip, paused)?;
    Ok((total, link))
}

/// Publishes a state and hands it back, so the loop's copy and the snapshot
/// cannot drift apart.
fn set_state(snapshot: &Arc<Mutex<Snapshot>>, state: PlayState) -> PlayState {
    update(snapshot, |s| s.state = state);
    state
}

fn update(snapshot: &Arc<Mutex<Snapshot>>, f: impl FnOnce(&mut Snapshot)) {
    if let Ok(mut s) = snapshot.lock() {
        f(&mut s);
    }
}

fn set_error(snapshot: &Arc<Mutex<Snapshot>>, msg: String) {
    use crate::runtime::diagnostics;
    diagnostics::note_playback_failure("Audio player failed");
    diagnostics::error("player", &msg);
    update(snapshot, |s| {
        s.state = PlayState::Idle;
        s.error = Some(msg);
    });
}

#[cfg(test)]
#[path = "seek_tests.rs"]
mod seek_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "uses a local AAC fixture (MTUI_AUDIO_FIXTURE), zero-volume audio, and loopback HTTP"]
    fn initial_403_recovers_once_and_stop_cancels_a_late_replacement() {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let done = Arc::new(AtomicBool::new(false));
        let server_done = done.clone();
        let audio = std::fs::read(std::env::var_os("MTUI_AUDIO_FIXTURE").expect("set MTUI_AUDIO_FIXTURE to an AAC/MP4 test file")).unwrap();
        let server = thread::spawn(move || {
            while !server_done.load(Ordering::Relaxed) {
                let Ok((mut socket, _)) = listener.accept() else { thread::sleep(Duration::from_millis(5)); continue; };
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut request = [0; 4096];
                let read = socket.read(&mut request).unwrap_or(0);
                let text = String::from_utf8_lossy(&request[..read]);
                if text.contains("/deny") {
                    let _ = socket.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                } else {
                    let lower = text.to_ascii_lowercase();
                    let (start, end) = lower.lines().find_map(|line| line.strip_prefix("range: bytes="))
                        .and_then(|range| range.split_once('-')).map(|(start, end)| (start.parse::<usize>().unwrap_or(0), end.parse::<usize>().unwrap_or(audio.len() - 1)))
                        .unwrap_or((0, audio.len() - 1));
                    let end = end.min(audio.len() - 1);
                    if start <= end {
                        let _ = write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/mp4\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nConnection: close\r\n\r\n", end - start + 1, audio.len());
                        let _ = socket.write_all(&audio[start..=end]);
                    }
                }
            }
        });
        let player = Player::spawn(0.0, None).unwrap();
        let choose = || {
            player.send(Command::Load { title: "Fixture".into() }).unwrap();
            player.send(Command::Play { url: format!("{base}/deny"), format: AudioFormat { itag: None }, title: "Fixture".into(), id: "fixture".into() }).unwrap();
        };
        let wait_for_recovery = || {
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline {
                if let Some(PlayerEvent::NeedsUrl { id, from }) = player.poll_event() {
                    assert_eq!(id, "fixture"); assert!(from.is_zero()); return;
                }
                thread::sleep(Duration::from_millis(20));
            }
            panic!("initial refusal did not request recovery: {:?}", player.snapshot());
        };
        choose(); wait_for_recovery();
        player.send(Command::Resume { url: format!("{base}/valid"), format: AudioFormat { itag: None }, from: Duration::ZERO }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        while player.snapshot().position < Duration::from_millis(300) && Instant::now() < deadline { thread::sleep(Duration::from_millis(20)); }
        assert_eq!(player.snapshot().state, PlayState::Playing);
        assert!(player.snapshot().position >= Duration::from_millis(300));
        choose(); wait_for_recovery();
        player.send(Command::Stop).unwrap();
        player.send(Command::Resume { url: format!("{base}/valid"), format: AudioFormat { itag: None }, from: Duration::ZERO }).unwrap();
        thread::sleep(Duration::from_millis(300));
        assert_eq!(player.snapshot().state, PlayState::Idle);
        choose(); wait_for_recovery();
        player.send(Command::Resume { url: format!("{base}/deny"), format: AudioFormat { itag: None }, from: Duration::ZERO }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while player.snapshot().error.is_none() && Instant::now() < deadline { thread::sleep(Duration::from_millis(20)); }
        assert_eq!(player.snapshot().state, PlayState::Idle);
        assert!(player.snapshot().error.is_some());
        assert!(player.poll_event().is_none(), "a second refusal must not create an endless retry");
        drop(player); done.store(true, Ordering::Relaxed); server.join().unwrap();
    }

    fn track(position: u64, total: Option<u64>) -> Track {
        Track {
            url: "https://example.com/a.m4a".into(),
            format: AudioFormat { itag: Some(140) },
            id: "dQw4w9WgXcQ".into(),
            link: StreamLink::default(),
            total: total.map(Duration::from_secs),
            offset: Duration::ZERO,
            position: Duration::from_secs(position),
            seeking_to: None,
            rebuilds: 0,
        }
    }

    #[test]
    fn output_replacement_survives_drained_clocks_and_preserves_rewinds() {
        let mut current = track(80, Some(213));
        assert_eq!(current.resume_at(Duration::ZERO), Duration::from_secs(80));
        current.offset = Duration::from_secs(60);
        assert_eq!(current.resume_at(Duration::from_secs(25)), Duration::from_secs(85));
        current.aim_at(Duration::from_secs(20));
        assert_eq!(current.resume_at(Duration::ZERO), Duration::from_secs(20));
    }

    #[test]
    fn only_the_same_known_format_can_resume_at_a_byte_offset() {
        let known = AudioFormat { itag: Some(141) };
        assert!(same_representation(known, known));
        assert!(!same_representation(known, AudioFormat { itag: Some(140) }));
        assert!(!same_representation(
            AudioFormat { itag: None },
            AudioFormat { itag: None }
        ));
    }

    #[test]
    fn the_same_quality_does_not_prove_byte_offsets_are_interchangeable() {
        let original = "https://example.com/a?clen=1234&lmt=5678";
        assert!(same_file(original, "https://other.example/b?lmt=5678&clen=1234&expire=999"));
        assert!(!same_file(original, "https://example.com/b?clen=1234&lmt=5679"));
        assert!(!same_file(original, "https://example.com/b?clen=1235&lmt=5678"));
        assert!(!same_file("https://example.com/a", "https://example.com/a"));

        let playlist = |song: &str, signature: &str| format!(
            "https://manifest.example/api/manifest/hls_playlist/expire/{signature}/id/{song}/itag/234/playlist/index.m3u8");
        assert!(same_file(&playlist("a", "1"), &playlist("a", "2")));
        assert!(!same_file(&playlist("a", "1"), &playlist("b", "1")));
        assert!(!same_file(&playlist("a", "1"), original));
    }

    #[test]
    fn a_late_resume_is_ignored_after_the_downloader_recovered() {
        assert!(resume_is_stale(PlayState::Playing, false));
        assert!(!resume_is_stale(PlayState::Playing, true));
        assert!(!resume_is_stale(PlayState::Buffering, false));
    }

    #[test]
    fn a_representation_change_uses_the_position_reached_while_resolving() {
        let requested = Duration::from_secs(10);
        let current = Duration::from_secs(18);
        assert_eq!(resume_position(PlayState::Playing, requested, current), current);
        assert_eq!(resume_position(PlayState::Paused, requested, current), current);
        assert_eq!(resume_position(PlayState::Buffering, requested, current), requested);
    }

    #[test]
    fn resuming_resets_the_clock_origin_without_resetting_the_retry_budget() {
        let mut resumed = track(18, Some(213));
        resumed.rebuilds = 2;
        resumed.commit_stream(Some(Duration::from_secs(210)), StreamLink::default(), Duration::from_secs(18));
        resumed.played_to(resumed.offset + Duration::from_secs(1));
        resumed.note_progress();
        assert_eq!(resumed.position, Duration::from_secs(19));
        assert_eq!(resumed.rebuilds, 2, "a repeated failure spent no retry budget");
        resumed.played_to(resumed.offset + PROGRESS);
        resumed.note_progress();
        assert_eq!(resumed.rebuilds, 0);
        assert_eq!(resumed.total, Some(Duration::from_secs(210)));
    }

    /// The same track, whose downloader recorded a refusal at `offset`.
    fn faulted(position: u64, total: Option<u64>, offset: u64) -> Track {
        let cur = track(position, total);
        cur.link.record_for_test(StreamFault {
            status: Some(reqwest::StatusCode::FORBIDDEN),
            offset,
        });
        cur
    }

    /// The same track, with a seek to `target` outstanding.
    fn seeking(position: u64, total: Option<u64>, target: u64) -> Track {
        Track {
            seeking_to: Some(Duration::from_secs(target)),
            ..track(position, total)
        }
    }

    #[test]
    fn reaching_the_end_is_a_finished_track() {
        assert!(matches!(track(213, Some(213)).ending(), Ending::Finished));
    }

    #[test]
    fn the_last_partial_frame_still_counts_as_finished() {
        // The decoder yields slightly less than the container advertises, so an
        // exact match is not something a real track ever produces.
        assert!(matches!(track(211, Some(213)).ending(), Ending::Finished));
    }

    #[test]
    fn stopping_short_is_a_stall_worth_rebuilding() {
        let Ending::Stalled(from) = track(80, Some(213)).ending() else {
            panic!("a source that stopped 2 minutes early has not finished");
        };
        assert_eq!(
            from,
            Duration::from_secs(80),
            "rebuild picks up where it died"
        );
    }

    #[test]
    fn a_livestream_never_falls_short() {
        // Nothing states an end, so there is nothing to have stopped short of.
        assert!(matches!(track(80, None).ending(), Ending::Finished));
    }

    /// The silent-skip case, and the reason the downloader now writes down what
    /// it hit. A container that states no duration -- a livestream, or a
    /// fragmented mp4 whose sample table is short -- used to make every
    /// mid-track death indistinguishable from a track that ended, so the queue
    /// advanced to the next song with no error and no attempt to recover. A
    /// recorded refusal is evidence the position alone could never supply.
    #[test]
    fn a_livestream_that_was_refused_is_a_stall_not_an_ending() {
        let Ending::Stalled(from) = faulted(80, None, 1024 * 1024).ending() else {
            panic!("a stream refused mid-track has not finished, stated length or not");
        };
        assert_eq!(from, Duration::from_secs(80));
    }

    /// A refusal on the last chunk is real but no longer interesting: the music
    /// played. Recovering there would replay the last few seconds only to
    /// arrive at the same end, and would do it on every track whose final range
    /// request happens to be refused.
    #[test]
    fn a_fault_at_the_very_end_is_still_a_finished_track() {
        assert!(matches!(
            faulted(211, Some(213), 3_400_000).ending(),
            Ending::Finished
        ));
    }

    #[test]
    fn a_spent_budget_reports_instead_of_retrying() {
        let mut stuck = track(80, Some(213));
        stuck.rebuilds = MAX_REBUILDS;
        let Ending::GaveUp { at, total, .. } = stuck.ending() else {
            panic!("the budget is spent, so this must not ask for another rebuild");
        };
        assert_eq!(
            (at, total),
            (Duration::from_secs(80), Some(Duration::from_secs(213)))
        );
    }

    /// What the user is left with when nothing worked, and the one place the
    /// cause is allowed to reach them. "stopped at 0:31 of 3:33" describes what
    /// they can already hear; the fault names which of several very different
    /// failures it was.
    #[test]
    fn the_message_names_the_fault_when_one_was_recorded() {
        let mut stuck = faulted(31, Some(213), 1024 * 1024);
        stuck.rebuilds = MAX_REBUILDS;
        let Ending::GaveUp { at, total, fault } = stuck.ending() else {
            panic!("the budget is spent, so this must not ask for another rebuild");
        };
        assert_eq!(
            stopped_message(at, total, fault),
            "stream stopped at 0:31 of 3:33 (HTTP 403 at 1.0 MiB)"
        );

        // Nothing recorded, so nothing invented.
        assert_eq!(
            stopped_message(at, total, None),
            "stream stopped at 0:31 of 3:33"
        );

        // A livestream has no length to name, and saying "of 0:00" would be
        // worse than saying nothing.
        assert_eq!(stopped_message(at, None, None), "stream stopped at 0:31");
    }

    /// The rewind case: a stream that could not follow the seek ends silently,
    /// and picking up where the dead decoder claimed to be would put the audio
    /// back where the rewind started while the clock -- and the lyrics reading
    /// off it -- stayed at the target.
    #[test]
    fn a_drain_under_a_seek_is_recovered_at_the_target() {
        let Ending::Stalled(from) = seeking(80, Some(213), 45).ending() else {
            panic!("a source that drained under a seek has not finished");
        };
        assert_eq!(
            from,
            Duration::from_secs(45),
            "the rebuild picks up where the seek was aimed"
        );
    }

    /// Otherwise a rewind landing inside the last few seconds would be read as
    /// the track ending, and answered by playing the next song.
    #[test]
    fn a_seek_outstanding_is_never_a_finished_track() {
        assert!(matches!(
            seeking(213, Some(213), 200).ending(),
            Ending::Stalled(_)
        ));
        // Nor for a livestream, where a drain is otherwise always taken at its
        // word for want of anything to have fallen short of.
        assert!(matches!(seeking(80, None, 45).ending(), Ending::Stalled(_)));
    }

    #[test]
    fn a_seek_is_believed_once_the_stream_plays_past_it() {
        let mut rewinding = track(80, Some(213));
        rewinding.aim_at(Duration::from_secs(45));

        // Arriving at the target proves nothing: rodio reports the position it
        // was asked to seek to whether or not the stream could follow.
        rewinding.played_to(Duration::from_secs(45));
        assert_eq!(rewinding.seeking_to, Some(Duration::from_secs(45)));

        // Playing on from it could only have come from audio decoded there.
        rewinding.played_to(Duration::from_secs(46));
        assert_eq!(rewinding.seeking_to, None);
    }

    /// Otherwise pressing forward once more at the end of a song would open a
    /// stream only to discover the track was over.
    #[test]
    fn a_seek_past_the_end_is_not_held_outstanding() {
        let mut ending = track(211, Some(213));
        ending.aim_at(Duration::from_secs(240));
        assert_eq!(ending.seeking_to, None);
        // So a drain right afterwards is read as the track ending, which is
        // what it is, rather than as a seek to recover.
        assert!(matches!(ending.ending(), Ending::Finished));

        // A livestream has no end to have been sent past.
        let mut live = track(200, None);
        live.aim_at(Duration::from_secs(240));
        assert_eq!(live.seeking_to, Some(Duration::from_secs(240)));
    }

    #[test]
    fn a_spent_budget_reports_the_seek_target_too() {
        let mut stuck = seeking(80, Some(213), 45);
        stuck.rebuilds = MAX_REBUILDS;
        let Ending::GaveUp { at, total, .. } = stuck.ending() else {
            panic!("the budget is spent, so this must not ask for another rebuild");
        };
        assert_eq!(
            (at, total),
            (Duration::from_secs(45), Some(Duration::from_secs(213)))
        );
    }

    #[test]
    fn playing_on_from_a_rebuild_returns_the_budget() {
        // A rebuild at 1:00 that has since played to 1:06 has recovered, so the
        // next stall in a long track is not held against it.
        let mut recovered = track(66, Some(213));
        recovered.offset = Duration::from_secs(60);
        recovered.rebuilds = MAX_REBUILDS;
        recovered.note_progress();
        assert_eq!(recovered.rebuilds, 0);

        // One that died again immediately keeps spending it, so a stream that
        // cannot play at all stops instead of retrying forever.
        let mut stalled = track(61, Some(213));
        stalled.offset = Duration::from_secs(60);
        stalled.rebuilds = 1;
        stalled.note_progress();
        assert_eq!(stalled.rebuilds, 1);
    }

    /// Opening a stream blocks for a second or more. What arrives during it
    /// decides whether the track that was opened is still the one wanted.
    #[test]
    fn a_choice_made_while_a_stream_opens_supersedes_it() {
        let (tx, rx) = channel();
        let mut queued = VecDeque::new();

        // Nothing waiting: the track that was opened is still the one to play.
        assert!(!drain(&rx, &mut queued));
        assert!(queued.is_empty());

        // A volume change says nothing about which track is wanted, so it is
        // kept for the new track rather than taken as a reason to drop it.
        tx.send(Command::SetVolume(0.5)).unwrap();
        assert!(!drain(&rx, &mut queued));
        assert_eq!(queued.len(), 1);

        // Moving the same track to another speaker is likewise applied after
        // the open; it does not make the chosen track stale.
        tx.send(Command::SetOutput(None)).unwrap();
        assert!(!drain(&rx, &mut queued));
        assert_eq!(queued.len(), 2);

        // The user chose something else while this was opening.
        tx.send(Command::Load {
            title: "another".into(),
        })
        .unwrap();
        assert!(drain(&rx, &mut queued));
        // Everything drained is kept in order: the commands still have to run,
        // it is only the stream in hand that is thrown away.
        assert_eq!(queued.len(), 3);
        assert!(matches!(queued[0], Command::SetVolume(_)));
        assert!(matches!(queued[1], Command::SetOutput(None)));
        assert!(matches!(queued[2], Command::Load { .. }));
    }

    #[test]
    fn volume_initialization_rejects_invalid_gain() {
        assert_eq!(normalized_volume(-0.5), 0.0);
        assert_eq!(normalized_volume(0.8), 0.8);
        assert_eq!(normalized_volume(1.0), 1.0);
        assert_eq!(normalized_volume(1.63), 1.0);
        assert_eq!(normalized_volume(3.0), 1.0);
        assert_eq!(normalized_volume(f32::INFINITY), 1.0);
    }

    #[test]
    fn a_stop_during_an_open_also_supersedes_it() {
        let (tx, rx) = channel();
        let mut queued = VecDeque::new();
        tx.send(Command::Stop).unwrap();
        assert!(drain(&rx, &mut queued), "nothing should start after a stop");
    }

    #[test]
    fn positions_are_named_as_a_clock() {
        assert_eq!(clock(Duration::from_secs(83)), "1:23");
        assert_eq!(clock(Duration::from_secs(9)), "0:09");
    }
}
