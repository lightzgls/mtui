use super::{DiskFull, directory, ensure_room, files};
use crate::source::{
    Track, cover,
    http::Http,
    listening::journal::Play,
    lrclib, worker,
    youtube::{
        YouTube, is_video_id,
        watch::{self, Lyrics},
    },
};
use anyhow::{Context, Result, bail, ensure};
use lofty::{
    config::WriteOptions,
    picture::{Picture, PictureType},
    prelude::*,
    tag::Tag,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    io::{BufRead, BufReader, Read},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

/// Marks the progress lines yt-dlp is asked to print, so they are never mistaken
/// for the metadata fields that share its output.
const PROGRESS_TAG: &str = "mtui-progress";

#[derive(Default)]
struct Cells {
    permille: AtomicU32,
    speed: AtomicU64,
    known: AtomicBool,
    cancelled: AtomicBool,
}

/// Live transfer state of the song being downloaded.
///
/// Written by the thread reading yt-dlp and read by the interface. Atomics keep
/// a frame from ever waiting on the download.
#[derive(Clone, Default)]
pub(crate) struct Progress(Arc<Cells>);

impl Progress {
    /// Asks the transfer to end. yt-dlp is killed and the song is not kept.
    pub(crate) fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }

    /// Clears the reading between attempts. A stop request survives it.
    pub(crate) fn reset(&self) {
        self.0.known.store(false, Ordering::Relaxed);
        self.0.permille.store(0, Ordering::Relaxed);
        self.0.speed.store(0, Ordering::Relaxed);
    }

    /// Fraction downloaded in `0.0..=1.0`, or `None` until yt-dlp knows the size.
    pub(crate) fn fraction(&self) -> Option<f32> {
        self.0
            .known
            .load(Ordering::Relaxed)
            .then(|| self.0.permille.load(Ordering::Relaxed) as f32 / 1000.0)
    }

    /// Current transfer rate in bytes per second, when reported.
    pub(crate) fn speed(&self) -> Option<u64> {
        Some(self.0.speed.load(Ordering::Relaxed)).filter(|v| *v > 0)
    }

    #[cfg(test)]
    pub(crate) fn set(&self, fraction: f32, speed: u64) {
        self.0
            .permille
            .store((fraction * 1000.0).round() as u32, Ordering::Relaxed);
        self.0.speed.store(speed, Ordering::Relaxed);
        self.0.known.store(true, Ordering::Relaxed);
    }

    /// Takes a line if it is a progress report. Returns whether it was one.
    fn take(&self, line: &str) -> bool {
        let Some(rest) = line.trim().strip_prefix(PROGRESS_TAG) else {
            return false;
        };
        let (fraction, speed) = parse_progress(rest);
        if let Some(fraction) = fraction {
            self.0
                .permille
                .store((fraction * 1000.0).round() as u32, Ordering::Relaxed);
            self.0.known.store(true, Ordering::Relaxed);
        }
        self.0.speed.store(speed.unwrap_or(0), Ordering::Relaxed);
        true
    }
}

/// Reads `downloaded total estimate speed`, each of which may be `NA`.
fn parse_progress(fields: &str) -> (Option<f32>, Option<u64>) {
    let mut values = fields
        .split_whitespace()
        .map(|field| field.parse::<f64>().ok().filter(|v| v.is_finite()));
    let (done, total, estimate, speed) = (
        values.next().flatten(),
        values.next().flatten(),
        values.next().flatten(),
        values.next().flatten(),
    );
    let fraction = done
        .zip(total.or(estimate).filter(|t| *t > 0.0))
        .map(|(done, total)| (done / total).clamp(0.0, 1.0) as f32);
    (fraction, speed.map(|v| v.max(0.0) as u64))
}

/// yt-dlp together with every process it starts.
///
/// The published yt-dlp is a launcher that runs the real program as a second
/// process. Killing only the launcher leaves that one downloading, and holding
/// our pipes open, until the song is complete.
struct ProcessTree {
    child: Child,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}

