//! Installing FFmpeg for the songs that need it. MP3 and FLAC songs wait in the
//! queue meanwhile, and nothing is installed unless the user says so.

use super::super::{App, MenuPage, controls::menu::{MenuAction, MenuItem}};
use super::Downloads;
use crate::runtime::diagnostics;
use crate::source::{ffmpeg, local::{Format, Progress}};
use std::thread::JoinHandle;

struct Install {
    progress: Progress,
    job: JoinHandle<anyhow::Result<()>>,
}

#[derive(Default)]
pub(super) struct Converter {
    /// Whether FFmpeg can be found. Unset in tests, so they never depend on
    /// what is installed on the computer they run on.
    pub(super) probe: Option<fn() -> bool>,
    install: Option<Install>,
    /// The queue is held until the user agrees to install FFmpeg.
    wanted: bool,
    /// Why the last install failed.
    error: Option<String>,
    /// Format picked in the menu that led to the offer.
    format: Option<Format>,
}

impl Converter {
    fn missing(&self) -> bool {
        self.probe.is_some_and(|found| !found())
    }

    pub(super) fn wanted(&self) -> bool {
        self.wanted
    }

    pub(super) fn installing(&self) -> bool {
        self.install.is_some()
    }

    pub(super) fn paint_step(&self) -> u64 {
        let percent = |install: &Install| install.progress.fraction().map_or(0, |f| (f * 100.0) as u64);
        self.install.as_ref().map_or(0, |install| percent(install) + 1)
    }

    /// Whether a song in this format has to wait before it can start.
    pub(super) fn holds(&self, format: Format) -> bool {
        format != Format::M4a && (self.installing() || self.missing())
    }

    fn start(&mut self, work: impl FnOnce(&Progress) -> anyhow::Result<()> + Send + 'static) {
        self.wanted = false;
        self.error = None;
        if self.installing() {
            return;
        }
        let progress = Progress::default();
        let shared = progress.clone();
        let job = std::thread::spawn(move || work(&shared));
        self.install = Some(Install { progress, job });
    }

    /// Starts installing unless the user has installed FFmpeg in the meantime.
    pub(super) fn answer_yes(&mut self) {
        self.wanted = false;
        if self.missing() {
            self.start(ffmpeg::install);
        }
    }

    /// Ends the install. Its thread removes the partial file by itself.
    pub(super) fn cancel(&mut self) -> Option<JoinHandle<anyhow::Result<()>>> {
        let install = self.install.take()?;
        install.progress.cancel();
        Some(install.job)
    }

    pub(super) fn notice(&self) -> Option<String> {
        if let Some(install) = &self.install {
            let percent = install.progress.fraction().unwrap_or(0.0) * 100.0;
            return Some(format!("Installing FFmpeg for MP3 and FLAC · {percent:.0}%"));
        }
        self.wanted.then(|| match &self.error {
            Some(error) => format!("{error}. Press p to retry."),
            None => match ffmpeg::download_megabytes() {
                Some(size) => format!("MP3 and FLAC need FFmpeg. Press p to install it ({size} MB)."),
                None => "MP3 and FLAC need FFmpeg. Install it, then press p.".into(),
            },
        })
    }
}

impl Downloads {
    /// Holds the queue because its next song needs FFmpeg.
    pub(super) fn want_converter(&mut self) {
        self.converter.wanted = true;
        self.paused = true;
    }

    /// Returns what to tell the user once an install has ended.
    pub(super) fn poll_converter(&mut self) -> Option<String> {
        if self.jobs.is_empty() && self.expanding.is_none() {
            self.converter.wanted = false;
            self.converter.error = None;
        }
        let install = self.converter.install.take_if(|install| install.job.is_finished())?;
        let result = install.job.join().unwrap_or_else(|_| Err(anyhow::anyhow!("Install interrupted")));
        let Err(error) = result else {
            return Some("FFmpeg installed".into());
        };
        diagnostics::error("download", &format!("could not install FFmpeg: {error:#}"));
        self.converter.error = Some(error.to_string());
        self.want_converter();
        Some(format!("Could not install FFmpeg · {error}"))
    }
}

impl App {
    pub(in crate::app) fn watch_converter(&mut self) {
        self.downloads.converter.probe = Some(|| ffmpeg::find().is_some());
    }

