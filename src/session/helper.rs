//! Native YouTube Music sign-in window.
//!
//! This module is compiled into the Unix companion executable and into the
//! Windows player. Keep it independent of MTUI's other modules: that boundary
//! is what lets the ordinary Unix player avoid linking the webview runtime.
//!
//! A webview is a whole browser, and YouTube Music alone makes it take several
//! hundred megabytes. So the window opens Google's form directly, and when that
//! leads back to Music, a tiny page of the same site is opened in its place.
//! The full page is only opened if that does not work out.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::window::WindowBuilder;
use wry::{PageLoadEvent, WebContext, WebViewBuilder};

use super::protocol;

const MUSIC: &str = "https://music.youtube.com/";
const TINY: &str = "https://music.youtube.com/robots.txt";
/// The address behind Music's own "Sign in" button.
const SIGN_IN: &str = "https://accounts.google.com/ServiceLogin?ltmpl=music&service=youtube&uilel=3&passive=true&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26app%3Ddesktop%26next%3Dhttps%253A%252F%252Fmusic.youtube.com%252F";
const POLL: Duration = Duration::from_millis(250);
/// Give response cookies a moment to land after a Music document has
/// finished. Reading the profile immediately can return the expired cookies
/// that made signing in again necessary instead of those from this page.
const COOKIE_SETTLE: Duration = Duration::from_millis(500);
/// How long the tiny page may take to say whether the sign-in worked.
const PATIENCE: Duration = Duration::from_secs(12);
/// How long Google's form may stay open out of sight. If it recognizes the
/// profile, it leads on well before that. If not, it waits for a person.
const FORM_PATIENCE: Duration = Duration::from_secs(4);
/// The longest a window may work out of sight.
const QUIET_LIMIT: Duration = Duration::from_secs(30);
/// Asks what the full page would say about the session, without showing it.
/// The answer arrives later, so this is asked again until it is there.
const TINY_CHECK: &str = r#"(() => {
    if (window.mtuiAnswer === undefined) {
        window.mtuiAnswer = null;
        document.title = 'YouTube Music';
        document.body.textContent = 'Finishing sign-in…';
        fetch('/', { cache: 'no-store' }).then(page => page.text()).then(page => {
            const found = page.match(/"LOGGED_IN":\s*(true|false)/);
            window.mtuiAnswer = found ? found[1] === 'true' : 'unknown';
        }).catch(() => { window.mtuiAnswer = 'unknown'; });
    }
    return window.mtuiAnswer;
})()"#;
const FULL_CHECK: &str = "(() => { const c = window.ytcfg; const v = c && c.get && c.get('LOGGED_IN'); return typeof v === 'boolean' ? v : null; })()";

/// Which page of Music the window is allowed to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Tiny,
    Full,
}

/// What a page said about the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    SignedIn,
    SignedOut,
    Unknown,
}

fn answer(raw: &str) -> Option<Answer> {
    match raw.trim() {
        "true" => Some(Answer::SignedIn),
        "false" => Some(Answer::SignedOut),
        "\"unknown\"" => Some(Answer::Unknown),
        // Still loading.
        _ => None,
    }
}

/// Whether the window should open the full page now.
///
/// It says why a session is refused and lets people deal with whatever else
/// Google wants, for example consent to cookies.
fn needs_full_page(page: Page, answer: Option<Answer>, waited: Duration) -> bool {
    page == Page::Tiny && match answer {
        Some(Answer::SignedIn) => false,
        Some(Answer::SignedOut | Answer::Unknown) => true,
        None => waited > PATIENCE,
    }
}

/// What a window that nobody sees says when it cannot go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stuck {
    NeedsUser,
    Failed,
}

