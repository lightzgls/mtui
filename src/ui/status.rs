//! Persistent player strip, footer feedback, and volume controls.

use std::time::Duration;

use ratatui::Frame;
use ratatui::buffer::CellDiffOption;
use crate::terminal::navigation::{Icon, current as symbols};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::app::{App, CoverSize, Mode, MouseAction, NowPlaying, RepeatMode, View};
use crate::player::{PlayState, Snapshot};

use super::shell;
use super::mouse::{MouseMap, MouseTarget, button_style};
use super::palette::{ambient, highlight};
use super::player::{
    has_player_identity, player_layout, progress_bar_spans, progress_bar_width, progress_line, volume_bar_width,
    volume_line, VOLUME_ICON_WIDTH, VOLUME_PERCENT_WIDTH,
};
use super::text::{clock, display_width, marquee, padded, truncate};

/// Widest the volume bar is drawn, however much room the panel has. It is a
/// setting rather than a position, so it is deliberately shorter than the
/// progress bar above it -- two bars of the same length read as two of the
/// same thing.
pub(super) const VOLUME_BAR_WIDTH: usize = 12;

/// Most the status bar gives its right-side key hints. The actual column shrinks
/// to each line, returning every unused cell to the mini-player.
pub(super) const HINTS_WIDTH: u16 = 40;

/// Even a narrow active player keeps enough room to identify itself before the
/// hint line is clipped.
pub(super) const MINI_PLAYER_FLOOR: u16 = 12;

/// Space reserved for `vol`, its bar, and the percentage in the persistent
/// player. It is shown only when the full row can still identify the track.
pub(super) const STATUS_VOLUME_WIDTH: u16 = 30;

pub(super) const MIN_WIDTH_WITH_STATUS_VOLUME: u16 = 80;

/// Three four-cell transport buttons: previous, play/pause, and next.
pub(super) const TRANSPORT_WIDTH: u16 = 12;

/// Named rather than inlined into [`hint_line`] so the test that checks they
/// fit [`HINTS_WIDTH`] measures the strings that are actually drawn.
pub(super) const HINTS_EDITING: &str = "Enter search  Esc cancel";

pub(super) const HINTS_BROWSE: &str = ". song actions  ? help";

pub(super) const HINTS_AWAY: &str = ". song actions  ? help";

pub(super) const HINTS_PLAYING: &str = "Tab panels  . song actions  ? help";

pub(super) fn render_status(frame: &mut Frame, app: &App, area: Rect, mouse: &mut MouseMap, sidebar_visible: bool) {
    frame.render_widget(Block::default().style(Style::default().bg(shell::SURFACE)), area);
    let area = shell::footer_content(area);
    let snap = app.snapshot();
    let obscured = app.overlay.is_open() || app.menu().is_some();
    let status = if obscured { "" } else { &app.status };
    let hint = if obscured { "" } else { hint_line(app) };
    let accent = ambient(app);
    let show_identity = if app.view != View::Playing { !sidebar_visible } else {
        app.cover_size == CoverSize::Full || app.now.as_ref().is_none_or(|now| {
            let main = shell::regions(frame.area())[1];
            !has_player_identity(&player_layout(main, now, app.cover.as_ref(), app.splits.size(super::Split::PlayerWidth, main.width)))
        })
    };
    if area.height >= 4 && let Some(now) = &app.now {
        render_active_footer(
            frame,
            FooterContext { now, snap: &snap, status, hint, accent, show_identity },
            area,
            mouse,
        );
        return;
    }
    let track = app.now.as_ref().map(|now| MiniTrack {
        title: &now.title,
        byline: &now.artist,
        duration: now.duration,
    });
    render_player_strip(
        frame,
        PlayerStrip {
            snap: &snap,
            track,
            status,
            hint,
            accent,
            show_identity,
            keys: (app.mode == Mode::Browse).then_some(app.view),
        },
        area,
        mouse,
    );
    if show_identity && let Some(now) = &app.now {
        register_footer_artist(frame, now, &snap, area, mouse);
    }
}

pub(super) struct PlayerStrip<'a> {
    pub(super) snap: &'a Snapshot,
    pub(super) track: Option<MiniTrack<'a>>,
    pub(super) status: &'a str,
    pub(super) hint: &'a str,
    pub(super) accent: Color,
    pub(super) show_identity: bool,
    pub(super) keys: Option<View>,
}

pub(super) struct FooterContext<'a> {
    pub(super) now: &'a NowPlaying,
    pub(super) snap: &'a Snapshot,
    pub(super) status: &'a str,
    pub(super) hint: &'a str,
    pub(super) accent: Color,
    pub(super) show_identity: bool,
}

