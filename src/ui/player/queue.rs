//! Queue spacing and hit targets use the same visible item geometry.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::{ArtistCreditSource, MouseAction, NowPlaying, Tab};
use crate::source::Track;
use crate::ui::mouse::{MouseMap, MouseTarget};
use crate::ui::palette::{row_detail, row_edge, row_title};
use crate::ui::text::{cell, display_width, focused_cell, truncate};

use super::message;
use crate::ui::cards::{artist_regions, artist_spans};

const MARKER_WIDTH: usize = 3;
const COLUMN_GAP: usize = 2;
const ARTIST_WIDTH: usize = 14;
const MIN_TITLE_WIDTH: usize = 16;
// One text row followed by one blank row in both player layouts.
const ROW_PITCH: u16 = 2;

fn header_height(area: Rect) -> u16 {
    if area.height >= 6 && area.width >= 20 { 2 }
    else { area.height.min(1) }
}

pub(super) struct Geometry {
    list: Rect,
    pub viewport: usize,
    pub(super) first: usize,
}

impl Geometry {
    pub fn new(now: &NowPlaying, area: Rect) -> Self {
        let header = header_height(area);
        let list = Rect::new(area.x, area.y + header, area.width, area.height - header);
        // A final song can use the last line without a trailing spacer.
        let viewport = usize::from(list.height.div_ceil(ROW_PITCH));
        let cursor = now.cursor[Tab::UpNext.index()].min(now.queue.len().saturating_sub(1));
        let mut first = now.queue_offset.min(now.queue.len().saturating_sub(viewport));
        if viewport > 0 {
            if cursor < first { first = cursor; }
            else if cursor >= first + viewport { first = cursor + 1 - viewport; }
        }
        Self {
            list,
            viewport,
            first,
        }
    }

    fn row(&self, slot: usize) -> Rect {
        Rect::new(
            self.list.x,
            self.list.y + slot as u16 * ROW_PITCH,
            self.list.width,
            1,
        )
    }
}

pub(super) fn register_targets(mouse: &mut MouseMap, now: &NowPlaying, area: Rect) {
    let layout = Geometry::new(now, area);
    let columns = Columns::new(area.width.into(), &now.queue);
    for (slot, track) in now
        .queue
        .iter()
        .skip(layout.first)
        .take(layout.viewport)
        .enumerate()
    {
        let index = layout.first + slot;
        let row = layout.row(slot);
        mouse
            .targets
            .push(MouseTarget::Area(row, MouseAction::SelectPageRow(index)));
        mouse.targets.push(MouseTarget::Area(Rect { width: row.width.min(MARKER_WIDTH as u16), ..row }, MouseAction::OpenPageRow(index)));
        for (credit, x, width) in artist_links(track, columns) {
            mouse.targets.push(MouseTarget::Area(
                Rect::new(row.x + x as u16, row.y, width as u16, 1),
                if credit == 0 { MouseAction::OpenQueueArtist(index) }
                else { MouseAction::OpenArtistCredit(ArtistCreditSource::Queue(index), credit) },
            ));
        }
    }
}

/// The source heading stays fixed while selection scrolls through queue items.
pub(in crate::ui) fn render(frame: &mut Frame, now: &NowPlaying, area: Rect, accent: Color, live: bool) -> usize {
    if now.queue.is_empty() {
        message(frame, "loading the queue ...", area);
        return 0;
    }
    let width = area.width as usize;
    frame.render_widget(
        Paragraph::new(format!(" {}", truncate(&now.queue_title, width.saturating_sub(1))))
            .style(Style::default().fg(Color::Gray).add_modifier(Modifier::BOLD)),
        Rect::new(area.x, area.y, area.width, area.height.min(1)),
    );
    let layout = Geometry::new(now, area);
    let columns = Columns::new(width, &now.queue);
    let cursor = now.cursor[Tab::UpNext.index()].min(now.queue.len().saturating_sub(1));
    for (slot, track) in now
        .queue
        .iter()
        .skip(layout.first)
        .take(layout.viewport)
        .enumerate()
    {
        let index = layout.first + slot;
        frame.render_widget(
            Paragraph::new(row_line(
                track,
                index == cursor,
                Some(index) == now.playing,
                live,
                width,
                columns,
                accent,
            )),
            layout.row(slot),
        );
    }
    now.queue.len()
}

