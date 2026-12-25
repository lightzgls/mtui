//! Finding FFmpeg, and installing a private copy when the user asks for one.
//!
//! Only MP3 and FLAC downloads need it, so unlike yt-dlp it is never fetched
//! on its own: most people keep the original M4A and should not pay 30 MB for
//! a tool they will not use.

use super::{
    command,
    local::Progress,
    youtube::bootstrap::{READ_TIMEOUT, bin_dir, make_executable},
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::{
    env::consts::{ARCH, EXE_SUFFIX, OS},
    fs::{self, File},
    future::Future,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

/// Static single-file builds, about a seventh the size of the usual Windows
/// archives. The version is pinned so its checksum can be too.
const RELEASE: &str = "https://github.com/eugeneware/ffmpeg-static/releases/download/b6.1.1/";
const PART_PREFIX: &str = "ffmpeg-part-";
/// How soon a stop request is noticed while the network is silent.
const CANCEL_CHECK: Duration = Duration::from_millis(100);

struct Build {
    os: &'static str,
    arch: &'static str,
    asset: &'static str,
    bytes: u64,
    /// Of the compressed file, as published with the release.
    sha256: &'static str,
}

const BUILDS: [Build; 6] = [
    Build {
        os: "windows",
        arch: "x86_64",
        asset: "ffmpeg-win32-x64.gz",
        bytes: 29_581_307,
        sha256: "8883a3dffbd0a16cf4ef95206ea05283f78908dbfb118f73c83f4951dcc06d77",
    },
    // Windows on ARM runs x64 programs, and there is no native build.
    Build {
        os: "windows",
        arch: "aarch64",
        asset: "ffmpeg-win32-x64.gz",
        bytes: 29_581_307,
        sha256: "8883a3dffbd0a16cf4ef95206ea05283f78908dbfb118f73c83f4951dcc06d77",
    },
    Build {
        os: "linux",
        arch: "x86_64",
        asset: "ffmpeg-linux-x64.gz",
        bytes: 29_354_986,
        sha256: "bfe8a8fc511530457b528c48d77b5737527b504a3797a9bc4866aeca69c2dffa",
    },
    Build {
        os: "linux",
        arch: "aarch64",
        asset: "ffmpeg-linux-arm64.gz",
        bytes: 25_568_691,
        sha256: "754a678672298bc68156adff58aa7385a592c2b30b1d0ae8750c45c915c4bac0",
    },
    Build {
        os: "macos",
        arch: "x86_64",
        asset: "ffmpeg-darwin-x64.gz",
        bytes: 25_296_431,
        sha256: "929b375c1182d956c51f7ac25e0b2b0411fb01f6f407aa15c9758efeb4242106",
    },
    Build {
        os: "macos",
        arch: "aarch64",
        asset: "ffmpeg-darwin-arm64.gz",
        bytes: 19_246_198,
        sha256: "8923876afa8db5585022d7860ec7e589af192f441c56793971276d450ed3bbfa",
    },
];

fn build() -> Option<&'static Build> {
    BUILDS.iter().find(|build| build.os == OS && build.arch == ARCH)
}

fn file_name() -> String {
    format!("ffmpeg{EXE_SUFFIX}")
}

/// Size of the download, or `None` where the user has to install FFmpeg.
pub(crate) fn download_megabytes() -> Option<u64> {
    build().map(|build| build.bytes.div_ceil(1_000_000))
}

/// The FFmpeg to use. One the user chose or installed wins over our copy, for
/// the same reason as yt-dlp: ours must not quietly replace their choice.
pub(crate) fn find() -> Option<PathBuf> {
    if let Some(chosen) = std::env::var_os("MTUI_FFMPEG").filter(|path| !path.is_empty()) {
        return Some(chosen.into());
    }
    let beside = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_owned()));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let folders = beside.into_iter().chain(std::env::split_paths(&path));
    find_in(folders).or_else(managed)
}

fn find_in(folders: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    folders
        // A relative entry would run whatever is in the current folder.
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(file_name()))
        .find(|path| runnable(path))
}

fn runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata().is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    path.is_file()
}

fn managed() -> Option<PathBuf> {
    let path = bin_dir().ok()?.join(file_name());
    #[cfg(unix)]
    super::youtube::bootstrap::check_managed_executable(&path).ok()?;
    runnable(&path).then_some(path)
}

/// Downloads our copy. It is only put in place once it is complete, matches
/// its checksum and can really write the formats MTUI offers.
pub(crate) fn install(progress: &Progress) -> Result<()> {
    let build = build().with_context(|| format!("There is no FFmpeg to download for {OS}/{ARCH}"))?;
    let dest = bin_dir()?.join(file_name());
    install_from(&format!("{RELEASE}{}", build.asset), build, &dest, progress, check)
}