pub(super) fn render_active_footer(
    frame: &mut Frame,
    context: FooterContext<'_>,
    area: Rect,
    mouse: &mut MouseMap,
) {
    let FooterContext { now, snap, status, hint, accent, show_identity } = context;
    let symbols = symbols();
    let row = |offset| {
        Rect::new(
            area.x,
            area.y + offset,
            area.width,
            u16::from(offset < area.height),
        )
    };
    let top = row(0);
    let wide = area.width >= 114;
    let full_download = !wide || area.width >= 148;
    // Leave space for volume, all five buttons and the right gutter.
    let reserved = if full_download { 82 } else { 73 };
    let control_row = row(1);
    // Odd-width buttons give one-cell glyphs a true center on the terminal grid.
    let side_button = if wide { 5 } else { 3 };
    let transport_width = control_row.width.min(4 * side_button + 7);
    let transport_left = (control_row.width - transport_width) / 2;
    let transport_left = if wide {
        transport_left.min(control_row.width.saturating_sub(transport_width + reserved))
    } else {
        transport_left
    };
    let transport = Rect::new(
        control_row.x + transport_left,
        control_row.y,
        transport_width,
        control_row.height,
    );
    let tools_row = if wide {
        Rect::new(
            transport.right() + 2,
            control_row.y,
            control_row.right() - transport.right() - 6,
            control_row.height,
        )
    } else {
        row(2)
    };

    let regular_tools = tools_row.width >= 54;
    let compact = tools_row.width < 37;
    let action_widths = if regular_tools {
        [10, 9, 9, 8, if full_download { 14 } else { 5 }]
    } else if !compact {
        [8, 7, 7, 6, 5]
    } else if tools_row.width >= 31 {
        [5, 7, 6, 5, 4]
    } else {
        [3, 3, 3, 3, 3]
    };
    let button_width = action_widths.iter().sum::<u16>();
    let gap = if tools_row.width >= 48 && tools_row.width >= button_width + 8 {
        2
    } else {
        u16::from(tools_row.width >= 19)
    };
    let actions_width = button_width + gap * 4;
    let volume_room = if wide {
        tools_row.width.saturating_sub(actions_width + gap)
    } else {
        control_row.right().saturating_sub(transport.right() + 2)
    };
    let volume_width = if volume_room >= 16 {
        volume_room.min(19)
    } else if volume_room >= 10 {
        10
    } else {
        0
    };
    let dock_volume = if wide { volume_width } else { 0 };
    let volume_gap = if dock_volume > 0 { gap } else { 0 };
    let dock_width = tools_row.width.min(dock_volume + volume_gap + actions_width);
    let dock_left = if wide { tools_row.width - dock_width } else { (tools_row.width - dock_width) / 2 };
    let dock = Rect::new(
        tools_row.x + dock_left,
        tools_row.y,
        dock_width,
        tools_row.height,
    );
    let actions_left = dock.x + dock_volume + volume_gap;
    let actions_row = Rect::new(actions_left, dock.y, dock.right() - actions_left, dock.height);
    let [output, like, share, save, download] = Layout::horizontal(action_widths.map(Constraint::Length))
        .spacing(gap)
        .areas(actions_row);
    let volume = if wide {
        Rect::new(dock.x, dock.y, dock_volume, dock.height)
    } else {
        Rect::new(control_row.right() - volume_width, control_row.y, volume_width, control_row.height)
    };
    let muted_feedback = player_feedback(status, !volume.is_empty());
    let failure = snap.error.as_deref();
    let retry = failure
        .filter(|_| snap.state == PlayState::Idle)
        .map(|failure| format!("{failure} · r retry · n skip"));
    let feedback = retry.as_deref().or(failure).unwrap_or(muted_feedback);
    let shortcuts = if wide && mouse.show_key_hints() && !hint.is_empty() && hint != HINTS_EDITING {
        "Space play/pause   ^L like   ^Y share   ^A save   ^D download   ^O output   ^P commands"
    } else {
        hint
    };
    if !show_identity {
        let style = Style::default().fg(if failure.is_some() { Color::Red } else { Color::Gray });
        frame.render_widget(
            Paragraph::new(truncate(feedback, usize::from(top.width))).style(style),
            top,
        );
        if wide {
            render_feedback(frame, "", shortcuts, row(2));
        }
    } else if wide {
        let width = transport.x.saturating_sub(area.x + 2);
        let title = Rect { width, ..top };
        let byline = Rect {
            width,
            ..control_row
        };
        render_footer_identity(
            frame,
            now,
            title,
            byline,
            feedback,
            failure.is_some(),
            mouse,
        );
        render_feedback(frame, "", shortcuts, row(2));
    } else {
        let title_width = if now.artist.is_empty() && feedback.is_empty() {
            top.width
        } else {
            (display_width(&now.title) + 3).min(usize::from(top.width * 2 / 3)) as u16
        };
        let title = Rect {
            width: title_width,
            ..top
        };
        let byline = Rect::new(
            title.right(),
            title.y,
            top.width - title_width,
            title.height,
        );
        render_footer_identity(
            frame,
            now,
            title,
            byline,
            feedback,
            failure.is_some(),
            mouse,
        );
    }

    let [shuffle, previous, toggle, next, repeat] = Layout::horizontal([
        Constraint::Length(side_button),
        Constraint::Length(side_button),
        Constraint::Length(7),
        Constraint::Length(side_button),
        Constraint::Length(side_button),
    ])
    .areas(transport);
    let pause = match snap.state {
        PlayState::Paused | PlayState::Idle => symbols.play(),
        PlayState::Buffering => symbols.nerd_or(Icon::Loading, "~"),
        PlayState::Playing => symbols.nerd_or(Icon::Pause, "II"),
    };
    let repeat_icon = symbols.nerd_or(Icon::Repeat, "R");
    let repeat_label = if now.repeat == RepeatMode::One {
        format!("{repeat_icon}1")
    } else {
        repeat_icon.into()
    };
    let quiet = Style::default().fg(Color::Gray);
    let button = quiet.bg(Color::Rgb(38, 38, 38));
    let active = Style::default().fg(accent);
    for (rect, label, action, style) in [
        (
            shuffle,
            symbols.nerd_or(Icon::Shuffle, "S"),
            MouseAction::ShufflePlayback,
            quiet,
        ),
        (
            previous,
            symbols.nerd_or(Icon::Previous, "<"),
            MouseAction::PreviousTrack,
            button,
        ),
        (
            toggle,
            pause,
            MouseAction::TogglePlayback,
            highlight(accent).add_modifier(Modifier::BOLD),
        ),
        (
            next,
            symbols.nerd_or(Icon::Next, ">"),
            MouseAction::NextTrack,
            button,
        ),
        (
            repeat,
            &repeat_label,
            MouseAction::RepeatPlayback,
            if now.repeat == RepeatMode::Off {
                quiet
            } else {
                active
            },
        ),
    ] {
        let enabled = action != MouseAction::TogglePlayback || snap.state != PlayState::Idle;
        let style = if enabled {
            style
        } else {
            Style::default().fg(Color::DarkGray)
        };
        render_footer_button(frame, rect, label, enabled.then_some(action), style, mouse);
    }

    if !volume.is_empty() {
        frame.render_widget(Block::default().style(Style::default().bg(Color::Rgb(16, 16, 16))), volume);
        let inset = Rect::new(volume.x + 1, volume.y, volume.width - 1, volume.height);
        render_volume_control(frame, snap.volume, inset);
        register_volume_targets(mouse, inset);
    }
    let online = !now.video_id.starts_with("local:");
    let (heart, like_label) = match (now.like_pending, now.liked == Some(true)) {
        (true, _) => (Icon::Loading, "Wait"),
        (false, true) => (Icon::Heart, "Liked"),
        (false, false) => (Icon::HeartOutline, "Like"),
    };
    let like_style = if now.liked == Some(true) { active } else { quiet };
    for (rect, icon, label, short, action, style) in [
        (output, Icon::Output, if compact { "Out" } else { "Output" }, "O",
            Some(MouseAction::ChooseOutput), quiet),
        (like, heart, like_label, "L",
            (online && !now.like_pending).then_some(MouseAction::LikePlaying), like_style),
        (share, Icon::Share, "Share", "Y", online.then_some(MouseAction::SharePlaying), quiet),
        (save, Icon::SaveTrack, "Save", "S", online.then_some(MouseAction::SavePlaying), quiet),
        (download, Icon::Download, if now.downloaded { "Downloaded" } else { "Download" }, "D", online.then_some(MouseAction::DownloadPlaying), quiet),
    ] {
        let label = if tools_row.width < 31 {
            symbols.nerd_or(icon, short).into()
        } else if rect == download && rect.width < 12 {
            if now.downloaded { "OK".into() } else { symbols.nerd_or(icon, "DL").into() }
        } else if regular_tools || (rect == like && !compact) {
            symbols.nerd_label(icon, label)
        } else {
            label.into()
        };
        let style = if action.is_none() { quiet.fg(Color::DarkGray) } else { style };
        render_footer_button(frame, rect, &label, action, style.bg(shell::BUTTON_SURFACE), mouse);
    }
    // Refresh the entire dock, including the blank cells between buttons.
    // The Windows backend uses these cells to anchor labels after icon glyphs.
    let dock = dock.intersection(frame.area());
    if !dock.is_empty() {
        let buffer = frame.buffer_mut();
        for x in dock.x..dock.right() {
            buffer[(x, dock.y)].set_diff_option(CellDiffOption::AlwaysUpdate);
        }
    }
    render_footer_timeline(frame, snap, now.duration, accent, row(3), mouse);
}

