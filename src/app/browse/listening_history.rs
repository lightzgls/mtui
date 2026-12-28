//! The local listening journal as a chronological, replayable list.

use std::{sync::Arc, time::Duration};

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent};

use crate::app::browse::navigation::{PageRequestKind, moved_cursor};
use crate::app::{App, Mode, View};
use crate::runtime::config::OfflineSort;
use crate::source::{Track, listening::journal::Play, worker::Request};

/// Names an album: its title in lowercase, or `None` for songs without one.
///
/// Files do not say whose album they are from, only who sings, so two albums
/// with one title are shown as one. The alternative takes a soundtrack apart.
type AlbumKey = Option<String>;

fn album_key(play: &Play) -> AlbumKey {
    play.album
        .as_deref()
        .map(|album| album.trim().to_lowercase())
        .filter(|album| !album.is_empty())
}

/// One row of the Offline album list.
#[derive(Debug, Clone)]
pub(crate) struct Album {
    key: AlbumKey,
    pub title: String,
    pub artist: String,
    pub songs: usize,
    pub duration: Option<Duration>,
    /// The song whose artwork stands for the album.
    pub cover: String,
}

impl Album {
    fn new(plays: &[Play]) -> Self {
        let first = &plays[0];
        let artist = if plays.iter().all(|play| play.artist == first.artist) {
            first.artist.clone()
        } else {
            "Various artists".into()
        };
        let key = album_key(first);
        Self {
            title: match &key {
                Some(_) => first.album.as_deref().unwrap_or_default().trim().to_owned(),
                None => "No album".into(),
            },
            artist,
            songs: plays.len(),
            duration: plays
                .iter()
                .map(|play| play.duration)
                .sum::<Option<u64>>()
                .map(Duration::from_secs),
            cover: first.id.clone(),
            key,
        }
    }
}

/// The album being looked at, and the filter to return to.
#[derive(Debug, Clone)]
struct OpenAlbum {
    album: Album,
    query: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct State {
    pub rows: Arc<[Play]>,
    all: Arc<[Play]>,
    /// Offline order, and with `Album` the rows shown until one is opened.
    pub sort: OfflineSort,
    albums: Arc<[Album]>,
    open: Option<OpenAlbum>,
    pub local: bool,
    pub editing: bool,
    pub query: String,
    saved: String,
    pub seconds: u64,
    pub selected: usize,
    pub offset: usize,
    pub visible: usize,
    pub error: Option<String>,
}

impl State {
    pub(crate) fn begin_filter(&mut self) {
        self.saved.clone_from(&self.query);
        self.editing = true;
    }

    fn rebuild(&mut self) {
        if self.sort != OfflineSort::Album {
            self.open = None;
        } else if let Some(open) = &self.open
            && !self.all.iter().any(|play| album_key(play) == open.album.key)
        {
            // Its last song was removed.
            self.query = self.open.take().unwrap().query;
        }
        let needle = self.query.trim().to_lowercase();
        self.rows = if needle.is_empty() {
            self.all.clone()
        } else {
            self.all
                .iter()
                .filter(|p| {
                    [&p.title, &p.artist]
                        .into_iter()
                        .any(|s| s.to_lowercase().contains(&needle))
                        || p.album
                            .as_ref()
                            .is_some_and(|a| a.to_lowercase().contains(&needle))
                })
                .cloned()
                .collect()
        };
        if self.local {
            self.arrange();
        }
        self.seconds = self
            .rows
            .iter()
            .fold(0u64, |t, p| t.saturating_add(p.listened));
        self.selected = 0;
        self.offset = 0;
    }

    /// Puts offline songs in the chosen order.
    fn arrange(&mut self) {
        let lower = |text: &str| text.trim().to_lowercase();
        let mut rows = self.rows.to_vec();
        if let Some(open) = &self.open {
            rows.retain(|play| album_key(play) == open.album.key);
        }
        match self.sort {
            OfflineSort::Title => rows.sort_by_cached_key(|play| (lower(&play.title), lower(&play.artist))),
            OfflineSort::Artist => rows.sort_by_cached_key(|play| {
                let artist = lower(&play.artist);
                (artist.is_empty(), artist, album_key(play), lower(&play.title))
            }),
            // Files carry no track number. An album is downloaded from its first
            // song on, so the order they arrived in is close to the real one.
            OfflineSort::Album => rows.sort_by_cached_key(|play| {
                let album = album_key(play);
                (album.is_none(), album, play.at, lower(&play.title))
            }),
            OfflineSort::Newest => rows.sort_by_cached_key(|play| (std::cmp::Reverse(play.at), lower(&play.title))),
        }
        self.albums = if self.sort == OfflineSort::Album && self.open.is_none() {
            rows.chunk_by(|a, b| album_key(a) == album_key(b)).map(Album::new).collect()
        } else {
            Arc::default()
        };
        self.rows = rows.into();
    }