fn install_from(
    url: &str,
    build: &Build,
    dest: &Path,
    progress: &Progress,
    check: impl Fn(&Path) -> Result<()>,
) -> Result<()> {
    let folder = dest.parent().context("FFmpeg needs a folder")?;
    fs::create_dir_all(folder).with_context(|| format!("Could not create {}", folder.display()))?;
    remove_leftovers(folder);
    let (file, part) = tempfile::Builder::new()
        .prefix(PART_PREFIX)
        .suffix(EXE_SUFFIX)
        .tempfile_in(folder)
        .context("Could not create the FFmpeg file")?
        .into_parts();
    let file = transfer(url, build, file, progress)?;
    file.sync_all().context("Could not save FFmpeg")?;
    // It cannot be run or renamed while it is open for writing.
    drop(file);
    make_executable(&part)?;
    check(&part)?;
    ensure!(!progress.cancelled(), "Install stopped");
    part.persist(dest).map_err(|error| error.error).context("Could not save FFmpeg")
}

/// Files from an install that was cut off by a crash or a power loss.
fn remove_leftovers(folder: &Path) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(PART_PREFIX) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Unpacks into `file` while downloading. The checksum is settled before the
/// caller gets the file back, so unverified bytes are never run.
fn transfer(url: &str, build: &Build, file: File, progress: &Progress) -> Result<File> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("Could not start the FFmpeg download")?;
    let client = reqwest::Client::builder()
        .connect_timeout(READ_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .build()
        .context("Could not start the FFmpeg download")?;
    runtime.block_on(async {
        let response = until_cancelled(progress, client.get(url).send())
            .await?
            .context("Could not reach GitHub")?
            .error_for_status()
            .context("GitHub refused the download")?;
        let mut stream = response.bytes_stream();
        let mut unpacked = flate2::write::GzDecoder::new(file);
        let mut hash = Sha256::new();
        let mut received = 0;
        while let Some(chunk) = until_cancelled(progress, stream.next()).await? {
            let chunk = chunk.context("The FFmpeg download was interrupted")?;
            received += chunk.len() as u64;
            ensure!(received <= build.bytes, "The FFmpeg download is not the expected file");
            hash.update(&chunk);
            unpacked.write_all(&chunk).context("Could not unpack FFmpeg")?;
            progress.set(received as f32 / build.bytes as f32, 0);
        }
        ensure!(received == build.bytes, "The FFmpeg download ended early");
        ensure!(
            format!("{:x}", hash.finalize()) == build.sha256,
            "The FFmpeg download is not the expected file"
        );
        unpacked.finish().context("Could not unpack FFmpeg")
    })
}

async fn until_cancelled<T>(progress: &Progress, work: impl Future<Output = T>) -> Result<T> {
    let mut work = std::pin::pin!(work);
    loop {
        if progress.cancelled() {
            bail!("Install stopped");
        }
        if let Ok(done) = tokio::time::timeout(CANCEL_CHECK, &mut work).await {
            return Ok(done);
        }
    }
}