fn render_footer_button(
    frame: &mut Frame,
    area: Rect,
    label: &str,
    action: Option<MouseAction>,
    style: Style,
    mouse: &mut MouseMap,
) {
    if area.is_empty() {
        return;
    }
    let width = usize::from(area.width);
    let label_width = display_width(label);
    if label_width > width {
        return;
    }
    let lead = (width - label_width).div_ceil(2);
    let label = padded(&format!("{}{label}", " ".repeat(lead)), width);
    frame.render_widget(Paragraph::new(label).style(style), area);
    if let Some(action) = action {
        mouse.targets.push(MouseTarget::Area(area, action));
    }
}

fn render_footer_identity(
    frame: &mut Frame,
    now: &NowPlaying,
    title: Rect,
    byline: Rect,
    feedback: &str,
    error: bool,
    mouse: &mut MouseMap,
) {
    let shared_row = title.y == byline.y && !byline.is_empty();
    let title_width = if shared_row {
        title.width.saturating_sub(3)
    } else {
        title.width
    };
    frame.render_widget(
        Paragraph::new(truncate(&now.title, usize::from(title_width))).style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        title,
    );
    if shared_row && title.width >= 3 {
        frame.render_widget(
            Paragraph::new(" · ").style(Style::default().fg(Color::DarkGray)),
            Rect::new(title.right() - 3, title.y, 3, 1),
        );
    }
    let width = usize::from(byline.width);
    let artist_limit = if feedback.is_empty() {
        width
    } else {
        width / 2
    };
    let artist = truncate(&now.artist, artist_limit);
    let has_artist = !artist.is_empty();
    let artist_width = display_width(&artist);
    let credits = super::cards::artist_regions(&artist, now.artist_ref.as_ref(), &now.additional_artists);
    let separator = if has_artist && !feedback.is_empty() {
        " · "
    } else {
        ""
    };
    let feedback_width = width.saturating_sub(artist_width + display_width(separator));
    let feedback_style = Style::default().fg(if error { Color::Red } else { Color::Gray });
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(artist, Style::default().fg(Color::Gray)),
            Span::styled(separator, Style::default().fg(Color::DarkGray)),
            Span::styled(truncate(feedback, feedback_width), feedback_style),
        ])),
        byline,
    );
    for (credit, start, width) in credits {
        let artist_area = Rect::new(byline.x + start as u16, byline.y, width as u16, 1);
        super::cards::underline_artist(frame, artist_area);
        let action = if credit == 0 { MouseAction::OpenPlayingArtist }
            else { MouseAction::OpenArtistCredit(crate::app::ArtistCreditSource::Playing, credit) };
        mouse.targets.push(MouseTarget::Area(artist_area, action));
    }
}

