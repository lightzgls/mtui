mod converter;
mod pacing;
mod saved_queue;

use super::{
    App, MenuPage, Panel, View,
    controls::menu::{MenuAction, MenuItem},
    playback::now_playing::Tab,
};
use crate::source::{
    Track,
    cover::Cover,
    local::{self, Entry, Format},
    youtube::watch::Lyrics,
};
use std::{
    collections::{HashMap, VecDeque},
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// How long a finished batch stays in the header after its last song.
const FINISHED_BADGE: Duration = Duration::from_secs(8);
/// Saved songs still listed in the Downloads panel.
const RECENT_SAVED: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DownloadState {
    Active,
    Waiting,
    Failed,
    Saved,
}

/// One song in the Downloads panel.
pub(crate) struct DownloadRow<'a> {
    pub track: &'a Track,
    pub format: Option<Format>,
    pub state: DownloadState,
    pub speed: Option<u64>,
}

/// The totals the Downloads panel draws. Songs are read row by row, so a long
/// queue costs a frame only what is on screen.
pub(crate) struct DownloadSnapshot {
    pub rows: usize,
    /// Row the user picked, if any.
    pub selected: Option<usize>,
    pub active: usize,
    pub waiting: usize,
    pub failed: usize,
    pub done: usize,
    pub total: usize,
    /// Progress of the whole session in `0.0..=1.0`.
    pub fraction: f32,
    pub time_left: Option<Duration>,
    pub reading_playlist: bool,
    pub paused: bool,
    /// Waiting for YouTube to accept downloads again.
    pub waiting_out: bool,
    pub notice: Option<String>,
    pub parallel: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BadgeTone {
    Active,
    Paused,
    /// Holding off until YouTube accepts downloads again.
    Waiting,
    Failed,
    Done,
}

/// What the header shows while downloads are, or just were, running.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DownloadBadge {
    pub tone: BadgeTone,
    /// One-based position of the current song, or the number saved or failed.
    pub position: usize,
    pub total: usize,
    pub fraction: Option<f32>,
}

type Media = (String, Option<Cover>, Option<Lyrics>);
type OfflineCovers = Vec<(String, Option<Cover>)>;
type Expansion = JoinHandle<anyhow::Result<(Vec<Track>, Format)>>;
struct CollectionChoice {
    title: String,
    tracks: Vec<Track>,
    more: Option<crate::source::BrowseEndpoint>,
    album: bool,
}
/// A song being downloaded right now.
struct Transfer {
    progress: local::Progress,
    job: JoinHandle<anyhow::Result<String>>,
}

#[derive(Default)]
pub(super) struct Downloads {
    collection: Option<CollectionChoice>,
    expanding: Option<Expansion>,
    failed: Vec<(Track, Format)>,
    completed: usize,
    skipped: usize,
    /// The queue. The first `active.len()` songs are the ones downloading.
    jobs: VecDeque<(Track, Format)>,
    /// Songs of the current batch that failed, kept apart from `failed`, which
    /// also holds earlier batches awaiting a retry.
    batch_failed: usize,
    /// Songs of the current session that are finished, whatever the outcome.
    /// Progress is measured against this and the queue, not per song.
    settled: usize,
    recent: VecDeque<Track>,
    /// Why each song in `failed` failed, by song ID.
    reasons: HashMap<String, String>,
    /// Holds the queue after the songs in progress. Those are allowed to
    /// finish because a partial transfer cannot be continued later.
    paused: bool,
    /// A stop was asked for, as opposed to skipping only the current song.
    stopping: bool,
    /// Song picked in the panel. Kept by ID because rows move as songs finish,
    /// and an action must never land on whichever song slid into the row.
    selected: Option<String>,
    store: saved_queue::Store,
    pacing: pacing::Pacing,
    budget: pacing::Budget,
    converter: converter::Converter,
    /// Songs to download at once, as set by the user.
    pub(super) parallel: u8,
    /// Last progress steps drawn, so only a visible change asks for a redraw.
    painted: u64,
    finished: Option<Instant>,
    /// In the order of `jobs`.
    active: Vec<Transfer>,
    removal: Option<JoinHandle<anyhow::Result<String>>>,
    scan: Option<JoinHandle<anyhow::Result<local::Library>>>,
    media: Option<JoinHandle<Media>>,
    offline_covers: Option<JoinHandle<OfflineCovers>>,
    pub(super) saved: HashMap<String, Entry>,
    pub(crate) bytes: u64,
    pub(super) chosen: Option<Track>,
}

impl Downloads {
    pub(super) fn new(parallel: u8) -> Self {
        Self { parallel, ..Self::default() }
    }

    /// Runs `work` for the first waiting song.
    fn start(&mut self, work: impl FnOnce(&local::Progress) -> anyhow::Result<String> + Send + 'static) {
        debug_assert!(self.active.len() < self.jobs.len());
        let progress = local::Progress::default();
        let shared = progress.clone();
        let job = std::thread::spawn(move || work(&shared));
        self.active.push(Transfer { progress, job });
    }

    fn cancel_transfers(&self) {
        for transfer in &self.active {
            transfer.progress.cancel();
        }
    }

    /// Changes whenever the header or panel would look different.
    fn paint_step(&self) -> u64 {
        let wait = self.retry_in().map_or(0, |wait| wait.as_secs().div_ceil(60) + 1);
        let wait = wait * 211 + self.converter.paint_step();
        self.active.iter().fold(wait, |step, transfer| {
            step * 211 + transfer.progress.fraction().map_or(0, |f| (f * 200.0) as u64 + 1)
        })
    }
}

