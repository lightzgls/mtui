//! One YouTube Music sign-in flow on every desktop.
//!
//! MTUI owns a small persistent webview profile and opens Google's real
//! `music.youtube.com` page in a separate helper process. On Unix that helper
//! is a companion executable, so the player never links WebKitGTK/WKWebView
//! and pays their memory cost only while the sign-in window exists. Windows
//! retains the single-file release: the main executable also handles the
//! private helper invocation there.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use anyhow::{Context, Result, bail};

use crate::runtime::config::{Cookies, Import};
use crate::source::sapisid;

static AUTHENTICATION_FAILED: AtomicBool = AtomicBool::new(false);

/// Ignore failures from a session which has already been replaced or logged out.
pub fn authentication_failed(cookies: &Cookies) {
    let Ok(_lock) = SESSION_COMMIT.lock() else { return; };
    if Cookies::available().ok().flatten().is_some_and(|current| current.header() == cookies.header()) {
        AUTHENTICATION_FAILED.store(true, Ordering::SeqCst);
    }
}

pub fn take_authentication_failure() -> bool {
    AUTHENTICATION_FAILED.swap(false, Ordering::SeqCst)
}

// Import commits and logout share a boundary. A helper which finishes after
// logout, a newer sign-in, or application shutdown cannot restore credentials.
static SESSION_COMMIT: Mutex<()> = Mutex::new(());
const SESSION_EPOCH: &str = "session-epoch";

// The lock file stays at the same path and inode across logout and import.
// The epoch is replaced atomically while that lock is held.
fn lock_profile() -> Result<(File, PathBuf)> {
    let dir = crate::runtime::config::dir()?;
    fs::create_dir_all(&dir)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("session.lock"))?;
    lock.lock()?;
    Ok((lock, dir.join(SESSION_EPOCH)))
}

fn read_epoch(path: &Path) -> Result<u64> {
    match fs::read_to_string(path) {
        Ok(value) => Ok(value.parse().context("invalid session epoch")?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error.into()),
    }
}

fn advance_epoch(path: &Path, epoch: u64) -> Result<()> {
    let next = epoch.checked_add(1).context("session epoch exhausted")?;
    crate::runtime::config::write_atomic(path, next.to_string().as_bytes())
}

fn profile_epoch() -> Result<u64> {
    let (_lock, epoch) = lock_profile()?;
    read_epoch(&epoch)
}

#[cfg(windows)]
mod helper;
mod protocol;
mod renewal;
mod revival;
pub use renewal::{keep_renewed, rejected, settle, take_recovered};
#[cfg(test)]
pub(crate) use {renewal::tests as renewal_tests, revival::tests as revival_tests};

#[cfg(not(windows))]
const PROFILE_ARG: &str = "--profile";
#[cfg(windows)]
const HELPER_ARG: &str = "--mtui-music-sign-in-helper";
#[cfg(not(windows))]
const HELPER_NAME: &str = "mtui-sign-in";
const SESSION_NAME: &str = "MTUI sign-in window";

/// Recognises the private child-process invocation before terminal setup, and
/// whether its window has to stay out of sight.
#[cfg(windows)]
pub fn helper_request() -> Option<bool> {
    let given = |wanted: &str| std::env::args_os().skip(1).any(|arg| arg == std::ffi::OsStr::new(wanted));
    given(HELPER_ARG).then(|| given(protocol::QUIET_ARG))
}

/// Runs the embedded Windows helper, where the process main thread is free for
/// the native window event loop. Its stdout is a private pipe owned by the
/// parent MTUI process.
#[cfg(windows)]
pub fn run_helper(quiet: bool) -> Result<()> {
    let header = helper::run(window_profile()?, quiet)?;
    println!("{header}");
    Ok(())
}

/// Starts the cross-platform sign-in helper and waits for its session. Called
/// on a worker thread, so the terminal remains responsive.
///
/// Only called when the user asks for it: the window is a whole browser and
/// takes far more memory than MTUI. [`revival`] is the one exception.
pub fn sign_in(generation: &AtomicU64, expected: u64) -> Result<String> {
    let epoch = profile_epoch()?;
    let header = capture_session()?;
    commit(&header, generation, expected, epoch)?;
    Ok(SESSION_NAME.to_string())
}

/// Where the sign-in window keeps its own cookies.
fn window_profile() -> Result<PathBuf> {
    Ok(crate::runtime::config::dir()?.join("webview"))
}

fn window_command() -> Result<std::process::Command> {
    let executable = std::env::current_exe().context("could not locate the MTUI executable")?;
    #[cfg(windows)]
    let process = {
        let mut process = crate::source::command(&executable);
        process.arg(HELPER_ARG);
        process
    };
    #[cfg(not(windows))]
    let process = sign_in_command(&executable, &window_profile()?)?;
    Ok(process)
}

