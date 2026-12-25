//! Downloads a complete song from the stream that playback uses.
//!
//! No account and no other program is involved: YouTube may suspend an account
//! for downloading, and helper programs take far more memory than MTUI.

use super::{DiskFull, Progress, Refused};
use anyhow::{Context, Result, bail};
use mtui_resolver::{
    ResolveErrorKind, ResolveRequest, Resolver,
    hls::{self, Playlist},
};
use std::{
    fs::File,
    future::Future,
    io::{BufWriter, ErrorKind, Write},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

/// Failures in a row, each after a pause and with a new link.
/// Signing in would not help here, whatever YouTube says.
const AGE_LIMIT: &str = "Age-restricted songs cannot be saved, because downloads never use your account";
const TRIES: u32 = 3;
const PAUSE: Duration = Duration::from_secs(2);
const TIMEOUT: Duration = Duration::from_secs(15);
/// How soon a stop request is noticed while the network is silent.
const CANCEL_CHECK: Duration = Duration::from_millis(50);
pub(super) const STOPPED: &str = "Download stopped";

/// How far a song got. A new link continues at `next`.
#[derive(Default)]
struct Part {
    list: Option<Arc<Playlist>>,
    next: usize,
    bytes: u64,
}

enum Failure {
    Stopped,
    /// Trying again would not help.
    Final(anyhow::Error),
    Again { detail: String, forbidden: bool },
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Self::Final(if error.kind() == ErrorKind::StorageFull { DiskFull.into() } else { error.into() })
    }
}

/// Writes the AAC frames of the song to the new file `dest`.
pub(super) fn song(id: &str, dest: &Path, progress: &Progress) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("Could not start the download")?;
    let client = reqwest::Client::builder()
        .connect_timeout(TIMEOUT)
        .read_timeout(TIMEOUT)
        .build()
        .context("Could not start the download")?;
    let mut resolver = Resolver::new().context("Could not start the download")?;
    let mut link = || {
        let request = ResolveRequest { video_id: id, bypass_cache: true };
        resolver.resolve_cancellable(request, &|| progress.cancelled()).map(|stream| stream.url).map_err(|error| {
            let detail = error.to_string();
            match error.kind() {
                _ if progress.cancelled() => Failure::Stopped,
                _ if error.is_age_limit() => Failure::Final(anyhow::anyhow!(AGE_LIMIT)),
                _ if refuses_everything(&detail) => Failure::Final(Refused { everything: true, detail }.into()),
                ResolveErrorKind::Network | ResolveErrorKind::TimedOut | ResolveErrorKind::Other => {
                    Failure::Again { detail, forbidden: false }
                }
                _ => Failure::Final(error.into()),
            }
        })
    };
    fetch(&runtime, &client, &mut link, dest, progress, PAUSE)
}

fn fetch(
    runtime: &tokio::runtime::Runtime,
    client: &reqwest::Client,
    link: &mut dyn FnMut() -> std::result::Result<String, Failure>,
    dest: &Path,
    progress: &Progress,
    pause: Duration,
) -> Result<()> {
    progress.reset();
    let mut out = BufWriter::new(File::create_new(dest).context("Could not create the download")?);
    let mut part = Part::default();
    let mut failures = 0;
    loop {
        let before = part.next;
        let result = link().and_then(|url| runtime.block_on(transfer(client, &url, &mut part, &mut out, progress)));
        match result {
            Ok(()) => return Ok(()),
            Err(Failure::Stopped) => bail!(STOPPED),
            Err(Failure::Final(error)) => return Err(error),
            Err(Failure::Again { detail, forbidden }) => {
                failures = if part.next > before { 1 } else { failures + 1 };
                if failures == TRIES {
                    return Err(if forbidden { Refused { everything: false, detail }.into() } else { anyhow::anyhow!(detail) });
                }
                if runtime.block_on(async { progress.unless_cancelled(tokio::time::sleep(pause * failures)).await }).is_none() {
                    bail!(STOPPED);
                }
            }
        }
    }
}

async fn transfer(
    client: &reqwest::Client,
    url: &str,
    part: &mut Part,
    out: &mut impl Write,
    progress: &Progress,
) -> std::result::Result<(), Failure> {
    let again = |detail: String| Failure::Again { detail, forbidden: false };
    let list = progress.unless_cancelled(hls::playlist(client, url)).await.ok_or(Failure::Stopped)?
        .map_err(|error| again(format!("{error:#}")))?;
    if list.is_live() {
        return Err(Failure::Final(anyhow::anyhow!("Live streams cannot be saved")));
    }
    if part.list.as_ref().is_some_and(|started| !started.matches(&list)) {
        return Err(Failure::Final(anyhow::anyhow!("The song changed while it was being downloaded")));
    }
    part.list = Some(list.clone());
    let (started, already) = (Instant::now(), part.bytes);
    while let Some(address) = list.url(part.next) {
        let segment = progress.unless_cancelled(hls::segment(client, &address)).await.ok_or(Failure::Stopped)?
            .map_err(|status| match status.map(|status| status.as_u16()) {
                Some(429) => Failure::Final(Refused { everything: true, detail: "HTTP 429: Too many requests".into() }.into()),
                Some(status) => Failure::Again { detail: format!("YouTube refused the song: HTTP {status}"), forbidden: status == 403 },
                None => again("The connection was lost".into()),
            })?;
        out.write_all(&segment)?;
        part.next += 1;
        part.bytes += segment.len() as u64;
        let speed = (part.bytes - already) as f64 / started.elapsed().as_secs_f64().max(0.001);
        progress.set(part.next as f32 / list.len() as f32, speed as u64);
    }
    out.flush()?;
    Ok(())
}