/// Whether a hidden window should give up. It never opens the full page, which
/// takes several times the memory.
fn stuck(on_form: Option<Duration>, full_page: bool, running: Duration) -> Option<Stuck> {
    if on_form.is_some_and(|waiting| waiting >= FORM_PATIENCE) {
        Some(Stuck::NeedsUser)
    } else if full_page || running >= QUIET_LIMIT {
        Some(Stuck::Failed)
    } else {
        None
    }
}

/// Returns the `Cookie` header of a session that YouTube Music accepts.
///
/// A `quiet` window stays out of sight and returns [`protocol::NEEDS_USER`] if
/// Google wants to see a person.
pub fn run(profile: PathBuf, quiet: bool) -> Result<String> {
    std::fs::create_dir_all(&profile)
        .with_context(|| format!("could not create {}", profile.display()))?;

    let mut event_loop = EventLoopBuilder::new().build();
    #[cfg(target_os = "macos")]
    if quiet {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        // No Dock icon, and the terminal stays in front.
        event_loop.set_activation_policy(ActivationPolicy::Prohibited);
        event_loop.set_activate_ignoring_other_apps(false);
    }
    let window = WindowBuilder::new()
        .with_title("MTUI - Sign in to YouTube Music")
        .with_inner_size(LogicalSize::new(520.0, 680.0))
        .with_min_inner_size(LogicalSize::new(400.0, 480.0))
        .with_visible(!quiet)
        .with_focused(!quiet)
        .build(&event_loop)
        .context("could not create the YouTube Music sign-in window")?;
    let mut context = WebContext::new(Some(profile));
    let loaded_at = Rc::new(Cell::new(None));
    let form_at = Rc::new(Cell::new(None));
    let page_generation = Rc::new(Cell::new(0_u64));
    let page = Rc::new(Cell::new(Page::Tiny));
    // Set when the form is done and leads to Music.
    let arrived = Rc::new(Cell::new(false));
    let page_loaded_at = Rc::clone(&loaded_at);
    let form_loaded_at = Rc::clone(&form_at);
    let navigation_generation = Rc::clone(&page_generation);
    let (allowed, returning) = (Rc::clone(&page), Rc::clone(&arrived));
    let builder = WebViewBuilder::new_with_web_context(&mut context)
        .with_devtools(false)
        .with_hotkeys_zoom(false)
        .with_focused(!quiet)
        .with_navigation_handler(move |url| {
            let instead = leaves_the_form(allowed.get(), &url);
            if instead {
                returning.set(true);
            }
            !instead
        })
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, PageLoadEvent::Started) {
                page_loaded_at.set(None);
                form_loaded_at.set(None);
                navigation_generation.set(navigation_generation.get().wrapping_add(1));
            } else if is_music_url(&url) {
                page_loaded_at.set(Some(Instant::now()));
            } else if is_form_url(&url) {
                form_loaded_at.set(Some(Instant::now()));
            }
        });
    // A form needs no graphics processor, and doing without saves about 60 MB.
    #[cfg(windows)]
    let builder = {
        use wry::WebViewBuilderExtWindows;
        builder.with_additional_browser_args("--disable-gpu")
    };
    #[cfg(target_os = "linux")]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;

        let container = window
            .default_vbox()
            .context("the Linux sign-in window has no GTK container")?;
        builder
            .build_gtk(container)
            .context("could not start the system webview")?
    };
    #[cfg(not(target_os = "linux"))]
    let webview = builder
        .build(&window)
        .context("could not start the system webview")?;
    webview
        .load_url(SIGN_IN)
        .context("could not open the Google sign-in page")?;

    let outcome: Rc<RefCell<Option<Result<String>>>> = Rc::new(RefCell::new(None));
    let result = Rc::clone(&outcome);
    let (checked_tx, checked_rx) = std::sync::mpsc::channel::<(u64, Option<Answer>)>();
    let mut checking = None;
    let mut answered = None;
    let mut arrived_at = None;
    let started = Instant::now();
    event_loop.run_return(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + POLL);
        match event {
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                let now = Instant::now();
                if arrived.take() {
                    (arrived_at, answered) = (Some(now), None);
                    let _ = webview.load_url(TINY);
                    return;
                }
                while let Ok((generation, found)) = checked_rx.try_recv() {
                    if generation == page_generation.get() {
                        checking = None;
                        answered = found.map(|answer| (generation, answer));
                    }
                }
                // An earlier page's answer says nothing about this one.
                answered = answered.filter(|(generation, _)| *generation == page_generation.get());
                let answer_now = answered.map(|(_, answer)| answer);
                let waited = arrived_at.map_or(Duration::ZERO, |at| now.duration_since(at));
                let full_page = needs_full_page(page.get(), answer_now, waited);
                if quiet {
                    let on_form = form_at.get().map(|at| now.duration_since(at));
                    if let Some(stuck) = stuck(on_form, full_page, now.duration_since(started)) {
                        *result.borrow_mut() = Some(match stuck {
                            Stuck::NeedsUser => Ok(protocol::NEEDS_USER.to_string()),
                            Stuck::Failed => Err(anyhow::anyhow!("YouTube Music did not confirm the session")),
                        });
                        *control_flow = ControlFlow::Exit;
                        return;
                    }
                }
                if full_page {
                    page.set(Page::Full);
                    answered = None;
                    let _ = webview.load_url(MUSIC);
                    return;
                }
                if !ready_to_capture(loaded_at.get(), now) || !is_music_url(&webview.url().unwrap_or_default()) {
                    return;
                }
                if answer_now != Some(Answer::SignedIn) {
                    let generation = page_generation.get();
                    if checking != Some(generation) {
                        checking = Some(generation);
                        let tx = checked_tx.clone();
                        let check = if page.get() == Page::Tiny { TINY_CHECK } else { FULL_CHECK };
                        if webview.evaluate_script_with_callback(check, move |raw| {
                            let _ = tx.send((generation, answer(&raw)));
                        }).is_err() {
                            checking = None;
                        }
                    }
                    return;
                }
                if let Some(captured) = capture(&webview).transpose() {
                    *result.borrow_mut() = Some(captured);
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *result.borrow_mut() =
                    Some(Err(anyhow::anyhow!("YouTube Music sign-in was cancelled")));
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });

    outcome
        .borrow_mut()
        .take()
        .unwrap_or_else(|| Err(anyhow::anyhow!("YouTube Music sign-in ended unexpectedly")))
}