fn capture_session() -> Result<String> {
    let output = window_command()?
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .context("could not start the YouTube Music sign-in window")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("the sign-in window closed without a session")
            .trim();
        bail!("{reason}");
    }

    let header = String::from_utf8(output.stdout)
        .context("the YouTube Music sign-in window returned an invalid session")?;
    let header = header.trim().to_string();
    if Cookies::from_header(&header).is_none() {
        bail!("YouTube Music did not provide a signing cookie");
    }
    Ok(header)
}

fn commit(
    header: &str,
    generation: &AtomicU64,
    expected: u64,
    expected_epoch: u64,
) -> Result<()> {
    let _lock = SESSION_COMMIT
        .lock()
        .map_err(|_| anyhow::anyhow!("session storage is unavailable"))?;
    if generation.load(Ordering::SeqCst) != expected {
        bail!("Sign-in was cancelled because the account changed.");
    }
    let (_profile_lock, epoch_path) = lock_profile()?;
    let epoch = read_epoch(&epoch_path)?;
    if epoch != expected_epoch
        || generation.load(Ordering::SeqCst) != expected
    {
        bail!("Sign-in was cancelled because the account changed.");
    }
    advance_epoch(&epoch_path, epoch)?;
    save(header)?;
    AUTHENTICATION_FAILED.store(false, Ordering::SeqCst);
    Ok(())
}

#[cfg(not(windows))]
fn sign_in_command(executable: &Path, profile: &Path) -> Result<std::process::Command> {
    let helper = helper_path(executable);
    if !helper.is_file() {
        bail!(
            "the YouTube Music sign-in helper is missing; install {} beside {}",
            helper.display(),
            executable.display()
        );
    }
    let mut process = std::process::Command::new(helper);
    process.arg(PROFILE_ARG).arg(profile);
    Ok(process)
}

#[cfg(not(windows))]
pub(crate) fn helper_path(executable: &Path) -> PathBuf {
    executable.with_file_name(format!("{HELPER_NAME}{}", std::env::consts::EXE_SUFFIX))
}

fn save(header: &str) -> Result<()> {
    if Cookies::from_header(header).is_none() {
        bail!("YouTube Music did not provide a signing cookie");
    }
    Import {
        browser: SESSION_NAME.to_string(),
        header: header.to_string(),
        at: sapisid::unix_now(),
        renewed: 0,
    }
    .save()
}

/// Removes every local route back into the signed-in Music session.
///
/// The credential files are the logout boundary. A WebView profile that could
/// not be removed is reported as a warning rather than turning a completed
/// logout into a failure; no authenticated request can be made without the
/// files that were removed first.
pub fn sign_out() -> Result<Option<String>> {
    // A browser that is renewing the session holds on to its profile.
    let stopped = revival::stop();
    let _lock = SESSION_COMMIT
        .lock()
        .map_err(|_| anyhow::anyhow!("session storage is unavailable"))?;
    let (_profile_lock, epoch_path) = lock_profile()?;
    advance_epoch(&epoch_path, read_epoch(&epoch_path)?)?;
    Cookies::forget()?;
    AUTHENTICATION_FAILED.store(false, Ordering::SeqCst);
    // Pending reports were collected under the account being left (or before
    // it signed in). A later account must not inherit that listening history.
    let pending = crate::source::listening::journal::forget_pending_reports()
        .err()
        .map(|error| format!("could not clear pending playback reports: {error}"));
    let home = crate::source::catalog::saved_home::forget()
        .err()
        .map(|error| format!("could not clear the saved Home: {error}"));
    let pending_warning =
        [pending, home].into_iter().flatten().reduce(|first, second| format!("{first}; {second}"));
    let profile = window_profile()?;
    let mut removed = fs::remove_dir_all(&profile);
    // The processes of a stopped browser take a moment to end.
    let tries = if stopped { 20 } else { 0 };
    for _ in 0..tries {
        if removed.is_ok() || !profile.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        removed = fs::remove_dir_all(&profile);
    }
    match removed {
        Ok(()) => Ok(pending_warning),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(pending_warning),
        Err(error) => {
            let profile_warning = format!(
                "could not clear the sign-in window data at {}: {error}",
                profile.display()
            );
            Ok(Some(match pending_warning {
                Some(pending) => format!("{pending}; {profile_warning}"),
                None => profile_warning,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logout_and_newer_sign_in_reject_late_helper_results() {
        let generation = AtomicU64::new(7);
        // The cancelled commit fails before it can write any credential file.
        let error = commit("SAPISID=fixture", &generation, 6, 0).unwrap_err();
        assert!(error.to_string().contains("cancelled"));
    }

    #[cfg(windows)]
    #[test]
    fn helper_flag_is_private() {
        assert!(HELPER_ARG.starts_with("--mtui-"));
    }

    #[cfg(not(windows))]
    #[test]
    fn companion_lives_beside_the_player() {
        let player = Path::new("/opt/mtui/bin/mtui");
        assert_eq!(
            helper_path(player),
            Path::new("/opt/mtui/bin")
                .join(format!("{HELPER_NAME}{}", std::env::consts::EXE_SUFFIX))
        );
    }
}