    /// The albums on screen, or `None` while it shows songs.
    pub(crate) fn album_list(&self) -> Option<&[Album]> {
        (self.local && self.sort == OfflineSort::Album && self.open.is_none()).then_some(&*self.albums)
    }

    pub(crate) fn opened_album(&self) -> Option<&Album> {
        self.open.as_ref().map(|open| &open.album)
    }

    /// How many rows are on screen, whether songs or albums.
    pub(crate) fn len(&self) -> usize {
        self.album_list().map_or(self.rows.len(), <[Album]>::len)
    }

    fn open_album(&mut self, index: usize) -> bool {
        let Some(album) = self.album_list().and_then(|albums| albums.get(index)).cloned() else {
            return false;
        };
        self.editing = false;
        self.open = Some(OpenAlbum { album, query: std::mem::take(&mut self.query) });
        self.rebuild();
        true
    }

    /// Returns from an album to the list, with its row selected.
    pub(in crate::app) fn close_album(&mut self) -> bool {
        let Some(open) = self.open.take() else { return false };
        self.editing = false;
        self.query = open.query;
        self.rebuild();
        self.selected = self.albums.iter().position(|album| album.key == open.album.key).unwrap_or(0);
        true
    }

    pub(crate) fn filter_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.editing = false;
                self.query.clone_from(&self.saved);
            }
            KeyCode::Enter => {
                self.editing = false;
                return;
            }
            KeyCode::Char(c) if !c.is_control() && self.query.len() < 128 => self.query.push(c),
            KeyCode::Backspace => {
                self.query.pop();
            }
            _ => return,
        }
        self.rebuild();
    }

    pub(crate) fn viewport(&mut self, visible: usize) {
        self.visible = visible;
        let last = self.len().saturating_sub(1);
        self.selected = self.selected.min(last);
        if visible == 0 {
            return;
        }
        self.offset = self
            .offset
            .min(self.selected)
            .max((self.selected + 1).saturating_sub(visible))
            .min(self.len().saturating_sub(visible));
    }

    pub(crate) fn track(&self, index: usize) -> Option<Track> {
        if self.album_list().is_some() {
            return None;
        }
        let row = self.rows.get(index)?;
        Some(Track {
            id: row.id.clone(),
            title: row.title.clone(),
            uploader: row.artist.clone(),
            album: row.album.clone(),
            duration: row.duration.map(Duration::from_secs),
            artist_ref: None,
            additional_artists: Vec::new(),
        })
    }
}

impl App {
    pub(in crate::app) fn open_listening_history(&mut self) {
        self.open_music_list(false);
    }

    pub(in crate::app) fn open_music_list(&mut self, local: bool) {
        if self.page_loading() || self.mode == Mode::Editing {
            return;
        }
        if self.view != View::ListeningHistory || self.listening_history.local != local {
            self.push_current_page();
            self.listening_history = State {
                local,
                sort: self.offline_sort,
                ..State::default()
            };
        }
        self.view = View::ListeningHistory;
        self.status.clear();
        self.refresh_listening_history();
    }

    pub(in crate::app) fn refresh_listening_history(&mut self) {
        if self.page_loading() {
            return;
        }
        if self.listening_history.local {
            self.scan_music();
            return;
        }
        self.listening_history.error = None;
        let request_id = self.begin_page_request(PageRequestKind::ListeningHistory);
        if self
            .source
            .send(Request::ListeningHistory { request_id })
            .is_err()
        {
            self.cancel_page_request();
            self.listening_history.error = Some("Could not open listening history.".into());
        }
    }

    pub(in crate::app) fn apply_listening_history(&mut self, plays: Result<Vec<Play>, String>) {
        if self.view != View::ListeningHistory {
            return;
        }
        match plays {
            Ok(mut plays) => {
                if !self.listening_history.local {
                    let aliases: std::collections::HashMap<_,_> = self.downloads.saved.values()
                        .map(|entry| (entry.key.as_str(), &entry.track)).collect();
                    for play in &mut plays {
                        if let Some(track) = aliases.get(play.id.as_str()) {
                            play.id.clone_from(&track.id);
                            play.title.clone_from(&track.title);
                            play.artist.clone_from(&track.uploader);
                            play.album.clone_from(&track.album);
                        }
                    }
                }
                let h = &mut self.listening_history;
                let previous = h.rows.get(h.selected).map(|p| (p.id.clone(), p.at));
                let album = h.album_list().and_then(|albums| albums.get(h.selected)).map(|album| album.key.clone());
                h.error = None;
                h.all = plays.into();
                h.sort = self.offline_sort;
                h.rebuild();
                if let Some(key) = album {
                    h.selected = h.albums.iter().position(|album| album.key == key).unwrap_or(0);
                    return;
                }
                if let Some((id, at)) = previous {
                    h.selected = h
                        .rows
                        .iter()
                        .position(|p| p.id == id && (h.local || p.at == at))
                        .unwrap_or(0);
                }
            }
            Err(error) => self.listening_history.error = Some(error),
        }
    }

