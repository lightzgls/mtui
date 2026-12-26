//! Brings back a sign-in that YouTube has stopped accepting.
//!
//! A sign-in that was not renewed for about two hours, because MTUI was closed
//! or the computer was asleep, is beyond what [`super::renewal`] can do. Google
//! still knows the sign-in window's own profile, though, and gives it a new
//! session without asking anything. So this opens that window out of sight.
//!
//! It is a whole browser and takes far more memory than MTUI ever may. That is
//! accepted here and nowhere else: only after YouTube has turned down a renewed
//! sign-in, for a few seconds, and never again and again.

use std::io::Read;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::{AUTHENTICATION_FAILED, SESSION_COMMIT, lock_profile, protocol, renewal};
use crate::runtime::config::{Cookies, Import};
use crate::runtime::diagnostics;
use crate::source::sapisid;

/// How long a request waits for the browser. Past that it goes on without the
/// account, and what it missed is loaded once the browser is done.
const WAIT: Duration = Duration::from_secs(12);
/// The window gives up by itself before this.
const LIMIT: Duration = Duration::from_secs(40);
/// A sign-in that is turned down again this soon is not worth another browser.
const AFTER_SUCCESS: Duration = Duration::from_secs(10 * 60);
const AFTER_FAILURE: Duration = Duration::from_secs(60);
const MAX_PAUSE: Duration = Duration::from_secs(2 * 60 * 60);
/// Cookies are a few kilobytes.
const MAX_OUTPUT: u64 = 128 * 1024;

static STATE: Mutex<State> = Mutex::new(State::new(0));
static FINISHED: Condvar = Condvar::new();
/// Ends the browser that is running.
static STOP: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Revived {
    /// The saved sign-in is a new one.
    Yes,
    /// Only the user can sign in again.
    No,
    /// Not yet. Nobody has to hear about it.
    Later,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Revived,
    NeedsUser,
    Failed,
}

struct State {
    /// When the user signed in, which tells one sign-in from the next.
    sign_in: u64,
    running: bool,
    last: Option<End>,
    ended: Option<Instant>,
    failures: u32,
    /// Somebody went on without waiting for the browser.
    missed: bool,
}

impl State {
    const fn new(sign_in: u64) -> Self {
        Self { sign_in, running: false, last: None, ended: None, failures: 0, missed: false }
    }

    fn follow(&mut self, import: &Import) {
        if self.sign_in != import.at && !self.running {
            *self = Self::new(import.at);
        }
    }

    fn pause(&self) -> Duration {
        match self.last {
            Some(End::Revived) => AFTER_SUCCESS,
            _ => AFTER_FAILURE.saturating_mul(1 << self.failures.saturating_sub(1).min(10)).min(MAX_PAUSE),
        }
    }

    fn may_start(&self) -> bool {
        !self.running
            && self.last != Some(End::NeedsUser)
            && self.ended.is_none_or(|ended| ended.elapsed() >= self.pause())
    }

    fn finish(&mut self, end: End) {
        self.running = false;
        self.last = Some(end);
        self.ended = Some(Instant::now());
        self.failures = if end == End::Failed { self.failures.saturating_add(1) } else { 0 };
        if end == End::Revived && std::mem::take(&mut self.missed) {
            AUTHENTICATION_FAILED.store(false, Ordering::SeqCst);
            renewal::recovered();
        }
    }

    fn verdict(&mut self) -> Revived {
        match self.last {
            Some(End::Revived) => Revived::Yes,
            // One browser that did not get through is no reason to bother
            // anyone. It is tried again in a minute.
            Some(End::Failed) if self.failures < 2 => {
                self.missed = true;
                Revived::Later
            }
            Some(End::Failed) => {
                self.missed = true;
                Revived::No
            }
            Some(End::NeedsUser) | None => Revived::No,
        }
    }
}

/// Renews a sign-in that YouTube still turns down after a normal renewal.
pub(super) fn revive(import: &Import) -> Revived {
    let Ok(mut state) = STATE.lock() else { return Revived::No };
    state.follow(import);
    if state.may_start() {
        start(&mut state, import);
    } else if !state.running {
        // Turned down again right after a new session.
        return if state.last == Some(End::Revived) { Revived::No } else { state.verdict() };
    }
    let Ok((mut state, _)) = FINISHED.wait_timeout_while(state, WAIT, |state| state.running) else {
        return Revived::No;
    };
    if state.running {
        state.missed = true;
        return Revived::Later;
    }
    state.verdict()
}