fn is_music_url(url: &str) -> bool {
    url == MUSIC.trim_end_matches('/') || url.starts_with(MUSIC)
}

fn is_form_url(url: &str) -> bool {
    url.starts_with("https://accounts.google.com/")
}

/// Whether `url` is where the form leads: to Music, or to YouTube itself if it
/// could not pass the session on. The tiny page is opened instead of either.
fn leaves_the_form(allowed: Page, url: &str) -> bool {
    let youtube = url.strip_prefix("https://www.youtube.com").is_some_and(|rest| {
        matches!(rest.split(['?', '#']).next(), Some("" | "/" | "/oops"))
    });
    allowed == Page::Tiny && url != TINY && (is_music_url(url) || youtube)
}

fn ready_to_capture(loaded_at: Option<Instant>, now: Instant) -> bool {
    loaded_at.is_some_and(|loaded| now.duration_since(loaded) >= COOKIE_SETTLE)
}

fn capture(webview: &wry::WebView) -> Result<Option<String>> {
    let cookies = webview
        .cookies_for_url(MUSIC)
        .context("could not read the YouTube Music session")?;
    let header = cookies
        .iter()
        .map(|cookie| format!("{}={}", cookie.name(), cookie.value()))
        .collect::<Vec<_>>()
        .join("; ");
    Ok(has_signing_cookie(&header).then_some(header))
}

