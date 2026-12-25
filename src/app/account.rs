//! Sign-in, expiry, and logout lifecycle.

use std::time::Instant;

use crate::runtime::config::Cookies;
use crate::terminal::graphics::art::ArtCache;
use crate::source::worker::Request;

use crate::app::{App, Overlay, SignIn, View};

const EXPIRED: &str = "Your YouTube Music sign-in expired. Press M to sign in again.";

#[derive(Default)]
pub(super) struct SessionState {
    signing_in: bool,
    /// The account that was saved when the sign-in window opened.
    previous_account: Option<String>,
    /// YouTube no longer accepts the saved sign-in.
    pub(super) expired: bool,
    expiry_shown: bool,
}

impl SessionState {
    pub(super) fn observe_error(&mut self, error: &str) {
        // Only our own explicit classification counts. Playlist permissions
        // and rate limits say nothing about the sign-in.
        self.expired |= error.starts_with("Your YouTube Music session expired.");
    }
}

impl App {

    pub(super) fn session_pending(&self) -> bool {
        self.session.signing_in
    }


    /// MTUI renews the sign-in by itself. Says once when YouTube refuses even
    /// that, because then only the user can sign in again. Returns whether there
    /// is something new to draw.
    pub(super) fn tick_session(&mut self) -> bool {
        if crate::session::take_recovered() && !self.session.signing_in {
            self.session_recovered();
            return true;
        }
        self.session.expired |= crate::session::take_authentication_failure();
        // A Home page clears the status line when it arrives.
        if !self.session.expired || self.session.expiry_shown || self.session.signing_in || self.home_pending {
            return false;
        }
        self.session.expiry_shown = true;
        self.status = EXPIRED.into();
        true
    }

    /// A renewal worked after YouTube had turned requests down for a while.
    /// What was missing is loaded again; everything else stays as it is.
    fn session_recovered(&mut self) {
        if self.status == EXPIRED {
            self.status.clear();
        }
        self.session_restored();
        if self.view == View::Library && self.library.collection().error.is_some() {
            self.refresh_library();
        }
        if self.view == View::Tracks && self.collection_error.is_some() {
            self.reload_collection();
        }
    }


    pub(super) fn begin_music_sign_in(&mut self) {
        if self.session_pending() {
            self.status = "the YouTube Music session import is already pending".to_string();
            return;
        }
        if self.overlay.is_open() && !matches!(self.overlay, Overlay::SignIn(SignIn::Failed { .. }))
        {
            self.status = "close the current panel, then press M to open sign-in".to_string();
            return;
        }
        self.menu = None;
        self.session.signing_in = true;
        self.session.previous_account = Cookies::active_account_key();
        self.status = "finish signing in in the YouTube Music window ...".to_string();
        self.overlay = Overlay::SignIn(SignIn::Music { started: Instant::now() });
        if self.source.send(Request::MusicSignIn).is_err() {
            self.session.signing_in = false;
            let reason = "source worker is not running".to_string();
            self.status = reason.clone();
            self.overlay = Overlay::SignIn(SignIn::Failed { reason });
        }
    }


    pub(super) fn apply_session_import(&mut self, browser: String) {
        let previous = self.session.previous_account.take();
        self.clear_account_actions();
        if previous.is_some() && previous == Cookies::active_account_key() {
            // The same account with new cookies. Private pages load again, but
            // this isn't a request to stop the music or leave the page.
            self.clear_account_cache();
            self.status = "signed in again".into();
        } else {
            self.clear_account_pages();
            self.status = format!("read your YouTube session from {browser}");
        }
        self.session_restored();
        let in_library = self.view == View::Library;
        self.reset_library();
        if in_library { self.open_library(); }
    }


    pub(super) fn apply_sign_in_failure(&mut self, message: String) {
        crate::runtime::diagnostics::error("auth", "YouTube Music sign-in failed");
        self.session.signing_in = false;
        self.status = message.clone();
        if matches!(self.overlay, Overlay::Settings) {
            self.preferences.notice = Some((message, true));
        } else {
            self.menu = None;
            self.overlay = Overlay::SignIn(SignIn::Failed { reason: message });
        }
    }


