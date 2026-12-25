//! Plays a complete song or a live stream from its HLS playlist.
//!
//! A song is a list of short AAC segments. A task fetches a few of them ahead
//! and the decoder reads them as one uninterrupted stream. Starting anywhere in
//! the song means starting at the segment for that time, so a seek does not
//! have to read what comes before it. A live stream has no such places: it always
//! starts shortly before its latest moment and is followed while it is on air.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use mtui_resolver::hls::{self, Playlist};
use symphonia::core::io::MediaSource;
use tokio::sync::mpsc::{Receiver, Sender, channel};
use tokio::time::{Instant, sleep, sleep_until};

use super::chunked::{StreamFault, StreamLink};

/// Segments held ready. Each is five to seven seconds and around 80 KB, so
/// this is about half a minute of music in half a megabyte.
const AHEAD: usize = 5;

/// How a live stream is followed.
#[derive(Clone, Copy)]
struct Pace {
    /// Longest wait before asking what was added.
    ask: Duration,
    /// Wait after an answer without anything new, and after a failure.
    retry: Duration,
    /// A stream that adds nothing for this long has ended.
    quiet: Duration,
}

const PACE: Pace = Pace {
    ask: Duration::from_secs(15),
    retry: Duration::from_secs(2),
    quiet: Duration::from_secs(120),
};
/// Failures in a row before asking for a new link.
const LIVE_TRIES: u32 = 3;

/// The segments of a song from some point on, as one stream of AAC frames.
pub(super) struct Segments {
    ready: Receiver<Bytes>,
    current: Bytes,
    link: StreamLink,
}

pub(super) struct Opened {
    pub segments: Segments,
    /// Where in the song the first segment starts.
    pub start: Duration,
    /// `None` for a live stream.
    pub total: Option<Duration>,
}

/// The first segment of a song, for [`open`] to start with later.
pub(super) async fn beginning(client: &reqwest::Client, url: &str) -> Result<Bytes> {
    let list = hls::playlist(client, url).await.context("failed to open audio stream")?;
    if list.is_live() {
        bail!("a live stream has moved on by the time it plays");
    }
    first_of(client, &list, 0).await
}

async fn first_of(client: &reqwest::Client, list: &Playlist, first: usize) -> Result<Bytes> {
    let address = list.url(first).context("the song has no audio")?;
    hls::segment(client, &address).await.map_err(|status| match status {
        Some(status) => anyhow::anyhow!("failed to open audio stream: HTTP {}", status.as_u16()),
        None => anyhow::anyhow!("failed to open audio stream: connection lost"),
    })
}

/// Opens the song at the segment playing at `at`. `beginning` is its first
/// segment, if that was fetched ahead of time.
///
/// The segment to start with is fetched here, so that a refused link is noticed
/// while the caller can still ask for another one.
pub(super) async fn open(
    client: &reqwest::Client,
    url: &str,
    at: Duration,
    beginning: Option<Bytes>,
    link: &StreamLink,
) -> Result<Opened> {
    let list = hls::playlist(client, url).await.context("failed to open audio stream")?;
    if list.is_live() {
        return tune_in(client, url, at, list, link, PACE).await;
    }
    let (first, start) = list.at(at);
    let current = match beginning.filter(|_| first == 0) {
        Some(segment) => segment,
        None => first_of(client, &list, first).await?,
    };
    let total = list.total();
    let (tx, ready) = channel(AHEAD);
    let read = current.len() as u64;
    let task = tokio::spawn(deliver(client.clone(), list, first + 1, read, tx, link.clone()));
    link.set_cancellation(move || task.abort());
    Ok(Opened { segments: Segments { ready, current, link: link.clone() }, start, total: Some(total) })
}

/// Opens a live stream. The clock goes on from `at`, which only means how long
/// it has been playing.
async fn tune_in(
    client: &reqwest::Client,
    url: &str,
    at: Duration,
    list: Arc<Playlist>,
    link: &StreamLink,
    pace: Pace,
) -> Result<Opened> {
    let current = first_of(client, &list, 0).await?;
    let (tx, ready) = channel(list.len().max(AHEAD));
    let live = Live {
        client: client.clone(),
        url: url.to_string(),
        next: list.first() + 1,
        read: current.len() as u64,
        format: format(&current),
        pace: Pace { ask: pace.ask.min(list.total() / 2), ..pace },
        link: link.clone(),
    };
    let task = tokio::spawn(live.follow(list, tx));
    link.set_cancellation(move || task.abort());
    Ok(Opened { segments: Segments { ready, current, link: link.clone() }, start: at, total: None })
}

