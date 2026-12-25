//! The Downloads panel and the header badge that opens it.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use std::time::Duration;

use crate::app::{App, BadgeTone, DownloadBadge, DownloadState, MouseAction};
use crate::terminal::navigation::{Icon, Symbols};
use crate::ui::mouse::{MouseMap, MouseTarget};
use crate::ui::text::{centred_offset, display_width, truncate};

use super::dialog::{self, Chrome};

const WIDTH: u16 = 78;
/// Songs shown at once when the window is tall enough.
const LIST_ROWS: usize = 12;
/// Picked-song detail and its actions, under the list.
const DETAIL_ROWS: u16 = 3;
const BAR_WIDTH: usize = 8;
const PANEL_BAR_WIDTH: usize = 36;

/// `(filled, empty)` halves of a bar `width` cells wide.
fn bar(fraction: f32, width: usize) -> (String, String) {
    let filled = ((fraction.clamp(0.0, 1.0) * width as f32).round() as usize).min(width);
    ("█".repeat(filled), "░".repeat(width - filled))
}

fn percent(fraction: f32) -> u32 {
    (fraction.clamp(0.0, 1.0) * 100.0).round() as u32
}

fn rate(bytes_per_second: u64) -> String {
    if bytes_per_second >= 1_000_000 {
        format!("{:.1} MB/s", bytes_per_second as f64 / 1e6)
    } else {
        format!("{} KB/s", bytes_per_second / 1000)
    }
}

/// Header badge text, longest form first so the caller can take what fits.
pub(in crate::ui) fn badge_labels(badge: DownloadBadge, symbols: Symbols) -> Vec<String> {
    let icon = symbols.nerd_or(Icon::Download, "↓");
    match badge.tone {
        BadgeTone::Failed => vec![format!(" {icon} {} failed ", badge.position)],
        BadgeTone::Done => vec![format!(" {icon} {} saved ", badge.position)],
        BadgeTone::Paused | BadgeTone::Waiting => {
            let count = format!("{}/{}", badge.position, badge.total.max(badge.position));
            let state = if badge.tone == BadgeTone::Paused { "paused" } else { "waiting" };
            vec![format!(" {icon} {count} {state} "), format!(" {icon} {count} ")]
        }
        BadgeTone::Active => {
            let count = format!("{}/{}", badge.position, badge.total.max(badge.position));
            let mut labels = Vec::new();
            if let Some(fraction) = badge.fraction {
                let (filled, empty) = bar(fraction, BAR_WIDTH);
                labels.push(format!(" {icon} {count} {filled}{empty} {}% ", percent(fraction)));
                labels.push(format!(" {icon} {count} {}% ", percent(fraction)));
            }
            labels.push(format!(" {icon} {count} "));
            labels
        }
    }
}

pub(in crate::ui) fn badge_style(tone: BadgeTone, accent: Color) -> Style {
    let fg = match tone {
        BadgeTone::Active => accent,
        BadgeTone::Paused | BadgeTone::Waiting => Color::Gray,
        BadgeTone::Failed => Color::Red,
        BadgeTone::Done => Color::Green,
    };
    Style::default().fg(fg).bg(super::super::shell::BUTTON_SURFACE)
}

fn name(title: &str, artist: &str, room: usize) -> String {
    if artist.is_empty() {
        truncate(title, room)
    } else {
        let artist_room = room / 3;
        let title = truncate(title, room.saturating_sub(artist_room + 3));
        format!("{title} · {}", truncate(artist, artist_room))
    }
}

/// Rounded the way a person would say it, since it is only an estimate.
fn time_left(left: Duration) -> String {
    let minutes = (left.as_secs() + 30) / 60;
    let minutes = if minutes >= 10 { (minutes + 2) / 5 * 5 } else { minutes };
    match (minutes / 60, minutes % 60) {
        (0, 0) => "under a minute left".into(),
        (0, minutes) => format!("about {minutes} min left"),
        (hours, 0) => format!("about {hours} h left"),
        (hours, minutes) => format!("about {hours} h {minutes} min left"),
    }
}