    /// Asks before the first song that needs FFmpeg. Returns whether it asked.
    pub(super) fn offer_converter(&mut self, format: Format) -> bool {
        let converter = &mut self.downloads.converter;
        if format == Format::M4a || converter.installing() || !converter.missing() {
            return false;
        }
        converter.format = Some(format);
        self.open_menu(MenuPage::Converter);
        true
    }

    pub(in crate::app) fn converter_items(&self) -> Vec<MenuItem> {
        let format = self.downloads.converter.format.map_or("This format", |format| match format {
            Format::M4a => "M4A",
            Format::Mp3 => "MP3",
            Format::Flac => "FLAC",
        });
        let size = ffmpeg::download_megabytes();
        vec![
            MenuItem::action(
                format!("{format} needs FFmpeg, a free converter"),
                None, false, Some("One-time setup"), MenuAction::Dismiss,
            ),
            MenuItem::action(
                size.map_or("Install FFmpeg yourself to use it".into(), |size| format!("Install FFmpeg · {size} MB")),
                None, size.is_some(), None, MenuAction::InstallConverter,
            ),
            MenuItem::action("Use M4A instead", None, true, None, MenuAction::StartDownload(Format::M4a)),
            MenuItem::action("Cancel", None, true, None, MenuAction::Dismiss),
        ]
    }

    /// Installs FFmpeg and queues the songs that were being downloaded.
    pub(in crate::app) fn install_converter(&mut self) {
        self.install_converter_with(ffmpeg::install);
    }

