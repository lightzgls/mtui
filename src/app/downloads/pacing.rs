//! How fast the queue may run: songs at once, waiting out YouTube's refusals,
//! room on the drive, and what that says about the time left.

use super::super::App;
use super::Downloads;
use crate::runtime::{config, diagnostics};
use crate::source::{
    Track,
    local::{self, Format},
};
use std::time::{Duration, Instant};

/// More at once gains little and draws YouTube's attention sooner.
pub(crate) const MAX_PARALLEL: u8 = 3;
/// Waits after each refusal in a row. The last one repeats.
const BACKOFF_MINUTES: [u64; 4] = [1, 5, 15, 30];
/// A song refused this often is given up, so one bad song cannot hold the rest.
const MAX_REFUSALS: u32 = 3;
/// Songs that may start right away, enough for an album or a small playlist.
const BURST: f64 = 50.0;
/// Pace after that. yt-dlp puts YouTube's limit at about 300 videos an hour
/// without an account. The most any hour can see is this plus the burst, which
/// leaves room for playing music.
const SONGS_PER_HOUR: f64 = 200.0;
/// Longest gap between two ticks counted as work. More means the computer slept.
const LONGEST_TICK: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Space {
    #[default]
    Unchecked,
    /// The queue does not fit; the user has yet to answer.
    Warned { free: u64 },
    /// The drive filled up while downloading.
    Full,
    /// The user wants the songs anyway.
    Accepted,
}

#[derive(Default)]
pub(super) struct Pacing {
    until: Option<Instant>,
    /// Refusals since a song last succeeded.
    streak: u32,
    /// Waits since a song last succeeded.
    waits: usize,
    /// After a wait the rest of the queue goes one song at a time.
    gentle: bool,
    refusals: std::collections::HashMap<String, u32>,
    pub(super) space: Space,
    /// Reads the free space. Unset in tests, so they never depend on the
    /// drive they happen to run on.
    pub(super) probe: Option<fn() -> Option<u64>>,
    meter: Meter,
}

/// Spaces out songs so a long queue stays under YouTube's hourly limit. It
/// belongs to the running program, not to one queue.
pub(super) struct Budget {
    songs: f64,
    at: Option<Instant>,
}

impl Default for Budget {
    fn default() -> Self {
        Self { songs: BURST, at: None }
    }
}

impl Budget {
    fn refill(&mut self, now: Instant) {
        if let Some(at) = self.at.replace(now) {
            let hours = now.saturating_duration_since(at).as_secs_f64() / 3600.0;
            self.songs = (self.songs + hours * SONGS_PER_HOUR).min(BURST);
        }
    }

    pub(super) fn allows_a_song(&self) -> bool {
        self.songs >= 1.0
    }

    pub(super) fn spend(&mut self) {
        self.songs -= 1.0;
    }

    /// Gives back a song that turned out to need nothing from YouTube.
    pub(super) fn refund(&mut self) {
        self.songs = (self.songs + 1.0).min(BURST);
    }

    /// Least time before this many more songs can all have started.
    fn time_for(&self, songs: usize) -> Duration {
        let beyond = (songs as f64 - self.songs).max(0.0);
        Duration::from_secs_f64(beyond * 3600.0 / SONGS_PER_HOUR)
    }
}

/// Measures how quickly songs get done.
#[derive(Default)]
struct Meter {
    working: Duration,
    last: Option<Instant>,
    done: f64,
    songs: usize,
}

impl Meter {
    fn tick(&mut self, now: Instant, busy: bool) {
        if let Some(last) = self.last.replace(now)
            && busy
        {
            self.working += now.saturating_duration_since(last).min(LONGEST_TICK);
        }
    }

    /// Starts over because the pace changes. What is already transferred of
    /// the running songs must not count towards the new pace.
    fn restart(&mut self, in_flight: f64) {
        *self = Self { last: self.last, done: -in_flight, ..Self::default() };
    }