/// Lays out `actions` from the left of `area`, making the usable ones clickable.
fn action_row(
    frame: &mut Frame,
    area: Rect,
    actions: &[(&str, bool, MouseAction)],
    mouse: &mut MouseMap,
) {
    let mut x = area.x + 1;
    for (label, enabled, action) in actions {
        let width = display_width(label) as u16;
        if area.is_empty() || x + width > area.right() {
            break;
        }
        let place = Rect::new(x, area.y, width, 1);
        let color = if *enabled { Color::Gray } else { Color::DarkGray };
        frame.render_widget(Paragraph::new(*label).style(Style::default().fg(color)), place);
        if *enabled {
            mouse.targets.push(MouseTarget::Area(place, *action));
        }
        x += width + 3;
    }
}

pub(in crate::ui) fn render(frame: &mut Frame, app: &App, mouse: &mut MouseMap) {
    let snap = app.download_snapshot();
    let dim = Style::default().fg(Color::Gray);
    let faint = Style::default().fg(Color::DarkGray);

    let mut top: Vec<Line> = Vec::new();
    let mut summary = if snap.total > 0 {
        format!("{} of {} songs done", snap.done, snap.total)
    } else {
        "No downloads running".to_owned()
    };
    if snap.failed > 0 {
        summary.push_str(&format!(" · {} failed", snap.failed));
    }
    if snap.reading_playlist {
        summary.push_str(" · Reading the playlist…");
    }
    if snap.paused {
        summary.push_str(match snap.active {
            0 => " · Paused",
            1 => " · Pausing after this song",
            _ => " · Pausing after these songs",
        });
    }
    top.push(Line::from(Span::styled(format!(" {summary}"), dim)));
    if snap.total > 0 {
        let (filled, empty) = bar(snap.fraction, PANEL_BAR_WIDTH);
        top.push(Line::from(vec![
            Span::raw(" "),
            Span::styled(filled, Style::default().fg(Color::Yellow)),
            Span::styled(empty, Style::default().fg(Color::Rgb(70, 70, 70))),
            Span::styled(format!(" {:>3}%", percent(snap.fraction)), Style::default().fg(Color::White)),
            Span::styled(snap.time_left.map_or(String::new(), |left| format!("  {}", time_left(left))), dim),
        ]));
    }
    if let Some(notice) = &snap.notice {
        let line = format!(" {}", truncate(notice, usize::from(WIDTH) - 4));
        top.push(Line::from(Span::styled(line, Style::default().fg(Color::Yellow))));
    }
    top.push(Line::from(""));

    // Two borders, and two rows each for the dialog's header and footer.
    let height = top.len() as u16 + snap.rows.clamp(1, LIST_ROWS) as u16 + DETAIL_ROWS + 6;
    let dialog = dialog::render(
        frame,
        Chrome {
            title: "Downloads",
            width: WIDTH,
            height,
            close_label: "Close",
            close: MouseAction::CloseDownloads,
            outside: MouseAction::CloseDownloads,
        },
        mouse,
    );
    let body = dialog.body;
    // A short window gives up the detail rows before the songs themselves.
    let top_height = (top.len() as u16).min(body.height);
    let left = body.height - top_height;
    let detail_height = if left > DETAIL_ROWS { DETAIL_ROWS } else { 0 };
    let list = Rect::new(body.x, body.y + top_height, body.width, left - detail_height);
    frame.render_widget(Paragraph::new(top), Rect { height: top_height, ..body });

    if snap.rows == 0 && !list.is_empty() {
        frame.render_widget(
            Paragraph::new(" Press Ctrl+D on a song, or use Download on a playlist.").style(faint),
            list,
        );
    }
    let viewport = usize::from(list.height);
    let first = centred_offset(snap.selected.unwrap_or(0), viewport, snap.rows);
    for (line, index) in (first..snap.rows).take(viewport).enumerate() {
        let Some(row) = app.download_row(index) else { break };
        let (mark, color, note) = match row.state {
            DownloadState::Active => ("▶", Color::Yellow, row.speed.map_or("Downloading".to_owned(), rate)),
            DownloadState::Waiting => ("·", Color::DarkGray, "Waiting".to_owned()),
            DownloadState::Failed => ("!", Color::Red, "Failed".to_owned()),
            DownloadState::Saved => ("✓", Color::Green, "Saved".to_owned()),
        };
        let area = Rect::new(list.x, list.y + line as u16, list.width, 1);
        let room = usize::from(list.width).saturating_sub(display_width(&note) + 6);
        let title = name(&row.track.title, &row.track.uploader, room);
        let gap = room.saturating_sub(display_width(&title)) + 2;
        let style = if snap.selected == Some(index) {
            Style::default().bg(Color::Rgb(58, 58, 58)).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!(" {mark} "), Style::default().fg(color)),
                Span::raw(title),
                Span::raw(" ".repeat(gap)),
                Span::styled(note, Style::default().fg(color)),
            ]))
            .style(style),
            area,
        );
        mouse.targets.push(MouseTarget::Area(area, MouseAction::SelectDownload(index)));
    }

    if detail_height > 0 {
        let picked = snap.selected.and_then(|index| app.download_row(index));
        let state = picked.as_ref().map(|row| row.state);
        let detail = match &picked {
            None if snap.rows > 0 => "Pick a song with ↑↓, the wheel or a click.".to_owned(),
            None => String::new(),
            Some(row) if row.state == DownloadState::Failed => app
                .download_failure(&row.track.id)
                .unwrap_or("Download failed")
                .to_owned(),
            Some(row) if row.state == DownloadState::Saved => "Saved. Manage the file from Library → Offline.".to_owned(),
            Some(row) => format!(
                "{} · song {} of {} in this session",
                row.format.map_or(String::new(), |f| f.ext().to_uppercase()),
                snap.done + snap.selected.unwrap_or(0) + 1,
                snap.total
            ),
        };
        let y = list.bottom() + 1;
        let color = if state == Some(DownloadState::Failed) { Color::Red } else { Color::DarkGray };
        frame.render_widget(
            Paragraph::new(format!(" {}", truncate(&detail, usize::from(body.width).saturating_sub(2))))
                .style(Style::default().fg(color)),
            Rect::new(body.x, y, body.width, 1),
        );
        let waiting = state == Some(DownloadState::Waiting);
        let remove = match state {
            Some(DownloadState::Active) => "x Skip song",
            Some(DownloadState::Failed) => "x Dismiss",
            _ => "x Remove",
        };
        action_row(
            frame,
            Rect::new(body.x, y + 1, body.width, 1),
            &[
                (remove, state.is_some_and(|s| s != DownloadState::Saved), MouseAction::RemoveSelectedDownload),
                ("t Download next", waiting, MouseAction::DownloadSelectedNext),
                ("Enter Retry song", state == Some(DownloadState::Failed), MouseAction::RetrySelectedDownload),
            ],
            mouse,
        );
    }

    let queued = snap.active > 0 || snap.waiting > 0 || snap.reading_playlist;
    let pause = if snap.paused {
        "p Resume"
    } else if snap.waiting_out {
        "p Try now"
    } else {
        "p Pause"
    };
    let parallel = format!("n {} at once", snap.parallel);
    action_row(
        frame,
        dialog.footer,
        &[
            (pause, queued, MouseAction::ToggleDownloadPause),
            ("s Stop all", queued, MouseAction::StopDownloads),
            ("c Cancel pending", snap.waiting > 0 || snap.reading_playlist, MouseAction::CancelDownloads),
            ("r Retry failed", snap.failed > 0, MouseAction::RetryDownloads),
            (&parallel, true, MouseAction::CycleParallelDownloads),
        ],
        mouse,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn badge(tone: BadgeTone, fraction: Option<f32>) -> DownloadBadge {
        DownloadBadge { tone, position: 2, total: 6, fraction }
    }

    #[test]
    fn badge_offers_shorter_forms_for_narrow_headers() {
        let labels = badge_labels(badge(BadgeTone::Active, Some(0.41)), Symbols::NONE);
        assert_eq!(labels.len(), 3);
        assert!(labels[0].contains("2/6") && labels[0].contains("41%") && labels[0].contains('█'));
        assert!(labels[1].contains("41%") && !labels[1].contains('█'));
        assert_eq!(labels[2].trim(), "↓ 2/6");
        assert!(labels.windows(2).all(|w| display_width(&w[0]) > display_width(&w[1])));
    }

    #[test]
    fn badge_without_a_known_size_shows_only_the_count() {
        let labels = badge_labels(badge(BadgeTone::Active, None), Symbols::NONE);
        assert_eq!(labels.len(), 1);
        assert_eq!(badge_labels(badge(BadgeTone::Failed, None), Symbols::NONE)[0].trim(), "↓ 2 failed");
        assert_eq!(badge_labels(badge(BadgeTone::Done, None), Symbols::NONE)[0].trim(), "↓ 2 saved");
    }

    fn draw(app: &App, width: u16, height: u16) -> (String, MouseMap) {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        let mut mouse = MouseMap::default();
        terminal.draw(|frame| render(frame, app, &mut mouse)).unwrap();
        let buffer = terminal.backend().buffer();
        let text = (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect::<String>() + "\n")
            .collect();
        (text, mouse)
    }

    fn position(mouse: &MouseMap, wanted: MouseAction) -> Option<(u16, u16)> {
        mouse.targets.iter().find_map(|target| match target {
            MouseTarget::Area(area, action) if *action == wanted => Some((area.x, area.y)),
            _ => None,
        })
    }

    #[test]
    fn a_long_queue_scrolls_to_the_picked_song_and_its_buttons_act_on_it() {
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        app.queue_test_downloads(100);
        app.handle_mouse_action(MouseAction::OpenDownloads).unwrap();
        let (text, mouse) = draw(&app, 100, 30);
        assert!(text.contains("0 of 100 songs done") && text.contains("Queued 0 "), "{text}");
        assert!(position(&mouse, MouseAction::RemoveSelectedDownload).is_none(), "nothing is picked yet");
        assert!(text.contains("r Retry failed") && text.contains("n 2 at once"), "{text}");

        app.handle_mouse_action(MouseAction::SelectDownload(70)).unwrap();
        let (text, mouse) = draw(&app, 100, 30);
        assert!(text.contains("Queued 70 ") && !text.contains("Queued 0 "), "{text}");
        assert!(text.contains("song 71 of 100"), "{text}");
        let (x, y) = position(&mouse, MouseAction::RemoveSelectedDownload).unwrap();
        let action = mouse.action_at(x, y).unwrap();
        app.handle_mouse_action(action).unwrap();
        let (text, _) = draw(&app, 100, 30);
        assert!(!text.contains("Queued 70 ") && text.contains("0 of 99 songs done"), "{text}");
    }

    #[test]
    #[ignore = "Downloads two Blender open movies' audio into MTUI_MUSIC_DIR with MTUI_YT_DLP"]
    fn two_real_songs_download_together() {
        assert!(std::env::var_os("MTUI_MUSIC_DIR").is_some());
        let yt = crate::source::youtube::YouTube::new(std::env::var("MTUI_YT_DLP").unwrap())
            .with_js_runtime(std::env::var("MTUI_JS_RUNTIME").ok());
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        app.queue_real_downloads(yt, &["aqz-KE-bpKQ", "eRsGyueVLvQ"]);
        app.handle_mouse_action(MouseAction::OpenDownloads).unwrap();
        let mut most = 0;
        let mut frame = String::new();
        for _ in 0..1800 {
            app.poll_downloads();
            let snap = app.download_snapshot();
            most = most.max(snap.active);
            let next = draw(&app, 80, 16).0;
            if next != frame && (snap.time_left.is_some() || snap.active == 2) {
                frame = next;
            }
            if !app.download_stoppable() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        println!("{frame}\n{}", draw(&app, 80, 16).0);
        assert_eq!(most, 2);
        let snap = app.download_snapshot();
        assert_eq!((snap.done, snap.failed), (2, 0), "{}", app.status);
    }

    #[test]
    fn the_panel_draws_at_any_window_size() {
        let (mut app, _driver, _requests) = crate::app::testing::scenarios::fixture();
        for songs in [0, 40] {
            app.queue_test_downloads(songs);
            app.handle_mouse_action(MouseAction::OpenDownloads).unwrap();
            app.handle_mouse_action(MouseAction::SelectDownload(20)).unwrap();
            for width in [1, 10, 40, 80, 200] {
                for height in [1, 4, 7, 9, 12, 16, 50] {
                    draw(&app, width, height);
                }
            }
        }
    }

    #[test]
    fn time_left_reads_like_an_estimate() {
        let text = |minutes: u64| time_left(Duration::from_secs(minutes * 60));
        assert_eq!(text(0), "under a minute left");
        assert_eq!(text(7), "about 7 min left");
        assert_eq!(text(41), "about 40 min left");
        assert_eq!(text(59), "about 1 h left");
        assert_eq!(text(83), "about 1 h 25 min left");
    }

    #[test]
    fn bars_never_overflow() {
        let (filled, empty) = bar(2.0, 8);
        assert_eq!((filled.chars().count(), empty.chars().count()), (8, 0));
        let (filled, empty) = bar(-1.0, 8);
        assert_eq!((filled.chars().count(), empty.chars().count()), (0, 8));
        assert_eq!(percent(0.455), 46);
    }
}