/// Tries again after a browser that did not get through.
pub(super) fn retry_if_due(import: &Import) {
    let Ok(mut state) = STATE.lock() else { return };
    state.follow(import);
    if state.last == Some(End::Failed) && state.may_start() {
        start(&mut state, import);
    }
}

fn start(state: &mut State, import: &Import) {
    state.running = true;
    STOP.store(false, Ordering::SeqCst);
    let import = import.clone();
    let spawned = std::thread::Builder::new().name("mtui-revival".into()).spawn(move || {
        let started = Instant::now();
        let end = browser().and_then(|header| match header {
            Some(header) => store(&import, header),
            None => Ok(End::NeedsUser),
        });
        let took = started.elapsed().as_secs_f32();
        let end = end.unwrap_or_else(|error| {
            diagnostics::warn("session", &format!("could not get a new session after {took:.1} s: {error:#}"));
            End::Failed
        });
        match end {
            End::Revived => diagnostics::info("session", &format!("expired sign-in renewed in {took:.1} s")),
            End::NeedsUser => diagnostics::warn("session", "Google wants the user to sign in again"),
            End::Failed => {}
        }
        if let Ok(mut state) = STATE.lock() {
            state.finish(end);
        }
        FINISHED.notify_all();
    });
    if let Err(error) = spawned {
        diagnostics::error("session", &format!("could not start the sign-in window: {error}"));
        state.finish(End::Failed);
    }
}

/// Saves the new session in place of the one that expired, unless the user has
/// signed out or in again since.
fn store(expired: &Import, header: String) -> Result<End> {
    let key = |header: &str| Cookies::from_header(header).map(|cookies| cookies.account_key());
    let new = key(&header).context("YouTube Music did not provide a signing cookie")?;
    if key(&expired.header) != Some(new) {
        // Never swaps one account for another behind the user's back.
        return Ok(End::NeedsUser);
    }
    let _lock = SESSION_COMMIT.lock().map_err(|_| anyhow::anyhow!("session storage is unavailable"))?;
    let (_profile_lock, _) = lock_profile()?;
    if let Some(current) = Import::load().filter(|current| current.at == expired.at) {
        Import { header, renewed: sapisid::unix_now(), ..current }.save()?;
    }
    Ok(End::Revived)
}

/// Ends a browser that is running and waits for it. Returns whether one was.
pub(super) fn stop() -> bool {
    let Ok(state) = STATE.lock() else { return false };
    if !state.running {
        return false;
    }
    STOP.store(true, Ordering::SeqCst);
    drop(FINISHED.wait_timeout_while(state, Duration::from_secs(2), |state| state.running));
    true
}

/// The new `Cookie` header, or `None` when Google wants to see the user.
type Answer = Result<Option<String>>;

#[cfg(not(test))]
fn browser() -> Answer {
    // Without a profile there is nobody for Google to recognize.
    if !super::window_profile()?.is_dir() {
        return Ok(None);
    }
    let mut process = super::window_command()?;
    process.arg(protocol::QUIET_ARG);
    read_answer(&run(&mut process, LIMIT)?)
}

/// Tests never open a browser.
#[cfg(test)]
static TEST_BROWSER: Mutex<Option<fn() -> Answer>> = Mutex::new(None);
#[cfg(test)]
fn browser() -> Answer {
    let browser = *TEST_BROWSER.lock().unwrap();
    browser.map_or(Ok(None), |browser| browser())
}

fn read_answer(output: &str) -> Answer {
    match output.trim() {
        "" => bail!("the sign-in window returned nothing"),
        protocol::NEEDS_USER => Ok(None),
        header => Ok(Some(header.to_string())),
    }
}