impl ProcessTree {
    fn spawn(cmd: &mut Command) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let child = cmd.spawn()?;
        Ok(Self {
            #[cfg(windows)]
            job: job_for(&child)
                .inspect_err(|error| {
                    crate::runtime::diagnostics::warn("download", &format!("No job object for yt-dlp: {error}"));
                })
                .ok(),
            child,
        })
    }

    fn kill(&mut self) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            use std::os::windows::io::AsRawHandle;
            use windows::Win32::{Foundation::HANDLE, System::JobObjects::TerminateJobObject};
            // SAFETY: the job handle is owned by `self` and still open.
            let _ = unsafe { TerminateJobObject(HANDLE(job.as_raw_handle()), 1) };
        }
        #[cfg(unix)]
        // SAFETY: the child leads its own group and has not been waited for,
        // so its ID cannot have been given to another process.
        unsafe {
            libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.child.kill();
    }
}

/// A job that ends `child` and its descendants when closed, which also covers
/// MTUI itself being closed or killed in the middle of a song.
#[cfg(windows)]
fn job_for(child: &Child) -> windows::core::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::Win32::{Foundation::HANDLE, System::JobObjects::*};
    // SAFETY: the new handle is owned at once, and both it and the child's
    // handle stay open for every call; the limits outlive the call reading them.
    unsafe {
        let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, None)?.0);
        let handle = HANDLE(job.as_raw_handle());
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        AssignProcessToJobObject(handle, HANDLE(child.as_raw_handle()))?;
        Ok(job)
    }
}

