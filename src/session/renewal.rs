//! Keeps the saved sign-in accepted, without a browser.
//!
//! YouTube replaces parts of a sign-in from time to time and stops accepting
//! the old ones. Its own pages ask for the new parts with one small request
//! every ten minutes. This does the same while MTUI is open, and also when
//! YouTube turns a request down, so that nobody has to sign in again. If that
//! does not help, [`super::revival`] takes over.
//!
//! The sign-in is sent to YouTube only. Nothing here ever logs any of it.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::revival::{self, Revived};
use super::{AUTHENTICATION_FAILED, SESSION_COMMIT, lock_profile};
use crate::runtime::config::{Cookies, Import};
use crate::runtime::diagnostics;
use crate::source::{http, sapisid};

const PAGE: &str = "/RotateCookiesPage?origin=https://music.youtube.com&yt_pid=1";
const RENEW: &str = "/RotateCookies";
const TIMEOUT: Duration = Duration::from_secs(8);
/// Both answers are a few hundred bytes.
const MAX_ANSWER: usize = 64 * 1024;
/// How often to look whether something is due.
const CHECK: Duration = Duration::from_secs(15);
/// Until YouTube says otherwise.
const INTERVAL: u64 = 600;
const MAX_INTERVAL: u64 = 2 * 60 * 60;
/// Before asking again after no answer, or after an answer that did not help.
const PAUSE: u64 = 60;
/// A sign-in that is turned down again this soon after a renewal needs more
/// than another one.
const RESCUE: Duration = Duration::from_secs(30 * 60);

static STATE: Mutex<State> = Mutex::new(State::new(0));
static RECOVERED: AtomicBool = AtomicBool::new(false);

struct State {
    /// When the user signed in, which tells one sign-in from the next.
    sign_in: u64,
    page: Option<Page>,
    /// Seconds between two renewals, as YouTube asks for.
    interval: u64,
    last_attempt: Option<Instant>,
    /// Seconds to leave after the last attempt.
    pause: u64,
    failures: u32,
    last: Option<Outcome>,
    /// YouTube turned a request down, and no renewal has worked since.
    rejected: bool,
    /// The last renewal that answered a request which had been turned down.
    rescued: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Renewed,
    /// YouTube no longer knows this sign-in.
    Refused,
    /// No usable answer. That says nothing about the sign-in.
    Unreachable,
}

impl State {
    const fn new(sign_in: u64) -> Self {
        Self {
            sign_in,
            page: None,
            interval: INTERVAL,
            last_attempt: None,
            pause: 0,
            failures: 0,
            last: None,
            rejected: false,
            rescued: None,
        }
    }

    fn follow(&mut self, import: &Import) {
        if self.sign_in != import.at {
            *self = Self::new(import.at);
        }
    }

    fn paused(&self) -> bool {
        self.last_attempt.is_some_and(|at| at.elapsed() < Duration::from_secs(self.pause))
    }

    fn due(&self, import: &Import, now: u64) -> bool {
        // A clock that was set back must not stop renewals for good.
        let last = import.renewed.max(import.at);
        let age = if last > now { u64::MAX } else { now - last };
        (self.rejected || age >= self.interval) && !self.paused()
    }

    fn renew(&mut self, import: &Import) -> Outcome {
        let outcome = match self.ask(import) {
            Ok(Some(header)) => match store(&import.header, header) {
                Ok(()) => Outcome::Renewed,
                Err(error) => {
                    diagnostics::warn("session", &format!("could not save the renewed sign-in: {error:#}"));
                    Outcome::Unreachable
                }
            },
            Ok(None) => Outcome::Refused,
            Err(error) => {
                // Offline for hours is one line in the log, not hundreds.
                if self.last != Some(Outcome::Unreachable) {
                    diagnostics::warn("session", &format!("could not renew the sign-in: {error:#}"));
                }
                Outcome::Unreachable
            }
        };
        self.last_attempt = Some(Instant::now());
        if outcome == Outcome::Renewed {
            self.failures = 0;
            self.pause = PAUSE;
            if self.rejected {
                self.rejected = false;
                AUTHENTICATION_FAILED.store(false, Ordering::SeqCst);
                RECOVERED.store(true, Ordering::SeqCst);
            }
        } else {
            self.page = None;
            self.failures = self.failures.saturating_add(1);
            let doubled = |first: u64, most: u64| first.saturating_mul(1 << (self.failures - 1).min(10)).min(most);
            self.pause = match outcome {
                Outcome::Refused => doubled(self.interval, MAX_INTERVAL),
                _ => doubled(PAUSE, INTERVAL),
            };
            if outcome == Outcome::Refused && self.last != Some(Outcome::Refused) {
                diagnostics::warn("session", "YouTube refused to renew the sign-in");
            }
        }
        self.last = Some(outcome);
        outcome
    }

