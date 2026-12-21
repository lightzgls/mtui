//! Day groups for the local journal and a compact list for offline files.

use chrono::{DateTime, Local, NaiveDate};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::Line,
    widgets::{Block, Paragraph},
};

use crate::app::{App, MouseAction};
use crate::ui::{
    mouse::{MouseMap, MouseTarget},
    palette::{ambient, highlight},
    shell,
    text::truncate,
};

fn local_time(unix: u64) -> Option<DateTime<Local>> {
    DateTime::from_timestamp(i64::try_from(unix).ok()?, 0).map(|utc| utc.with_timezone(&Local))
}

fn day_heading(day: Option<NaiveDate>, today: NaiveDate) -> String {
    match day {
        Some(d) if d == today => "Today".into(),
        Some(d) if Some(d) == today.pred_opt() => "Yesterday".into(),
        Some(d) => d.format("%a, %d %b %Y").to_string(),
        None => "Unknown date".into(),
    }
}

pub(in crate::ui) fn render(frame: &mut Frame, app: &mut App, area: Rect, mouse: &mut MouseMap) {
    render_list(frame, app, shell::inset(area), mouse);
}

pub(super) fn render_list(frame: &mut Frame, app: &mut App, area: Rect, mouse: &mut MouseMap) {
    if area.is_empty() {
        return;
    }
    if app.offline_tab() {
        super::browse::render_offline(frame, app, area, mouse);
        return;
    }
    let accent = ambient(app);
    let loading = app.page_loading();
    let use_images = app.protocol_images() && !app.overlay.is_open() && app.menu().is_none();
    let history = &mut app.listening_history;
    let mut heading = format!("Listening history · {}", history.rows.len());
    if area.width >= 53 {
        heading.push_str(&format!(
            " · {}h {:02}m",
            history.seconds / 3600,
            history.seconds / 60 % 60
        ));
    }
    if history.editing || !history.query.is_empty() {
        heading = format!(
            "Filter · {}{}  ({})",
            history.query,
            if history.editing { "▏" } else { "" },
            history.rows.len()
        );
    } else if area.width >= 66 {
        heading.push_str("    f Filter    r Refresh");
    } else if area.width >= 36 {
        heading.push_str("   f Filter");
    }
    frame.render_widget(
        Paragraph::new(truncate(&heading, area.width as usize)).style(Style::default().fg(accent)),
        Rect::new(area.x, area.y, area.width, 1),
    );
    let rows = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    if rows.is_empty() {
        return;
    }
    if loading || history.error.is_some() || history.rows.is_empty() {
        let message = if loading {
            "Loading listening history…"
        } else if let Some(error) = history.error.as_deref() {
            error
        } else if !history.query.is_empty() {
            "No matches. Esc clears the filter."
        } else {
            "No plays recorded yet."
        };
        frame.render_widget(
            Paragraph::new(message).wrap(ratatui::widgets::Wrap { trim: true }),
            rows,
        );
        return;
    }
    if rows.height < 3 {
        let visible = usize::from(rows.height);
        history.viewport(visible);
        let history = &app.listening_history;
        for (slot, play) in history
            .rows
            .iter()
            .skip(history.offset)
            .take(visible)
            .enumerate()
        {
            let index = history.offset + slot;
            let row = Rect::new(rows.x, rows.y + slot as u16, rows.width, 1);
            let song = if play.artist.is_empty() {
                play.title.clone()
            } else {
                format!("{} · {}", play.title, play.artist)
            };
            let style = if index == history.selected {
                highlight(accent)
            } else {
                Style::default()
            };
            frame.render_widget(
                Paragraph::new(truncate(&song, row.width as usize)).style(style),
                row,
            );
            mouse
                .targets
                .push(MouseTarget::Area(row, MouseAction::PlayHistoryTrack(index)));
        }
        app.want_art(Vec::new());
        return;
    }

    // Count actual lines back from the cursor, including each date heading.
    // The first visible song always gets its day, even halfway through a group.
    let day = |i: usize| local_time(history.rows[i].at).map(|t| t.date_naive());
    let stride = if rows.height >= 10 { 3 } else { 2 };
    history.selected = history.selected.min(history.rows.len() - 1);
    let mut first = history.selected;
    let mut used = 3;
    while first > 0 {
        let extra = stride + u16::from(day(first - 1) != day(first));
        if used + extra > rows.height {
            break;
        }
        first -= 1;
        used += extra;
    }
    history.offset = history.offset.clamp(first, history.selected);
    let today = Local::now().date_naive();
    let mut images = use_images.then_some((&mut app.images, app.graphics));
    let mut wanted = Vec::new();
    let mut y = rows.y;
    let mut previous = None;
    let mut visible = 0;
    for (index, play) in history.rows.iter().enumerate().skip(history.offset) {
        let time = local_time(play.at);
        let date = time.map(|t| t.date_naive());
        let new_day = index == history.offset || date != previous;
        if rows.bottom().saturating_sub(y) < 2 + u16::from(new_day) {
            break;
        }
        if new_day {
            frame.render_widget(
                Paragraph::new(truncate(&day_heading(date, today), rows.width as usize))
                    .style(Style::default().fg(accent).bold()),
                Rect::new(rows.x, y, rows.width, 1),
            );
            y += 1;
        }
        previous = date;
        let row = Rect::new(rows.x, y, rows.width, 2);
        let selected = index == history.selected;
        let style = if selected {
            highlight(accent)
        } else {
            Style::default()
        };
        let muted = if selected {
            style
        } else {
            Style::default().fg(Color::Gray)
        };
        frame.render_widget(Block::default().style(style), row);
        let thumb = if row.width >= 16 {
            super::browse::square_cols(2, app.graphics).clamp(3, 7)
        } else {
            0
        };
        if thumb > 0 {
            let tile = Rect::new(row.x, y, thumb, 2);
            if play.id.starts_with("local:") {
                frame.render_widget(Paragraph::new("♪").centered().style(muted), tile);
            } else {
                let url = crate::source::cover::thumb_url(&play.id);
                wanted.push((play.id.clone(), Some(url)));
                crate::ui::cards::render_tile(
                    frame,
                    app.art.get(&play.id),
                    &play.id,
                    tile,
                    &mut images,
                );
            }
        }
        let x = row.x + thumb + u16::from(thumb > 0);
        let meta = if row.width >= 32 { 9 } else { 0 };
        let width = row.right().saturating_sub(x + meta);
        frame.render_widget(
            Paragraph::new(truncate(&play.title, width as usize)).style(style.bold()),
            Rect::new(x, y, width, 1),
        );
        frame.render_widget(
            Paragraph::new(truncate(
                &if app.art.downloaded.contains(&play.id) {
                    format!("Downloaded · {}", play.artist)
                } else {
                    play.artist.clone()
                },
                width as usize,
            ))
            .style(muted),
            Rect::new(x, y + 1, width, 1),
        );
        if meta > 0 {
            let clock = time
                .map(|t| t.format("%H:%M").to_string())
                .unwrap_or_default();
            let listened = format!("{}:{:02}", play.listened / 60, play.listened % 60);
            frame.render_widget(
                Paragraph::new(vec![Line::from(clock), Line::from(listened)])
                    .right_aligned()
                    .style(muted),
                Rect::new(row.right() - meta + 1, y, meta - 2, 2),
            );
        }
        mouse
            .targets
            .push(MouseTarget::Area(row, MouseAction::PlayHistoryTrack(index)));
        visible += 1;
        y = y.saturating_add(stride);
    }
    history.visible = visible;
    app.want_art(wanted);
}
