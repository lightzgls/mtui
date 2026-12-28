//! Shared navigation chrome. Geometry, rendering, and mouse targets are kept
//! together so a visible button always owns exactly the cells it draws in.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_segmentation::UnicodeSegmentation;

use crate::app::{Mode, MouseAction, View};
use crate::terminal::navigation::{Icon, Symbols};

use super::{
    HEADER_HEIGHT, HERO_HEIGHT, INFO_HEIGHT, MIN_WIDTH_WITH_COVER, PANEL_MIN_WIDTH, STATUS_HEIGHT,
};
use super::mouse::{MouseMap, MouseTarget};
use super::palette::highlight;
use super::text::{display_width, truncate};

pub(super) const BACKGROUND: Color = Color::Rgb(12, 12, 12);
pub(super) const SURFACE: Color = Color::Rgb(26, 26, 26);
/// Behind the row or card under the cursor.
pub(super) const SELECTED: Color = Color::Rgb(38, 38, 38);
pub(super) const BUTTON_SURFACE: Color = Color::Rgb(44, 44, 44);
/// The lines between the sections of a page, and the frame of the sidebar.
pub(super) const EDGE: Color = Color::Rgb(74, 74, 74);
/// Narrowest search field that still leaves room to type a query.
const MIN_SEARCH_WIDTH: u16 = 20;

pub(super) fn regions(area: Rect) -> [Rect; 3] {
    let [header, content, _, status] = Layout::vertical([
        Constraint::Length(HEADER_HEIGHT),
        Constraint::Min(1),
        // At 20 rows the split player still needs this row for its cover and byline.
        Constraint::Length(u16::from(area.height > 20)),
        Constraint::Length(STATUS_HEIGHT),
    ])
    .areas(area);
    [header, content, status]
}

/// Whether the sidebar has a frame. Lower windows need the rows for what is in
/// it, and part it from the page with a line.
pub(super) fn has_frame(page: Rect) -> bool {
    page.height >= 13
}

/// What a page keeps free on either side.
pub(super) fn margin(width: u16) -> u16 {
    match width {
        80.. => 3,
        40.. => 2,
        24.. => 1,
        _ => 0,
    }
}

pub(super) fn inset(area: Rect) -> Rect {
    let margin = margin(area.width);
    Rect::new(
        area.x + margin,
        area.y,
        area.width.saturating_sub(margin * 2),
        area.height,
    )
}

/// Keep footer text off the side edges and reserve a blank row below actions.
pub(super) fn footer_content(area: Rect) -> Rect {
    let mut inner = inset(area);
    if inner.height >= STATUS_HEIGHT {
        inner.height -= 1;
    }
    inner
}

/// Extra side padding on normal panels, retaining compact tabs at the floor.
pub(super) fn panel_inset(area: Rect) -> Rect {
    let margin = if area.width >= 40 {
        2
    } else {
        area.width.min(2) / 2
    };
    Rect::new(
        area.x + margin,
        area.y,
        area.width.saturating_sub(margin * 2),
        area.height,
    )
}

pub(super) struct PlayerAreas {
    pub hero: Option<Rect>,
    pub art: Option<Rect>,
    pub info: Option<Rect>,
    /// The line between them, which can be dragged.
    pub divider: Option<Rect>,
    pub panel: Rect,
}