    fn left(&self, in_flight: f64, queued: f64) -> Option<Duration> {
        let done = self.done + in_flight;
        // One finished song is the least that says anything about the rest.
        if self.songs == 0 || done <= 0.0 {
            return None;
        }
        let seconds = (queued - in_flight) * self.working.as_secs_f64() / done;
        Duration::try_from_secs_f64(seconds).ok()
    }
}

/// Work in a song: its length, plus what every song costs whatever its length.
fn weight(track: &Track) -> f64 {
    60.0 + track.duration.map_or(210.0, |d| d.as_secs_f64())
}

fn size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else {
        format!("{} MB", bytes / 1_000_000)
    }
}

fn wait_text(wait: Duration) -> String {
    format!("{} min", wait.as_secs().div_ceil(60).max(1))
}

impl Downloads {
    pub(super) fn limit(&self) -> usize {
        if self.pacing.gentle { 1 } else { self.parallel.clamp(1, MAX_PARALLEL).into() }
    }

    pub(super) fn retry_in(&self) -> Option<Duration> {
        self.pacing.until.map(|until| until.saturating_duration_since(Instant::now()))
    }

    fn in_flight(&self) -> f64 {
        self.jobs
            .iter()
            .zip(&self.active)
            .map(|((track, _), transfer)| {
                weight(track) * f64::from(transfer.progress.fraction().unwrap_or(0.0))
            })
            .sum()
    }

    pub(super) fn time_left(&self) -> Option<Duration> {
        if self.jobs.is_empty() || self.paused || self.pacing.until.is_some() {
            return None;
        }
        let queued = self.jobs.iter().map(|(track, _)| weight(track)).sum();
        let measured = self.pacing.meter.left(self.in_flight(), queued);
        // Whichever is slower decides: the transfers or the hourly limit.
        let limited = self.budget.time_for(self.jobs.len() - self.active.len());
        measured.max(Some(limited).filter(|time| !time.is_zero()))
    }

    /// Returns whether a wait just ended.
    pub(super) fn tick_pacing(&mut self) -> bool {
        self.pacing.meter.tick(Instant::now(), !self.active.is_empty());
        self.budget.refill(Instant::now());
        if self.jobs.is_empty() && self.expanding.is_none() {
            // None of this outlives the queue it was about.
            self.pacing = Pacing { probe: self.pacing.probe, ..Pacing::default() };
        }
        let over = self.retry_in().is_some_and(|wait| wait.is_zero());
        if over {
            self.pacing.until = None;
        }
        over
    }

    pub(super) fn song_succeeded(&mut self, track: &Track) {
        let p = &mut self.pacing;
        p.streak = 0;
        p.waits = 0;
        p.refusals.remove(&track.id);
        p.meter.songs += 1;
        p.meter.done += weight(track);
    }

    /// Keeps a song that failed for a reason that is not its own, and slows or
    /// holds the queue. Returns what to tell the user, or `None` when the song
    /// really failed.
    pub(super) fn hold_song(
        &mut self,
        track: &Track,
        format: Format,
        error: &anyhow::Error,
    ) -> Option<String> {
        if error.is::<local::DiskFull>() {
            self.jobs.insert(self.active.len(), (track.clone(), format));
            self.paused = true;
            self.pacing.space = Space::Full;
            return Some("Download drive is almost full · Downloads paused".into());
        }
        let refused = error.downcast_ref::<local::Refused>()?;
        diagnostics::warn("download", &format!("{} was refused: {error:#}", track.id));
        self.pacing.streak += 1;
        // A single 403 is often just that song. A second one in a row, or
        // YouTube saying so, means it is refusing us. Songs that were already
        // running when a wait began are part of the same refusal.
        if self.pacing.until.is_none() && (refused.everything || self.pacing.streak >= 2) {
            let minutes = BACKOFF_MINUTES[self.pacing.waits.min(BACKOFF_MINUTES.len() - 1)];
            self.pacing.until = Some(Instant::now() + Duration::from_secs(minutes * 60));
            self.pacing.waits += 1;
            self.pacing.gentle = true;
            let in_flight = self.in_flight();
            self.pacing.meter.restart(in_flight);
        }
        if !refused.everything {
            let count = self.pacing.refusals.entry(track.id.clone()).or_default();
            *count += 1;
            if *count >= MAX_REFUSALS {
                self.pacing.refusals.remove(&track.id);
                return None;
            }
        }
        // To the back, so the next try uses another song.
        self.jobs.push_back((track.clone(), format));
        Some(match self.retry_in() {
            Some(wait) => format!("YouTube is refusing downloads · Trying again in {}", wait_text(wait)),
            None => format!("{} was refused · Trying again later", track.title),
        })
    }