/// The part of an AAC frame's header that says how to decode it: profile,
/// sample rate and channels.
fn format(segment: &[u8]) -> Option<[u8; 2]> {
    Some([segment.get(2)? & 0xfd, segment.get(3)? & 0xc0])
}

struct Live {
    client: reqwest::Client,
    url: String,
    /// Number of the segment to fetch next.
    next: u64,
    read: u64,
    format: Option<[u8; 2]>,
    pace: Pace,
    link: StreamLink,
}

impl Live {
    /// Fetches segments as they are added. Ends when the stream does, or with a
    /// recorded fault when the player has to open it again.
    async fn follow(mut self, mut list: Arc<Playlist>, tx: Sender<Bytes>) {
        let (mut asked, mut heard) = (Instant::now(), Instant::now());
        let mut failures = 0;
        let mut renewed = false;
        loop {
            let mut status = None;
            let mut failed = false;
            while let Some(address) = list.numbered(self.next) {
                let Ok(place) = tx.reserve().await else { return };
                match hls::segment(&self.client, &address).await {
                    // The decoder was set up for something else.
                    Ok(segment) if format(&segment) != self.format => {
                        return self.link.record(StreamFault { status: None, offset: self.read });
                    }
                    Ok(segment) => {
                        self.read += segment.len() as u64;
                        self.next += 1;
                        place.send(segment);
                        if failures > 0 || renewed {
                            self.link.forget_fault();
                        }
                        (failures, renewed, heard) = (0, false, Instant::now());
                    }
                    Err(refused) => {
                        (status, failed) = (refused, true);
                        break;
                    }
                }
            }
            if !failed {
                if !list.is_live() || heard.elapsed() > self.pace.quiet {
                    return;
                }
                // Nothing new after asking: ask again soon.
                sleep_until(asked + if list.len() == 0 { self.pace.retry } else { self.pace.ask }).await;
            }
            asked = Instant::now();
            match hls::news(&self.client, &self.url, self.next).await {
                Ok(news) => {
                    self.next = news.first();
                    list = Arc::new(news);
                }
                Err(_) => failed = true,
            }
            if !failed {
                continue;
            }
            failures += 1;
            if failures < LIVE_TRIES {
                sleep(self.pace.retry).await;
                continue;
            }
            // Links expire after some hours, which a live stream reaches by
            // simply playing.
            self.link.record(StreamFault { status, offset: self.read });
            if renewed {
                return;
            }
            let Some(url) = self.link.refresh(self.read).await else { return };
            self.url = url.into();
            (failures, renewed) = (0, true);
            match hls::news(&self.client, &self.url, self.next).await {
                Ok(news) => {
                    self.next = news.first();
                    list = Arc::new(news);
                }
                Err(_) => return,
            }
        }
    }
}

/// Fetches the remaining segments in order, waiting while enough are ready.
async fn deliver(
    client: reqwest::Client,
    mut list: Arc<Playlist>,
    mut next: usize,
    mut read: u64,
    tx: Sender<Bytes>,
    link: StreamLink,
) {
    while let Some(address) = list.url(next) {
        // Before fetching: a segment without a place would be held on top.
        let Ok(place) = tx.reserve().await else { return };
        let segment = match hls::segment(&client, &address).await {
            Ok(segment) => segment,
            Err(status) => {
                link.record(StreamFault { status, offset: read });
                // Links expire after some hours, for example during a long
                // pause. The same song signed again continues at this segment.
                let Some(url) = link.refresh(read).await else { return };
                match hls::playlist(&client, url.as_str()).await {
                    Ok(fresh) if fresh.matches(&list) => list = fresh,
                    _ => return,
                }
                let Some(address) = list.url(next) else { return };
                let Ok(segment) = hls::segment(&client, &address).await else { return };
                segment
            }
        };
        read += segment.len() as u64;
        next += 1;
        place.send(segment);
    }
}