/// Small windows retain track identity above the tabs. Wide windows reserve
/// the left side for artwork and the right side for all four player panels.
pub(super) fn player_areas(area: Rect, requested_width: Option<u16>) -> PlayerAreas {
    if area.width < MIN_WIDTH_WITH_COVER {
        return lyrics_areas(area);
    }

    let margin = margin(area.width);
    // At normal widths keep title, artist, duration, and their gaps visible.
    let minimum = margin + if area.width >= 96 { 46 } else { PANEL_MIN_WIDTH };
    let panel_width = requested_width.map_or_else(
        || (area.width * 2 / 5).max(minimum),
        |width| width.clamp(margin + PANEL_MIN_WIDTH, area.width - 22),
    );
    let [left, divider, panel] = Layout::horizontal([
        Constraint::Min(1),
        Constraint::Length(2),
        Constraint::Length(panel_width),
    ])
    .areas(area);
    let left = inset(left);
    let info_height = if left.height >= 18 { INFO_HEIGHT } else { 3 };
    let (art, info) = if left.height > info_height {
        let [art, info] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(info_height)]).areas(left);
        (Some(art), info)
    } else {
        (None, left)
    };
    PlayerAreas {
        hero: None,
        art,
        info: Some(info),
        // Ends in line with the bars above and below it.
        panel: Rect { x: panel.x + 2, width: panel.width.saturating_sub(margin + 2), ..panel },
        divider: Some(Rect::new(
            divider.x + divider.width / 2,
            divider.y,
            1,
            divider.height,
        )),
    }
}

/// Reading mode is explicit and retains track identity above the full-width panel.
pub(super) fn lyrics_areas(area: Rect) -> PlayerAreas {
    let (hero, panel) = if area.height >= HERO_HEIGHT + 6 {
        let [hero, panel] =
            Layout::vertical([Constraint::Length(HERO_HEIGHT), Constraint::Min(0)]).areas(area);
        (Some(inset(hero)), panel)
    } else {
        (None, area)
    };
    PlayerAreas {
        hero,
        art: None,
        info: None,
        divider: None,
        panel: inset(panel),
    }
}

pub(super) struct Header<'a> {
    pub mode: Mode,
    pub view: View,
    pub query: &'a str,
    pub query_cursor: usize,
    pub can_go_back: bool,
    pub accent: Color,
    pub has_player: bool,
    pub accepts_input: bool,
    pub symbols: Symbols,
    pub downloads: Option<crate::app::DownloadBadge>,
}

fn header_areas(area: Rect, show_keys: bool, has_player: bool) -> [Rect; 7] {
    let area = inset(area);
    let row = Rect::new(
        area.x,
        area.y + u16::from(area.height >= 3),
        area.width,
        area.height.min(1),
    );
    let gap = if row.width >= 86 { 2 } else { 1 };
    let brand = if row.width >= 104 { 9 } else { 0 };
    let roomy = show_keys && row.width >= 110;
    let back = if roomy { 12 } else if row.width >= 36 { 8 } else if row.width >= 24 { 3 } else { 0 };
    let home = if roomy { 10 } else if row.width >= 48 { 8 } else { 0 };
    let library = if roomy { 13 } else if row.width >= 64 { 11 } else { 0 };
    let player = if roomy { 13 }
        else if row.width >= 86 || (has_player && row.width >= 28) { 11 }
        else { 0 };
    let menu = if roomy { 11 } else if row.width >= 16 { 8 } else { 0 };
    let mut x = row.x;
    let navigation = [brand, back, home, library, player].map(|width| {
        let rect = Rect::new(x, row.y, width, row.height);
        if width > 0 {
            x += width + gap;
        }
        rect
    });
    let menu = Rect::new(row.right() - menu, row.y, menu, row.height);
    let search_right = menu.x.saturating_sub(if menu.is_empty() { 0 } else { gap });
    let input = Rect::new(x, row.y, search_right.saturating_sub(x), row.height);
    let [brand, back, home, library, player] = navigation;
    [brand, back, home, library, player, input, menu]
}