    fn session_restored(&mut self) {
        self.session = SessionState::default();
        let _ = self.source.send(Request::RetryReports);
        if self.now.as_ref().is_none_or(|now| !now.like_pending) {
            self.request_rating();
        }
        // Supersede any guest Home requests made before authentication.
        self.request_home();
    }


    fn clear_account_pages(&mut self) {
        let in_library = self.view == View::Library;
        if self.now.is_some() {
            self.stop();
        }
        self.go_home();
        if in_library {
            self.view = View::Library;
        }
        self.clear_account_cache();
        self.clear_home();
    }

    fn clear_account_cache(&mut self) {
        // Back and search snapshots can contain private playlists.
        self.history.clear();
        self.search_page = None;
        self.player_back = None;
        self.back_to = View::Home;
        self.search_origin = View::Home;
        let showing_search = self.view == View::Tracks && self.browsing.is_none();
        if !showing_search {
            if self.mode != crate::app::Mode::Editing {
                self.query.clear();
                self.query_cursor = 0;
            }
            self.results.clear();
            self.search_items.clear();
            self.collection = None;
            self.collection_error = None;
            self.selected = 0;
            self.offset = 0;
            if self.view == View::Tracks && self.browsing_endpoint.is_some() {
                // Re-fetch a visible collection without reusing its private title or rows.
                self.cancel_page_request();
                self.browsing = Some("Collection".into());
                self.reload_collection();
            } else {
                self.browsing = None;
                self.browsing_endpoint = None;
            }
        }
        if self.view != View::Artist {
            self.artist = None;
        }
        self.menu = None;
        if !matches!(self.overlay, Overlay::Settings) {
            self.overlay = Overlay::None;
        }

        self.home_generation = self.home_generation.wrapping_add(1);
        self.home_pending = false;
    }

    fn clear_home(&mut self) {
        self.home_saved = false;
        self.home.clear();
        self.home_scroll.clear();
        self.home_shelf = 0;
        self.home_card = 0;
        self.home_top = 0;
        self.art = ArtCache::default();
        self.sync_art_resolution(self.cover_edge());
    }