    pub(in crate::app) fn play_history_track(&mut self, index: usize) {
        if self.page_loading() || self.listening_history.error.is_some() {
            return;
        }
        if let Some(track) = self.listening_history.track(index) {
            self.listening_history.selected = index;
            self.play_track(track, false);
            if self.listening_history.local
                && let Some(now) = self.now.as_mut()
            {
                now.queue = (0..self.listening_history.rows.len())
                    .filter_map(|i| self.listening_history.track(i))
                    .collect();
                now.queue_offset = 0;
                now.playing = Some(index);
                now.cursor[super::super::playback::now_playing::Tab::UpNext.index()] = index;
                now.finite_queue = true;
                now.queue_title = self.listening_history.opened_album()
                    .map_or_else(|| "Offline music".into(), |album| album.title.clone());
            } else if !self.listening_history.local {
                self.open_player();
            }
        }
    }

    pub(in crate::app) fn open_offline_album(&mut self, index: usize) {
        self.listening_history.open_album(index);
    }

    /// Opens an album and plays it from its first song.
    pub(in crate::app) fn play_offline_album(&mut self, index: usize) {
        if self.listening_history.open_album(index) {
            self.play_history_track(0);
        }
    }

    pub(in crate::app) fn cycle_offline_sort(&mut self) {
        // An open album has its own order.
        if self.listening_history.open.is_some() {
            return;
        }
        self.offline_sort = self.offline_sort.next();
        self.listening_history.sort = self.offline_sort;
        self.listening_history.rebuild();
        self.status = format!("sorted by {}", self.offline_sort.label().to_lowercase());
        self.save_view("sorting");
    }