    fn needed(&self) -> u64 {
        self.jobs.iter().map(|(track, format)| local::expected_bytes(track, *format)).sum()
    }

    /// Free space when the whole queue does not fit in it.
    fn short_of_space(&self) -> Option<u64> {
        (self.pacing.probe?)().filter(|free| self.needed() + local::QUEUE_RESERVE > *free)
    }

    /// Holds a queue that would fill the drive. Returns whether it did.
    pub(super) fn check_space(&mut self) -> bool {
        if self.pacing.space == Space::Accepted {
            return false;
        }
        let Some(free) = self.short_of_space() else {
            self.pacing.space = Space::Unchecked;
            return false;
        };
        self.pacing.space = Space::Warned { free };
        self.paused = true;
        true
    }

    /// Why downloads are held or slowed, for the Downloads panel.
    pub(super) fn notice(&self) -> Option<String> {
        match self.pacing.space {
            Space::Warned { free } => {
                let needed = self.needed();
                return Some(if needed + local::QUEUE_RESERVE > free {
                    format!(
                        "Needs about {} but only {} is free. Press p to download anyway.",
                        size(needed),
                        size(free)
                    )
                } else {
                    "The songs left fit on the drive. Press p to continue.".into()
                });
            }
            Space::Full if self.paused => {
                return Some("The drive is almost full. Free some space, then press p.".into());
            }
            _ => {}
        }
        if let Some(notice) = self.converter.notice() {
            return Some(notice);
        }
        if let Some(wait) = self.retry_in() {
            return Some(format!("YouTube is refusing downloads. Trying again in {}.", wait_text(wait)));
        }
        if self.pacing.gentle {
            return Some("One song at a time since YouTube refused downloads.".into());
        }
        (!self.budget.allows_a_song() && self.jobs.len() > self.active.len())
            .then(|| "Spacing songs out so YouTube does not block downloads.".into())
    }
}

impl App {
    pub(in crate::app) fn watch_download_space(&mut self) {
        self.downloads.pacing.probe = Some(local::download_drive_space);
    }

    /// Pauses, resumes, or ends a wait early, whichever fits what is going on.
    pub(in crate::app) fn toggle_download_pause(&mut self) {
        let stoppable = self.download_stoppable();
        let d = &mut self.downloads;
        if d.paused {
            if matches!(d.pacing.space, Space::Warned { .. }) {
                d.pacing.space = Space::Accepted;
            } else {
                if d.pacing.space == Space::Full {
                    d.pacing.space = Space::Unchecked;
                }
                if d.check_space() {
                    self.status = "Low disk space · See Downloads".into();
                    return;
                }
            }
            if d.converter.wanted() {
                d.converter.answer_yes();
            }
            d.paused = false;
        } else if d.pacing.until.take().is_none() && stoppable {
            d.paused = true;
        }
    }

    pub(in crate::app) fn cycle_parallel_downloads(&mut self) {
        let d = &mut self.downloads;
        d.parallel = d.parallel.clamp(1, MAX_PARALLEL) % MAX_PARALLEL + 1;
        // Choosing a number overrides the slow-down.
        d.pacing.gentle = false;
        let in_flight = d.in_flight();
        d.pacing.meter.restart(in_flight);
        let count = d.parallel;
        self.status = match self.current_settings().save() {
            Ok(()) if count == 1 => "Downloading one song at a time".into(),
            Ok(()) => format!("Downloading {count} songs at once"),
            Err(error) => {
                diagnostics::error("config", &format!("could not save settings: {error:#}"));
                format!("could not save settings: {error:#}")
            }
        };
    }
}