    /// The renewed `Cookie` header, or `None` when YouTube refuses this one.
    fn ask(&mut self, import: &Import) -> Result<Option<String>> {
        let host = host().context("renewals are off in tests")?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        // Following a redirect could take the sign-in somewhere else.
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(http::USER_AGENT)
            .build()?;
        let mut jar = Jar::parse(&import.header);
        let send = |request: reqwest::RequestBuilder, jar: &mut Jar| -> Result<Option<String>> {
            let request = request.header(reqwest::header::COOKIE, jar.header());
            runtime.block_on(async {
                // The error would name the address, which is of no use to anyone.
                let response = request.send().await.map_err(reqwest::Error::without_url)?;
                let status = response.status();
                if status == reqwest::StatusCode::UNAUTHORIZED {
                    return Ok(None);
                }
                if !status.is_success() {
                    bail!("HTTP {}", status.as_u16());
                }
                for cookie in response.headers().get_all(reqwest::header::SET_COOKIE) {
                    jar.apply(cookie.to_str().unwrap_or_default());
                }
                let body = http::body::read(response, MAX_ANSWER).await?;
                Ok(Some(String::from_utf8_lossy(&body).into_owned()))
            })
        };

        // A YouTube tab opens this page once and keeps using what it says.
        if self.page.is_none() {
            let request = client
                .get(format!("{host}{PAGE}"))
                .header(reqwest::header::REFERER, "https://music.youtube.com/");
            let Some(text) = send(request, &mut jar)? else { return Ok(None) };
            self.page = Some(Page::parse(&text).context("YouTube's renewal page has changed")?);
        }
        let page = self.page.as_ref().expect("the page was just read");
        let request = client
            .post(format!("{host}{RENEW}"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ORIGIN, host.as_str())
            .header(reqwest::header::REFERER, format!("{host}{PAGE}"))
            .body(page.request());
        let Some(text) = send(request, &mut jar)? else { return Ok(None) };
        self.interval = next_interval(&text).unwrap_or(INTERVAL);
        if !jar.signed_in() {
            return Ok(None);
        }
        if jar.replaced {
            diagnostics::info("session", "sign-in renewed");
        }
        Ok(Some(jar.header()))
    }
}

#[cfg(not(test))]
fn host() -> Option<String> {
    Some("https://accounts.youtube.com".into())
}

/// Tests reach a server of their own or nothing at all.
#[cfg(test)]
static TEST_HOST: Mutex<Option<String>> = Mutex::new(None);
#[cfg(test)]
fn host() -> Option<String> {
    TEST_HOST.lock().unwrap().clone()
}

/// Replaces the sign-in that was sent, unless it was changed or removed since.
fn store(sent: &str, header: String) -> Result<()> {
    let _lock = SESSION_COMMIT.lock().map_err(|_| anyhow::anyhow!("session storage is unavailable"))?;
    let (_profile_lock, _) = lock_profile()?;
    match Import::load() {
        Some(current) if current.header == sent => {
            Import { header, renewed: sapisid::unix_now(), ..current }.save()
        }
        _ => Ok(()),
    }
}

/// Renews the sign-in for as long as MTUI runs. The thread ends with it.
pub fn keep_renewed() {
    let spawned = std::thread::Builder::new().name("mtui-session".into()).spawn(|| {
        loop {
            renew_if_due();
            std::thread::sleep(CHECK);
        }
    });
    if let Err(error) = spawned {
        diagnostics::error("session", &format!("could not start sign-in renewal: {error}"));
    }
}

fn renew_if_due() {
    // Cookies pasted in by hand belong to the browser that renews them.
    let Some(import) = Import::load() else { return };
    let Ok(mut state) = STATE.lock() else { return };
    state.follow(&import);
    if state.due(&import, sapisid::unix_now()) {
        state.renew(&import);
    }
    let reachable = state.last != Some(Outcome::Unreachable);
    drop(state);
    if reachable {
        revival::retry_if_due(&import);
    }
}

/// YouTube turned down a request signed with these cookies. Renews them and
/// returns the ones to repeat the request with. `None` means that there is
/// nothing better to send.
pub fn rejected(cookies: &Cookies) -> Option<Cookies> {
    after_rejection(cookies)?.or_else(|| {
        super::authentication_failed(cookies);
        None
    })
}

/// `Some(None)` when the sign-in is really gone, `None` when that is unknown.
fn after_rejection(cookies: &Cookies) -> Option<Option<Cookies>> {
    let Ok(mut state) = STATE.lock() else { return Some(None) };
    let Some(import) = Import::load() else { return Some(None) };
    let current = Cookies::from_header(&import.header)?;
    if current.header() != cookies.header() {
        // Renewed while this request was under way, or not this account at all.
        return (current.account_key() == cookies.account_key()).then_some(Some(current));
    }
    state.follow(&import);
    state.rejected = true;
    let rescued = state.rescued.is_some_and(|at| at.elapsed() < RESCUE);
    let outcome = match state.last {
        // Renewed a moment ago and still turned down.
        Some(last) if state.paused() || (rescued && last == Outcome::Renewed) => last,
        _ => {
            let missed = RECOVERED.load(Ordering::SeqCst);
            let outcome = state.renew(&import);
            // The request is about to be repeated, so there is nothing to catch up on.
            RECOVERED.store(missed, Ordering::SeqCst);
            if outcome == Outcome::Renewed {
                state.rescued = Some(Instant::now());
                return Import::load().and_then(|import| Cookies::from_header(&import.header)).map(Some);
            }
            outcome
        }
    };
    if outcome == Outcome::Unreachable {
        return None;
    }
    // Another renewal would not change that, so it must not count as a recovery.
    state.rejected = outcome != Outcome::Renewed;
    // A new session comes with a page of its own.
    state.page = None;
    drop(state);
    match revival::revive(&import) {
        Revived::Yes => Import::load().and_then(|import| Cookies::from_header(&import.header)).map(Some),
        Revived::No => Some(None),
        Revived::Later => None,
    }
}

/// What was missing without the account can be loaded now.
pub(super) fn recovered() {
    RECOVERED.store(true, Ordering::SeqCst);
}

/// Whether a renewal worked after YouTube had turned requests down, so that
/// pages loaded in between can be loaded again.
pub fn take_recovered() -> bool {
    RECOVERED.swap(false, Ordering::SeqCst)
}

/// Lets a renewal that is under way finish before MTUI exits. YouTube may
/// already have replaced the saved sign-in with one that is not saved yet.
pub fn settle() {
    revival::stop();
    let deadline = Instant::now() + Duration::from_secs(2);
    while matches!(STATE.try_lock(), Err(std::sync::TryLockError::WouldBlock)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What the renewal page hands to its script: `init('ID', a, b, c, seconds)`.
struct Page {
    id: String,
    numbers: [i64; 3],
}

impl Page {
    fn parse(text: &str) -> Option<Self> {
        let (_, call) = text.split_once("init(")?;
        let (arguments, _) = call.split_once(')')?;
        let mut arguments = arguments.split(',').map(str::trim);
        let id = arguments.next()?.trim_matches(['\'', '"']);
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit() || byte == b'-') {
            return None;
        }
        let mut number = || arguments.next()?.parse::<f64>().ok().map(|value| value as i64);
        Some(Self { id: id.to_string(), numbers: [number()?, number()?, number()?] })
    }

    /// The script leaves out numbers that are zero.
    fn request(&self) -> String {
        let number = |value: i64| if value == 0 { serde_json::Value::Null } else { value.into() };
        let [first, second, third] = self.numbers.map(number);
        let mut fields = vec![first, self.id.as_str().into(), second, third];
        while fields.last().is_some_and(serde_json::Value::is_null) {
            fields.pop();
        }
        serde_json::Value::Array(fields).to_string()
    }
}

/// Reads `)]}'` and `[["identity.hfcr",600],…]`.
fn next_interval(text: &str) -> Option<u64> {
    let answer: serde_json::Value = serde_json::from_str(&text[text.find("[[")?..]).ok()?;
    let seconds = answer.as_array()?.iter().find(|entry| entry[0] == "identity.hfcr")?[1].as_u64()?;
    Some(seconds.clamp(PAUSE, MAX_INTERVAL))
}

/// The cookies of one `Cookie` header, in their order.
struct Jar {
    cookies: Vec<(String, String)>,
    /// Whether a part that YouTube replaces has been replaced.
    replaced: bool,
}

impl Jar {
    fn parse(header: &str) -> Self {
        let cookies = header
            .split(';')
            .filter_map(|pair| pair.trim().split_once('='))
            // These only live for ten minutes. A browser drops them by then,
            // but a saved header does not say how old they are.
            .filter(|(name, _)| !name.ends_with("PSIDRTS"))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        Self { cookies, replaced: false }
    }

    fn header(&self) -> String {
        self.cookies.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("; ")
    }

    /// Takes over one `Set-Cookie` header, if it is meant for all of YouTube.
    fn apply(&mut self, cookie: &str) {
        let mut parts = cookie.split(';').map(str::trim);
        let Some((name, value)) = parts.next().and_then(|pair| pair.split_once('=')) else { return };
        let (mut everywhere, mut cleared) = (false, value.is_empty() || value == "EXPIRED");
        for (key, value) in parts.filter_map(|part| part.split_once('=')) {
            if key.eq_ignore_ascii_case("domain") {
                everywhere = value.trim_start_matches('.').eq_ignore_ascii_case("youtube.com");
            } else if key.eq_ignore_ascii_case("max-age") {
                cleared |= value.parse::<i64>().is_ok_and(|seconds| seconds <= 0);
            }
        }
        if !everywhere {
            return;
        }
        let known = self.cookies.iter().position(|(known, _)| known == name);
        match (known, cleared) {
            (Some(index), true) => drop(self.cookies.remove(index)),
            (Some(index), false) => {
                self.replaced |= name.ends_with("PSIDTS") && self.cookies[index].1 != value;
                self.cookies[index].1 = value.to_string();
            }
            (None, false) => self.cookies.push((name.to_string(), value.to_string())),
            (None, true) => {}
        }
    }

    /// An answer that signs the user out clears these.
    fn signed_in(&self) -> bool {
        ["SID", "SAPISID"].iter().all(|wanted| self.cookies.iter().any(|(name, _)| name == wanted))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::app::testing::scenarios::isolated_config;
    use crate::source::http::test_http::serve;

    pub(crate) const SAVED: &str = "SID=s; SAPISID=me; LOGIN_INFO=in; __Secure-1PSIDTS=old; __Secure-1PSIDRTS=short; SIDCC=a";

    pub(crate) fn page() -> Vec<u8> {
        answer("200 OK", &[], "<script>init('4918977577182784547',  0.0 ,  1.0 ,  0.0 ,  600.0 )</script>")
    }

    pub(crate) fn answer(status: &str, cookies: &[&str], body: &str) -> Vec<u8> {
        let cookies: String = cookies.iter().map(|cookie| format!("Set-Cookie: {cookie}\r\n")).collect();
        format!("HTTP/1.1 {status}\r\n{cookies}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_bytes()
    }

    pub(crate) fn renewed(value: &str) -> Vec<u8> {
        let cookie = format!("__Secure-1PSIDTS={value}; Domain=.youtube.com; Path=/; Secure; HttpOnly");
        answer("200 OK", &[&cookie], ")]}'\n\n[[\"identity.hfcr\",900],[\"di\",14]]")
    }

    pub(crate) fn answers(replies: Vec<Vec<u8>>) -> std::thread::JoinHandle<Vec<String>> {
        let (url, server) = serve(replies.into_iter().map(|reply| (reply, Duration::ZERO)).collect());
        *TEST_HOST.lock().unwrap() = Some(url.trim_end_matches("/fixture").to_string());
        server
    }

    #[cfg(windows)]
    pub(crate) fn ask_youtube() {
        *TEST_HOST.lock().unwrap() = Some("https://accounts.youtube.com".into());
    }

    pub(crate) fn save(header: &str, at: u64) {
        Import { browser: "fixture".into(), header: header.into(), at, renewed: 0 }.save().unwrap();
    }

    fn saved() -> Import {
        Import::load().unwrap()
    }

    /// As if the pause after an attempt were over.
    fn later() {
        STATE.lock().unwrap().last_attempt = None;
    }

    #[test]
    fn an_open_mtui_renews_the_sign_in_like_an_open_youtube_tab() {
        if isolated_config("an_open_mtui_renews_the_sign_in_like_an_open_youtube_tab").is_none() { return; }
        save(SAVED, 1);
        let server = answers(vec![page(), renewed("new"), renewed("newer")]);
        renew_if_due();
        let first = saved();
        assert_eq!(first.header, "SID=s; SAPISID=me; LOGIN_INFO=in; __Secure-1PSIDTS=new; SIDCC=a");
        assert_eq!(first.at, 1, "it is still the same sign-in");
        assert!(first.renewed > 1_700_000_000);

        later();
        renew_if_due();
        assert_eq!(saved().header, first.header, "nothing is due yet");
        assert_eq!(STATE.lock().unwrap().interval, 900, "YouTube sets the pace");
        Import { renewed: first.renewed - 900, ..first }.save().unwrap();
        renew_if_due();
        assert!(saved().header.contains("PSIDTS=newer"));

        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 3, "the page is only opened once");
        assert!(requests[0].starts_with("GET /RotateCookiesPage?"));
        assert!(requests[1].starts_with("POST /RotateCookies ") && requests[2].starts_with("POST /RotateCookies "));
        assert!(!requests[0].contains("PSIDRTS"), "a browser has dropped these by now");
        assert!(requests[2].contains("PSIDTS=new;"));
        assert!(!take_recovered(), "a routine renewal is not worth a reload");
    }

    #[test]
    fn a_rejected_request_gets_a_renewed_sign_in_to_repeat_it_with() {
        if isolated_config("a_rejected_request_gets_a_renewed_sign_in_to_repeat_it_with").is_none() { return; }
        save(SAVED, 1);
        let old = Cookies::available().unwrap().unwrap();
        let server = answers(vec![page(), renewed("new")]);
        let new = rejected(&old).unwrap();
        assert!(new.header().contains("PSIDTS=new"));
        assert_eq!((new.account_key(), new.report_scope()), (old.account_key(), old.report_scope()));
        // A second request that was under way with the old one asks nobody.
        assert_eq!(rejected(&old).unwrap().header(), new.header());
        assert_eq!(server.join().unwrap().len(), 2);
        assert!(!super::super::take_authentication_failure() && !take_recovered());

        // Still turned down right after a renewal: now it is really over.
        assert!(rejected(&new).is_none());
        assert!(super::super::take_authentication_failure());
        assert!(!STATE.lock().unwrap().rejected, "or every renewal would reload Home");
        let stranger = Cookies::from_header("SAPISID=someone-else").unwrap();
        assert!(rejected(&stranger).is_none());
        assert!(!super::super::take_authentication_failure());
    }

    #[test]
    fn only_a_refusal_counts_as_expired_and_a_later_renewal_makes_up_for_it() {
        if isolated_config("only_a_refusal_counts_as_expired_and_a_later_renewal_makes_up_for_it").is_none() { return; }
        save(SAVED, 1);
        let cookies = Cookies::available().unwrap().unwrap();
        assert!(rejected(&cookies).is_none(), "there is no connection");
        assert!(!super::super::take_authentication_failure());
        later();
        answers(vec![answer("503 Service Unavailable", &[], "")]);
        renew_if_due();
        assert!(!super::super::take_authentication_failure());

        later();
        answers(vec![answer("401 Unauthorized", &[], "")]);
        assert!(rejected(&cookies).is_none());
        assert!(super::super::take_authentication_failure());
        assert_eq!(saved().header, SAVED, "a refusal never touches the saved sign-in");
        assert!(STATE.lock().unwrap().pause >= INTERVAL, "a refusal is not repeated soon");

        later();
        answers(vec![page(), renewed("new")]);
        renew_if_due();
        assert!(take_recovered() && !take_recovered());
        assert!(saved().header.contains("PSIDTS=new"));
    }

    #[test]
    fn a_renewal_never_brings_back_or_replaces_another_sign_in() {
        if isolated_config("a_renewal_never_brings_back_or_replaces_another_sign_in").is_none() { return; }
        save("SID=2; SAPISID=second", 2);
        store(SAVED, "SID=s; SAPISID=me".into()).unwrap();
        assert_eq!(saved().header, "SID=2; SAPISID=second");
        super::super::sign_out().unwrap();
        store("SID=2; SAPISID=second", "SID=3; SAPISID=second".into()).unwrap();
        assert!(Import::load().is_none(), "signing out is final");
        renew_if_due();

        // An answer that signs the account out is a refusal, not a renewal.
        save(SAVED, 3);
        answers(vec![page(), answer("200 OK", &["SID=EXPIRED; Domain=.youtube.com; Max-Age=0"], "")]);
        renew_if_due();
        assert_eq!(saved().header, SAVED);
        assert_eq!(STATE.lock().unwrap().last, Some(Outcome::Refused));
    }

    #[test]
    fn the_request_matches_what_youtubes_own_script_sends() {
        let page = |text: &str| Page::parse(text).map(|page| page.request());
        assert_eq!(page("init('4918977577182784547',  0.0 ,  1.0 ,  0.0 ,  600.0 )").unwrap(), r#"[null,"4918977577182784547",1]"#);
        assert_eq!(page("init('-7', 2.0, 0.0, 3.0, 600.0)").unwrap(), r#"[2,"-7",null,3]"#);
        for changed in ["", "init()", "init('abc', 0.0, 1.0, 0.0, 600.0)", "init('7', 0.0)"] {
            assert!(page(changed).is_none(), "{changed}");
        }
        assert_eq!(next_interval(")]}'\n\n[[\"identity.hfcr\",600],[\"di\",14]]"), Some(600));
        assert_eq!(next_interval("[[\"identity.hfcr\",1]]"), Some(PAUSE));
        assert_eq!(next_interval(")]}'"), None);
    }

    #[test]
    fn cookies_for_other_places_are_ignored_and_cleared_ones_removed() {
        let mut jar = Jar::parse("SID=s; SAPISID=me; A=1; B=2; __Secure-3PSIDRTS=short");
        for cookie in [
            "A=3; Domain=.google.com", "A=4", "A=5; Domain=accounts.youtube.com", "nonsense",
            "B=; domain=youtube.com", "C=6; Domain=.youtube.com; Expires=Sat, 25-Dec-2027 20:27:49 GMT", "D=7; Domain=.youtube.com; Max-Age=0",
        ] {
            jar.apply(cookie);
        }
        assert_eq!(jar.header(), "SID=s; SAPISID=me; A=1; C=6");
        assert!(jar.signed_in() && !jar.replaced);
    }

    #[test]
    fn a_clock_set_back_does_not_stop_renewals() {
        let import = |renewed| Import { browser: String::new(), header: String::new(), at: 100, renewed };
        let state = State::new(100);
        assert!(!state.due(&import(1000), 1000 + INTERVAL - 1));
        assert!(state.due(&import(1000), 1000 + INTERVAL));
        assert!(state.due(&import(5000), 1000));
    }
}