fn check(path: &Path) -> Result<()> {
    let output = command(path)
        .args(["-hide_banner", "-encoders"])
        .stdin(Stdio::null())
        .output()
        .context("The downloaded FFmpeg does not run on this computer")?;
    let encoders = String::from_utf8_lossy(&output.stdout);
    let has = |name| encoders.lines().any(|line| line.split_whitespace().nth(1) == Some(name));
    ensure!(
        output.status.success() && has("libmp3lame") && has("flac"),
        "The downloaded FFmpeg does not work on this computer"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::http::test_http::{immediate, serve};

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn reply(length: usize, body: &[u8]) -> Vec<u8> {
        let mut reply =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n").into_bytes();
        reply.extend_from_slice(body);
        reply
    }

    fn build_of(packed: &[u8]) -> Build {
        Build {
            os: OS,
            arch: ARCH,
            asset: "",
            bytes: packed.len() as u64,
            sha256: Box::leak(format!("{:x}", Sha256::digest(packed)).into_boxed_str()),
        }
    }

    fn names(folder: &Path) -> Vec<String> {
        fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
    }

    #[test]
    fn every_build_is_pinned_to_a_real_checksum() {
        for build in &BUILDS {
            assert!(build.asset.starts_with("ffmpeg-") && build.asset.ends_with(".gz"));
            assert!(build.sha256.len() == 64 && build.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!((15_000_000..40_000_000).contains(&build.bytes));
        }
    }

    #[test]
    fn a_verified_download_replaces_the_old_copy_and_leaves_nothing_else() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("bin");
        fs::create_dir(&folder).unwrap();
        let dest = folder.join(file_name());
        fs::write(&dest, "old").unwrap();
        fs::write(folder.join(format!("{PART_PREFIX}crashed")), "half").unwrap();
        let packed = gzip(b"new ffmpeg");
        let (url, server) = serve(vec![immediate(&reply(packed.len(), &packed))]);
        let progress = Progress::default();
        install_from(&url, &build_of(&packed), &dest, &progress, |part| {
            assert_eq!(fs::read(part)?, b"new ffmpeg");
            Ok(())
        })
        .unwrap();
        server.join().unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new ffmpeg");
        assert_eq!(names(&folder), [file_name()]);
        assert_eq!(progress.fraction(), Some(1.0));
    }

    #[test]
    fn a_bad_download_is_never_run_and_keeps_the_old_copy() {
        let packed = gzip(b"expected contents");
        let changed = gzip(b"changed! contents");
        assert_eq!(packed.len(), changed.len());
        let longer = [packed.as_slice(), b"more"].concat();
        let cases: [(&str, Vec<u8>); 5] = [
            ("changed", reply(changed.len(), &changed)),
            ("short", reply(packed.len() - 4, &packed[..packed.len() - 4])),
            ("cut off", reply(packed.len(), &packed[..packed.len() - 4])),
            ("too long", reply(longer.len(), &longer)),
            ("refused", b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()),
        ];
        for (case, body) in cases {
            let root = tempfile::tempdir().unwrap();
            let dest = root.path().join(file_name());
            fs::write(&dest, "old").unwrap();
            let (url, server) = serve(vec![immediate(&body)]);
            let result = install_from(&url, &build_of(&packed), &dest, &Progress::default(), |_| {
                panic!("{case}: an unverified file must not be run")
            });
            server.join().unwrap();
            assert!(result.is_err(), "{case}");
            assert_eq!(fs::read(&dest).unwrap(), b"old", "{case}");
            assert_eq!(names(root.path()), [file_name()], "{case}");
        }
    }

    #[test]
    fn a_copy_that_does_not_work_is_discarded() {
        let root = tempfile::tempdir().unwrap();
        let packed = gzip(b"not a program");
        let (url, server) = serve(vec![immediate(&reply(packed.len(), &packed))]);
        let dest = root.path().join(file_name());
        assert!(install_from(&url, &build_of(&packed), &dest, &Progress::default(), check).is_err());
        server.join().unwrap();
        assert!(names(root.path()).is_empty());
    }

    #[test]
    fn stopping_does_not_wait_for_a_silent_server() {
        let root = tempfile::tempdir().unwrap();
        let packed = gzip(b"never finished");
        let hold = (reply(packed.len(), &packed[..4]), Duration::from_secs(2));
        let (url, server) = serve(vec![hold]);
        let progress = Progress::default();
        let stop = progress.clone();
        let stopper = std::thread::spawn(move || {
            while stop.fraction().is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
            stop.cancel();
            std::time::Instant::now()
        });
        let dest = root.path().join(file_name());
        assert!(install_from(&url, &build_of(&packed), &dest, &progress, |_| Ok(())).is_err());
        assert!(stopper.join().unwrap().elapsed() < Duration::from_secs(1));
        assert!(names(root.path()).is_empty());
        server.join().unwrap();
    }

    #[test]
    fn only_absolute_folders_are_searched() {
        let root = tempfile::tempdir().unwrap();
        let found = root.path().join(file_name());
        fs::write(&found, "").unwrap();
        make_executable(&found).unwrap();
        let empty = tempfile::tempdir().unwrap();
        let folders = ["".into(), ".".into(), empty.path().into(), root.path().into()];
        assert_eq!(find_in(folders.into_iter()), Some(found));
        assert_eq!(find_in([PathBuf::from(".")].into_iter()), None);
    }

    /// Runs a real FFmpeg through the whole install without the internet.
    #[test]
    #[ignore = "Needs a working FFmpeg in MTUI_TEST_FFMPEG"]
    fn a_real_ffmpeg_survives_packing_download_and_checks() {
        let packed = gzip(&fs::read(std::env::var_os("MTUI_TEST_FFMPEG").unwrap()).unwrap());
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join(file_name());
        // The shared fixture's write timeout is too short for this much data.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/ffmpeg.gz", listener.local_addr().unwrap());
        let build = build_of(&packed);
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let _ = std::io::Read::read(&mut socket, &mut [0; 4096]);
            socket.write_all(&reply(packed.len(), &packed)).unwrap();
        });
        install_from(&url, &build, &dest, &Progress::default(), check).unwrap();
        server.join().unwrap();
        assert_eq!(names(root.path()), [file_name()]);
        check(&dest).unwrap();
    }

    #[test]
    #[ignore = "Downloads FFmpeg from GitHub into a temporary folder"]
    fn the_published_build_installs() {
        let build = build().unwrap();
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join(file_name());
        let url = format!("{RELEASE}{}", build.asset);
        install_from(&url, build, &dest, &Progress::default(), check).unwrap();
        assert_eq!(names(root.path()), [file_name()]);
    }
}
