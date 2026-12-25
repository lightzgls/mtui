//! The download queue on disk, so closing MTUI does not lose it.

use super::super::App;
use crate::runtime::{config, diagnostics};
use crate::source::{Track, local::Format};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Holding a reorder key changes the queue many times a second.
const WRITE_INTERVAL: Duration = Duration::from_secs(1);

/// Where the queue is kept. Without a path nothing is read or written, which
/// is what keeps tests away from the user's own queue.
#[derive(Default)]
pub(super) struct Store {
    path: Option<PathBuf>,
    written: Option<Instant>,
    /// The queue changed since it was last written.
    pub(super) stale: bool,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct SavedQueue {
    /// Songs still to download, the interrupted one first.
    #[serde(default)]
    waiting: Vec<SavedSong>,
    #[serde(default)]
    failed: Vec<SavedSong>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedSong {
    track: Track,
    format: Format,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn write(path: &Path, queue: &SavedQueue) -> anyhow::Result<()> {
    if queue.waiting.is_empty() && queue.failed.is_empty() {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    config::write_atomic(path, &serde_json::to_vec(queue)?)
}

impl App {
    pub(in crate::app) fn restore_saved_downloads(&mut self) {
        match config::dir() {
            Ok(folder) => self.restore_downloads(folder.join("download-queue.json")),
            Err(error) => diagnostics::warn("download", &format!("Queue will not be saved: {error:#}")),
        }
    }

    /// Brings back the songs left over from last time. They wait for the user
    /// rather than starting hundreds of downloads just because MTUI opened.
    pub(super) fn restore_downloads(&mut self, path: PathBuf) {
        let queue = match std::fs::read(&path) {
            Ok(body) => serde_json::from_slice(&body).unwrap_or_else(|error| {
                diagnostics::warn("download", &format!("Saved queue is unreadable: {error}"));
                SavedQueue::default()
            }),
            Err(error) if error.kind() == ErrorKind::NotFound => SavedQueue::default(),
            Err(error) => {
                // It may be readable next time, so it must not be overwritten.
                diagnostics::warn("download", &format!("Could not read the saved queue: {error}"));
                return;
            }
        };
        let d = &mut self.downloads;
        d.store.path = Some(path);
        let mut ids = std::collections::HashSet::new();
        for song in queue.waiting {
            if ids.insert(song.track.id.clone()) {
                d.jobs.push_back((song.track, song.format));
            }
        }
        for song in queue.failed {
            if ids.insert(song.track.id.clone()) {
                if let Some(error) = song.error {
                    d.reasons.insert(song.track.id.clone(), error);
                }
                d.failed.push((song.track, song.format));
            }
        }
        d.paused = !d.jobs.is_empty();
        match d.jobs.len() {
            0 => {}
            1 => self.status = "1 download left from last time · Resume from Menu".into(),
            left => self.status = format!("{left} downloads left from last time · Resume from Menu"),
        }
    }

    /// Writes the queue if it changed. `now` skips the wait between writes.
    pub(super) fn save_downloads(&mut self, now: bool) {
        let d = &mut self.downloads;
        if !d.store.stale
            || !now && d.store.written.is_some_and(|at| at.elapsed() < WRITE_INTERVAL)
        {
            return;
        }
        let Some(path) = &d.store.path else {
            return;
        };
        // A song being stopped or skipped stays in the queue until its process
        // ends, but it is no longer wanted.
        let wanted = |index: &usize| !d.active.get(*index).is_some_and(|t| t.progress.cancelled());
        let song = |(track, format): &(Track, Format)| SavedSong {
            track: track.clone(),
            format: *format,
            error: d.reasons.get(&track.id).cloned(),
        };
        let queue = SavedQueue {
            waiting: d.jobs.iter().enumerate().filter(|(i, _)| wanted(i)).map(|(_, job)| song(job)).collect(),
            failed: d.failed.iter().map(song).collect(),
        };
        if let Err(error) = write(path, &queue) {
            diagnostics::warn("download", &format!("Could not save the queue: {error:#}"));
        }
        d.store.stale = false;
        d.store.written = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::scenarios::fixture;

    fn waiting(app: &App) -> Vec<&str> {
        app.downloads.jobs.iter().map(|(track, _)| track.id.as_str()).collect()
    }

    fn run_until_cancelled(app: &mut App) {
        app.downloads.start(|progress| {
            while !progress.cancelled() {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(anyhow::anyhow!("Download stopped"))
        });
    }

    #[test]
    fn closing_mid_song_keeps_the_queue_and_waits_to_be_resumed() {
        let folder = tempfile::tempdir().unwrap();
        // The folder is missing on a first run.
        let path = folder.path().join("mtui").join("queue.json");
        let (mut app, _driver, _requests) = fixture();
        app.restore_downloads(path.clone());
        assert!(!app.downloads_paused());
        let song = app.results[0].clone();
        let songs = ["a", "b", "c", "d"].map(|id| Track { id: id.into(), ..song.clone() });
        app.enqueue_tracks(songs.to_vec(), Format::Flac);
        app.downloads.start(|_| Err(anyhow::anyhow!("Private video")));
        while !app.downloads.active[0].job.is_finished() {
            std::thread::yield_now();
        }
        app.poll_downloads();
        run_until_cancelled(&mut app);
        drop(app);

        let (mut app, _driver, _requests) = fixture();
        app.restore_downloads(path.clone());
        assert_eq!(waiting(&app), ["b", "c", "d"], "the interrupted song starts over");
        assert!(app.downloads.jobs.iter().all(|(_, format)| *format == Format::Flac));
        assert_eq!(app.failed_download_count(), 1);
        assert_eq!(app.download_failure("a"), Some("Private video"));
        assert!(app.status.starts_with("3 downloads left"));
        app.poll_downloads();
        assert!(app.downloads.active.is_empty(), "nothing downloads until it is resumed");
        app.enqueue_tracks(vec![Track { id: "e".into(), ..song }], Format::M4a);
        assert!(app.status.contains("Paused"), "a new song says why it is not starting");
        app.toggle_download_pause();
        assert!(!app.downloads_paused());
    }

    #[test]
    fn stopped_and_skipped_songs_do_not_come_back() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("queue.json");
        let (mut app, _driver, _requests) = fixture();
        app.restore_downloads(path.clone());
        app.queue_test_downloads(3);
        run_until_cancelled(&mut app);
        app.select_download(0);
        app.remove_selected_download();
        drop(app);
        let (mut app, _driver, _requests) = fixture();
        app.restore_downloads(path.clone());
        assert_eq!(waiting(&app), ["queued-1", "queued-2"]);
        run_until_cancelled(&mut app);
        app.stop_downloads();
        drop(app);
        assert!(!path.exists(), "an empty queue leaves no file");
    }

    #[test]
    fn a_damaged_queue_does_not_stop_mtui_or_later_saving() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("queue.json");
        std::fs::write(&path, b"{\"waiting\":[{").unwrap();
        let (mut app, _driver, _requests) = fixture();
        app.restore_downloads(path.clone());
        assert!(waiting(&app).is_empty());
        let song = app.results[0].clone();
        app.enqueue_tracks(vec![song.clone()], Format::Mp3);
        app.save_downloads(false);
        let (mut app, _driver, _requests) = fixture();
        app.restore_downloads(path);
        assert_eq!(waiting(&app), [song.id.as_str()]);
    }
}