/// Runs yt-dlp to the end, feeding progress reports to `progress` and keeping
/// everything else. Both pipes are drained so the child can never block on one.
fn run_with_progress(
    mut cmd: Command,
    progress: &Progress,
) -> std::io::Result<(ExitStatus, Vec<u8>, String)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = ProcessTree::spawn(&mut cmd)?;
    let stderr = child.child.stderr.take().expect("stderr is piped");
    let stdout = child.child.stdout.take().expect("stdout is piped");
    let child = Arc::new(Mutex::new(child));
    let finished = Arc::new(AtomicBool::new(false));
    // Reading blocks until the pipes close, so a stop request is honoured from
    // here: killing the process closes them and ends the reads.
    let watcher = {
        let (child, finished, progress) = (child.clone(), finished.clone(), progress.clone());
        std::thread::spawn(move || {
            while !finished.load(Ordering::Relaxed) {
                if progress.cancelled() {
                    if let Ok(mut child) = child.lock() {
                        child.kill();
                    }
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };
    let shared = progress.clone();
    let errors = std::thread::spawn(move || {
        let mut text = String::new();
        pump(stderr, &shared, |line| {
            text.push_str(line);
            text.push('\n');
        });
        text
    });
    let mut out = Vec::new();
    pump(stdout, progress, |line| {
        out.extend_from_slice(line.as_bytes());
        out.push(b'\n');
    });
    finished.store(true, Ordering::Relaxed);
    let _ = watcher.join();
    let status = child.lock().map_err(|_| std::io::Error::other("poisoned"))?.child.wait()?;
    Ok((status, out, errors.join().unwrap_or_default()))
}

fn pump(pipe: impl Read, progress: &Progress, mut keep: impl FnMut(&str)) {
    let mut reader = BufReader::new(pipe);
    let mut raw = Vec::new();
    loop {
        raw.clear();
        match reader.read_until(b'\n', &mut raw) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&raw);
                let line = line.trim_end_matches(['\r', '\n']);
                if !progress.take(line) {
                    keep(line);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Format {
    M4a,
    Mp3,
    Flac,
}
impl Format {
    pub(crate) fn ext(self) -> &'static str {
        match self {
            Self::M4a => "m4a",
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
        }
    }
}
#[derive(Clone)]
pub(crate) struct Entry {
    pub key: String,
    pub bytes: u64,
    pub path: PathBuf,
    pub managed: bool,
    pub track: Track,
}
#[derive(Default)]
pub(crate) struct Library {
    pub rows: Vec<Play>,
    pub saved: HashMap<String, Entry>,
    pub bytes: u64,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Receipt {
    track: Track,
    audio: String,
}

fn digest(path: &Path) -> Result<String> {
    let mut h = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}
fn read_small(path: &Path) -> Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file() && meta.len() < 2_000_000, "Invalid metadata");
    Ok(fs::read(path)?)
}

// The library keeps deletion proofs in application state. Only the tagged
// audio is published to the user's Music folder.
fn proof(path: &Path) -> Result<PathBuf> {
    let hash = Sha256::digest(path.as_os_str().as_encoded_bytes());
    Ok(crate::runtime::config::dir()?
        .join("downloads")
        .join(format!("{hash:x}.json")))
}
fn receipt(path: &Path, id: &str) -> Option<Receipt> {
    let r: Receipt = serde_json::from_slice(&read_small(&proof(path).ok()?).ok()?).ok()?;
    (r.track.id == id).then_some(r)
}

pub(crate) fn scan() -> Result<Library> {
    scan_at(&directory()?)
}
/// When a song joined the folder, in unix seconds. A copied file keeps its old
/// modification time, so that is only the fallback.
fn added(path: &Path) -> u64 {
    path.metadata()
        .and_then(|meta| meta.created().or_else(|_| meta.modified()))
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_secs())
}
fn scan_at(root: &Path) -> Result<Library> {
    let mut lib = Library::default();
    for (key, path) in files(root)? {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let parsed = name
            .strip_prefix("MTUI - ")
            .and_then(|s| s.rsplit_once(" ["))
            .and_then(|(t, s)| Some((t, s.strip_suffix(']')?)))
            .filter(|(_, id)| is_video_id(id));
        if let Some((title, id)) = parsed
            && !lib.saved.contains_key(id)
        {
            let meta = receipt(&path, id);
            let managed = meta.is_some();
            let mut track = meta.map(|r| r.track).unwrap_or_else(|| Track {
                id: id.into(),
                title: title.into(),
                uploader: String::new(),
                album: None,
                duration: None,
                artist_ref: None,
                additional_artists: Vec::new(),
            });
            // Copied downloads have their embedded fields but no local ownership record.
            if !managed
                && let Ok(file) = lofty::read_from_path(&path)
                && let Some(tag) = file.primary_tag().or_else(|| file.first_tag())
            {
                if let Some(t) = tag.title() {
                    track.title = t.into_owned();
                }
                if let Some(a) = tag.artist() {
                    track.uploader = a.into_owned();
                }
                track.album = tag.album().map(|a| a.into_owned());
                track.duration = Some(file.properties().duration());
            }
            let bytes = path.metadata()?.len();
            lib.bytes += bytes;
            lib.rows.push(Play { at: added(&path), ..Play::new(&track, Duration::ZERO) });
            lib.saved.insert(
                id.into(),
                Entry {
                    key,
                    bytes,
                    path,
                    managed,
                    track,
                },
            );
        } else {
            let (artist, title) = name.split_once(" - ").unwrap_or(("", &name));
            lib.rows.push(Play {
                id: key,
                title: title.into(),
                artist: artist.into(),
                album: None,
                at: added(&path),
                listened: 0,
                duration: None,
            });
        }
    }
    lib.rows.sort_by_cached_key(|r| r.title.to_lowercase());
    Ok(lib)
}

pub(crate) fn remove(entry: &Entry) -> Result<String> {
    let path = &entry.path;
    let r = receipt(path, &entry.track.id).context("Unmanaged file")?;
    ensure!(
        entry.managed && path.symlink_metadata()?.is_file() && digest(path)? == r.audio,
        "File changed. Kept your copy"
    );
    fs::remove_file(path)?;
    let _ = fs::remove_file(proof(path)?);
    Ok("Download removed".into())
}

pub(crate) fn ffmpeg() -> PathBuf {
    if let Some(p) = std::env::var_os("MTUI_FFMPEG") {
        return p.into();
    }
    if let Ok(exe) = std::env::current_exe() {
        let p = exe.with_file_name(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX));
        if p.is_file() {
            return p;
        }
    }
    "ffmpeg".into()
}

fn convert(src: &Path, dest: &Path, format: Format) -> Result<()> {
    if format == Format::M4a {
        fs::rename(src, dest)?;
        return Ok(());
    }
    let mut cmd = crate::source::command(ffmpeg());
    cmd.args(["-nostdin", "-loglevel", "error", "-n", "-i"])
        .arg(src)
        .args(["-vn", "-map_metadata", "-1"]);
    if format == Format::Mp3 {
        cmd.args(["-c:a", "libmp3lame", "-b:a", "320k"]);
    } else {
        cmd.args(["-c:a", "flac"]);
    }
    ensure!(
        cmd.arg(dest)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("Install FFmpeg for this format")?
            .success(),
        "Conversion failed"
    );
    Ok(())
}

fn lrc(lyrics: &Lyrics) -> String {
    lyrics
        .timed
        .iter()
        .map(|line| {
            let t = line.start.as_millis();
            format!(
                "[{:02}:{:02}.{:03}]{}\n",
                t / 60000,
                t / 1000 % 60,
                t % 1000,
                line.text.replace(['\r', '\n'], " ")
            )
        })
        .collect()
}
fn embed(
    path: &Path,
    track: &Track,
    genre: Option<&str>,
    jpeg: Option<&[u8]>,
    lyrics: Option<&Lyrics>,
) -> Result<()> {
    let mut file = lofty::read_from_path(path)?;
    let ty = file.primary_tag_type();
    let mut tag = Tag::new(ty);
    tag.set_title(track.title.clone());
    tag.set_artist(track.uploader.clone());
    if let Some(album) = &track.album {
        tag.set_album(album.clone());
    }
    if let Some(genre) = genre {
        tag.set_genre(genre.to_owned());
    }
    tag.set_comment(format!("https://music.youtube.com/watch?v={}", track.id));
    if let Some(words) = lyrics {
        tag.insert_text(
            ItemKey::Lyrics,
            if words.timed.is_empty() {
                words.text.clone()
            } else {
                lrc(words)
            },
        );
    }
    if let Some(jpg) = jpeg {
        let mut pic = Picture::from_reader(&mut std::io::Cursor::new(jpg))?;
        pic.set_pic_type(PictureType::CoverFront);
        tag.push_picture(pic);
    }
    // Keep timestamped text for LRC readers, and the native millisecond
    // timeline for players that recognize ID3 synchronized lyrics.
    if ty == lofty::tag::TagType::Id3v2
        && let Some(words) = lyrics.filter(|s| !s.timed.is_empty())
    {
        use lofty::TextEncoding;
        use lofty::id3::v2::{
            BinaryFrame, Frame, FrameId, Id3v2Tag, SyncTextContentType, SynchronizedTextFrame,
            TimestampFormat,
        };
        let cues = words
            .timed
            .iter()
            .map(|line| {
                (
                    line.start.as_millis().min(u32::MAX as u128) as u32,
                    line.text.clone(),
                )
            })
            .collect();
        let synced = SynchronizedTextFrame::new(
            TextEncoding::UTF8,
            *b"und",
            TimestampFormat::MS,
            SyncTextContentType::Lyrics,
            None,
            cues,
        );
        let mut id3 = Id3v2Tag::from(tag);
        id3.insert(Frame::Binary(BinaryFrame::new(
            FrameId::new("SYLT")?,
            synced.as_bytes()?,
        )));
        id3.save_to_path(path, WriteOptions::default())?;
        return Ok(());
    }
    file.insert_tag(tag);
    file.save_to_path(path, WriteOptions::default())?;
    Ok(())
}

pub(crate) fn read_media(path: &Path, edge: u32) -> (Option<cover::Cover>, Option<Lyrics>) {
    let file = lofty::read_from_path(path).ok();
    let tag = file
        .as_ref()
        .and_then(|f| f.primary_tag().or_else(|| f.first_tag()));
    let art = tag
        .and_then(|t| t.pictures().first())
        .and_then(|pic| cover::decode(pic.data(), edge).ok());
    let timed = tag
        .and_then(|t| t.get_string(&ItemKey::Lyrics))
        .map(lrclib::parse_lrc)
        .unwrap_or_default();
    let words = if timed.is_empty() {
        tag.and_then(|t| t.get_string(&ItemKey::Lyrics))
            .map(|s| Lyrics {
                text: s.into(),
                source: None,
                timed: vec![],
            })
    } else {
        Some(Lyrics::from_timed(timed, None))
    };
    (art, words)
}

fn publish(
    root: &Path,
    stage: &Path,
    track: &Track,
    format: Format,
    genre: Option<&str>,
    jpeg: Option<&[u8]>,
    words: Option<&Lyrics>,
) -> Result<()> {
    let title: String = track
        .title
        .chars()
        .take(55)
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let final_path = root.join(format!("MTUI - {title} [{}].{}", track.id, format.ext()));
    let output = stage.join(format!("tagged.{}", format.ext()));
    let input = fs::read_dir(stage)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.file_stem().is_some_and(|stem| stem == "audio"))
        .context("Downloaded audio is missing")?;
    convert(&input, &output, format).context("Could not prepare the selected audio format")?;
    embed(&output, track, genre, jpeg, words).context("Could not write audio metadata")?;
    let receipt = Receipt {
        track: track.clone(),
        audio: digest(&output)?,
    };
    let index = proof(&final_path)?;
    fs::create_dir_all(index.parent().unwrap())?;
    // Atomic no-clobber publication on the same volume.
    tempfile::TempPath::try_from_path(output)?
        .persist_noclobber(&final_path)
        .context("Could not save the download in the music folder")?;
    if let Err(error) = crate::runtime::config::write_atomic(&index, &serde_json::to_vec(&receipt)?)
    {
        crate::runtime::diagnostics::error(
            "download",
            &format!(
                "Saved {} but could not register it for removal: {error:#}",
                track.id
            ),
        );
    }
    Ok(())
}

