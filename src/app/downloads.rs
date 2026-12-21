use super::{App, Panel, View};
use crate::source::{cover::Cover, local::{self, Entry}, youtube::watch::Lyrics};
use std::{collections::HashMap, thread::JoinHandle};

type Media = (String, Option<Cover>, Option<Lyrics>);
type OfflineCovers = Vec<(String, Option<Cover>)>;
#[derive(Default)]
pub(super) struct Downloads {
    scan: Option<JoinHandle<anyhow::Result<local::Library>>>,
    media: Option<JoinHandle<Media>>,
    offline_covers: Option<JoinHandle<OfflineCovers>>,
    pub(super) saved: HashMap<String, Entry>,
    pub(crate) bytes: u64,
}

impl App {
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
        changed
    }
}