#[derive(Clone, Copy)]
struct Columns {
    title: usize,
    artist: usize,
    duration: usize,
}

impl Columns {
    fn new(width: usize, queue: &[Track]) -> Self {
        let duration = queue.iter().max_by_key(|track| track.duration)
            .map_or(4, |track| track.duration_str().len().max(4));
        let available = width.saturating_sub(MARKER_WIDTH + duration + COLUMN_GAP + 1);
        let artist_room = available.saturating_sub(MIN_TITLE_WIDTH + COLUMN_GAP);
        let artist = if artist_room >= ARTIST_WIDTH {
            queue.iter()
                .filter(|track| !track.additional_artists.is_empty())
                .map(|track| display_width(&track.uploader) + 1)
                .max()
                .unwrap_or(ARTIST_WIDTH)
                .clamp(ARTIST_WIDTH, artist_room)
        } else {
            0
        };
        let title = available.saturating_sub(artist + if artist > 0 { COLUMN_GAP } else { 0 });
        Self { title, artist, duration }
    }
}

#[cfg(test)]
pub(in crate::ui) fn line(
    track: &Track,
    selected: bool,
    playing: bool,
    width: usize,
    accent: Color,
) -> Line<'static> {
    row_line(track, selected, playing, false, width, Columns::new(width, std::slice::from_ref(track)), accent)
}

fn row_line(
    track: &Track,
    selected: bool,
    playing: bool,
    live: bool,
    width: usize,
    columns: Columns,
    accent: Color,
) -> Line<'static> {
    if width == 0 {
        return Line::default();
    }
    let style = row_title(selected, playing, accent);
    let dim = |colour: Color| row_detail(selected, colour);
    let symbols = crate::terminal::navigation::current();
    let marker = if playing { symbols.play() } else {
        symbols.nerd_or(crate::terminal::navigation::Icon::Forward, "›")
    };
    // Only the player knows that a stream is live.
    let duration = if playing && live { "LIVE".to_owned() } else { track.duration_str() };
    if columns.title < 8 {
        return Line::from(vec![
            row_edge(selected, accent),
            Span::styled(truncate(&format!("{marker} {}", track.title), width - 1), style),
        ]);
    }
    let mut spans = vec![
        row_edge(selected, accent),
        Span::styled(
            format!("{marker} "),
            if playing { style } else { dim(Color::DarkGray) },
        ),
        Span::styled(focused_cell(&track.title, columns.title, selected), style),
    ];
    if columns.artist > 0 {
        spans.push(Span::styled(" ".repeat(COLUMN_GAP), style));
        let text = cell(&track.uploader, columns.artist);
        if has_single_credit(track) {
            let visible = text.trim_end().to_owned();
            let padding = text.len() - visible.len();
            spans.push(Span::styled(visible, dim(Color::Gray).add_modifier(Modifier::UNDERLINED)));
            spans.push(Span::styled(" ".repeat(padding), dim(Color::Gray)));
        } else {
            spans.extend(artist_spans(&text,
                track.artist_ref.as_ref(), &track.additional_artists, dim(Color::Gray)));
        }
    }
    spans.push(Span::styled(" ".repeat(COLUMN_GAP), style));
    spans.push(Span::styled(format!("{duration:>width$} ", width = columns.duration), dim(Color::DarkGray)));
    Line::from(spans)
}

fn artist_links(track: &Track, columns: Columns) -> Vec<(usize, usize, usize)> {
    if columns.artist == 0 {
        return Vec::new();
    }
    let visible = truncate(&track.uploader, columns.artist.saturating_sub(1));
    let first = MARKER_WIDTH + columns.title + COLUMN_GAP;
    if has_single_credit(track) {
        return vec![(0, first, display_width(&visible))];
    }
    artist_regions(&visible, track.artist_ref.as_ref(), &track.additional_artists).into_iter()
        .map(|(credit, x, width)| (credit, first + x, width)).collect()
}