fn render_footer_timeline(
    frame: &mut Frame,
    snap: &Snapshot,
    total: Option<Duration>,
    accent: Color,
    area: Rect,
    mouse: &mut MouseMap,
) {
    let elapsed = clock(snap.position);
    let total = total.filter(|duration| !duration.is_zero());
    let duration = total.map(clock).unwrap_or_default();
    let left = display_width(&elapsed);
    let right = display_width(&duration);
    let width = usize::from(area.width);
    let style = Style::default().fg(Color::Gray);
    let bar_width = width.saturating_sub(left + right + 2);
    if let Some(total) = total.filter(|_| bar_width >= 4) {
        let [played, rest] = progress_bar_spans(snap.position, total, bar_width, accent);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(elapsed, style),
                Span::raw(" "),
                played,
                rest,
                Span::raw(" "),
                Span::styled(duration, style),
            ])),
            area,
        );
        if snap.state != PlayState::Idle && snap.error.is_none() {
            mouse.targets.push(MouseTarget::Progress(Rect {
                x: area.x + left as u16 + 1,
                width: bar_width as u16,
                ..area
            }));
        }
    } else {
        let [left, right] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(right as u16)]).areas(area);
        frame.render_widget(
            Paragraph::new(truncate(&elapsed, usize::from(left.width))).style(style),
            left,
        );
        frame.render_widget(Paragraph::new(duration).style(style), right);
    }
}