impl Progress {
    /// Runs `work` to its end, or gives up on it when asked to stop.
    pub(crate) async fn unless_cancelled<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        let mut work = std::pin::pin!(work);
        loop {
            if self.cancelled() {
                return None;
            }
            if let Ok(done) = tokio::time::timeout(CANCEL_CHECK, &mut work).await {
                return Some(done);
            }
        }
    }
}

/// Whether YouTube is limiting this computer, so trying again at once would
/// only prolong it.
fn refuses_everything(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    ["429", "too many requests", "not a bot", "rate-limited"].iter().any(|needle| message.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;

    /// Serves playlists of `segments` one-byte-per-number segments. `answer`
    /// picks the status for each request.
    fn server(segments: usize, answer: impl Fn(&str) -> u16 + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let own = base.clone();
        std::thread::spawn(move || {
            for socket in listener.incoming().map_while(Result::ok) {
                let mut socket = socket;
                let mut request = [0; 2048];
                let read = socket.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]);
                let Some(path) = request.split(' ').nth(1).map(str::to_owned) else { continue };
                let (link, name) = path[1..].split_once('/').unwrap();
                let body = if name == "list" {
                    let lines: String = (0..segments).map(|i| format!("#EXTINF:5,\n{own}/{link}/{i}\n")).collect();
                    let end = if link == "live" { "" } else { "#EXT-X-ENDLIST\n" };
                    format!("#EXTM3U\n{lines}{end}").into_bytes()
                } else {
                    vec![b'0' + name.parse::<u8>().unwrap(); 4]
                };
                let status = answer(&path);
                let _ = write!(socket, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = socket.write_all(&body);
            }
        });
        base
    }

    fn run(base: &str, progress: &Progress) -> (Result<()>, Vec<u8>, usize) {
        let folder = tempfile::tempdir().unwrap();
        let dest = folder.path().join("audio.aac");
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut links = 0;
        let mut link = || {
            links += 1;
            Ok(format!("{base}/{links}/list"))
        };
        let result = fetch(&runtime, &client, &mut link, &dest, progress, Duration::from_millis(1));
        (result, std::fs::read(&dest).unwrap(), links)
    }

    #[test]
    fn a_new_link_continues_where_the_last_one_stopped() {
        let base = server(4, |path| if path == "/1/2" { 403 } else { 200 });
        let progress = Progress::default();
        let (result, bytes, links) = run(&base, &progress);
        result.unwrap();
        assert_eq!((bytes.as_slice(), links), (b"0000111122223333".as_slice(), 2));
        assert_eq!(progress.fraction(), Some(1.0));
        assert!(progress.speed().is_some());
    }

    #[test]
    fn a_song_that_stays_refused_is_told_apart_from_a_blocked_computer() {
        let refused = |status| {
            let base = server(3, move |path| if path.ends_with("/1") { status } else { 200 });
            let (result, _, links) = run(&base, &Progress::default());
            (result.unwrap_err().downcast::<Refused>().map(|refused| refused.everything).ok(), links)
        };
        // The first link got one segment further, so it starts a new count.
        assert_eq!(refused(403), (Some(false), 3));
        assert_eq!(refused(429), (Some(true), 1), "asking again would only prolong it");
        assert_eq!(refused(404), (None, 3));
    }

    #[test]
    fn a_live_stream_is_not_saved() {
        let base = server(3, |_| 200);
        let folder = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut link = || Ok(format!("{base}/live/list"));
        let dest = folder.path().join("audio.aac");
        let error = fetch(&runtime, &client, &mut link, &dest, &Progress::default(), Duration::ZERO).unwrap_err();
        assert_eq!(error.to_string(), "Live streams cannot be saved");
        assert!(std::fs::read(&dest).unwrap().is_empty());
    }

    #[test]
    fn a_stop_request_ends_the_transfer() {
        let progress = Progress::default();
        let stopper = progress.clone();
        let base = server(4, move |path| {
            if path.ends_with("/2") {
                stopper.cancel();
                std::thread::sleep(Duration::from_secs(3));
            }
            200
        });
        let started = Instant::now();
        let (result, bytes, _) = run(&base, &progress);
        assert_eq!(result.unwrap_err().to_string(), STOPPED);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(bytes.len() <= 8);
    }

    #[test]
    fn a_block_is_told_apart_from_a_broken_song() {
        for line in ["Sign in to confirm you\u{2019}re not a bot", "HTTP status client error (429 Too Many Requests)"] {
            assert!(refuses_everything(line), "{line}");
        }
        for line in ["Private video", "Sign in to confirm your age", "HTTP 403"] {
            assert!(!refuses_everything(line), "{line}");
        }
    }
}