/// Runs a program to its end, but never past `limit`. Its output is private, so
/// it is not part of any error.
fn run(process: &mut std::process::Command, limit: Duration) -> Result<String> {
    let mut child = process
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not start the sign-in window")?;
    // Read while it runs, or a full pipe would hold it up.
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(pipe) = pipe {
                let _ = pipe.take(MAX_OUTPUT).read_to_string(&mut text);
            }
            text
        })
    };
    let output = read(child.stdout.take().map(|pipe| Box::new(pipe) as _));
    let errors = read(child.stderr.take().map(|pipe| Box::new(pipe) as _));
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let stopped = STOP.load(Ordering::SeqCst);
        if stopped || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{}", if stopped { "stopped" } else { "the sign-in window took too long" });
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    if !status.success() {
        let errors = errors.join().unwrap_or_default();
        let reason = errors.lines().map(str::trim).find(|line| !line.is_empty());
        bail!("{}", reason.unwrap_or("the sign-in window closed without a session"));
    }
    output.join().map_err(|_| anyhow::anyhow!("the sign-in window's answer was lost"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::app::testing::scenarios::isolated_config;
    use crate::session::renewal::tests::{SAVED, answer, answers, page, save};
    use crate::session::{rejected, take_authentication_failure, take_recovered};
    use std::sync::atomic::AtomicU32;

    static OPENED: AtomicU32 = AtomicU32::new(0);

    pub(crate) fn browser_answers(browser: fn() -> Answer) {
        *TEST_BROWSER.lock().unwrap() = Some(browser);
    }

    pub(crate) fn new_session() -> Answer {
        OPENED.fetch_add(1, Ordering::SeqCst);
        Ok(Some("SID=s2; SAPISID=me; __Secure-1PSIDTS=revived".into()))
    }

    pub(crate) fn opened() -> u32 {
        OPENED.load(Ordering::SeqCst)
    }

    fn saved() -> Import {
        Import::load().unwrap()
    }

    fn cookies() -> Cookies {
        Cookies::available().unwrap().unwrap()
    }

    /// As if the pause after the last browser were over.
    fn later() {
        STATE.lock().unwrap().ended = None;
    }

    fn wait() {
        let state = STATE.lock().unwrap();
        drop(FINISHED.wait_timeout_while(state, Duration::from_secs(10), |state| state.running).unwrap());
    }

    /// What YouTube answers for a sign-in that was left alone for hours: the
    /// renewal seems to work, but replaces nothing that counts.
    fn pointless_renewal() {
        answers(vec![page(), answer("200 OK", &["SIDCC=b; Domain=.youtube.com"], ")]}'\n\n[[\"identity.hfcr\",600]]")]);
    }

    #[test]
    fn an_expired_sign_in_is_renewed_by_the_browser_only_when_nothing_else_helps() {
        if isolated_config("an_expired_sign_in_is_renewed_by_the_browser_only_when_nothing_else_helps").is_none() { return; }
        save(SAVED, 1);
        browser_answers(new_session);
        pointless_renewal();
        let renewed = rejected(&cookies()).unwrap();
        assert!(renewed.header().contains("SIDCC=b"));
        assert_eq!(opened(), 0, "the light renewal comes first");

        let revived = rejected(&renewed).unwrap();
        assert!(revived.header().contains("PSIDTS=revived"));
        assert_eq!((opened(), saved().at), (1, 1), "it is still the same sign-in");
        assert!(saved().renewed > 1_700_000_000);
        assert_eq!(rejected(&renewed).unwrap().header(), revived.header(), "others get it too");
        assert_eq!(opened(), 1);
        assert!(!take_authentication_failure() && !take_recovered(), "nobody has to hear about it");

        // Turned down again at once: another browser would not help either.
        assert!(rejected(&revived).is_none());
        assert_eq!(opened(), 1);
        assert!(take_authentication_failure());
    }

    #[test]
    fn a_refused_renewal_goes_straight_to_the_browser() {
        if isolated_config("a_refused_renewal_goes_straight_to_the_browser").is_none() { return; }
        save(SAVED, 1);
        browser_answers(new_session);
        answers(vec![answer("401 Unauthorized", &[], "")]);
        assert!(rejected(&cookies()).unwrap().header().contains("PSIDTS=revived"));
    }

    #[test]
    fn without_a_connection_no_browser_opens() {
        if isolated_config("without_a_connection_no_browser_opens").is_none() { return; }
        save(SAVED, 1);
        browser_answers(new_session);
        assert!(rejected(&cookies()).is_none() && rejected(&cookies()).is_none());
        assert_eq!(opened(), 0);
        assert!(!take_authentication_failure());
    }

    #[test]
    fn a_person_is_only_asked_for_when_google_wants_one() {
        if isolated_config("a_person_is_only_asked_for_when_google_wants_one").is_none() { return; }
        fn asks_for_a_password() -> Answer {
            OPENED.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }
        save(SAVED, 1);
        browser_answers(asks_for_a_password);
        for _ in 0..3 {
            later();
            assert_eq!(revive(&saved()), Revived::No);
        }
        assert_eq!(opened(), 1, "asking again would not change that");
        assert_eq!(saved().header, SAVED);

        // Signing in again starts over.
        save(SAVED, 2);
        browser_answers(new_session);
        assert_eq!(revive(&saved()), Revived::Yes);
    }

    #[test]
    fn a_browser_that_fails_is_tried_again_and_what_was_missed_is_loaded() {
        if isolated_config("a_browser_that_fails_is_tried_again_and_what_was_missed_is_loaded").is_none() { return; }
        fn fails() -> Answer {
            OPENED.fetch_add(1, Ordering::SeqCst);
            bail!("no answer")
        }
        save(SAVED, 1);
        browser_answers(fails);
        assert_eq!(revive(&saved()), Revived::Later, "one failure is no reason to bother anyone");
        assert_eq!(revive(&saved()), Revived::Later);
        retry_if_due(&saved());
        assert_eq!(opened(), 1, "not right away");
        later();
        assert_eq!(revive(&saved()), Revived::No);
        assert_eq!(STATE.lock().unwrap().pause(), AFTER_FAILURE * 2);
        STATE.lock().unwrap().failures = 50;
        assert_eq!(STATE.lock().unwrap().pause(), MAX_PAUSE);

        browser_answers(new_session);
        later();
        retry_if_due(&saved());
        wait();
        assert!(saved().header.contains("PSIDTS=revived"));
        assert!(take_recovered() && !take_recovered());
    }

    #[test]
    fn the_browser_never_changes_the_account_or_undoes_a_sign_out() {
        if isolated_config("the_browser_never_changes_the_account_or_undoes_a_sign_out").is_none() { return; }
        fn somebody_else() -> Answer {
            Ok(Some("SID=x; SAPISID=someone-else".into()))
        }
        save(SAVED, 1);
        browser_answers(somebody_else);
        assert_eq!(revive(&saved()), Revived::No);
        assert_eq!(saved().header, SAVED);

        let expired = saved();
        crate::session::sign_out().unwrap();
        store(&expired, "SID=s2; SAPISID=me".into()).unwrap();
        assert!(Import::load().is_none(), "signing out is final");
        save("SID=2; SAPISID=me", 2);
        store(&expired, "SID=s2; SAPISID=me".into()).unwrap();
        assert_eq!(saved().header, "SID=2; SAPISID=me", "a newer sign-in wins");
    }

    /// The real window of the build in `MTUI_EXE`, for the live test.
    #[cfg(windows)]
    pub(crate) fn real_window() -> Answer {
        OPENED.fetch_add(1, Ordering::SeqCst);
        let mut process = crate::source::command(std::env::var_os("MTUI_EXE").unwrap());
        read_answer(&run(process.args([crate::session::HELPER_ARG, protocol::QUIET_ARG]), LIMIT)?)
    }

    #[test]
    fn the_windows_answer_is_told_from_a_session() {
        assert_eq!(read_answer("needs-user\n").unwrap(), None);
        assert_eq!(read_answer("SID=s; SAPISID=me\r\n").unwrap().as_deref(), Some("SID=s; SAPISID=me"));
        assert!(read_answer(" \n").is_err());
    }

    #[test]
    fn a_window_that_hangs_is_ended() {
        let command = |unix: &str, windows: &str| {
            let (shell, flag, script) = if cfg!(windows) { ("cmd", "/C", windows) } else { ("sh", "-c", unix) };
            let mut command = std::process::Command::new(shell);
            command.args([flag, script]);
            command
        };
        let started = Instant::now();
        let error = run(&mut command("exec sleep 20", "ping -n 20 127.0.0.1 >nul"), Duration::from_millis(300)).unwrap_err();
        assert!(error.to_string().contains("too long") && started.elapsed() < Duration::from_secs(10));
        assert_eq!(run(&mut command("echo hello", "echo hello"), LIMIT).unwrap().trim(), "hello");
        let error = run(&mut command("echo broken >&2; exit 1", "echo broken 1>&2 & exit 1"), LIMIT).unwrap_err();
        assert_eq!(error.to_string(), "broken");
    }
}