    fn install_converter_with(&mut self, work: impl FnOnce(&Progress) -> anyhow::Result<()> + Send + 'static) {
        let Some(format) = self.downloads.converter.format.take() else {
            return;
        };
        self.downloads.converter.start(work);
        self.start_download(format);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::scenarios::fixture;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::sync::mpsc::{Sender, channel};

    fn without_ffmpeg() -> App {
        let (mut app, _driver, _requests) = fixture();
        app.downloads.converter.probe = Some(|| false);
        app
    }

    fn choose(app: &mut App, format: Format) {
        let song = app.results[0].clone();
        app.download(song);
        app.menu = None;
        app.start_download(format);
    }

    /// An install that ends when told how.
    fn install(app: &mut App) -> Sender<anyhow::Result<()>> {
        let (end, ended) = channel();
        app.menu = None;
        app.install_converter_with(move |_| ended.recv().unwrap());
        end
    }

    fn finish(app: &mut App) {
        while !app.downloads.converter.install.as_ref().unwrap().job.is_finished() {
            std::thread::yield_now();
        }
        assert!(app.poll_downloads());
    }

    fn labels(app: &App) -> Vec<String> {
        app.menu_items().into_iter().map(|item| item.label).collect()
    }

    #[test]
    fn m4a_never_asks_and_other_formats_ask_only_without_ffmpeg() {
        let mut app = without_ffmpeg();
        choose(&mut app, Format::M4a);
        assert!(app.menu.is_none() && app.downloads.jobs.len() == 1);

        let mut app = without_ffmpeg();
        choose(&mut app, Format::Mp3);
        assert!(app.downloads.jobs.is_empty(), "nothing is queued before the answer");
        assert!(labels(&app)[0].starts_with("MP3 needs FFmpeg"));
        let menu = app.menu.as_ref().unwrap();
        assert!(menu.items[menu.selected].enabled);

        app.menu = None;
        app.downloads.converter.probe = Some(|| true);
        choose(&mut app, Format::Flac);
        assert!(app.menu.is_none() && app.downloads.jobs.len() == 1);
    }

    #[test]
    fn m4a_can_be_taken_instead_and_cancelling_queues_nothing() {
        for (row, queued) in [("Use M4A instead", 1), ("Cancel", 0)] {
            let mut app = without_ffmpeg();
            choose(&mut app, Format::Flac);
            let at = labels(&app).iter().position(|label| label == row).unwrap();
            app.menu.as_mut().unwrap().selected = at;
            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)).unwrap();
            assert!(app.menu.is_none() && !app.downloads.converter.installing());
            assert_eq!(app.downloads.jobs.len(), queued, "{row}");
            assert!(app.downloads.jobs.iter().all(|(_, format)| *format == Format::M4a));
        }
    }

    #[test]
    fn songs_wait_for_the_install_and_then_start() {
        let mut app = without_ffmpeg();
        choose(&mut app, Format::Mp3);
        let end = install(&mut app);
        assert_eq!(app.downloads.jobs[0].1, Format::Mp3);
        app.poll_downloads();
        assert!(app.downloads.active.is_empty() && !app.downloads_paused());
        assert!(app.downloads.notice().unwrap().contains("Installing FFmpeg"));
        let other = crate::source::Track { id: "another".into(), ..app.results[0].clone() };
        app.downloads.chosen = Some(other);
        app.start_download(Format::Flac);
        assert!(app.menu.is_none(), "it is not offered twice");
        app.downloads.converter.probe = Some(|| true);
        end.send(Ok(())).unwrap();
        finish(&mut app);
        // The id is not a real video, so this ends without using the network.
        assert_eq!(app.downloads.active.len(), 2);
        assert!(app.downloads.notice().is_none());
    }

    #[test]
    fn a_failed_install_keeps_the_songs_and_says_why() {
        let mut app = without_ffmpeg();
        choose(&mut app, Format::Mp3);
        let end = install(&mut app);
        end.send(Err(anyhow::anyhow!("Could not reach GitHub"))).unwrap();
        finish(&mut app);
        assert_eq!((app.downloads.jobs.len(), app.failed_download_count()), (1, 0));
        assert!(app.downloads_paused() && app.downloads.active.is_empty());
        assert!(app.status.contains("Could not reach GitHub"), "{}", app.status);
        assert!(app.downloads.notice().unwrap().contains("Could not reach GitHub. Press p to retry"));
        app.stop_downloads();
        app.poll_downloads();
        assert!(!app.downloads_paused() && app.downloads.notice().is_none());
    }

    #[test]
    fn a_queue_from_last_time_asks_instead_of_failing_every_song() {
        let mut app = without_ffmpeg();
        let song = app.results[0].clone();
        app.enqueue_tracks(vec![song], Format::Flac);
        app.poll_downloads();
        assert!(app.downloads_paused() && app.downloads.active.is_empty());
        assert_eq!(app.failed_download_count(), 0);
        assert!(!app.downloads.converter.installing(), "nothing is installed unasked");
        assert!(app.downloads.notice().unwrap().contains("need FFmpeg"));
        assert_eq!(app.download_pause_label(), "Install FFmpeg and resume");
        // The user installed it themselves before answering.
        app.downloads.converter.probe = Some(|| true);
        app.toggle_download_pause();
        assert!(!app.downloads_paused() && !app.downloads.converter.installing());
        app.poll_downloads();
        assert_eq!(app.downloads.active.len(), 1);
    }

    #[test]
    fn the_offer_and_the_wait_are_readable_on_screen() {
        let screen = |app: &mut App| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
            terminal.draw(|frame| { crate::ui::render(frame, app, &mut Default::default()); }).unwrap();
            let buffer = terminal.backend().buffer();
            (0..24)
                .map(|y| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>() + "\n")
                .collect::<String>()
        };
        let mut app = without_ffmpeg();
        choose(&mut app, Format::Mp3);
        let text = screen(&mut app);
        println!("{text}");
        assert!(text.contains("MP3 needs FFmpeg, a free converter") && text.contains("Use M4A instead"), "{text}");
        let end = install(&mut app);
        app.downloads.converter.install.as_ref().unwrap().progress.set(0.42, 0);
        app.open_downloads();
        let text = screen(&mut app);
        println!("{text}");
        assert!(text.contains("Installing FFmpeg for MP3 and FLAC · 42%"), "{text}");
        end.send(Err(anyhow::anyhow!("The FFmpeg download was interrupted"))).unwrap();
        finish(&mut app);
        let text = screen(&mut app);
        println!("{text}");
        assert!(text.contains("The FFmpeg download was interrupted. Press p to retry."), "{text}");
    }

    #[test]
    fn stopping_or_closing_ends_the_install() {
        for close in [false, true] {
            let mut app = without_ffmpeg();
            choose(&mut app, Format::Mp3);
            app.menu = None;
            let (stopped, seen) = channel();
            app.install_converter_with(move |progress| {
                while !progress.cancelled() {
                    std::thread::yield_now();
                }
                stopped.send(()).unwrap();
                anyhow::bail!("Install stopped")
            });
            if close {
                drop(app);
            } else {
                app.stop_downloads();
                assert!(!app.downloads.converter.installing() && app.downloads.jobs.is_empty());
            }
            seen.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        }
    }
}