    pub(super) fn log_out_music(&mut self) {
        self.clear_account_pages();
        self.reset_library();
        self.clear_account_actions();
        self.session = SessionState::default();
        // Clear the worker's in-memory copy even if removing credentials or
        // the durable outbox reports an error below.
        let _ = self.source.send(Request::ClearReports);
        match crate::session::sign_out() {
            Ok(warning) => {
                self.status = warning.map_or_else(
                    || "logged out of YouTube Music -- loading guest Home".to_string(),
                    |warning| format!("logged out; {warning}"),
                );
                self.request_home();
            }
            Err(error) => {
                self.status = format!("could not log out of YouTube Music: {error:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::app::browse::navigation::{PageRequestKind, View};
    use crate::app::testing::scenarios::fixture;
    use crate::source::BrowseEndpoint;
    use crate::source::catalog::collection::{Details, Page};
    use crate::source::catalog::home::Shelf;
    use crate::source::catalog::library::browse::Category;
    use crate::source::worker::{Request, Response};

    #[test]
    fn session_switch_discards_private_collections_and_rejects_late_browse() {
        let (mut app, driver, _requests) = fixture();
        app.play_collection(0, false);
        let endpoint = BrowseEndpoint::new("VLLM");
        app.view = View::Tracks;
        app.browsing = Some("Private list".into());
        app.browsing_endpoint = Some(endpoint.clone());
        app.push_current_page();
        let request_id = app.begin_page_request(PageRequestKind::Browse);
        app.clear_account_pages();
        assert!(app.now.is_none());
        assert!(driver.commands.try_iter().any(|cmd| matches!(cmd, crate::player::Command::Stop)));

        app.apply(Response::Browsed {
            request_id,
            endpoint,
            title: "Private list".into(),
            page: Box::new(Ok(Page {
                details: Details { title: "Private list".into(), ..Details::default() },
                tracks: Vec::new(),
            })),
        });
        assert_eq!(app.view, View::Home);
        assert!(app.history.is_empty() && app.browsing.is_none() && app.collection.is_none());
        assert!(!app.page_loading());
    }

    fn save_account(header: &str) {
        crate::runtime::config::Import { browser: "fixture".into(), header: header.into(), at: 1, renewed: 0 }.save().unwrap();
    }

    fn sign_in(app: &mut crate::app::App, header: &str) {
        app.begin_music_sign_in();
        assert!(app.session_pending());
        save_account(header);
        app.apply(Response::CookiesImported {
            generation: app.source.session_generation(), browser: "fixture".into(),
        });
        assert!(!app.session_pending() && !app.overlay.is_open());
    }

    #[test]
    fn signing_in_again_keeps_the_same_accounts_music_playing() {
        use crate::app::testing::scenarios::{isolated_config, resolve};
        use crate::player::{Command, PlayState};
        let Some(_) = isolated_config("signing_in_again_keeps_the_same_accounts_music_playing") else { return };

        for resolved in [true, false] {
            save_account("SAPISID=me; SIDCC=old");
            let (mut app, driver, requests) = fixture();
            app.play_collection(0, false);
            if resolved {
                resolve(&mut app, 0);
                driver.snapshot.lock().unwrap().state = PlayState::Playing;
            }
            app.open_player();
            app.now.as_mut().unwrap().liked = Some(true);
            app.home = vec![Shelf { title: "Your Home".into(), cards: Vec::new() }];
            sign_in(&mut app, "SAPISID=me; SIDCC=new");

            assert!(!driver.commands.try_iter().any(|cmd| matches!(cmd, Command::Stop)));
            assert_eq!((app.view, app.now.as_ref().unwrap().video_id.as_str()), (View::Playing, "song-0"));
            assert_eq!(app.now.as_ref().unwrap().queue.len(), 4);
            assert_eq!(app.now.as_ref().unwrap().liked, None, "the rating is asked for again");
            assert_eq!(app.playback.is_loading(), !resolved);
            assert_eq!(app.home.len(), 1, "Home stays up while the new one loads");
            assert!(requests.try_iter().any(|request| matches!(request, Request::PersonalHome { .. })));
        }

        let (mut app, driver, _requests) = fixture();
        app.play_collection(0, false);
        app.home = vec![Shelf { title: "Your Home".into(), cards: Vec::new() }];
        sign_in(&mut app, "SAPISID=someone-else");
        assert!(app.now.is_none() && app.home.is_empty());
        assert!(driver.commands.try_iter().any(|cmd| matches!(cmd, Command::Stop)));
    }

    #[test]
    fn signing_in_again_reloads_the_page_that_is_open() {
        use crate::app::testing::scenarios::isolated_config;
        let Some(_) = isolated_config("signing_in_again_reloads_the_page_that_is_open") else { return };
        save_account("SAPISID=me; SIDCC=old");

        let (mut app, _driver, requests) = fixture();
        let endpoint = BrowseEndpoint::new("VLLM");
        app.browsing = Some("Private list".into());
        app.browsing_endpoint = Some(endpoint.clone());
        let old_request = app.begin_page_request(PageRequestKind::Browse);
        sign_in(&mut app, "SAPISID=me; SIDCC=new");
        assert_eq!(app.view, View::Tracks);
        assert!(app.results.is_empty());
        assert!(!app.accept_page_response(old_request));
        assert!(requests.try_iter().any(|request| matches!(request,
            Request::OpenBrowse { endpoint: requested, request_id, .. }
                if requested == endpoint && request_id != old_request)));

        let (mut app, _driver, requests) = fixture();
        app.view = View::Library;
        app.library.connected = true;
        app.library.collection_mut().error = Some("Your YouTube Music session expired.".into());
        sign_in(&mut app, "SAPISID=me; SIDCC=newer");
        assert_eq!(app.view, View::Library);
        assert!(app.library.loading() && app.library.collection().error.is_none());
        assert!(requests.try_iter().any(|request| matches!(request, Request::Library { category: Category::All, .. })));
    }

    #[test]
    fn an_expired_sign_in_is_said_once_and_never_opens_a_browser() {
        let (mut app, _driver, requests) = fixture();
        app.status.clear();
        for error in [
            "HTTP 403",
            "Your account changed while this action was waiting. Try again.",
            "YouTube Music denied permission for this action. HTTP 403",
            "HTTP 429",
            "HTTP 500",
        ] {
            app.session.observe_error(error);
        }
        assert!(!app.session.expired);

        app.session.observe_error("Your YouTube Music session expired. Sign in again. HTTP 401");
        app.home_pending = true;
        assert!(!app.tick_session(), "Home would clear the message when it arrives");
        app.home_pending = false;
        assert!(app.tick_session());
        assert!(app.status.contains("Press M to sign in again"));
        app.status.clear();
        app.session.observe_error("Your YouTube Music session expired. Sign in again. HTTP 401");
        assert!(!app.tick_session() && app.status.is_empty());
        assert!(!app.overlay.is_open() && !app.session_pending());
        assert!(requests.try_recv().is_err());

        // Only a finished sign-in clears it, so the menu keeps offering one.
        app.begin_music_sign_in();
        app.apply(Response::MusicSignInFailed {
            generation: app.source.session_generation(), message: "YouTube Music sign-in was cancelled".into(),
        });
        assert!(app.session.expired && !app.session_pending());
    }

    #[test]
    fn a_late_renewal_only_loads_again_what_was_missing() {
        let (mut app, driver, requests) = fixture();
        app.play_collection(0, false);
        app.session.expired = true;
        assert!(app.tick_session());
        app.view = View::Library;
        app.library.connected = true;
        app.library.collection_mut().error = Some("Your YouTube Music session expired.".into());
        app.home = vec![Shelf { title: "Your Home".into(), cards: Vec::new() }];
        app.push_current_page();
        let pages = app.history.len();
        requests.try_iter().for_each(drop);

        app.session_recovered();
        assert!(app.status.is_empty() && !app.session.expired);
        assert_eq!((app.view, app.home.len(), app.history.len()), (View::Library, 1, pages));
        assert!(app.now.is_some() && !driver.commands.try_iter().any(|cmd| matches!(cmd, crate::player::Command::Stop)));
        let sent: Vec<_> = requests.try_iter().collect();
        assert!(sent.iter().any(|request| matches!(request, Request::PersonalHome { .. })));
        assert!(sent.iter().any(|request| matches!(request, Request::Library { .. })));
        assert!(sent.iter().any(|request| matches!(request, Request::RetryReports)));

        app.status = "Now playing".into();
        app.view = View::Home;
        app.session_recovered();
        assert_eq!(app.status, "Now playing");
    }

    #[test]
    fn a_new_sign_in_rejects_the_old_home_and_late_answers() {
        let (mut app, _driver, requests) = fixture();
        app.view = View::Home;
        app.request_home();
        let old_generation = app.home_generation;
        app.session.signing_in = true;
        app.apply(Response::CookiesImported {
            generation: app.source.session_generation(), browser: "fixture".into(),
        });
        assert!(app.home_pending);
        assert_ne!(app.home_generation, old_generation);
        app.apply(Response::Home {
            generation: old_generation,
            shelves: vec![Shelf { title: "Late guest shelf".into(), cards: Vec::new() }],
        });
        assert!(app.home.is_empty() && app.home_pending);
        app.apply(Response::Home {
            generation: app.home_generation,
            shelves: vec![Shelf { title: "Your Home".into(), cards: Vec::new() }],
        });
        assert_eq!(app.home[0].title, "Your Home");

        while requests.try_recv().is_ok() {}
        let (home_generation, late) = (app.home_generation, app.source.session_generation());
        app.source.invalidate_account();
        app.apply(Response::CookiesImported { generation: late, browser: "fixture".into() });
        assert_eq!(app.home_generation, home_generation);
        assert!(requests.try_recv().is_err());
    }
}