impl App {
    pub(super) fn switch_download_folder(&mut self) {
        self.downloads.saved.clear();
        self.downloads.bytes = 0;
        self.downloads.offline_covers = None;
        self.art.downloaded.clear();
        if let Some(now) = self.now.as_mut() {
            now.downloaded = false;
        }
        self.scan_music();
    }

    pub(super) fn download_selection(&self) -> Option<Track> {
        let track = if self.view == View::Playing && self.now.as_ref()?.tab == Tab::UpNext {
            let now = self.now.as_ref()?;
            now.queue.get(now.cursor()).cloned()
        } else {
            self.selected_queue_track()
        };
        track.filter(|t| !t.id.starts_with("local:"))
    }

    pub(super) fn download_count(&self) -> usize {
        self.downloads
            .jobs
            .len()
            .saturating_sub(self.downloads.active.len())
            + usize::from(self.downloads.expanding.is_some())
    }
    pub(super) fn failed_download_count(&self) -> usize {
        self.downloads.failed.len()
    }

    pub(super) fn retry_failed_downloads(&mut self) {
        for (track, format) in std::mem::take(&mut self.downloads.failed) {
            self.enqueue_tracks(vec![track], format);
        }
    }

    pub(crate) fn has_download_activity(&self) -> bool {
        let d = &self.downloads;
        !d.jobs.is_empty()
            || d.expanding.is_some()
            || !d.failed.is_empty()
            || !d.recent.is_empty()
    }

    pub(crate) fn download_stoppable(&self) -> bool {
        !self.downloads.jobs.is_empty() || self.downloads.expanding.is_some()
    }

    pub(super) fn open_downloads(&mut self) {
        if self.overlay.is_open() {
            return;
        }
        self.menu = None;
        self.downloads.selected = None;
        self.overlay = super::Overlay::Downloads;
    }

    fn download_row_count(&self) -> usize {
        let d = &self.downloads;
        d.jobs.len() + d.failed.len() + d.recent.len()
    }