    pub(in crate::app) fn handle_listening_history_key(&mut self, key: KeyEvent) -> Result<()> {
        if self.offline_tab() && !self.listening_history.editing && self.library_tab_key(key.code) {
            return Ok(());
        }
        let history = &mut self.listening_history;
        let delta = match key.code {
            KeyCode::Down | KeyCode::Char('j') => 1,
            KeyCode::Up | KeyCode::Char('k') => -1,
            KeyCode::PageDown => history.visible.max(1) as isize,
            KeyCode::PageUp => -(history.visible.max(1) as isize),
            _ => 0,
        };
        if delta != 0 {
            history.selected = moved_cursor(history.selected, delta, history.len());
            return Ok(());
        }
        match key.code {
            KeyCode::Home | KeyCode::Char('g') => history.selected = 0,
            KeyCode::End | KeyCode::Char('G') => {
                history.selected = history.len().saturating_sub(1)
            }
            KeyCode::Enter => {
                let selected = history.selected;
                if history.album_list().is_some() {
                    self.open_offline_album(selected);
                } else {
                    self.play_history_track(selected);
                }
            }
            KeyCode::Char('f') => history.begin_filter(),
            KeyCode::Char('o') if history.local => self.cycle_offline_sort(),
            KeyCode::Esc if !history.query.is_empty() => {
                history.query.clear();
                history.rebuild();
            }
            KeyCode::Char('r') => self.refresh_listening_history(),
            KeyCode::Char('/') | KeyCode::Char('i') => self.begin_search(),
            KeyCode::Esc => self.go_back(),
            KeyCode::Char(
                'q' | ' ' | 'm' | 's' | 'p' | 'P' | 'H' | 'M' | 'D' | 'S' | 'B' | '+' | '=' | '-'
                | '_',
            )
            | KeyCode::Left
            | KeyCode::Right => return self.handle_browse_key(key),
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::MouseAction;
    use crate::source::worker::Response;

    #[test]
    fn filtering_and_refresh_keep_repeated_plays_distinct() {
        let (mut app, _, _) = crate::app::testing::scenarios::fixture();
        app.view = View::ListeningHistory;
        let plays = |id: &str, at| Play {
            id: id.into(),
            at,
            title: id.into(),
            artist: "Artist".into(),
            album: None,
            listened: 40,
            duration: Some(200),
        };
        app.apply_listening_history(Ok(vec![plays("X", 3), plays("B", 2), plays("X", 1)]));
        let h = &mut app.listening_history;
        h.begin_filter();
        h.filter_key(KeyEvent::from(KeyCode::Char('x')));
        h.filter_key(KeyEvent::from(KeyCode::Enter));
        assert_eq!((h.rows.len(), h.seconds), (2, 80));
        h.selected = 1;
        app.apply_listening_history(Ok(vec![plays("X", 4), plays("X", 3), plays("X", 1)]));
        assert_eq!(app.listening_history.selected, 2);
    }

    fn song(id: &str, artist: &str, album: Option<&str>, at: u64) -> Play {
        Play {
            id: id.into(),
            at,
            title: id.into(),
            artist: artist.into(),
            album: album.map(Into::into),
            listened: 0,
            duration: Some(60),
        }
    }

    fn offline_app() -> App {
        let (mut app, _, _) = crate::app::testing::scenarios::fixture();
        app.view = View::ListeningHistory;
        app.listening_history.local = true;
        app.apply_listening_history(Ok(vec![
            song("Delta", "Zed", Some("Night"), 40),
            song("alpha", "Zed", Some("night "), 50),
            song("Charlie", "Amy", Some("Dawn"), 10),
            song("Bravo", "", None, 30),
            song("Echo", "Amy", Some("Night"), 20),
        ]));
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_listening_history_key(KeyEvent::from(code)).unwrap();
    }

    fn titles(app: &App) -> Vec<&str> {
        app.listening_history.rows.iter().map(|play| play.title.as_str()).collect()
    }

    /// An album row is drawn under its first song's cover, and must not take
    /// that song's play mark with it.
    #[test]
    fn only_songs_are_marked_as_playing_offline() {
        let mut app = offline_app();
        let mut song = crate::app::testing::scenarios::track(0);
        song.id = "Echo".into();
        app.now = Some(crate::app::NowPlaying::new(&song));
        let play = crate::terminal::navigation::current().play();
        let marked = |app: &mut App, title: &str| {
            let mut mouse = crate::ui::MouseMap::default();
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 50)).unwrap();
            terminal.draw(|frame| crate::ui::render(frame, app, &mut mouse)).unwrap();
            let rows: Vec<String> = terminal.backend().buffer().content.chunks(80)
                .map(|row| row.iter().map(|cell| cell.symbol()).collect()).collect();
            let row = rows.iter().find(|row| row.contains(title) && row.contains('░')).unwrap_or_else(|| panic!("{rows:#?}"));
            row.trim_start_matches([' ', '▌']).starts_with(play)
        };
        assert!(marked(&mut app, "Echo"));
        press(&mut app, KeyCode::Char('o'));
        press(&mut app, KeyCode::Char('o'));
        assert!(app.listening_history.album_list().is_some());
        assert!(!marked(&mut app, "Night"));
    }

    #[test]
    fn offline_music_sorts_by_title_artist_album_and_newest() {
        let mut app = offline_app();
        assert_eq!(titles(&app), ["alpha", "Bravo", "Charlie", "Delta", "Echo"]);
        press(&mut app, KeyCode::Char('o'));
        assert_eq!(titles(&app), ["Charlie", "Echo", "alpha", "Delta", "Bravo"], "no artist comes last");
        press(&mut app, KeyCode::Char('o'));
        let albums: Vec<_> = app.listening_history.album_list().unwrap().iter()
            .map(|album| (album.title.as_str(), album.artist.as_str(), album.songs)).collect();
        assert_eq!(albums, [("Dawn", "Amy", 1), ("Night", "Various artists", 3), ("No album", "", 1)]);
        press(&mut app, KeyCode::Char('o'));
        assert_eq!(titles(&app), ["alpha", "Delta", "Bravo", "Echo", "Charlie"]);
        assert!(app.listening_history.album_list().is_none());
        press(&mut app, KeyCode::Char('o'));
        assert_eq!(app.offline_sort, OfflineSort::Title);
    }

