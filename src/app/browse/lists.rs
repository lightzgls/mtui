//! Long lists arrive a page at a time, each asked for shortly before it is needed.

use crate::app::App;
use crate::app::browse::{artist::new_songs, navigation::View};
use crate::app::playback::now_playing::Panel;
use crate::source::catalog::collection::{More, PAGE_SIZE};
use crate::source::worker::{PageRequestId, Request};

/// How close the cursor gets to the last loaded row before more are asked for.
const AHEAD: usize = 50;

impl App {
    /// Moves to `row` of the open list once it has loaded, unless the cursor moves first.
    pub(in crate::app) fn await_row(&mut self, row: usize) {
        if self.collection.as_ref().is_some_and(|list| list.more.is_some() && !list.truncated) {
            self.awaited_row = Some((row, self.selected));
            self.status = "Loading more…".into();
        }
    }

    /// Asks for the next page of the list on screen when it is wanted. Called once per frame.
    pub(in crate::app) fn tick_lists(&mut self) {
        if self.awaited_row.is_some_and(|(_, from)| from != self.selected) {
            self.awaited_row = None;
            self.status.clear();
        }
        if self.more_request.is_some() || self.page_loading() { return; }
        let (loaded, wanted, more, title) = match self.view {
            View::Tracks => {
                let Some(list) = self.collection.as_ref().filter(|list| !list.truncated) else { return; };
                let pages = (self.selected.max(self.offset) + AHEAD) / PAGE_SIZE + 1;
                let awaited = self.awaited_row.map_or(0, |(row, _)| row.saturating_add(1));
                (self.results.len(), awaited.max(pages * PAGE_SIZE), &list.more, list.title.clone())
            }
            View::Artist => {
                let Some(view) = self.artist.as_ref().filter(|view| view.songs_expanded) else { return; };
                let Some(page) = view.content().filter(|page| !page.songs_truncated) else { return; };
                (page.top_songs.len(), view.song.max(view.song_offset) + AHEAD, &page.songs_more, page.artist.name.clone())
            }
            _ => return,
        };
        let Some(token) = more.clone().filter(|_| loaded < wanted) else { return; };
        self.page_request = self.page_request.wrapping_add(1).max(1);
        let request_id = self.page_request;
        self.more_request = Some(request_id);
        if self.source.send(Request::MoreTracks { request_id, token: token.clone(), title }).is_err() {
            self.apply_more_tracks(request_id, &token, Err("source worker is not running".into()));
        }
    }

    pub(in crate::app) fn apply_more_tracks(&mut self, request_id: PageRequestId, token: &str, more: Result<More, String>) {
        if self.more_request != Some(request_id) { return; }
        self.more_request = None;
        let error = match self.view {
            View::Tracks => {
                let Some(list) = self.collection.as_mut().filter(|list| list.more.as_deref() == Some(token)) else { return; };
                let error = more.map(|more| list.append(&mut self.results, more)).err();
                list.truncated = error.is_some();
                let ended = list.truncated || list.more.is_none();
                self.reach_awaited_row(ended);
                error
            }
            View::Artist => {
                let Some(Panel::Ready(page)) = self.artist.as_mut().map(|view| &mut view.page) else { return; };
                if page.songs_more.as_deref() != Some(token) { return; }
                let error = more.map(|more| {
                    let songs = new_songs(page, more.tracks.into_iter().map(|(track, _)| track), true);
                    page.top_songs.extend(songs);
                    page.songs_more = more.next;
                }).err();
                page.songs_truncated = error.is_some();
                error
            }
            // The list is asked for again when it is next on screen.
            _ => None,
        };
        if let Some(error) = error { self.report(error); }
    }

    fn reach_awaited_row(&mut self, ended: bool) {
        let Some((row, _)) = self.awaited_row.filter(|(_, from)| *from == self.selected) else { return; };
        let last = self.results.len().saturating_sub(1);
        // End follows the list down as it grows; a page waits for its first row.
        if row <= last || row == usize::MAX {
            self.selected = row.min(last);
            self.offset = self.selected;
        }
        self.awaited_row = (row > last && !ended).then_some((row, self.selected));
        if self.awaited_row.is_none() { self.status.clear(); }
    }
}