impl Read for Segments {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        // An end reached early is told apart by the player, which knows how
        // long the song is and what the link recorded.
        while self.current.is_empty() {
            match self.ready.blocking_recv() {
                Some(segment) => self.current = segment,
                None => return Ok(0),
            }
        }
        if self.link.cancelled() {
            return Ok(0);
        }
        let read = out.len().min(self.current.len());
        out[..read].copy_from_slice(&self.current.split_to(read));
        Ok(read)
    }
}

impl Seek for Segments {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

impl MediaSource for Segments {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::{self, JoinHandle};

    use rodio::Source;

    use super::*;
    use crate::player::decoder::AacDecoder;

    /// One silent stereo AAC-LC frame at 44.1 kHz, 1024 samples a channel.
    const FRAME: [u8; 16] = [
        0xff, 0xf1, 0x50, 0x80, 0x02, 0x1f, 0xfc, 0x21, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80,
    ];
    const FRAMES: usize = 43;

    struct Server {
        base: String,
        done: Arc<AtomicBool>,
        thread: Option<JoinHandle<Vec<String>>>,
    }

    impl Server {
        /// Answers each path with a status and a body, until dropped.
        fn new(answer: impl Fn(&str, &str) -> (u16, Vec<u8>) + Send + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let done = Arc::new(AtomicBool::new(false));
            let (own, stop) = (base.clone(), done.clone());
            let thread = thread::spawn(move || {
                let mut asked = Vec::new();
                for socket in listener.incoming() {
                    if stop.load(Ordering::SeqCst) { break; }
                    let mut socket = socket.unwrap();
                    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    let mut request = [0; 2048];
                    let read = socket.read(&mut request).unwrap_or(0);
                    let request = String::from_utf8_lossy(&request[..read]);
                    let Some(path) = request.split(' ').nth(1) else { continue };
                    let (status, body) = answer(&own, path);
                    asked.push(path.to_string());
                    let _ = write!(socket, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = socket.write_all(&body);
                }
                asked
            });
            Self { base, done, thread: Some(thread) }
        }

        fn finish(mut self) -> Vec<String> {
            self.done.store(true, Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(self.base.trim_start_matches("http://"));
            self.thread.take().unwrap().join().unwrap()
        }
    }

    fn list(base: &str, signature: &str, segments: usize) -> Vec<u8> {
        let mut text = String::from("#EXTM3U\n");
        for i in 0..segments {
            text += &format!("#EXTINF:0.998458,\n{base}/{signature}/{i}\n");
        }
        (text + "#EXT-X-ENDLIST\n").into_bytes()
    }

    /// A second of silence behind the tag YouTube puts on every segment.
    fn segment() -> Vec<u8> {
        let mut bytes = b"ID3\x04\x00\x00\x00\x00\x00\x3f".to_vec();
        bytes.resize(73, 0xff);
        bytes.extend(FRAME.repeat(FRAMES));
        bytes
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap()
    }

    fn start(runtime: &tokio::runtime::Runtime, url: &str, at: Duration) -> Result<(AacDecoder, StreamLink)> {
        let link = StreamLink::default();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let opened = runtime.block_on(open(&client, url, at, None, &link))?;
        Ok((AacDecoder::segments(opened)?, link))
    }

    #[test]
    fn segments_play_as_one_song_from_any_time() {
        let server = Server::new(|base, path| match path {
            "/list" => (200, list(base, "a", 4)),
            _ => (200, segment()),
        });
        let runtime = runtime();
        let url = format!("{}/list", server.base);
        let (whole, link) = start(&runtime, &url, Duration::ZERO).unwrap();
        assert_eq!(whole.total_duration(), Some(Duration::from_secs_f64(0.998458) * 4));
        assert_eq!((whole.start(), whole.sample_rate().get(), whole.channels().get()), (Duration::ZERO, 44_100, 2));
        assert_eq!(whole.count(), 4 * FRAMES * 1024 * 2, "every frame, and nothing from the tags");
        assert!(link.fault().is_none());

        let (late, _link) = start(&runtime, &url, Duration::from_millis(2500)).unwrap();
        assert_eq!(late.start(), Duration::from_secs_f64(0.998458) * 2);
        assert_eq!(late.count(), 2 * FRAMES * 1024 * 2);
        // The playlist is remembered and nothing before the target is fetched.
        assert_eq!(server.finish(), ["/list", "/a/0", "/a/1", "/a/2", "/a/3", "/a/2", "/a/3"]);
    }

    #[test]
    fn a_prepared_song_starts_without_the_network() {
        let server = Server::new(|base, path| match path {
            "/list" => (200, list(base, "a", 1)),
            _ => (200, segment()),
        });
        let runtime = runtime();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("{}/list", server.base);
        let first = runtime.block_on(beginning(&client, &url)).unwrap();
        assert_eq!(server.finish(), ["/list", "/a/0"]);

        let link = StreamLink::default();
        let opened = runtime.block_on(open(&client, &url, Duration::ZERO, Some(first), &link)).unwrap();
        assert_eq!(AacDecoder::segments(opened).unwrap().count(), FRAMES * 1024 * 2);
        assert!(link.fault().is_none());
    }

    #[test]
    fn an_expired_link_is_replaced_without_a_gap() {
        let server = Server::new(|base, path| match path {
            "/list-old" => (200, list(base, "old", 4)),
            "/list-new" => (200, list(base, "new", 4)),
            "/old/2" | "/old/3" => (403, Vec::new()),
            _ => (200, segment()),
        });
        let runtime = runtime();
        let (song, link) = start(&runtime, &format!("{}/list-old", server.base), Duration::ZERO).unwrap();
        let player = thread::spawn({
            let (link, fresh) = (link.clone(), format!("{}/list-new", server.base));
            move || {
                while link.wants_url().is_none() { thread::sleep(Duration::from_millis(5)); }
                link.supply_url(&fresh)
            }
        });
        assert_eq!(song.count(), 4 * FRAMES * 1024 * 2);
        assert!(player.join().unwrap());
        assert_eq!(link.fault().unwrap().status, Some(reqwest::StatusCode::FORBIDDEN));
        assert_eq!(server.finish(), ["/list-old", "/old/0", "/old/1", "/old/2", "/list-new", "/new/2", "/new/3"]);
    }

    #[test]
    fn a_different_song_is_never_joined_on() {
        let server = Server::new(|base, path| match path {
            "/list-one" => (200, list(base, "one", 3)),
            "/list-two" => (200, list(base, "two", 5)),
            "/one/1" => (403, Vec::new()),
            _ => (200, segment()),
        });
        let runtime = runtime();
        let (song, link) = start(&runtime, &format!("{}/list-one", server.base), Duration::ZERO).unwrap();
        link.supply_url(&format!("{}/list-two", server.base));
        assert_eq!(song.count(), FRAMES * 1024 * 2, "the player notices the early end and starts again");
        assert!(link.fault().is_some());
        assert!(!server.finish().iter().any(|path| path.starts_with("/two")));
    }

    #[test]
    fn brief_failures_are_retried_and_lasting_ones_reported() {
        let failures = std::sync::atomic::AtomicUsize::new(0);
        let server = Server::new(move |base, path| match path {
            "/list-retry" => (200, list(base, "a", 1)),
            "/list-gone" => (200, list(base, "gone", 1)),
            "/gone/0" => (403, Vec::new()),
            _ if failures.fetch_add(1, Ordering::SeqCst) < 2 => (503, Vec::new()),
            _ => (200, segment()),
        });
        let runtime = runtime();
        let (song, _link) = start(&runtime, &format!("{}/list-retry", server.base), Duration::ZERO).unwrap();
        assert_eq!(song.count(), FRAMES * 1024 * 2);
        let error = start(&runtime, &format!("{}/list-gone", server.base), Duration::ZERO).err().unwrap();
        assert!(error.to_string().contains("HTTP 403"), "{error}");
        assert_eq!(server.finish().iter().filter(|path| *path == "/gone/0").count(), 1);
    }

    const QUICK: Pace = Pace {
        ask: Duration::from_millis(40),
        retry: Duration::from_millis(20),
        quiet: Duration::from_millis(300),
    };

    fn live_list(base: &str, signature: &str, numbers: std::ops::Range<u64>, over: bool) -> Vec<u8> {
        let mut text = format!("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:{}\n", numbers.start);
        for number in numbers {
            text += &format!("#EXTINF:0.998458,\n{base}/{signature}/{number}\n");
        }
        if over { text += "#EXT-X-ENDLIST\n"; }
        text.into_bytes()
    }

    fn follow(runtime: &tokio::runtime::Runtime, url: &str, at: Duration) -> (AacDecoder, StreamLink) {
        let link = StreamLink::default();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let opened = runtime.block_on(async {
            let list = hls::playlist(&client, url).await.unwrap();
            tune_in(&client, url, at, list, &link, QUICK).await
        });
        (AacDecoder::segments(opened.unwrap()).unwrap(), link)
    }

    #[test]
    fn a_live_stream_is_followed_until_it_is_over() {
        let asked = std::sync::atomic::AtomicU64::new(0);
        let server = Server::new(move |base, path| match path {
            // Two more each time, sometimes nothing, and then the end.
            "/live" => match asked.fetch_add(1, Ordering::SeqCst) {
                0 => (200, live_list(base, "a", 100..104, false)),
                1 | 2 => (200, live_list(base, "a", 102..106, false)),
                _ => (200, live_list(base, "a", 104..108, true)),
            },
            _ => (200, segment()),
        });
        let runtime = runtime();
        let (live, link) = follow(&runtime, &format!("{}/live", server.base), Duration::from_secs(3600));
        assert_eq!((live.total_duration(), live.start()), (None, Duration::from_secs(3600)), "the clock goes on");
        assert_eq!(live.count(), 8 * FRAMES * 1024 * 2);
        assert!(link.fault().is_none());
        let segments: Vec<_> = server.finish().into_iter().filter(|path| path != "/live").collect();
        assert_eq!(segments, (100..108).map(|number| format!("/a/{number}")).collect::<Vec<_>>());
    }

    #[test]
    fn a_live_stream_outlasts_its_link() {
        let old = std::sync::atomic::AtomicU64::new(0);
        let server = Server::new(move |base, path| match path {
            "/old" if old.fetch_add(1, Ordering::SeqCst) == 0 => (200, live_list(base, "a", 7..9, false)),
            "/new" => (200, live_list(base, "b", 8..12, true)),
            "/old" => (403, Vec::new()),
            _ => (200, segment()),
        });
        let runtime = runtime();
        let (live, link) = follow(&runtime, &format!("{}/old", server.base), Duration::ZERO);
        let player = thread::spawn({
            let (link, fresh) = (link.clone(), format!("{}/new", server.base));
            move || {
                while link.wants_url().is_none() { thread::sleep(Duration::from_millis(5)); }
                assert!(link.fault().is_some());
                link.supply_url(&fresh)
            }
        });
        assert_eq!(live.count(), 5 * FRAMES * 1024 * 2);
        assert!(player.join().unwrap());
        assert!(link.fault().is_none(), "it ended because it was over");
        let segments: Vec<_> = server.finish().into_iter().filter(|path| path != "/old" && path != "/new").collect();
        assert_eq!(segments, ["/a/7", "/a/8", "/b/9", "/b/10", "/b/11"]);
    }

    #[test]
    fn a_live_stream_that_goes_quiet_or_changes_its_sound_is_let_go() {
        let server = Server::new(|base, path| match path {
            "/quiet" => (200, live_list(base, "a", 0..2, false)),
            "/changed" => (200, live_list(base, "a", 1..5, false)),
            // 48 kHz instead of 44.1.
            "/a/3" => (200, segment().iter().enumerate().map(|(i, byte)| if i > 73 && *byte == 0x50 { 0x4c } else { *byte }).collect()),
            _ => (200, segment()),
        });
        let runtime = runtime();
        let (live, link) = follow(&runtime, &format!("{}/quiet", server.base), Duration::ZERO);
        assert_eq!(live.count(), 2 * FRAMES * 1024 * 2);
        assert!(link.fault().is_none());
        let (live, link) = follow(&runtime, &format!("{}/changed", server.base), Duration::ZERO);
        assert_eq!(live.count(), 2 * FRAMES * 1024 * 2);
        assert!(link.fault().is_some(), "the player opens it again for the new format");
        server.finish();
    }

    #[test]
    fn a_live_stream_is_not_prepared_ahead() {
        let server = Server::new(|base, _| (200, live_list(base, "a", 0..2, false)));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert!(runtime().block_on(beginning(&client, &format!("{}/live", server.base))).is_err());
        assert_eq!(server.finish(), ["/live"]);
    }
}