pub(super) fn render_header(
    frame: &mut Frame,
    area: Rect,
    header: Header<'_>,
    mouse: &mut MouseMap,
) {
    let [brand, back, home, library, player, input, menu] = header_areas(area, mouse.show_key_hints(), header.has_player);
    // Download progress takes the right end of the search field, and only when
    // enough of the field is left to type in.
    let (input, badge) = match header.downloads {
        Some(info) if input.height > 0 => {
            super::modals::downloads::badge_labels(info, header.symbols)
                .into_iter()
                .map(|label| (display_width(&label) as u16, label))
                .find(|(width, _)| input.width >= width + 1 + MIN_SEARCH_WIDTH)
                .map_or((input, None), |(width, label)| {
                    let field = Rect { width: input.width - width - 1, ..input };
                    let area = Rect::new(field.right() + 1, input.y, width, input.height);
                    (field, Some((area, label, info.tone)))
                })
        }
        _ => (input, None),
    };
    let compact = inset(area).width < 86;
    let arrow = header.symbols.nerd_or(Icon::Back, "<");
    let back_label = if back.width >= 8 { format!("{arrow} Back") } else { arrow.into() };
    let back_style = Style::default().fg(if header.can_go_back { Color::Gray } else { Color::DarkGray }).bg(SURFACE);
    frame.render_widget(
        Paragraph::new(mouse.hinted_label(&back_label, (!compact).then_some("Esc"), back.width.saturating_sub(2)))
            .style(back_style).alignment(Alignment::Center),
        back,
    );
    if !back.is_empty() && header.can_go_back {
        mouse.targets.push(MouseTarget::Area(back, MouseAction::GoBack));
    }
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("▂▄▆▃ ", Style::default().fg(header.accent)),
            Span::styled("MTUI", Style::default().add_modifier(Modifier::BOLD)),
        ])),
        brand,
    );
    for (icon, label, rect, active, enabled, action) in [
        (Icon::Library, "Library", library, header.view == View::Library, true, MouseAction::OpenLibrary),
        (
            Icon::Home,
            "Home",
            home,
            header.view == View::Home,
            true,
            MouseAction::GoHome,
        ),
        (
            Icon::Playing,
            "Playing",
            player,
            header.view == View::Playing,
            header.has_player,
            MouseAction::OpenPlayer,
        ),
        (
            Icon::Menu,
            "Menu",
            menu,
            false,
            true,
            MouseAction::OpenAppMenu,
        ),
    ] {
        let style = if active {
            highlight(header.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(if enabled {
                Color::Gray
            } else {
                Color::DarkGray
            }).bg(SURFACE)
        };
        let key = match action {
            MouseAction::GoHome => "H", MouseAction::OpenLibrary => "L",
            MouseAction::OpenPlayer => "P", _ => "^K",
        };
        frame.render_widget(
            Paragraph::new(super::button_style(mouse.hinted_label(&header.symbols.label(icon, label),
                (!compact && (header.mode == Mode::Browse || action == MouseAction::OpenAppMenu)).then_some(key), rect.width.saturating_sub(2)), style)).style(style)
            .alignment(Alignment::Center),
            rect,
        );
        if rect.width > 0 && rect.height > 0 && enabled {
            mouse.targets.push(MouseTarget::Area(rect, action));
        }
    }

    let prefix = match (header.symbols.symbol(Icon::Search), !compact && mouse.show_key_hints()) {
        ("", false) => " ".into(),
        ("", true) => " / ".into(),
        (icon, false) => format!(" {icon} "),
        (icon, true) => format!(" {icon} / "),
    };
    let field = input;
    let room = usize::from(field.width).saturating_sub(display_width(&prefix) + 1);
    let editing = header.mode == Mode::Editing;
    let (text, caret) = if header.query.is_empty() && !editing {
        let prompt = if room >= display_width("Search songs, albums, artists") {
            "Search songs, albums, artists"
        } else {
            "Search"
        };
        (truncate(prompt, room), 0)
    } else if editing {
        visible_query(header.query, header.query_cursor, room)
    } else {
        (truncate(header.query, room), 0)
    };
    let cursor_offset = display_width(&prefix) + caret;
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(prefix, Style::default().fg(header.accent)),
            Span::styled(
                text,
                Style::default().fg(if editing { Color::White } else { Color::Gray }),
            ),
        ]))
        .style(Style::default().bg(SURFACE)),
        field,
    );
    if input.width > 0 && input.height > 0 {
        mouse
            .targets
            .push(MouseTarget::Area(input, MouseAction::EditSearch));
        if editing && header.accepts_input {
            let offset = cursor_offset.min(field.width.saturating_sub(1) as usize) as u16;
            frame.set_cursor_position((
                field.x + offset,
                input.y,
            ));
        }
    }
    if let Some((badge_area, label, tone)) = badge {
        frame.render_widget(
            Paragraph::new(label)
                .style(super::modals::downloads::badge_style(tone, header.accent)),
            badge_area,
        );
        mouse
            .targets
            .push(MouseTarget::Area(badge_area, MouseAction::OpenDownloads));
    }
}