pub(super) fn register_footer_artist(frame: &mut Frame, now: &NowPlaying, snap: &Snapshot, area: Rect, mouse: &mut MouseMap) {
    if area.height < 2 || now.artist_ref.is_none() || snap.error.is_some() || snap.state == PlayState::Idle { return; }
    let controls = Rect::new(area.x, area.y + 1, area.width, 1);
    let hint_width = if area.height > 2 { 0 } else { display_width(HINTS_PLAYING) as u16 };
    let centered = area.width >= 40;
    let identity = if centered { centered_control_areas(controls, mouse.show_key_hints())[0] }
        else { status_control_areas(controls, true, hint_width)[0] };
    let start = if centered { 1 } else { usize::from(TRANSPORT_WIDTH) } + display_width(&now.title) + 3;
    let width = display_width(&now.artist);
    if start + width > usize::from(identity.width.saturating_sub(1)) || width == 0 { return; }
    let rect = Rect::new(identity.x + start as u16, identity.y, width as u16, 1);
    frame.render_widget(Paragraph::new(now.artist.clone()).style(Style::default().fg(Color::Gray).add_modifier(Modifier::UNDERLINED)), rect);
    mouse.targets.push(MouseTarget::Area(rect, MouseAction::OpenPlayingArtist));
}

pub(super) fn render_player_strip(
    frame: &mut Frame,
    strip: PlayerStrip<'_>,
    area: Rect,
    mouse: &mut MouseMap,
) {
    if area.is_empty() {
        return;
    }
    frame.render_widget(
        Block::default().style(Style::default().bg(shell::SURFACE)),
        area,
    );
    let PlayerStrip {
        snap,
        track,
        status,
        hint,
        accent,
        show_identity,
        keys,
    } = strip;
    let (progress_area, controls_area, hint_area) = if area.height >= 2 {
        let [progress, controls, hints] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .areas(area);
        (Some(progress), controls, hints)
    } else {
        (None, area, Rect::default())
    };

    if snap.state != PlayState::Idle
        && let Some(progress_area) = progress_area
    {
        let total = track.and_then(|track| track.duration);
        frame.render_widget(
            Paragraph::new(progress_line(
                snap,
                total,
                progress_area.width as usize,
                accent,
            )),
            progress_area,
        );
        if let Some(width) = progress_bar_width(snap, total, progress_area.width as usize) {
            mouse.targets.push(MouseTarget::Progress(Rect {
                width: width as u16,
                ..progress_area
            }));
        }
    }
    if snap.state == PlayState::Idle
        && let Some(progress) = progress_area
    {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "─".repeat(progress.width as usize),
                Style::default().fg(Color::Rgb(38, 38, 38)),
            ))),
            progress,
        );
    }

    if (area.width >= 40 || !show_identity) && snap.state != PlayState::Idle && snap.error.is_none() {
        let [identity, transport, volume] = centered_control_areas(controls_area, mouse.show_key_hints());
        let title = track.map_or(snap.title.as_str(), |track| track.title);
        let artist = track.map_or("", |track| track.byline);
        let room = identity.width.saturating_sub(2) as usize;
        let details = if artist.is_empty() { title.to_owned() } else { format!("{title} · {artist}") };
        let line = if display_width(&details) <= room {
            Line::from(vec![
                Span::raw(" "),
                Span::styled(title.to_owned(), Style::default().fg(Color::White).add_modifier(Modifier::BOLD)),
                Span::styled(if artist.is_empty() { String::new() } else { format!(" · {artist}") }, Style::default().fg(Color::Gray)),
            ])
        } else {
            Line::from(Span::styled(format!(" {}", marquee(&details, room)), Style::default().fg(Color::White)))
        };
        if show_identity {
            frame.render_widget(Paragraph::new(line), identity);
        }
        let symbol = match snap.state {
            PlayState::Paused => symbols().play(),
            PlayState::Buffering => symbols().nerd_or(Icon::Loading, "~"),
            _ => symbols().nerd_or(Icon::Pause, "II"),
        };
        render_centered_transport(frame, symbol, highlight(accent).add_modifier(Modifier::BOLD), transport, keys, mouse);
        if volume.width > 0 {
            render_volume_control(frame, snap.volume, volume);
            register_volume_targets(mouse, volume);
        }
        render_feedback(frame, player_feedback(status, volume.width > 0), hint, hint_area);
        return;
    }

    let [now_playing, volume, hints] = status_control_areas(
        controls_area,
        snap.state != PlayState::Idle,
        if hint_area.height > 0 {
            0
        } else {
            display_width(hint) as u16
        },
    );

    frame.render_widget(
        Paragraph::new(mini_player_line(
            snap,
            track,
            status,
            progress_area.is_none(),
            (now_playing.width as usize).saturating_sub(1),
            accent,
        )),
        now_playing,
    );
    if snap.state != PlayState::Idle && snap.error.is_none() && now_playing.width > 0 {
        register_transport_targets(mouse, now_playing);
    }
    if volume.width > 0 {
        render_volume_control(frame, snap.volume, volume);
        register_volume_targets(mouse, volume);
    }
    let hints = if hint_area.height > 0 {
        hint_area
    } else {
        hints
    };
    render_feedback(frame, if snap.state == PlayState::Idle { "" } else {
        player_feedback(status, volume.width > 0)
    }, hint, hints);
}

