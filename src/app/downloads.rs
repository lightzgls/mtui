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
};

type Media = (String, Option<Cover>, Option<Lyrics>);
type OfflineCovers = Vec<(String, Option<Cover>)>;
type Expansion = JoinHandle<anyhow::Result<(Vec<Track>, Format)>>;
struct CollectionChoice {
    title: String,
    tracks: Vec<Track>,
    more: Option<crate::source::BrowseEndpoint>,
    album: bool,
}
#[derive(Default)]
pub(super) struct Downloads {
    collection: Option<CollectionChoice>,
    expanding: Option<Expansion>,
    failed: Vec<(Track, Format)>,
    completed: usize,
    skipped: usize,
    jobs: VecDeque<(Track, Format)>,
    active: Option<JoinHandle<anyhow::Result<String>>>,
    removal: Option<JoinHandle<anyhow::Result<String>>>,
    scan: Option<JoinHandle<anyhow::Result<local::Library>>>,
    media: Option<JoinHandle<Media>>,
    offline_covers: Option<JoinHandle<OfflineCovers>>,
    pub(super) saved: HashMap<String, Entry>,
    pub(crate) bytes: u64,
    pub(super) chosen: Option<Track>,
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
            .saturating_sub(usize::from(self.downloads.active.is_some()))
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

    pub(super) fn cancel_downloads(&mut self) {
        let d = &mut self.downloads;
        d.expanding = None;
        d.jobs.truncate(usize::from(d.active.is_some()));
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
                    "Keep download",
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
    }
    fn enqueue_tracks(&mut self, tracks: Vec<Track>, format: Format) {
        let d = &mut self.downloads;
        if d.jobs.is_empty() {
            d.skipped = 0;
            d.completed = 0;
        }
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
            d.jobs.push_back((t, format));
        }
        self.status = if d.jobs.is_empty() {
            "All songs already downloaded".into()
        } else {
            format!("{} queued · {} skipped", d.jobs.len(), d.skipped)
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

    pub(super) fn poll_downloads(&mut self) -> bool {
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
        if d.active.as_ref().is_some_and(|job| job.is_finished()) {
            let (track, format) = d
                .jobs
                .pop_front()
                .expect("active download has a queue entry");
            let result = d
                .active
                .take()
                .unwrap()
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Download interrupted")));
            let failed = result.is_err();
            self.status = match result {
                Ok(message) => {
                    if message == "Already downloaded" {
                        d.skipped += 1;
                    } else {
                        d.completed += 1;
                    }
                    message
                }
                Err(error) => {
                    crate::runtime::diagnostics::error(
                        "download",
                        &format!("{} ({}) {format:?}: {error:#}", track.title, track.id),
                    );
                    let message = format!("{} · {error:#}", track.title);
                    d.failed.push((track, format));
                    message
                }
            };
            if d.jobs.is_empty() && d.failed.len() + d.completed + d.skipped > 1 {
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
        if d.active.is_none()
            && let Some((track, format)) = d.jobs.front().cloned()
        {
            self.status = format!("Downloading · {} left · {}", d.jobs.len(), track.title);
            let yt = self.source.downloader.clone();
            d.active = Some(std::thread::spawn(move || {
                local::download(&yt, track, format)
            }));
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
        app.downloads.active = Some(std::thread::spawn(|| Err(anyhow::anyhow!("HTTP 503"))));
        while !app.downloads.active.as_ref().unwrap().is_finished() {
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