/// Keep the actual caret in a long query visible, without splitting a CJK glyph
/// or a composed emoji as the search field narrows.
pub(super) fn visible_query(query: &str, cursor: usize, room: usize) -> (String, usize) {
    let cursor = query.grapheme_indices(true).map(|(at, _)| at).chain(std::iter::once(query.len()))
        .take_while(|at| *at <= cursor).last().unwrap_or(0);
    let mut used = 0;
    let mut start = cursor;
    for (at, grapheme) in query[..cursor].grapheme_indices(true).rev() {
        let width = display_width(grapheme);
        if used + width > room {
            break;
        }
        used += width;
        start = at;
    }
    let caret = used;
    let mut text = String::new();
    used = 0;
    for grapheme in query[start..].graphemes(true) {
        let width = display_width(grapheme);
        if used + width > room { break; }
        text.push_str(grapheme); used += width;
    }
    (text, caret)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn download_badge_opens_the_panel_and_yields_to_the_search_field() {
        let badge = crate::app::DownloadBadge {
            tone: crate::app::BadgeTone::Active,
            position: 2,
            total: 6,
            fraction: Some(0.41),
        };
        for width in [40u16, 60, 80, 120, 200] {
            let mut terminal = Terminal::new(TestBackend::new(width, 2)).unwrap();
            let mut mouse = MouseMap::default();
            terminal
                .draw(|frame| {
                    render_header(
                        frame,
                        frame.area(),
                        Header {
                            mode: Mode::Browse,
                            view: View::Home,
                            query: "",
                            query_cursor: 0,
                            can_go_back: true,
                            accent: Color::Magenta,
                            has_player: true,
                            accepts_input: true,
                            symbols: Symbols::NONE,
                            downloads: Some(badge),
                        },
                        &mut mouse,
                    );
                })
                .unwrap();
            let target = mouse.targets.iter().find_map(|t| match t {
                MouseTarget::Area(rect, MouseAction::OpenDownloads) => Some(*rect),
                _ => None,
            });
            let [_, _, _, _, _, input, menu] = header_areas(Rect::new(0, 0, width, 2), true, true);
            let Some(rect) = target else {
                assert!(input.width < 20 + 1 + 8, "badge missing at {width} columns");
                continue;
            };
            assert!(rect.right() <= menu.x, "badge overlaps Menu at {width} columns");
            assert!(rect.x > input.x + 20, "search field kept less than 20 columns at {width}");
            let text: String = (rect.x..rect.right())
                .map(|x| terminal.backend().buffer()[(x, rect.y)].symbol().to_string())
                .collect();
            assert!(text.contains("2/6"), "{text:?}");
            assert_eq!(mouse.action_at(rect.x, rect.y), Some(MouseAction::OpenDownloads));
            if width >= 200 {
                assert!(text.contains("41%") && text.contains('█'), "{text:?}");
            }
        }
    }

    #[test]
    fn header_buttons_and_search_keep_distinct_hit_regions_at_every_width() {
        for (width, symbols) in [1, 19, 30, 50, 72, 100, 160].into_iter().flat_map(|width| {
            [Symbols::NONE, Symbols::from_mask(0x15), Symbols::ALL, Symbols::NERD].map(|symbols| (width, symbols))
        }) {
            let mut terminal = Terminal::new(TestBackend::new(width, 2)).unwrap();
            let mut mouse = MouseMap::default();
            terminal
                .draw(|frame| {
                    render_header(
                        frame,
                        frame.area(),
                        Header {
                            mode: Mode::Browse,
                            view: View::Home,
                            query: "",
                            query_cursor: 0,
                            can_go_back: true,
                            accent: Color::Magenta,
                            has_player: true,
                            accepts_input: true,
                            symbols,
                            downloads: None,
                        },
                        &mut mouse,
                    );
                })
                .unwrap();
            let [_, back, home, library, player, input, menu] = header_areas(Rect::new(0, 0, width, 2), true, true);
            let visible: Vec<_> = [back, home, library, player, input, menu]
                .into_iter().filter(|rect| !rect.is_empty()).collect();
            for pair in visible.windows(2) {
                let [left, right] = [pair[0], pair[1]];
                assert!(left.right() < right.x, "missing gap at {width} columns");
                for x in left.right()..right.x {
                    assert_eq!(mouse.action_at(x, left.y), None);
                    let cell = &terminal.backend().buffer()[(x, left.y)];
                    assert_eq!(cell.symbol(), " ");
                    assert_eq!(cell.bg, Color::Reset);
                }
            }
            if !library.is_empty() {
                let buffer = terminal.backend().buffer();
                assert_eq!(buffer[(library.x, library.y)].bg, SURFACE);
                assert_ne!(buffer[(home.x, home.y)].bg, SURFACE);
            }
            for (rect, expected) in [
                (back, MouseAction::GoBack),
                (home, MouseAction::GoHome),
                (library, MouseAction::OpenLibrary),
                (player, MouseAction::OpenPlayer),
                (input, MouseAction::EditSearch),
                (menu, MouseAction::OpenAppMenu),
            ] {
                if rect.width > 0 {
                    assert_eq!(
                        mouse.action_at(rect.x, rect.y),
                        Some(expected),
                        "at width {width}"
                    );
                    assert!(rect.right() <= width);
                }
            }
        }
    }

    #[test]
    fn editing_keeps_the_query_tail_visible_on_grapheme_boundaries() {
        assert_eq!(visible_query("long query 日本語", usize::MAX, 6), ("日本語".into(), 6));
        assert_eq!(visible_query("long query 👩‍💻", usize::MAX, 2), ("👩‍💻".into(), 2));
        assert_eq!(visible_query("abc", 0, 0), ("".into(), 0));
        assert_eq!(visible_query("abc 日本語", 4, 6), ("abc 日".into(), 4));
    }

    #[test]
    fn artwork_dominates_playback_and_only_explicit_reading_mode_hides_it() {
        for width in [100, 160, 240] {
            let area = Rect::new(3, 4, width, 40);
            let playback = player_areas(area, None);
            let art = playback.art.unwrap();
            assert!(art.width > playback.panel.width);
            assert!(art.height >= 35);
            assert!(art.bottom() <= playback.info.unwrap().y);
            let reading = lyrics_areas(area);
            assert!(reading.art.is_none());
            assert_eq!(reading.panel, Rect { y: reading.panel.y, height: reading.panel.height, ..inset(area) });
            assert!(reading.panel.bottom() <= area.bottom());
        }
    }

    #[test]
    fn padded_header_keeps_search_cursor_inside_its_visible_field() {
        for (width, symbols) in [1, 19, 30, 50, 72, 100].into_iter().flat_map(|width| {
            [Symbols::ALL, Symbols::NERD].map(|symbols| (width, symbols))
        }) {
            let mut terminal = Terminal::new(TestBackend::new(width, HEADER_HEIGHT)).unwrap();
            let mut mouse = MouseMap::default();
            terminal
                .draw(|frame| {
                    render_header(
                        frame,
                        frame.area(),
                        Header {
                            mode: Mode::Editing,
                            view: View::Home,
                            query: "long search 日本語 👩‍💻",
                            query_cursor: usize::MAX,
                            can_go_back: true,
                            accent: Color::Cyan,
                            has_player: true,
                            accepts_input: true,
                            symbols,
                            downloads: None,
                        },
                        &mut mouse,
                    )
                })
                .unwrap();
            let [_, _, _, _, _, input, _] = header_areas(Rect::new(0, 0, width, HEADER_HEIGHT), true, true);
            if input.width > 0 {
                let cursor = terminal.get_cursor_position().unwrap();
                assert!(cursor.x >= input.x && cursor.x < input.right());
                assert_eq!(cursor.y, input.y);
            }
        }
    }
}