/// The volume control already reports successful changes; errors still need feedback.
pub(super) fn player_feedback(status: &str, volume_visible: bool) -> &str {
    let volume_change = matches!(status, "muted" | "muted -- press m or click mut to restore volume")
        || status.strip_prefix("volume ").and_then(|value| value.strip_suffix('%'))
            .and_then(|value| value.parse::<u8>().ok()).is_some_and(|value| value <= 100);
    if volume_visible && volume_change { "" } else { status }
}

/// Feedback owns its row even while transport is active. Narrow windows keep
/// the result of the last action; the menus still expose the shortcut list.
pub(super) fn render_feedback(frame: &mut Frame, status: &str, hint: &str, area: Rect) {
    if area.is_empty() { return; }
    let area = Rect { height: 1, ..area };
    let hint_width = if status.is_empty() { area.width }
        else if area.width >= 90 { (display_width(hint) as u16).min(area.width / 2) } else { 0 };
    let status_width = area.width.saturating_sub(hint_width + u16::from(hint_width > 0 && !status.is_empty()) * 2);
    frame.render_widget(Paragraph::new(truncate(status, status_width as usize))
        .style(Style::default().fg(Color::Gray)), Rect { width: status_width, ..area });
    if hint_width > 0 {
        frame.render_widget(Paragraph::new(truncate(hint, hint_width as usize))
            .style(Style::default().fg(Color::Gray)).alignment(ratatui::layout::Alignment::Right),
            Rect::new(area.right() - hint_width, area.y, hint_width, 1));
    }
}

/// Artwork can dominate the page while transport stays in one predictable place.
pub(super) fn centered_control_areas(area: Rect, show_keys: bool) -> [Rect; 3] {
    let transport_width = if show_keys && area.width >= 110 { 33 }
        else if area.width < TRANSPORT_WIDTH { area.width.min(3) } else { TRANSPORT_WIDTH };
    let left = area.width.saturating_sub(transport_width) / 2;
    let volume_width = if area.width >= MIN_WIDTH_WITH_STATUS_VOLUME {
        STATUS_VOLUME_WIDTH.min(area.width.saturating_sub(left + transport_width))
    } else { 0 };
    [
        Rect::new(area.x, area.y, left, area.height),
        Rect::new(area.x + left, area.y, transport_width, area.height),
        Rect::new(area.right() - volume_width, area.y, volume_width, area.height),
    ]
}

pub(super) fn centered_label(label: &str, width: usize) -> String {
    let left = width.saturating_sub(display_width(label)) / 2;
    padded(&format!("{}{label}", " ".repeat(left)), width)
}

pub(super) fn render_centered_transport(frame: &mut Frame, symbol: &str, toggle_style: Style, area: Rect, keys: Option<View>, mouse: &mut MouseMap) {
    if area.width < 33 {
        frame.render_widget(Paragraph::new(transport_line(symbol, toggle_style, usize::from(area.width))), area);
        register_transport_targets(mouse, area);
        return;
    }
    for (index, label, key, action, style) in [
        (0, symbols().nerd_or(Icon::Previous, "‹‹"), (keys == Some(View::Playing)).then_some("p"), MouseAction::PreviousTrack, Style::default().fg(Color::Gray)),
        (1, symbol, keys.map(|_| "Space"), MouseAction::TogglePlayback, toggle_style),
        (2, symbols().nerd_or(Icon::Next, "››"), (keys == Some(View::Playing)).then_some("n"), MouseAction::NextTrack, Style::default().fg(Color::Gray)),
    ] {
        let rect = Rect::new(area.x + index * 11, area.y, 11, area.height);
        let mut line = mouse.hinted_label(label, key, rect.width);
        let padding = usize::from(rect.width).saturating_sub(line.width());
        line.spans.insert(0, Span::raw(" ".repeat(padding / 2)));
        line.spans.push(Span::raw(" ".repeat(padding - padding / 2)));
        frame.render_widget(Paragraph::new(button_style(line, style)), rect);
        mouse.targets.push(MouseTarget::Area(rect, action));
    }
}

