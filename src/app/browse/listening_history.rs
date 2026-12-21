//! The local listening journal as a chronological, replayable list.

use std::{sync::Arc, time::Duration};

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent};

use crate::app::browse::navigation::{PageRequestKind, moved_cursor};
use crate::app::{App, Mode, View};
use crate::source::{Track, listening::journal::Play, worker::Request};

#[derive(Debug, Clone, Default)]
pub(crate) struct State {
    pub rows: Arc<[Play]>,
    all: Arc<[Play]>,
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
        self.seconds = self
            .rows
            .iter()
            .fold(0u64, |t, p| t.saturating_add(p.listened));
        self.selected = 0;
        self.offset = 0;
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
        let last = self.rows.len().saturating_sub(1);
        self.selected = self.selected.min(last);
        if visible == 0 {
            return;
        }
        self.offset = self
            .offset
            .min(self.selected)
            .max((self.selected + 1).saturating_sub(visible))
            .min(self.rows.len().saturating_sub(visible));
    }

    pub(crate) fn track(&self, index: usize) -> Option<Track> {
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
                h.error = None;
                h.all = plays.into();
                h.rebuild();
                if let Some((id, at)) = previous {
                    h.selected = h
                        .rows
                        .iter()
                        .position(|p| p.id == id && p.at == at)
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
                now.queue_title = "Offline music".into();
            } else if !self.listening_history.local {
                self.open_player();
            }
        }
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
            history.selected = moved_cursor(history.selected, delta, history.rows.len());
            return Ok(());
        }
        match key.code {
            KeyCode::Home | KeyCode::Char('g') => history.selected = 0,
            KeyCode::End | KeyCode::Char('G') => {
                history.selected = history.rows.len().saturating_sub(1)
            }
            KeyCode::Enter => {
                let selected = history.selected;
                self.play_history_track(selected);
            }
            KeyCode::Char('f') => history.begin_filter(),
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