    /// Rows run in the order things happen: the current song, those waiting,
    /// then failures and saved songs, newest first.
    pub(crate) fn download_row(&self, index: usize) -> Option<DownloadRow<'_>> {
        let d = &self.downloads;
        if let Some((track, format)) = d.jobs.get(index) {
            let transfer = d.active.get(index);
            let state = if transfer.is_some() { DownloadState::Active } else { DownloadState::Waiting };
            let speed = transfer.and_then(|transfer| transfer.progress.speed());
            return Some(DownloadRow { track, format: Some(*format), state, speed });
        }
        let index = index - d.jobs.len();
        if let Some((track, format)) = d.failed.get(index) {
            return Some(DownloadRow { track, format: Some(*format), state: DownloadState::Failed, speed: None });
        }
        d.recent
            .get(index - d.failed.len())
            .map(|track| DownloadRow { track, format: None, state: DownloadState::Saved, speed: None })
    }

    fn selected_download(&self) -> Option<usize> {
        let id = self.downloads.selected.as_deref()?;
        (0..self.download_row_count())
            .find(|&index| self.download_row(index).is_some_and(|row| row.track.id == id))
    }

    pub(super) fn select_download(&mut self, index: usize) {
        let last = self.download_row_count().saturating_sub(1);
        self.downloads.selected = self.download_row(index.min(last)).map(|row| row.track.id.clone());
    }

    /// The first move picks the top row; later ones step from the picked song.
    pub(super) fn move_download_selection(&mut self, delta: isize) {
        let index = self
            .selected_download()
            .map_or(0, |index| index.saturating_add_signed(delta));
        self.select_download(index);
    }

    pub(crate) fn download_failure(&self, id: &str) -> Option<&str> {
        self.downloads.reasons.get(id).map(String::as_str)
    }

    /// Drops the picked song: skips it if it is downloading, takes it out of
    /// the queue if it is waiting, or dismisses it if it failed. A saved file
    /// is never deleted from here.
    pub(super) fn remove_selected_download(&mut self) {
        let Some(index) = self.selected_download() else {
            return;
        };
        let state = self.download_row(index).expect("the selected row exists").state;
        let d = &mut self.downloads;
        match state {
            DownloadState::Active => {
                // It leaves the queue once its process has really ended.
                d.active[index].progress.cancel();
                d.store.stale = true;
                return;
            }
            DownloadState::Waiting => {
                d.jobs.remove(index);
            }
            DownloadState::Failed => {
                let (track, _) = d.failed.remove(index - d.jobs.len());
                d.reasons.remove(&track.id);
            }
            DownloadState::Saved => return,
        }
        d.store.stale = true;
        // Stay on the row, unless that would jump into a different kind of song.
        let same_kind = |app: &App, index: usize| {
            app.download_row(index).is_some_and(|row| row.state == state)
        };
        if same_kind(self, index) {
            self.select_download(index);
        } else if index > 0 && same_kind(self, index - 1) {
            self.select_download(index - 1);
        } else {
            self.downloads.selected = None;
        }
    }

    /// Moves the picked waiting song to the front, behind those in progress.
    pub(super) fn download_selected_next(&mut self) {
        self.move_waiting_download(|_, first, _| first);
    }

    /// Moves the picked waiting song one place up or down the queue.
    pub(super) fn shift_selected_download(&mut self, down: bool) {
        self.move_waiting_download(|index, first, last| {
            if down { (index + 1).min(last) } else { index.saturating_sub(1).max(first) }
        });
    }

    fn move_waiting_download(&mut self, target: impl Fn(usize, usize, usize) -> usize) {
        let Some(index) = self.selected_download() else {
            return;
        };
        let d = &mut self.downloads;
        let first = d.active.len();
        if index < first || index >= d.jobs.len() {
            return;
        }
        let to = target(index, first, d.jobs.len() - 1);
        if let Some(job) = d.jobs.remove(index) {
            d.jobs.insert(to, job);
            d.store.stale = true;
        }
    }

    /// Queues the picked failed song again, leaving other failures alone.
    pub(super) fn retry_selected_download(&mut self) {
        let Some(index) = self.selected_download() else {
            return;
        };
        let d = &mut self.downloads;
        let Some(at) = index.checked_sub(d.jobs.len()).filter(|at| *at < d.failed.len()) else {
            return;
        };
        let (track, format) = d.failed.remove(at);
        self.enqueue_tracks(vec![track], format);
    }

    #[cfg(test)]
    pub(crate) fn downloads_paused(&self) -> bool {
        self.downloads.paused
    }

    /// Label for what [`Self::toggle_download_pause`] would do.
    pub(super) fn download_pause_label(&self) -> &'static str {
        if self.downloads.paused && self.downloads.converter.wanted() {
            "Install FFmpeg and resume"
        } else if self.downloads.paused {
            "Resume downloads"
        } else if self.downloads.retry_in().is_some() {
            "Try downloading now"
        } else {
            "Pause downloads"
        }
    }

    /// How much of the whole session is done: finished songs plus the share of
    /// the songs in flight, out of everything queued since the session began.
    fn session_fraction(&self) -> f32 {
        let d = &self.downloads;
        let total = d.settled + d.jobs.len();
        if total == 0 {
            return 0.0;
        }
        let current: f32 = d.active.iter().filter_map(|t| t.progress.fraction()).sum();
        ((d.settled as f32 + current) / total as f32).clamp(0.0, 1.0)
    }

    pub(crate) fn download_badge(&self) -> Option<DownloadBadge> {
        let d = &self.downloads;
        let total = d.settled + d.jobs.len();
        if !d.jobs.is_empty() || d.expanding.is_some() {
            return Some(DownloadBadge {
                tone: if !d.active.is_empty() {
                    BadgeTone::Active
                } else if d.paused {
                    BadgeTone::Paused
                } else if d.retry_in().is_some() {
                    BadgeTone::Waiting
                } else {
                    BadgeTone::Active
                },
                position: (d.settled + 1).min(total.max(1)),
                total,
                fraction: Some(self.session_fraction()),
            });
        }
        if !d.failed.is_empty() {
            return Some(DownloadBadge {
                tone: BadgeTone::Failed,
                position: d.failed.len(),
                total,
                fraction: None,
            });
        }
        d.finished
            .filter(|at| at.elapsed() < FINISHED_BADGE && d.completed > 0)
            .map(|_| DownloadBadge {
                tone: BadgeTone::Done,
                position: d.completed,
                total,
                fraction: None,
            })
    }

    pub(crate) fn download_snapshot(&self) -> DownloadSnapshot {
        let d = &self.downloads;
        DownloadSnapshot {
            rows: self.download_row_count(),
            selected: self.selected_download(),
            active: d.active.len(),
            waiting: d.jobs.len() - d.active.len(),
            failed: d.failed.len(),
            done: d.settled,
            total: d.settled + d.jobs.len(),
            fraction: self.session_fraction(),
            time_left: d.time_left(),
            reading_playlist: d.expanding.is_some(),
            paused: d.paused,
            waiting_out: d.retry_in().is_some(),
            notice: d.notice(),
            parallel: d.parallel.clamp(1, pacing::MAX_PARALLEL),
        }
    }

    /// Ends the whole session: drops every pending song and kills the transfer
    /// in progress. The interrupted songs are not reported as failures.
    pub(super) fn stop_downloads(&mut self) {
        let d = &mut self.downloads;
        d.expanding = None;
        d.converter.cancel();
        d.jobs.truncate(d.active.len());
        d.store.stale = true;
        self.status = if !d.active.is_empty() {
            d.cancel_transfers();
            d.stopping = true;
            "Stopping downloads…".into()
        } else {
            "Downloads stopped".into()
        };
    }

    /// Queues real videos, for tests that are asked to use the network.
    #[cfg(test)]
    pub(crate) fn queue_real_downloads(&mut self, yt: crate::source::youtube::YouTube, ids: &[&str]) {
        self.source.downloader = yt;
        let first = self.results[0].clone();
        let tracks = ids.iter().map(|id| Track { id: (*id).into(), title: String::new(), duration: None, ..first.clone() });
        self.enqueue_tracks(tracks.collect(), Format::M4a);
    }

    #[cfg(test)]
    pub(crate) fn queue_test_downloads(&mut self, count: usize) {
        let first = self.results[0].clone();
        for i in 0..count {
            let track = Track { id: format!("queued-{i}"), title: format!("Queued {i}"), ..first.clone() };
            self.downloads.jobs.push_back((track, Format::M4a));
        }
        self.downloads.store.stale = true;
    }

    /// Ends the current transfer when MTUI closes and gives it a moment to
    /// delete its partial file. Tagging cannot be interrupted, so it is not
    /// waited for beyond that.
    pub(super) fn end_download_for_exit(&mut self) {
        // Before cancelling, so the interrupted song is kept for next time.
        self.save_downloads(true);
        self.downloads.cancel_transfers();
        let install = self.downloads.converter.cancel();
        let deadline = Instant::now() + Duration::from_secs(2);
        let wait = |ended: &dyn Fn() -> bool| {
            while !ended() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        for transfer in self.downloads.active.drain(..) {
            wait(&|| transfer.job.is_finished());
        }
        if let Some(job) = install {
            wait(&|| job.is_finished());
        }
    }

    pub(super) fn cancel_downloads(&mut self) {
        let d = &mut self.downloads;
        d.expanding = None;
        d.converter.cancel();
        d.jobs.truncate(d.active.len());
        d.store.stale = true;
        self.status = "Cancelled pending downloads".into();
    }
    pub(super) fn download_collection(&mut self) {
        if self.view != View::Tracks || self.page_loading() || self.results.is_empty() {
            return;
        }
        let Some(details) = &self.collection else {
            return;
        };
        if self.downloads.expanding.is_some() {
            self.status = "Reading a playlist…".into();
            return;
        }
        if details.truncated && self.browsing_endpoint.is_none() {
            self.status = "Cannot load the entire playlist".into();
            return;
        }
        self.downloads.chosen = None;
        self.downloads.collection = Some(CollectionChoice {
            title: details.title.clone(),
            tracks: self.results.clone(),
            more: if details.truncated {
                self.browsing_endpoint.clone()
            } else {
                None
            },
            album: self
                .browsing_endpoint
                .as_ref()
                .is_some_and(|e| e.browse_id.starts_with("MPRE")),
        });
        self.open_menu(MenuPage::Format);
    }

    pub(super) fn download_playing(&mut self) {
        if let Some(now) = &self.now {
            let t = Track {
                id: now.video_id.clone(),
                title: now.title.clone(),
                uploader: now.artist.clone(),
                album: now.album.clone(),
                duration: now.duration,
                artist_ref: now.artist_ref.clone(),
                additional_artists: now.additional_artists.clone(),
            };
            self.download(t);
        }
    }
    pub(super) fn download(&mut self, track: Track) {
        if track.id.starts_with("local:") {
            self.status = "Already offline".into();
            return;
        }
        if self.downloads.jobs.iter().any(|(t, _)| t.id == track.id) {
            self.status = "Already queued".into();
            return;
        }
        let saved = self.downloads.saved.contains_key(&track.id);
        self.downloads.collection = None;
        self.downloads.chosen = Some(track);
        self.open_menu(if saved {
            MenuPage::ManageDownload
        } else {
            MenuPage::Format
        });
    }

    pub(super) fn download_items(&self, manage: bool) -> Vec<MenuItem> {
        let (title, section) = if let Some(list) = &self.downloads.collection {
            (
                if list.more.is_some() {
                    format!("{} · All songs", list.title)
                } else {
                    format!("{} · {} songs", list.title, list.tracks.len())
                },
                "Collection",
            )
        } else if let Some(t) = &self.downloads.chosen {
            (t.title.clone(), "Song")
        } else {
            return vec![];
        };
        let mut items = vec![MenuItem::action(
            title,
            None,
            false,
            Some(section),
            MenuAction::Dismiss,
        )];
        if manage {
            if let Some(e) = self
                .downloads
                .chosen
                .as_ref()
                .and_then(|t| self.downloads.saved.get(&t.id))
            {
                let fmt = e
                    .path
                    .extension()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_uppercase();
                items.push(MenuItem::action(
                    format!("Downloaded · {fmt} · {:.1} MB", e.bytes as f64 / 1e6),
                    None,
                    false,
                    None,
                    MenuAction::Dismiss,
                ));
                items.push(MenuItem::action(
                    "Close",
                    None,
                    true,
                    None,
                    MenuAction::Dismiss,
                ));
                items.push(MenuItem::action(
                    if e.managed {
                        "Remove download"
                    } else {
                        "Unverified file · remove manually"
                    },
                    None,
                    e.managed && self.downloads.removal.is_none(),
                    None,
                    MenuAction::RemoveDownload,
                ));
            }
        } else {
            for (fmt, label) in [
                (Format::M4a, "M4A · Original AAC"),
                (Format::Mp3, "MP3 · 320 kbps"),
                (Format::Flac, "FLAC · Converted from AAC"),
            ] {
                items.push(MenuItem::action(
                    label,
                    None,
                    true,
                    None,
                    MenuAction::StartDownload(fmt),
                ));
            }
        }
        items
    }

    pub(super) fn start_download(&mut self, format: Format) {
        if self.offer_converter(format) {
            return;
        }
        if let Some(mut list) = self.downloads.collection.take() {
            if let Some(endpoint) = list.more {
                self.status = "Reading all playlist pages…".into();
                self.downloads.expanding = Some(std::thread::spawn(move || {
                    let mut tracks =
                        crate::source::catalog::collection::download_tracks(&endpoint)?;
                    if list.album {
                        for t in &mut tracks {
                            t.album.get_or_insert_with(|| list.title.clone());
                        }
                    }
                    Ok((tracks, format))
                }));
                return;
            }
            if list.album {
                for t in &mut list.tracks {
                    t.album.get_or_insert_with(|| list.title.clone());
                }
            }
            self.enqueue_tracks(list.tracks, format);
        } else if let Some(t) = self.downloads.chosen.take() {
            self.enqueue_tracks(vec![t], format);
        }
        // Straight from the user's own click, so it cannot interrupt typing.
        if self.downloads.paused && self.downloads.notice().is_some() {
            self.open_downloads();
        }
    }
    fn enqueue_tracks(&mut self, tracks: Vec<Track>, format: Format) {
        let d = &mut self.downloads;
        if d.jobs.is_empty() {
            d.skipped = 0;
            d.completed = 0;
            d.batch_failed = 0;
            d.settled = 0;
        }
        d.store.stale = true;
        let mut ids: std::collections::HashSet<_> =
            d.jobs.iter().map(|(t, _)| t.id.clone()).collect();
        for t in tracks {
            if t.id.starts_with("local:")
                || d.saved.contains_key(&t.id)
                || !ids.insert(t.id.clone())
            {
                d.skipped += 1;
                continue;
            }
            d.failed.retain(|(failed, _)| failed.id != t.id);
            d.reasons.remove(&t.id);
            d.recent.retain(|saved| saved.id != t.id);
            d.jobs.push_back((t, format));
        }
        let short = !d.jobs.is_empty() && d.check_space();
        self.status = if d.jobs.is_empty() {
            "All songs already downloaded".into()
        } else {
            let paused = if short {
                " · Low disk space, see Downloads in Menu"
            } else if d.paused {
                " · Paused, resume from Menu"
            } else if d.retry_in().is_some() {
                " · Waiting for YouTube"
            } else if d.converter.installing() {
                " · Installing FFmpeg"
            } else {
                ""
            };
            format!("{} queued · {} skipped{paused}", d.jobs.len(), d.skipped)
        };
    }

    pub(super) fn remove_download(&mut self) {
        let Some(track) = self.downloads.chosen.take() else {
            return;
        };
        if self.downloads.removal.is_some() {
            return;
        }
        if let Some(entry) = self.downloads.saved.get(&track.id).cloned() {
            self.status = "Removing download…".into();
            self.downloads.removal = Some(std::thread::spawn(move || local::remove(&entry)));
        }
    }

    pub(crate) fn saved_song(&self, id: &str) -> Option<&Entry> {
        self.downloads.saved.get(id)
    }

    pub(crate) fn download_size(&self) -> u64 {
        self.downloads.bytes
    }
    pub(crate) fn scanning_music(&self) -> bool {
        self.downloads.scan.is_some()
    }
    pub(super) fn scan_music(&mut self) {
        if self.view == View::ListeningHistory && self.listening_history.local {
            self.listening_history.error = None;
        }
        self.downloads.scan = Some(std::thread::spawn(local::scan));
    }

    pub(crate) fn want_offline_covers(&mut self, keys: Vec<String>) {
        self.source.visible_art(std::iter::empty());
        if self.downloads.offline_covers.is_some() {
            return;
        }
        let keys = self.art.want_visible(keys.iter().map(String::as_str));
        let files: Vec<_> = keys
            .into_iter()
            .filter_map(|id| {
                let path = self.saved_song(&id)?.path.clone();
                Some((id, path))
            })
            .collect();
        if !files.is_empty() {
            let edge = self.art.edge();
            self.downloads.offline_covers = Some(std::thread::spawn(move || {
                files
                    .into_iter()
                    .map(|(id, path)| {
                        let cover = local::read_media(&path, edge).0;
                        (id, cover)
                    })
                    .collect()
            }));
        }
    }

    pub(super) fn load_saved_media(&mut self, id: String) {
        let Some(entry) = self.downloads.saved.get(&id) else {
            return;
        };
        let path = entry.path.clone();
        let edge = self.cover_edge();
        self.downloads.media = Some(std::thread::spawn(move || {
            let (art, lyrics) = local::read_media(&path, edge);
            (id, art, lyrics)
        }));
    }

    pub(crate) fn poll_downloads(&mut self) -> bool {
        self.save_downloads(false);
        let mut changed = false;
        if self
            .downloads
            .offline_covers
            .as_ref()
            .is_some_and(|job| job.is_finished())
        {
            if let Ok(covers) = self.downloads.offline_covers.take().unwrap().join() {
                for (id, cover) in covers {
                    self.art.store(id, cover);
                }
            }
            changed = true;
        }
        if self
            .downloads
            .expanding
            .as_ref()
            .is_some_and(|job| job.is_finished())
        {
            match self.downloads.expanding.take().unwrap().join() {
                Ok(Ok((tracks, fmt))) => self.enqueue_tracks(tracks, fmt),
                Ok(Err(error)) => {
                    crate::runtime::diagnostics::error("download", &format!("{error:#}"));
                    self.status = format!("Could not load the full playlist · {error}");
                }
                Err(_) => self.status = "Playlist download interrupted".into(),
            }
            changed = true;
        }
        if self
            .downloads
            .media
            .as_ref()
            .is_some_and(|j| j.is_finished())
            && let Ok((id, art, lyrics)) = self.downloads.media.take().unwrap().join()
            && let Some(now) = self
                .now
                .as_mut()
                .filter(|n| n.video_id == id && n.from_disk)
        {
            now.lyrics = lyrics
                .map(Panel::Ready)
                .unwrap_or_else(|| Panel::Empty("No offline lyrics".into()));
            self.cover = art;
            self.invalidate_artwork(super::ImageSource::Playing);
            changed = true;
        }
        if self
            .downloads
            .scan
            .as_ref()
            .is_some_and(|job| job.is_finished())
        {
            changed = true;
            let result = self
                .downloads
                .scan
                .take()
                .unwrap()
                .join()
                .map_err(|_| "Scan failed".to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
            let rows = result.map(|lib| {
                self.downloads.saved = lib.saved;
                self.downloads.bytes = lib.bytes;
                self.art.downloaded = self.downloads.saved.keys().cloned().collect();
                if let Some(n) = self.now.as_mut() {
                    n.downloaded = self.downloads.saved.contains_key(&n.video_id);
                }
                lib.rows
            });
            if self.view == View::ListeningHistory && self.listening_history.local {
                self.apply_listening_history(rows);
            }
        }
        let d = &mut self.downloads;
        if d.removal.as_ref().is_some_and(|job| job.is_finished()) {
            self.status = match d.removal.take().unwrap().join() {
                Ok(Ok(message)) => message,
                Ok(Err(error)) => format!("{error:#}"),
                Err(_) => "Removal interrupted".into(),
            };
            self.scan_music();
            return true;
        }
        if let Some(index) = d.active.iter().position(|transfer| transfer.job.is_finished()) {
            let transfer = d.active.remove(index);
            let (track, format) = d
                .jobs
                .remove(index)
                .expect("active download has a queue entry");
            let result = transfer
                .job
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Download interrupted")));
            let stopped = result.is_err() && transfer.progress.cancelled();
            let stopping = d.stopping;
            d.stopping &= d.active.iter().any(|transfer| transfer.progress.cancelled());
            if !stopped
                && let Err(error) = &result
                && let Some(status) = d.hold_song(&track, format, error)
            {
                self.status = status;
                d.store.stale = true;
                return true;
            }
            d.settled += 1;
            d.store.stale = true;
            let failed = result.is_err() && !stopped;
            if !failed && d.selected.as_ref() == Some(&track.id) {
                // The highlight does not chase a finished song down the list.
                d.selected = None;
            }
            self.status = match result {
                Err(_) if stopped && stopping => "Downloads stopped".to_owned(),
                Err(_) if stopped => format!("Skipped {}", track.title),
                Ok(message) => {
                    if message == "Already downloaded" {
                        d.skipped += 1;
                        d.budget.refund();
                    } else {
                        d.completed += 1;
                        d.song_succeeded(&track);
                        d.recent.push_front(track.clone());
                        d.recent.truncate(RECENT_SAVED);
                    }
                    d.finished = Some(Instant::now());
                    message
                }
                Err(error) => {
                    crate::runtime::diagnostics::error(
                        "download",
                        &format!("{} ({}) {format:?}: {error:#}", track.title, track.id),
                    );
                    let message = format!("{} · {error:#}", track.title);
                    d.reasons.insert(track.id.clone(), format!("{error:#}"));
                    d.failed.push((track, format));
                    d.batch_failed += 1;
                    message
                }
            };
            if !stopped && d.jobs.is_empty() && d.failed.len() + d.completed + d.skipped > 1 {
                self.status = format!(
                    "{} saved · {} skipped · {} failed{}",
                    d.completed,
                    d.skipped,
                    d.failed.len(),
                    if d.failed.is_empty() {
                        ""
                    } else {
                        " · Retry from Menu"
                    }
                );
            }
            if !failed {
                self.scan_music();
            }
            return true;
        }
        if let Some(status) = d.poll_converter() {
            self.status = status;
            changed = true;
        }
        changed |= d.tick_pacing();
        let step = d.paint_step();
        if step != d.painted {
            d.painted = step;
            changed = true;
        }
        // A pause belongs to the queue it was asked for, so it must not hold up
        // whatever is queued after that one has emptied.
        if d.paused && d.jobs.is_empty() && d.expanding.is_none() {
            d.paused = false;
            changed = true;
        }
        while !d.paused
            && d.retry_in().is_none()
            && d.active.len() < d.limit()
            && d.budget.allows_a_song()
        {
            let Some((track, format)) = d.jobs.get(d.active.len()).cloned() else {
                break;
            };
            if d.converter.holds(format) {
                if !d.converter.installing() {
                    d.want_converter();
                    self.status = "MP3 and FLAC need FFmpeg · See Downloads in Menu".into();
                    changed = true;
                }
                break;
            }
            // Progress lives in the header badge and the Downloads panel.
            self.status.clear();
            let yt = self.source.downloader.clone();
            d.budget.spend();
            d.start(move |progress| local::download(&yt, track, format, progress));
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_download_can_be_requeued_in_its_original_format() {
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        let track = app.results[0].clone();
        app.downloads.jobs.push_back((track.clone(), Format::Flac));
        app.downloads.start(|_| Err(anyhow::anyhow!("HTTP 503")));
        while !app.downloads.active[0].job.is_finished() {
            std::thread::yield_now();
        }
        assert!(app.poll_downloads());
        assert!(app.status.contains("HTTP 503"));
        assert_eq!(app.failed_download_count(), 1);
        app.retry_failed_downloads();
        assert_eq!(app.failed_download_count(), 0);
        let (queued, format) = app.downloads.jobs.front().unwrap();
        assert_eq!(queued.id, track.id);
        assert_eq!(*format, Format::Flac);
    }

    fn queue(app: &mut App, count: usize) {
        app.queue_test_downloads(count);
    }

    #[test]
    fn badge_follows_the_queue_and_the_active_transfer() {
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        assert!(app.download_badge().is_none());
        assert!(!app.has_download_activity());

        queue(&mut app, 3);
        app.downloads.settled = 1;
        run_until_cancelled(&mut app);
        app.downloads.active[0].progress.set(0.4, 2_000_000);
        let badge = app.download_badge().unwrap();
        assert_eq!(badge.tone, BadgeTone::Active);
        assert_eq!((badge.position, badge.total), (2, 4));
        // One song of four is done and the next is 40% through: the badge
        // reports the session, not the current song.
        assert!((badge.fraction.unwrap() - 0.35).abs() < 1e-6);

        let snap = app.download_snapshot();
        assert_eq!(snap.active, 1);
        assert_eq!(app.download_row(0).unwrap().speed, Some(2_000_000));
        assert_eq!(snap.waiting, 2);
        assert_eq!((snap.done, snap.total), (1, 4));
        assert!((snap.fraction - 0.35).abs() < 1e-6);
    }

    #[test]
    fn badge_reports_failures_until_they_are_retried_then_a_short_done_notice() {
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        let track = app.results[0].clone();
        app.downloads.failed.push((track, Format::M4a));
        let badge = app.download_badge().unwrap();
        assert_eq!((badge.tone, badge.position), (BadgeTone::Failed, 1));
        app.retry_failed_downloads();
        assert_eq!(app.download_badge().unwrap().tone, BadgeTone::Active);

        app.downloads.jobs.clear();
        app.downloads.completed = 2;
        app.downloads.finished = Some(Instant::now());
        let badge = app.download_badge().unwrap();
        assert_eq!((badge.tone, badge.position), (BadgeTone::Done, 2));
        app.downloads.finished = Some(Instant::now() - FINISHED_BADGE - Duration::from_secs(1));
        assert!(app.download_badge().is_none());
    }

    #[test]
    fn panel_keys_cancel_pending_songs_without_touching_the_active_one() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        queue(&mut app, 3);
        run_until_cancelled(&mut app);
        app.open_downloads();
        assert!(matches!(app.overlay, crate::app::Overlay::Downloads));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)).unwrap();
        assert_eq!(app.downloads.jobs.len(), 1, "the transfer in progress stays queued");
        assert!(matches!(app.overlay, crate::app::Overlay::Downloads));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)).unwrap();
        assert!(!app.overlay.is_open());
    }

    #[test]
    fn stopping_ends_the_transfer_in_progress_without_calling_it_a_failure() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        queue(&mut app, 3);
        assert!(app.download_stoppable());
        run_until_cancelled(&mut app);
        let progress = app.downloads.active[0].progress.clone();
        app.open_downloads();
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE)).unwrap();
        assert!(progress.cancelled());
        assert_eq!(app.downloads.jobs.len(), 1, "pending songs are dropped at once");
        while !app.downloads.active[0].job.is_finished() {
            std::thread::yield_now();
        }
        assert!(app.poll_downloads());
        assert!(app.downloads.jobs.is_empty() && app.downloads.active.is_empty());
        assert_eq!(app.failed_download_count(), 0, "a stopped song is not offered for retry");
        assert_eq!(app.status, "Downloads stopped");
        assert!(!app.download_stoppable());
    }

    fn press(app: &mut App, code: crossterm::event::KeyCode, modifiers: crossterm::event::KeyModifiers) {
        app.handle_key(crossterm::event::KeyEvent::new(code, modifiers)).unwrap();
    }

    fn ids(app: &App) -> Vec<String> {
        app.downloads.jobs.iter().map(|(t, _)| t.id.clone()).collect()
    }

    /// A transfer that ends only when asked to, like a killed yt-dlp.
    fn run_until_cancelled(app: &mut App) {
        app.downloads.start(|progress| {
            while !progress.cancelled() {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(anyhow::anyhow!("Download stopped"))
        });
    }

    fn settle(app: &mut App) {
        while !app.downloads.active[0].job.is_finished() {
            std::thread::yield_now();
        }
        assert!(app.poll_downloads());
    }

    #[test]
    fn panel_keys_reorder_and_remove_only_the_picked_waiting_song() {
        use crossterm::event::{KeyCode::*, KeyModifiers};
        const NONE: KeyModifiers = KeyModifiers::NONE;
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        queue(&mut app, 4);
        run_until_cancelled(&mut app);
        app.open_downloads();
        press(&mut app, Char('x'), NONE);
        assert_eq!(ids(&app).len(), 4, "nothing is removed before a song is picked");
        assert!(!app.downloads.active[0].progress.cancelled());

        press(&mut app, End, NONE);
        press(&mut app, Char('t'), NONE);
        assert_eq!(ids(&app), ["queued-0", "queued-3", "queued-1", "queued-2"]);
        press(&mut app, Up, KeyModifiers::ALT);
        assert_eq!(ids(&app)[0], "queued-0", "nothing moves ahead of the current song");
        press(&mut app, Down, KeyModifiers::ALT);
        assert_eq!(ids(&app), ["queued-0", "queued-1", "queued-3", "queued-2"]);
        press(&mut app, Char('x'), NONE);
        assert_eq!(ids(&app), ["queued-0", "queued-1", "queued-2"]);
        assert_eq!(app.downloads.selected.as_deref(), Some("queued-2"));
        press(&mut app, Delete, NONE);
        press(&mut app, Delete, NONE);
        press(&mut app, Delete, NONE);
        assert_eq!(ids(&app), ["queued-0"]);
        assert!(!app.downloads.active[0].progress.cancelled(), "repeated removal stops before the current song");
        app.downloads.active[0].progress.cancel();
    }

    #[test]
    fn the_picked_song_stays_picked_when_the_queue_moves_on() {
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        queue(&mut app, 3);
        app.downloads.start(|_| Ok("Saved".into()));
        app.select_download(2);
        settle(&mut app);
        assert_eq!(app.selected_download(), Some(1));
        app.remove_selected_download();
        assert_eq!(ids(&app), ["queued-1"]);
    }

    #[test]
    fn skipping_the_current_song_keeps_the_rest_of_the_queue() {
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        queue(&mut app, 3);
        run_until_cancelled(&mut app);
        app.select_download(0);
        app.remove_selected_download();
        settle(&mut app);
        assert_eq!(ids(&app), ["queued-1", "queued-2"]);
        assert!(app.status.starts_with("Skipped"));
        assert_eq!(app.failed_download_count(), 0);
        assert_eq!(app.downloads.selected, None);
    }

    #[test]
    fn pausing_holds_the_queue_and_never_outlives_it() {
        use crossterm::event::{KeyCode::Char, KeyModifiers};
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        app.open_downloads();
        press(&mut app, Char('p'), KeyModifiers::NONE);
        assert!(!app.downloads_paused(), "there is nothing to pause");
        queue(&mut app, 2);
        app.downloads.start(|_| Ok("Saved".into()));
        press(&mut app, Char('p'), KeyModifiers::NONE);
        assert_eq!(app.download_badge().unwrap().tone, BadgeTone::Active, "the current song finishes");
        settle(&mut app);
        app.poll_downloads();
        assert!(app.downloads.active.is_empty());
        assert_eq!(ids(&app), ["queued-1"]);
        assert_eq!(app.download_badge().unwrap().tone, BadgeTone::Paused);
        app.stop_downloads();
        app.poll_downloads();
        assert!(!app.downloads_paused());
        assert_eq!(app.status, "Downloads stopped");
    }

    #[test]
    fn songs_downloading_together_finish_in_any_order() {
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        queue(&mut app, 5);
        run_until_cancelled(&mut app);
        run_until_cancelled(&mut app);
        app.downloads.active[0].progress.set(0.5, 1);
        app.downloads.active[1].progress.set(0.25, 1);
        assert!((app.download_badge().unwrap().fraction.unwrap() - 0.15).abs() < 1e-6);
        // Moving a waiting song stays behind both.
        app.select_download(4);
        app.download_selected_next();
        assert_eq!(ids(&app)[..3], ["queued-0", "queued-1", "queued-4"]);
        app.select_download(1);
        app.remove_selected_download();
        assert!(!app.downloads.active[0].progress.cancelled());
        while !app.downloads.active[1].job.is_finished() {
            std::thread::yield_now();
        }
        assert!(app.poll_downloads());
        assert_eq!(ids(&app), ["queued-0", "queued-4", "queued-2", "queued-3"]);
        assert_eq!(app.downloads.active[0].progress.fraction(), Some(0.5), "the other song goes on");
        run_until_cancelled(&mut app);
        app.stop_downloads();
        assert_eq!(ids(&app), ["queued-0", "queued-4"]);
        for _ in 0..2 {
            settle(&mut app);
            assert_eq!(app.status, "Downloads stopped");
        }
        assert!(app.downloads.jobs.is_empty() && app.failed_download_count() == 0);
    }

    #[test]
    fn the_queue_fills_every_free_place() {
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        queue(&mut app, 5);
        // The ids are not real videos, so these end without using the network.
        app.poll_downloads();
        assert_eq!(app.downloads.active.len(), 2);
    }

    #[test]
    fn closing_mtui_ends_the_transfer_in_progress() {
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        queue(&mut app, 2);
        run_until_cancelled(&mut app);
        let progress = app.downloads.active[0].progress.clone();
        drop(app);
        assert!(progress.cancelled());
    }

    #[test]
    fn one_failed_song_can_be_retried_or_dismissed_on_its_own() {
        use crossterm::event::{KeyCode::*, KeyModifiers};
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        queue(&mut app, 3);
        app.downloads.paused = true;
        for _ in 0..2 {
            app.downloads.start(|_| Err(anyhow::anyhow!("Private video")));
            settle(&mut app);
        }
        assert_eq!(app.download_failure("queued-0"), Some("Private video"));
        app.open_downloads();
        app.select_download(1);
        press(&mut app, Enter, KeyModifiers::NONE);
        assert_eq!(ids(&app), ["queued-2", "queued-0"]);
        assert_eq!(app.failed_download_count(), 1);
        assert_eq!(app.download_failure("queued-0"), None);
        assert!(app.overlay.is_open());
        press(&mut app, End, KeyModifiers::NONE);
        press(&mut app, Char('x'), KeyModifiers::NONE);
        assert_eq!(app.failed_download_count(), 0);
        assert_eq!(app.download_failure("queued-1"), None);
    }

    #[test]
    fn download_status_no_longer_logs_into_the_bottom_bar() {
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        queue(&mut app, 1);
        app.status = "stale".into();
        app.poll_downloads();
        assert!(!app.status.contains("Downloading"));
        assert!(app.status.is_empty());
    }

    #[test]
    fn collection_pages_keep_global_indices_and_download_the_whole_album() {
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        app.collection = Some(crate::source::catalog::collection::Details {
            title: "Test".into(),
            ..Default::default()
        });
        app.browsing_endpoint = Some(crate::source::BrowseEndpoint::new("MPREtest"));
        let first = app.results[0].clone();
        app.results = (0..200)
            .map(|i| Track {
                id: format!("song-{i}"),
                ..first.clone()
            })
            .collect();
        app.turn_collection_page(true);
        assert_eq!(app.selected, 0);
        app.results.push(first.clone());
        app.turn_collection_page(true);
        app.clamp_scroll(20);
        assert_eq!((app.selected, app.offset), (200, 200));
        app.turn_collection_page(false);
        assert_eq!((app.selected, app.offset), (0, 0));
        app.results.push(Track {
            id: "last".into(),
            ..first.clone()
        });
        app.turn_collection_page(true);
        app.downloads.saved.insert(
            first.id.clone(),
            Entry {
                key: "test".into(),
                bytes: 1,
                path: Default::default(),
                managed: true,
                track: first,
            },
        );
        app.download_collection();
        app.start_download(Format::Mp3);
        assert_eq!(app.downloads.jobs.len(), 200);
        assert_eq!(app.downloads.jobs.back().unwrap().0.id, "last");
        assert!(
            app.downloads
                .jobs
                .iter()
                .all(|(t, f)| *f == Format::Mp3 && t.album.as_deref() == Some("Test"))
        );
        app.cancel_downloads();
        assert!(app.downloads.jobs.is_empty());
    }
}