pub(super) fn transport_line(symbol: &str, toggle_style: Style, width: usize) -> Line<'static> {
    if width < TRANSPORT_WIDTH as usize {
        return Line::from(Span::styled(centered_label(symbol, width.min(3)), toggle_style));
    }
    Line::from(vec![
        Span::styled(centered_label(symbols().nerd_or(Icon::Previous, "‹‹"), 4), Style::default().fg(Color::Gray)),
        Span::styled(centered_label(symbol, 4), toggle_style),
        Span::styled(centered_label(symbols().nerd_or(Icon::Next, "››"), 4), Style::default().fg(Color::Gray)),
    ])
}

pub(super) fn status_control_areas(area: Rect, active: bool, requested_hint_width: u16) -> [Rect; 3] {
    let volume_width = if active && area.width >= MIN_WIDTH_WITH_STATUS_VOLUME {
        STATUS_VOLUME_WIDTH
    } else {
        0
    };
    let hint_width = requested_hint_width.min(HINTS_WIDTH).min(
        area.width
            .saturating_sub(volume_width)
            .saturating_sub(MINI_PLAYER_FLOOR.min(area.width)),
    );
    Layout::horizontal([
        Constraint::Min(0),
        Constraint::Length(volume_width),
        Constraint::Length(hint_width),
    ])
    .areas(area)
}

pub(super) fn register_transport_targets(mouse: &mut MouseMap, area: Rect) {
    if area.width >= TRANSPORT_WIDTH {
        mouse.targets.extend([
            MouseTarget::Area(
                Rect::new(area.x, area.y, 4, 1),
                MouseAction::PreviousTrack,
            ),
            MouseTarget::Area(
                Rect::new(area.x + 4, area.y, 4, 1),
                MouseAction::TogglePlayback,
            ),
            MouseTarget::Area(
                Rect::new(area.x + 8, area.y, 4, 1),
                MouseAction::NextTrack,
            ),
        ]);
    } else {
        mouse.targets.push(MouseTarget::Area(
            Rect::new(area.x, area.y, area.width.min(3), 1),
            MouseAction::TogglePlayback,
        ));
    }
}

pub(super) fn register_volume_targets(mouse: &mut MouseMap, area: Rect) {
    mouse.targets.push(MouseTarget::VolumeControl(area));
    let inner = volume_control_inner(area);
    if inner.x > area.x {
        mouse.targets.push(MouseTarget::Area(Rect::new(area.x, area.y, 3, area.height.min(1)), MouseAction::AdjustVolume(false)));
        mouse.targets.push(MouseTarget::Area(Rect::new(area.right() - 3, area.y, 3, area.height.min(1)), MouseAction::AdjustVolume(true)));
    }
    let area = inner;
    let icon_width = VOLUME_ICON_WIDTH as u16;
    mouse.targets.push(MouseTarget::Area(
        Rect::new(area.x, area.y, icon_width.min(area.width), 1),
        MouseAction::ToggleMute,
    ));
    let bar_width = volume_bar_width(area.width as usize);
    if bar_width >= 4 {
        mouse.targets.push(MouseTarget::Volume(Rect::new(
            area.x + icon_width,
            area.y,
            bar_width as u16,
            1,
        )));
    }
}

pub(super) fn volume_control_inner(area: Rect) -> Rect {
    if area.width >= 19 {
        Rect::new(area.x + 4, area.y, area.width - 8, area.height)
    } else {
        Rect { width: area.width.saturating_sub(1), ..area }
    }
}

pub(super) fn render_volume_control(frame: &mut Frame, volume: f32, area: Rect) {
    let inner = volume_control_inner(area);
    let line = volume_line(volume, usize::from(inner.width));
    let label_end = inner.x.saturating_add(line.width() as u16);
    let label = Rect::new(label_end - VOLUME_PERCENT_WIDTH as u16, inner.y, VOLUME_PERCENT_WIDTH as u16 + 1, 1)
        .intersection(area)
        .intersection(frame.area());
    frame.render_widget(Paragraph::new(line), inner);
    // Resend the blanks on both sides of the digits to clear stale console cells.
    if !label.is_empty() {
        let buffer = frame.buffer_mut();
        for x in label.x..label.right() {
            buffer[(x, label.y)].set_diff_option(CellDiffOption::AlwaysUpdate);
        }
    }
    if inner.x > area.x {
        for (x, label) in [(area.x, symbols().nerd_or(Icon::Minus, "-")), (area.right() - 3, symbols().nerd_or(Icon::Plus, "+"))] {
            frame.render_widget(Paragraph::new(centered_label(label, 3)).style(Style::default().fg(Color::White).bg(shell::SURFACE)), Rect::new(x, area.y, 3, area.height.min(1)));
        }
    }
}