fn has_signing_cookie(header: &str) -> bool {
    header.split(';').any(|pair| {
        let Some((name, value)) = pair.split_once('=') else {
            return false;
        };
        matches!(name.trim(), "SAPISID" | "__Secure-3PAPISID") && !value.trim().is_empty()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_a_cookie_that_can_sign_music_requests() {
        assert!(!has_signing_cookie("YSC=x; PREF=y"));
        assert!(has_signing_cookie("YSC=x; SAPISID=secret"));
        assert!(has_signing_cookie("__Secure-3PAPISID=secret; PREF=y"));
        assert!(!has_signing_cookie("SAPISID=  "));
    }

    #[test]
    fn only_a_completed_music_page_can_release_cookies() {
        let now = Instant::now();
        assert!(!ready_to_capture(None, now));
        assert!(!ready_to_capture(Some(now), now));
        assert!(ready_to_capture(Some(now - COOKIE_SETTLE), now));
        assert!(is_music_url(MUSIC));
        assert!(is_music_url(TINY));
        assert!(is_music_url("https://music.youtube.com/library"));
        assert!(!is_music_url("https://accounts.google.com/"));
        assert!(!is_music_url("https://music.youtube.com.evil.example/"));
    }

    #[test]
    fn a_tiny_page_opens_in_place_of_music_until_the_full_one_is_needed() {
        for url in [
            MUSIC,
            "https://music.youtube.com",
            "https://music.youtube.com/?cbrd=1",
            "https://www.youtube.com/",
            "https://www.youtube.com/?app=desktop",
            "https://www.youtube.com/oops",
        ] {
            assert!(leaves_the_form(Page::Tiny, url), "{url}");
            assert!(!leaves_the_form(Page::Full, url), "{url}");
        }
        for url in [
            TINY,
            SIGN_IN,
            "https://www.youtube.com/signin?next=https%3A%2F%2Fmusic.youtube.com%2F",
            "https://www.youtube.com.evil.example/",
            "https://accounts.youtube.com/accounts/SetSID",
            "https://consent.youtube.com/m",
        ] {
            assert!(!leaves_the_form(Page::Tiny, url), "{url}");
        }
    }

    #[test]
    fn a_hidden_window_waits_for_google_but_never_for_a_person() {
        let soon = Duration::from_secs(1);
        assert!(is_form_url(SIGN_IN) && is_form_url("https://accounts.google.com/v3/signin/identifier"));
        assert!(!is_form_url(TINY) && !is_form_url("https://accounts.google.com.evil.example/"));
        assert_eq!(stuck(None, false, soon), None);
        assert_eq!(stuck(Some(soon), false, soon), None, "it may still lead on");
        assert_eq!(stuck(Some(FORM_PATIENCE), false, FORM_PATIENCE), Some(Stuck::NeedsUser));
        assert_eq!(stuck(None, true, soon), Some(Stuck::Failed), "the full page stays closed");
        assert_eq!(stuck(None, false, QUIET_LIMIT), Some(Stuck::Failed));
    }

    #[test]
    fn the_full_page_opens_when_the_tiny_one_cannot_confirm_the_session() {
        assert_eq!(answer("true"), Some(Answer::SignedIn));
        assert_eq!(answer("false"), Some(Answer::SignedOut));
        assert_eq!(answer("\"unknown\""), Some(Answer::Unknown));
        assert_eq!(answer("null"), None);
        let soon = Duration::from_secs(1);
        assert!(!needs_full_page(Page::Tiny, None, soon));
        assert!(!needs_full_page(Page::Tiny, Some(Answer::SignedIn), PATIENCE * 2));
        assert!(needs_full_page(Page::Tiny, Some(Answer::SignedOut), soon));
        assert!(needs_full_page(Page::Tiny, Some(Answer::Unknown), soon));
        assert!(needs_full_page(Page::Tiny, None, PATIENCE * 2));
        assert!(!needs_full_page(Page::Full, Some(Answer::SignedOut), PATIENCE * 2), "it is already open");
    }
}