    #[test]
    fn an_album_opens_plays_whole_and_returns_to_its_row_and_filter() {
        let mut app = offline_app();
        press(&mut app, KeyCode::Char('o'));
        press(&mut app, KeyCode::Char('o'));
        assert!(app.selected_queue_track().is_none(), "an album is not a song");
        app.listening_history.begin_filter();
        app.listening_history.filter_key(KeyEvent::from(KeyCode::Char('i')));
        app.listening_history.filter_key(KeyEvent::from(KeyCode::Enter));
        let row = app.listening_history.albums.iter().position(|album| album.title.trim() == "Night").unwrap();
        app.listening_history.selected = row;
        press(&mut app, KeyCode::Enter);
        assert_eq!(titles(&app), ["Echo", "Delta", "alpha"], "every song, in the order it arrived");

        press(&mut app, KeyCode::Enter);
        let now = app.now.as_ref().unwrap();
        assert_eq!(now.video_id, "Echo");
        assert_eq!(now.queue.iter().map(|track| track.id.as_str()).collect::<Vec<_>>(), ["Echo", "Delta", "alpha"]);
        assert_eq!(now.queue_title.trim().to_lowercase(), "night");

        // A finished download rescans the folder without closing the album.
        let mut plays = app.listening_history.all.to_vec();
        plays.push(song("Foxtrot", "Zed", Some("Night"), 60));
        app.view = View::ListeningHistory;
        app.apply_listening_history(Ok(plays));
        assert_eq!(app.listening_history.len(), 4);

        app.go_back();
        assert_eq!(app.view, View::ListeningHistory);
        assert_eq!((app.listening_history.selected, app.listening_history.query.as_str()), (row, "i"));
        assert!(app.listening_history.album_list().is_some());

        app.play_offline_album(row);
        assert_eq!(app.now.as_ref().unwrap().queue.len(), 4);
        // Removing the album's songs returns to the list instead of an empty page.
        app.view = View::ListeningHistory;
        app.apply_listening_history(Ok(vec![song("Charlie", "Amy", Some("Dawn"), 10)]));
        assert!(app.listening_history.opened_album().is_none());
    }

    #[test]
    fn the_offline_page_draws_and_clicks_albums_at_every_size() {
        for (width, height) in [(140, 40), (80, 32), (40, 16), (24, 10), (1, 1)] {
            let mut app = offline_app();
            press(&mut app, KeyCode::Char('o'));
            press(&mut app, KeyCode::Char('o'));
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            let mut draw = |app: &mut App, name: &str| {
                let mut mouse = crate::ui::MouseMap::default();
                terminal.draw(|frame| crate::ui::render(frame, app, &mut mouse)).unwrap();
                crate::ui::preview_buffer(&format!("{name}-{width}x{height}"), terminal.backend().buffer());
                mouse
            };
            let has = |mouse: &crate::ui::MouseMap, action: MouseAction| {
                (0..height).any(|y| (0..width).any(|x| mouse.action_at(x, y).as_ref() == Some(&action)))
            };
            let mouse = draw(&mut app, "albums");
            if width < 80 { continue; }
            assert!(has(&mouse, MouseAction::OpenOfflineAlbum(1)));
            assert!(has(&mouse, MouseAction::SortOfflineMusic));
            app.handle_mouse_action(MouseAction::OpenOfflineAlbum(1)).unwrap();
            let mouse = draw(&mut app, "album");
            assert!(has(&mouse, MouseAction::PlayHistoryTrack(2)));
            assert!(has(&mouse, MouseAction::CloseOfflineAlbum));
            assert!(!has(&mouse, MouseAction::SortOfflineMusic));
            app.handle_mouse_action(MouseAction::CloseOfflineAlbum).unwrap();
            assert_eq!(app.listening_history.selected, 1);
        }
    }

    #[test]
    fn local_queue_advances_without_online_requests() {
        let (mut app, _driver, requests) = crate::app::testing::scenarios::fixture();
        app.view = View::ListeningHistory;
        app.listening_history.local = true;
        app.apply_listening_history(Ok(["local:one", "local:two"]
            .map(|id| Play {
                id: id.into(),
                at: 0,
                title: id.into(),
                artist: String::new(),
                album: None,
                listened: 0,
                duration: None,
            })
            .into()));
        app.play_history_track(0);
        app.advance(1, true);
        let now = app.now.as_ref().unwrap();
        assert_eq!(now.video_id, "local:two");
        assert!(now.finite_queue);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn history_opens_while_signed_out_and_ignores_a_reply_after_back() {
        let (mut app, _, requests) = crate::app::testing::scenarios::fixture();
        app.view = View::Library;
        assert!(!app.library.connected);
        app.handle_mouse_action(MouseAction::OpenListeningHistory)
            .unwrap();
        assert_eq!(app.view, View::ListeningHistory);
        let Request::ListeningHistory { request_id } = requests.try_recv().unwrap() else {
            panic!("expected a local history read");
        };
        app.handle_mouse_action(MouseAction::GoBack).unwrap();
        app.apply(Response::ListeningHistory {
            request_id,
            plays: Err("stale reply".into()),
        });
        assert_eq!(app.view, View::Library);
        assert!(app.listening_history.error.is_none());
    }
}