/// Default for [`config::Settings::parallel_downloads`].
const _: () = assert!(config::DEFAULT_PARALLEL_DOWNLOADS <= MAX_PARALLEL);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::BadgeTone;
    use crate::app::testing::scenarios::fixture;

    fn refused(everything: bool) -> anyhow::Error {
        local::Refused { everything, detail: "HTTP Error 403: Forbidden".into() }.into()
    }

    /// Runs the next waiting song to the given end.
    fn finish_next(app: &mut App, result: anyhow::Result<String>) {
        let index = app.downloads.active.len();
        app.downloads.start(|_| result);
        while !app.downloads.active[index].job.is_finished() {
            std::thread::yield_now();
        }
        assert!(app.poll_downloads());
    }

    fn ids(app: &App) -> Vec<&str> {
        app.downloads.jobs.iter().map(|(track, _)| track.id.as_str()).collect()
    }

    #[test]
    fn a_block_holds_the_queue_then_tries_one_song_at_a_time() {
        let (mut app, _driver, _requests) = fixture();
        app.queue_test_downloads(4);
        assert_eq!(app.downloads.limit(), 2);
        finish_next(&mut app, Err(refused(true)));
        assert_eq!(ids(&app), ["queued-1", "queued-2", "queued-3", "queued-0"], "the song is kept");
        assert_eq!(app.failed_download_count(), 0);
        assert!(app.status.contains("Trying again in 1 min"), "{}", app.status);
        app.poll_downloads();
        assert!(app.downloads.active.is_empty(), "nothing starts during the wait");
        assert_eq!(app.download_badge().unwrap().tone, BadgeTone::Waiting);

        app.downloads.pacing.until = Some(Instant::now());
        assert!(app.downloads.tick_pacing());
        assert_eq!(app.downloads.limit(), 1);
        finish_next(&mut app, Err(refused(true)));
        assert!(app.downloads.retry_in().unwrap() > Duration::from_secs(4 * 60), "waits grow");
        app.toggle_download_pause();
        assert!(app.downloads.retry_in().is_none() && !app.downloads_paused(), "p tries now");
        finish_next(&mut app, Ok("Saved".into()));
        finish_next(&mut app, Err(refused(true)));
        assert!(app.downloads.retry_in().unwrap() <= Duration::from_secs(60), "success starts over");
    }

    #[test]
    fn songs_refused_together_count_as_one_block() {
        let (mut app, _driver, _requests) = fixture();
        app.queue_test_downloads(3);
        app.downloads.start(|_| Err(refused(true)));
        app.downloads.start(|_| Err(refused(true)));
        while !app.downloads.active.iter().all(|t| t.job.is_finished()) {
            std::thread::yield_now();
        }
        app.poll_downloads();
        app.poll_downloads();
        assert_eq!(ids(&app).len(), 3);
        assert_eq!(app.downloads.pacing.waits, 1);
    }

    #[test]
    fn one_song_that_is_always_refused_fails_without_holding_the_others() {
        let (mut app, _driver, _requests) = fixture();
        app.queue_test_downloads(6);
        for _ in 0..2 {
            finish_next(&mut app, Err(refused(false)));
            assert!(app.downloads.retry_in().is_none(), "one refusal does not stop the queue");
            assert_eq!(ids(&app).last(), Some(&"queued-0"));
            finish_next(&mut app, Ok("Saved".into()));
            let refused_song = app.downloads.jobs.pop_back().unwrap();
            app.downloads.jobs.push_front(refused_song);
        }
        finish_next(&mut app, Err(refused(false)));
        assert_eq!(app.failed_download_count(), 1);
        assert!(app.download_failure("queued-0").unwrap().contains("403"));
        assert!(!ids(&app).contains(&"queued-0"));
    }

    #[test]
    fn a_queue_too_big_for_the_drive_waits_for_an_answer() {
        let (mut app, _driver, _requests) = fixture();
        app.downloads.pacing.probe = Some(|| Some(1_000_000_000));
        let song = app.results[0].clone();
        app.enqueue_tracks(vec![song.clone()], Format::M4a);
        assert!(!app.downloads_paused(), "one song fits");
        let songs = (0..200).map(|i| Track { id: format!("s{i}"), ..song.clone() }).collect();
        app.enqueue_tracks(songs, Format::Flac);
        assert!(app.downloads_paused());
        assert!(app.downloads.notice().unwrap().contains("only 1.0 GB is free"));
        app.poll_downloads();
        assert!(app.downloads.active.is_empty());
        app.toggle_download_pause();
        assert!(!app.downloads_paused(), "p accepts");
        app.enqueue_tracks(vec![Track { id: "more".into(), ..song }], Format::Flac);
        assert!(!app.downloads_paused(), "it is asked once per queue");
    }

    #[test]
    fn a_full_drive_pauses_instead_of_failing_every_song() {
        let (mut app, _driver, _requests) = fixture();
        app.queue_test_downloads(3);
        finish_next(&mut app, Err(local::DiskFull.into()));
        assert_eq!(ids(&app), ["queued-0", "queued-1", "queued-2"]);
        assert!(app.downloads_paused());
        assert_eq!(app.failed_download_count(), 0);
        assert!(app.downloads.notice().unwrap().contains("almost full"));
        app.toggle_download_pause();
        assert!(!app.downloads_paused() && app.downloads.notice().is_none());
    }

    #[test]
    fn a_long_queue_stays_under_the_hourly_limit() {
        let mut budget = Budget::default();
        let start = Instant::now();
        let mut started = 0;
        for second in 0..3600 {
            budget.refill(start + Duration::from_secs(second));
            while budget.allows_a_song() {
                budget.spend();
                started += 1;
            }
        }
        assert!((240..=250).contains(&started), "{started} songs in the first hour");
        budget.refill(start + Duration::from_secs(100 * 3600));
        assert!(budget.songs <= BURST, "idle time is not saved up");
    }

    #[test]
    fn a_spent_budget_holds_the_next_song_and_shows_in_the_time_left() {
        let (mut app, _driver, _requests) = fixture();
        app.queue_test_downloads(400);
        // 350 songs beyond the burst at 200 an hour.
        assert_eq!(app.downloads.time_left().unwrap().as_secs(), 6300);
        app.downloads.budget.songs = 0.0;
        app.poll_downloads();
        assert!(app.downloads.active.is_empty());
        assert!(app.downloads.notice().unwrap().contains("Spacing songs out"));
        assert_eq!(app.download_badge().unwrap().tone, BadgeTone::Active);
        app.downloads.budget.songs = 1.0;
        app.poll_downloads();
        assert_eq!(app.downloads.active.len(), 1);
        // Emptying the queue must not hand out a new burst.
        app.stop_downloads();
        app.downloads.jobs.clear();
        app.downloads.active.clear();
        app.poll_downloads();
        assert!(app.downloads.budget.songs < 1.0);
    }

    #[test]
    fn time_left_follows_the_measured_pace() {
        let mut meter = Meter::default();
        let start = Instant::now();
        meter.tick(start, true);
        for second in 1..=30 {
            meter.tick(start + Duration::from_secs(second), true);
        }
        assert_eq!(meter.left(100.0, 1000.0), None, "too early to say");
        meter.songs = 1;
        meter.done = 200.0;
        // 300 of the work took 30 seconds and 900 is left.
        assert_eq!(meter.left(100.0, 1000.0), Some(Duration::from_secs(90)));
        meter.tick(start + Duration::from_secs(9000), true);
        assert_eq!(meter.working, Duration::from_secs(40), "sleep is not work");
        meter.restart(100.0);
        meter.songs = 1;
        assert_eq!(meter.left(100.0, 1000.0), None, "earlier progress is not new pace");
    }
}