fn has_single_credit(track: &Track) -> bool {
    track.additional_artists.is_empty()
        && track.artist_ref.as_ref().is_some_and(|artist| !artist.name.is_empty() && artist.name == track.uploader)
}

#[cfg(test)]
pub(in crate::ui) fn artist_region(track: &Track, width: usize) -> Option<(usize, usize)> {
    artist_links(track, Columns::new(width, std::slice::from_ref(track))).into_iter().find(|(credit, _, _)| *credit == 0)
        .map(|(_, x, width)| (x, width))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Tab;
    use crate::source::{ArtistRef, BrowseEndpoint};
    use ratatui::{Terminal, backend::TestBackend};
    use std::time::Duration;

    fn fixture() -> NowPlaying {
        let track = Track {
            id: "fixture".into(),
            title: "A long evening song 日本語 👩‍💻".into(),
            uploader: "銀河小魚 and Evening Artist".into(),
            duration: Some(Duration::from_secs(180)),
            album: None,
            artist_ref: Some(ArtistRef {
                name: "銀河小魚".into(),
                endpoint: BrowseEndpoint::new("UCfixture"),
            }), additional_artists: Vec::new(),
        };
        let mut now = NowPlaying::new(&track);
        now.queue = (0..30)
            .map(|i| Track {
                id: i.to_string(),
                // Fits the narrowest title column so geometry assertions do
                // not depend on when the independently tested marquee moves.
                title: format!("{i:02} 日本語"),
                ..track.clone()
            })
            .collect();
        now.queue_title = "Evening Mix".into();
        now.playing = Some(0);
        now
    }

    #[test]
    fn spaced_rows_scroll_to_each_selection_and_blank_rows_have_no_actions() {
        let mut now = fixture();
        for (width, height) in [(20, 4), (40, 10), (50, 11), (64, 12), (64, 40)] {
            for cursor in [0, 15, 29] {
                now.cursor[Tab::UpNext.index()] = cursor;
                let area = Rect::new(0, 0, width, height);
                let geometry = Geometry::new(&now, area);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let mut mouse = MouseMap::default();
                terminal
                    .draw(|frame| {
                        render(frame, &now, area, Color::Cyan, false);
                        register_targets(&mut mouse, &now, area);
                    })
                    .unwrap();
                let buffer = terminal.backend().buffer();
                assert_eq!(
                    geometry.row(1).y - geometry.row(0).y,
                    2,
                    "queue items need a blank line between them"
                );
                assert!(
                    (0..height)
                        .any(|y| mouse.action_at(0, y) == Some(MouseAction::OpenPageRow(cursor))),
                    "selected item missing at {width}x{height}"
                );
                for slot in 0..geometry.viewport.min(now.queue.len() - geometry.first) {
                    let row = geometry.row(slot);
                    let index = geometry.first + slot;
                    let rendered: String =
                        (0..width).map(|x| buffer[(x, row.y)].symbol()).collect();
                    let title: String = rendered.chars().skip(MARKER_WIDTH).collect();
                    assert!(title.starts_with(&format!("{index:02} ")), "{rendered}");
                    // Wide glyphs leave continuation cells in the buffer.
                    assert!(['日', '本', '語'].into_iter().all(|glyph| title.contains(glyph)), "{rendered}");
                    assert_eq!(
                        mouse.action_at(0, row.y),
                        Some(MouseAction::OpenPageRow(index))
                    );
                    assert_eq!(
                        mouse.context_action_at(0, row.y),
                        Some(MouseAction::SelectPageRow(index))
                    );
                    assert_eq!(mouse.queue_row_at(0, row.y), Some(index));
                    if row.y + 1 < area.bottom() {
                        for x in 0..width {
                            assert_eq!(buffer[(x, row.y + 1)].symbol(), " ");
                            assert_eq!(mouse.action_at(x, row.y + 1), None);
                            assert_eq!(mouse.context_action_at(x, row.y + 1), None);
                            assert_eq!(mouse.queue_row_at(x, row.y + 1), None);
                        }
                    }
                    if let Some((x, _)) = artist_region(&now.queue[index], width as usize) {
                        assert_eq!(
                            mouse.action_at(x as u16, row.y),
                            Some(MouseAction::OpenQueueArtist(index))
                        );
                        assert_eq!(
                            mouse.context_action_at(x as u16, row.y),
                            Some(MouseAction::SelectPageRow(index))
                        );
                        assert_ne!(buffer[(x as u16, row.y)].symbol(), " ");
                    }
                }
            }
        }
    }

    #[test]
    fn queue_aligns_artist_credits_even_when_longer_rows_scroll_into_view() {
        let mut now = fixture();
        let primary = ArtistRef {
            name: "Evening Artist".into(),
            endpoint: BrowseEndpoint::new("UCprimary"),
        };
        let guest = ArtistRef {
            name: "銀河小魚".into(),
            endpoint: BrowseEndpoint::new("UCguest"),
        };
        now.queue.truncate(3);
        now.queue[0].uploader = primary.name.clone();
        now.queue[0].artist_ref = Some(primary.clone());
        now.queue[1].uploader = format!("{} & {}", primary.name, guest.name);
        now.queue[1].artist_ref = Some(primary.clone());
        now.queue[1].additional_artists = vec![guest];
        now.queue[1].duration = Some(Duration::from_secs(3605));
        now.queue[2].uploader = primary.name;
        now.queue[2].artist_ref = None;
        now.queue[2].duration = Some(Duration::from_secs(605));

        let area = Rect::new(0, 0, 62, 3);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        let mut artist_x = None;
        for (index, duration) in ["3:00", "1:00:05", "10:05"].into_iter().enumerate() {
            now.cursor[Tab::UpNext.index()] = index;
            let mut mouse = MouseMap::default();
            terminal.draw(|frame| {
                render(frame, &now, area, Color::Cyan, false);
                register_targets(&mut mouse, &now, area);
            }).unwrap();
            let buffer = terminal.backend().buffer();
            let row: String = (0..area.width).map(|x| buffer[(x, 1)].symbol()).collect();
            assert!(row.contains("Evening Artist"));
            let offset = (0..area.width).find(|&x| buffer[(x, 1)].symbol() == "E").unwrap();
            assert_eq!(*artist_x.get_or_insert(offset), offset);
            assert!(row.ends_with(&format!("{duration} ")));
            let action = mouse.action_at(offset, 1);
            if index < 2 {
                assert_eq!(action, Some(MouseAction::OpenQueueArtist(index)));
            } else {
                assert_eq!(action, Some(MouseAction::SelectPageRow(index)));
            }
            if index == 1 {
                assert_eq!(mouse.action_at(offset + 15, 1), Some(MouseAction::SelectPageRow(1)));
                assert_eq!(mouse.action_at(offset + 17, 1), Some(MouseAction::OpenArtistCredit(ArtistCreditSource::Queue(1), 1)));
            }
        }
    }

    #[test]
    fn long_unicode_metadata_keeps_column_gaps_and_fits_the_row() {
        let mut track = fixture().queue.remove(0);
        track.title = "An overflowing song title 日本語 👩‍💻".into();
        for duration in [
            None,
            Some(Duration::from_secs(180)),
            Some(Duration::from_secs(360_000)),
        ] {
            track.duration = duration;
            for width in [0, 1, 4, 20, 36, 50, 64, 80] {
                let rendered = line(&track, false, false, width, Color::Cyan);
                let text: String = rendered
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect();
                assert!(display_width(&text) <= width, "{width}: {text}");
                if let Some((x, _)) = artist_region(&track, width) {
                    let mut terminal = Terminal::new(TestBackend::new(width as u16, 1)).unwrap();
                    terminal
                        .draw(|frame| frame.render_widget(Paragraph::new(rendered), frame.area()))
                        .unwrap();
                    let buffer = terminal.backend().buffer();
                    for gap in 1..=COLUMN_GAP {
                        assert_eq!(buffer[((x - gap) as u16, 0)].symbol(), " ");
                    }
                    let duration_x = width - display_width(&track.duration_str()) - 1;
                    for gap in 1..=COLUMN_GAP {
                        assert_eq!(buffer[((duration_x - gap) as u16, 0)].symbol(), " ");
                    }
                }
            }
        }
    }
}