/// The key hints name navigation entry points rather than repeating every
/// command. The shared menus carry the full command vocabulary.
///
/// Mode matters as much as view: in the search box every printable key is text,
/// so only Enter and Esc are advertised there.
pub(super) fn hint_line(app: &App) -> &'static str {
    if !app.show_key_hints { "" }
    else if app.mode == Mode::Editing {
        HINTS_EDITING
    } else if app.view == View::Library {
        ". item actions  ? help"
    } else if app.view == View::Playing {
        HINTS_PLAYING
    } else if app.now.is_some() {
        HINTS_AWAY
    } else {
        HINTS_BROWSE
    }
}

#[derive(Clone, Copy)]
pub(super) struct MiniTrack<'a> {
    pub(super) title: &'a str,
    pub(super) byline: &'a str,
    pub(super) duration: Option<Duration>,
}

/// Persistent playback state for the bar along the bottom.
///
/// `progress` is false while the player page already has a clock and scrubber.
/// The helper takes only render data so every width and player state can be
/// tested without opening an audio device through [`App`].
pub(super) fn mini_player_line(
    snap: &Snapshot,
    track: Option<MiniTrack<'_>>,
    idle_status: &str,
    progress: bool,
    width: usize,
    ambient: Color,
) -> Line<'static> {
    if width == 0 {
        return Line::default();
    }

    // An error outranks everything else -- it is the thing the user must see.
    if let Some(err) = &snap.error {
        let err = if snap.state == PlayState::Idle && track.is_some() {
            format!("{err} · r retry · n skip")
        } else {
            err.clone()
        };
        return Line::from(Span::styled(
            format!(" {}", truncate(&err, width.saturating_sub(1))),
            Style::default().fg(Color::Red),
        ));
    }

    let (symbol, colour) = match snap.state {
        PlayState::Idle => ("-", Color::DarkGray),
        PlayState::Buffering => (symbols().nerd_or(Icon::Loading, "~"), Color::Yellow),
        PlayState::Playing => (symbols().nerd_or(Icon::Pause, "II"), Color::Green),
        PlayState::Paused => (symbols().play(), Color::Yellow),
    };

    if snap.state == PlayState::Idle {
        return Line::from(Span::styled(
            format!(" {}", truncate(idle_status, width.saturating_sub(1))),
            Style::default().fg(Color::DarkGray),
        ));
    }

    let mut spans = transport_line(symbol, Style::default().fg(colour), width).spans;
    let mut remaining = width.saturating_sub(
        spans
            .iter()
            .map(|span| display_width(&span.content))
            .sum::<usize>(),
    );

    const BAR_WIDTH: usize = 5;
    const TEXT_FLOOR: usize = 8;
    if progress {
        let total = track
            .and_then(|track| track.duration)
            .filter(|total| !total.is_zero());
        let time = match total {
            Some(total) => format!("{}/{}", clock(snap.position), clock(total)),
            None => clock(snap.position),
        };
        let time_cost = display_width(&time) + 2;
        if remaining >= time_cost + TEXT_FLOOR {
            if let Some(total) =
                total.filter(|_| remaining >= BAR_WIDTH + 1 + time_cost + TEXT_FLOOR)
            {
                let filled = ((snap.position.as_secs_f64() / total.as_secs_f64()).min(1.0)
                    * BAR_WIDTH as f64)
                    .round() as usize;
                spans.extend([
                    Span::styled(
                        "━".repeat(filled),
                        Style::default().fg(ambient).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "─".repeat(BAR_WIDTH - filled),
                        Style::default().fg(Color::DarkGray),
                    ),
                    Span::raw(" "),
                ]);
                remaining = remaining.saturating_sub(BAR_WIDTH + 1);
            }
            spans.push(Span::styled(
                format!("{time}  "),
                Style::default().fg(Color::Gray),
            ));
            remaining = remaining.saturating_sub(time_cost);
        }
    }

    let title = track.map_or(snap.title.as_str(), |track| track.title);
    let byline = track.map_or("", |track| track.byline);
    let details = if byline.is_empty() {
        title.to_string()
    } else {
        format!("{title} · {byline}")
    };
    if !details.is_empty() && remaining > 0 {
        if !byline.is_empty() && display_width(&details) <= remaining {
            spans.extend([
                Span::styled(
                    truncate(title, remaining),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(" · ", Style::default().fg(Color::DarkGray)),
                Span::styled(byline.to_string(), Style::default().fg(Color::Gray)),
            ]);
        } else {
            spans.push(Span::styled(
                marquee(&details, remaining),
                Style::default().add_modifier(Modifier::BOLD),
            ));
        }
    }
    Line::from(spans)
}