/// YouTube turned a download away for a reason that may pass.
#[derive(Debug)]
pub(crate) struct Refused {
    /// YouTube is refusing this computer, not just this song.
    pub everything: bool,
    pub detail: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}
impl std::error::Error for Refused {}

/// Whether YouTube is limiting this computer, so trying again at once would
/// only prolong it.
fn refuses_everything(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    ["http error 429", "too many requests", "not a bot", "rate-limited"]
        .iter()
        .any(|needle| message.contains(needle))
}

fn should_retry_download(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "timed out",
        "timeout",
        "connection reset",
        "connection aborted",
        "remote end closed",
        "temporary failure",
        "unable to download fragment",
        "incomplete read",
        "did not get any data blocks",
        // A refused media URL; the next attempt extracts a fresh one.
        "http error 403",
        "http error 408",
        "http error 500",
        "http error 502",
        "http error 503",
        "http error 504",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn fetch_audio(
    yt: &YouTube,
    root: &Path,
    id: &str,
    format: Format,
    progress: &Progress,
) -> Result<(tempfile::TempDir, Vec<u8>)> {
    let formats = if format == Format::M4a {
        "141/140/bestaudio[ext=m4a]"
    } else {
        "141/140/bestaudio[ext=m4a]/bestaudio"
    };
    let mut cmd = crate::source::command(yt.bin());
    // Never add the user's cookies here: YouTube may suspend an account for
    // downloading. Ignoring yt-dlp's own configuration keeps out any set there.
    cmd.args([
        "--ignore-config",
        "--no-playlist",
        "--no-overwrites",
        "--progress",
        "--newline",
        "--progress-template",
        "download:mtui-progress %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s %(progress.speed)s",
        "--no-js-runtimes",
        "--socket-timeout",
        "15",
        "--retries",
        "3",
        "--fragment-retries",
        "3",
        "--abort-on-unavailable-fragments",
        "--retry-sleep",
        "http:linear=1::2",
        "--retry-sleep",
        "fragment:linear=1::2",
        "--http-chunk-size",
        "512K",
        "-f",
        formats,
        "-o",
        "audio.%(ext)s",
        "--no-simulate",
        "--print",
        "%(title,track)j",
        "--print",
        "%(artist,uploader)j",
        "--print",
        "%(album)j",
        "--print",
        "%(genre)j",
    ]);
    if let Some(runtime) = yt.js_runtime() {
        cmd.args(["--js-runtimes", runtime]);
    }
    cmd.arg(format!("https://www.youtube.com/watch?v={id}"))
        .stdin(Stdio::null());
    let mut forbidden = false;
    for attempt in 1..=3 {
        let stage = tempfile::Builder::new()
            .prefix(".mtui-")
            .tempdir_in(root)
            .context("Could not create a temporary download folder")?;
        // Use the same arguments but a fresh folder after a failed process.
        if progress.cancelled() {
            bail!("Download stopped");
        }
        progress.reset();
        let mut attempt_cmd = crate::source::command(cmd.get_program());
        attempt_cmd.args(cmd.get_args());
        // Last resort after a 403: the mobile web client with the PO token
        // provider. Never on earlier attempts, because a provider which cannot
        // start makes yt-dlp fail the whole extraction.
        let fallback = yt
            .pot_plugin_dir()
            .zip(yt.pot_server_home())
            .filter(|_| forbidden && attempt == 3);
        if let Some((plugin_dir, server_home)) = fallback {
            attempt_cmd
                .args(["--plugin-dirs", plugin_dir, "--extractor-args"])
                .arg(format!("youtubepot-bgutilscript:server_home={server_home}"))
                .args(["--extractor-args", "youtube:player_client=mweb"]);
        }
        attempt_cmd.arg("--paths").arg(stage.path());
        let (status, stdout, stderr) =
            run_with_progress(attempt_cmd, progress).context("Could not start yt-dlp")?;
        if progress.cancelled() {
            bail!("Download stopped");
        }
        if status.success() {
            return Ok((stage, stdout));
        }
        let mut detail = stderr
            .lines()
            .rev()
            .find(|line| line.starts_with("ERROR:"))
            .or_else(|| stderr.lines().next_back())
            .map(crate::runtime::diagnostics::safe_message)
            .filter(|line| !line.is_empty())
            .unwrap_or_else(|| format!("yt-dlp exited with {status}"));
        // The fallback's own trouble should not hide why it was needed.
        if fallback.is_some() {
            detail = format!("HTTP Error 403: Forbidden, and the fallback failed: {detail}");
        }
        if stderr.to_ascii_lowercase().contains("no space left") {
            return Err(DiskFull.into());
        }
        if refuses_everything(&stderr) {
            return Err(Refused { everything: true, detail }.into());
        }
        forbidden |= stderr.to_ascii_lowercase().contains("http error 403");
        if attempt == 3 || !should_retry_download(&stderr) {
            if forbidden {
                return Err(Refused { everything: false, detail }.into());
            }
            bail!("{detail}");
        }
        // In short steps, so a stop request does not wait for the next attempt.
        for _ in 0..20 * attempt {
            if progress.cancelled() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    unreachable!("the final attempt always returns")
}

pub(crate) fn download(
    yt: &YouTube,
    mut track: Track,
    format: Format,
    progress: &Progress,
) -> Result<String> {
    let id = track.id.clone();
    if !is_video_id(&id) {
        bail!("Invalid song ID");
    }
    let root = directory()?;
    if scan_at(&root)?.saved.contains_key(&id) {
        return Ok("Already downloaded".into());
    }
    ensure_room(&root, &track, format)?;
    let (stage, stdout) = fetch_audio(yt, &root, &id, format, progress)?;
    let output = String::from_utf8_lossy(&stdout);
    let mut fields = output.lines().map(|s| {
        serde_json::from_str::<String>(s)
            .ok()
            .filter(|v| v != "NA" && !v.is_empty())
    });
    let (title, artist, album) = (
        fields.next().flatten(),
        fields.next().flatten(),
        fields.next().flatten(),
    );
    let genre = fields.next().flatten();
    let genre = genre
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty() && *v != "NA");
    let http = Http::signed_out().ok();
    let watch = http.as_ref().and_then(|h| watch::fetch(h, &id).ok());
    if let Some(t) = watch
        .as_ref()
        .and_then(|w| w.queue.iter().find(|t| t.id == id))
    {
        track.title.clone_from(&t.title);
        if !t.uploader.is_empty() {
            track.uploader.clone_from(&t.uploader);
        }
        track.duration = t.duration.or(track.duration);
        track.album = t.album.clone().or(track.album);
    }
    if track.title.is_empty() {
        track.title = title.unwrap_or_else(|| id.clone());
    }
    if track.uploader.is_empty() {
        track.uploader = artist.unwrap_or_default();
    }
    track.album = track.album.or(album);
    let query = lrclib::Query::new(
        &track.uploader,
        &track.title,
        track.album.as_deref(),
        track.duration,
    );
    let words = http.as_ref().and_then(|h| {
        worker::lyrics(
            h,
            watch.as_ref().and_then(|w| w.lyrics_id.as_deref()),
            query.as_ref(),
        )
        .ok()
    });
    let img = cover::download_jpeg(&id, watch.as_ref().and_then(|w| w.artwork_url.as_deref()));
    publish(
        &root,
        stage.path(),
        &track,
        format,
        genre,
        img.as_deref(),
        words.as_ref(),
    )?;
    Ok("Saved to Offline music".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::youtube::watch::TimedLine;

    #[test]
    fn progress_lines_report_a_fraction_and_speed() {
        assert_eq!(
            parse_progress(" 500 1000 NA 2048.7"),
            (Some(0.5), Some(2048))
        );
        assert_eq!(parse_progress("250 NA 1000 NA"), (Some(0.25), None));
        assert_eq!(parse_progress("NA NA NA NA"), (None, None));
        assert_eq!(parse_progress("2000 1000 NA NA").0, Some(1.0));
        assert_eq!(parse_progress("10 0 NA NA").0, None);
    }

    #[test]
    fn a_stop_request_survives_a_retry_reset() {
        let progress = Progress::default();
        progress.cancel();
        progress.reset();
        assert!(progress.cancelled());
    }

    /// Cancels as soon as progress shows, and returns how long the end took.
    fn cancel_once_running(cmd: Command) -> Duration {
        let progress = Progress::default();
        let stopper = progress.clone();
        let cancelled = std::thread::spawn(move || {
            while stopper.fraction().is_none() {
                std::thread::sleep(Duration::from_millis(10));
            }
            stopper.cancel();
            std::time::Instant::now()
        });
        let (status, _, _) = run_with_progress(cmd, &progress).unwrap();
        assert!(!status.success());
        cancelled.join().unwrap().elapsed()
    }

    #[test]
    fn stopping_ends_the_processes_yt_dlp_started_too() {
        // Like yt-dlp's launcher, the outer process only waits for an inner one
        // which does the work and holds the pipes.
        #[cfg(windows)]
        let cmd = {
            let mut cmd = Command::new("cmd");
            cmd.args(["/D", "/C", "echo mtui-progress 10 100 NA 5& ping -n 30 127.0.0.1"]);
            cmd
        };
        #[cfg(unix)]
        let cmd = {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "echo mtui-progress 10 100 NA 5; sleep 30; true"]);
            cmd
        };
        assert!(cancel_once_running(cmd) < Duration::from_secs(5));
    }

    #[test]
    #[ignore = "Starts downloading the public test video with the yt-dlp named by MTUI_YTDLP_SAMPLE"]
    fn stopping_ends_a_real_yt_dlp_download() {
        let folder = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(std::env::var_os("MTUI_YTDLP_SAMPLE").unwrap());
        cmd.args([
            "--ignore-config", "--quiet", "--progress", "--newline", "--limit-rate", "50K",
            "--progress-template",
            "download:mtui-progress %(progress.downloaded_bytes)s %(progress.total_bytes)s NA NA",
            "-f", "140", "-o", "audio.%(ext)s", "--paths",
        ])
        .arg(folder.path())
        .arg("https://www.youtube.com/watch?v=aqz-KE-bpKQ");
        assert!(cancel_once_running(cmd) < Duration::from_secs(5));
        // Windows refuses this while any process still has the file open.
        folder.close().unwrap();
    }

    #[test]
    fn only_tagged_lines_are_taken_as_progress() {
        let progress = Progress::default();
        assert!(progress.fraction().is_none());
        assert!(!progress.take("\"Some Title\""));
        assert!(progress.take("mtui-progress 300 1000 NA 4096"));
        assert_eq!(progress.fraction(), Some(0.3));
        assert_eq!(progress.speed(), Some(4096));
        progress.reset();
        assert!(progress.fraction().is_none());
    }

    #[test]
    fn a_block_is_told_apart_from_a_broken_song() {
        for line in [
            "ERROR: unable to download video data: HTTP Error 429: Too Many Requests",
            "ERROR: [youtube] x: Sign in to confirm you\u{2019}re not a bot. Use --cookies",
            "ERROR: This content isn't available, try again later. The current session has been rate-limited by YouTube",
        ] {
            assert!(refuses_everything(line), "{line}");
            assert!(!should_retry_download(line), "{line}");
        }
        for line in [
            "ERROR: Private video",
            "ERROR: Sign in to confirm your age",
            "ERROR: unable to download video data: HTTP Error 403: Forbidden",
        ] {
            assert!(!refuses_everything(line), "{line}");
        }
    }

    #[test]
    fn only_temporary_download_failures_restart_the_transfer() {
        assert!(should_retry_download(
            "ERROR: HTTP Error 503: Service Unavailable"
        ));
        assert!(should_retry_download("ERROR: Connection reset by peer"));
        assert!(should_retry_download(
            "ERROR: unable to download video data: HTTP Error 403: Forbidden"
        ));
        assert!(!should_retry_download("ERROR: Private video"));
        assert!(!should_retry_download("ERROR: No space left on device"));
    }

    #[test]
    fn lrc_precision_and_unicode_survive() {
        let lyrics = Lyrics::from_timed(
            vec![TimedLine {
                text: "Đêm".into(),
                start: Duration::from_millis(63125),
            }],
            None,
        );
        let parsed = lrclib::parse_lrc(&lrc(&lyrics));
        assert_eq!(parsed[0].text, "Đêm");
        assert_eq!(parsed[0].start, Duration::from_millis(63125));
    }

    #[test]
    #[ignore = "Needs a complete M4A, a JPEG and FFmpeg. Uses isolated temporary folders."]
    fn embedded_metadata_roundtrip() {
        let sample = std::env::var_os("MTUI_TAG_SAMPLE").unwrap();
        let image = fs::read(std::env::var_os("MTUI_TAG_IMAGE").unwrap()).unwrap();
        let track = Track {
            id: "aqz-KE-bpKQ".into(),
            title: "Thử nghiệm".into(),
            uploader: "Artist".into(),
            album: Some("Record".into()),
            duration: None,
            artist_ref: None,
            additional_artists: vec![],
        };
        let lyrics = Lyrics::from_timed(
            vec![
                TimedLine {
                    text: "Xin chào".into(),
                    start: Duration::from_millis(1350),
                },
                TimedLine {
                    text: "One two".into(),
                    start: Duration::from_millis(65250),
                },
            ],
            None,
        );
        for format in [Format::M4a, Format::Mp3, Format::Flac] {
            let root = tempfile::tempdir().unwrap();
            let stage = tempfile::tempdir_in(root.path()).unwrap();
            fs::copy(&sample, stage.path().join("audio.m4a")).unwrap();
            publish(
                root.path(),
                stage.path(),
                &track,
                format,
                Some("Indie Pop"),
                Some(&image),
                Some(&lyrics),
            )
            .unwrap();
            drop(stage);
            let lib = scan_at(root.path()).unwrap();
            let e = &lib.saved[&track.id];
            println!("{} {} bytes", format.ext(), e.bytes);
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
            if format == Format::Mp3 {
                let mut head = vec![0; 32768];
                use std::io::Read;
                fs::File::open(&e.path)
                    .unwrap()
                    .read_exact(&mut head)
                    .unwrap();
                assert!(head.windows(4).any(|w| w == b"SYLT"));
            }
            let f = lofty::read_from_path(&e.path).unwrap();
            let tag = f.primary_tag().unwrap();
            assert_eq!(tag.title().as_deref(), Some("Thử nghiệm"));
            assert_eq!(tag.artist().as_deref(), Some("Artist"));
            assert_eq!(tag.album().as_deref(), Some("Record"));
            assert_eq!(tag.genre().as_deref(), Some("Indie Pop"));
            let (art, l) = read_media(&e.path, 128);
            assert!(art.is_some(), "missing cover {format:?}");
            let words = l.unwrap();
            assert_eq!(words.timed[0].text, "Xin chào");
            assert_eq!(words.timed[1].start, lyrics.timed[1].start);
            let copy = root.path().join("keep.m4a");
            fs::write(&copy, b"personal").unwrap();
            remove(e).unwrap();
            assert!(!e.path.exists() && copy.exists());
        }
    }
}
