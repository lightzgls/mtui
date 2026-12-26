//! Mixed search rows and provider category filters share keyboard/mouse actions.
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::app::{App, ArtistCreditSource, CardShape, MouseAction};
use crate::source::catalog::search::Filter;
use crate::terminal::navigation::{Icon, current as symbols};
use crate::ui::shell;
use crate::ui::cards::{Tiles, artist_regions, underline_artist};
use crate::ui::mouse::{MouseMap, MouseTarget};
use crate::ui::palette::ambient;
use crate::ui::player::message;
use crate::ui::text::{display_width, focused_text, truncate};

use super::browse;

const LIVE: &str = "LIVE";

pub(super) fn render(frame: &mut Frame, app: &mut App, area: Rect, mouse: &mut MouseMap) {
    let area = shell::inset(area);
    let [header, filters, list] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(if area.width < 62 { 3 } else { 2 }),
        Constraint::Min(0),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(truncate(
            &format!("Results for “{}”", app.search_results_query()),
            header.width as usize,
        ))
        .style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        header,
    );
    let mut x = filters.x;
    let mut y = filters.y;
    for (index, filter) in Filter::ALL.into_iter().enumerate() {
        let key = (index + 1).to_string();
        let title = if filters.width >= 72 {
            let icon = match filter {
                Filter::All => Icon::Search,
                Filter::Songs => Icon::Related,
                Filter::Artists => Icon::Artist,
                Filter::Albums => Icon::Album,
                Filter::Playlists => Icon::Playlist,
                Filter::Videos => Icon::Video,
            };
            symbols().nerd_label(icon, filter.label())
        } else {
            filter.label().to_owned()
        };
        let label = mouse.hinted_label(&title, Some(&key), filters.width);
        let width = (label.width() as u16).min(filters.width);
        if x + width > filters.right() {
            x = filters.x;
            y += 1;
        }
        if y >= filters.bottom() {
            break;
        }
        let rect = Rect::new(x, y, width, 1);
        let style = if app.search_filter == filter {
            Style::default()
                .fg(ambient(app))
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::default().fg(Color::Gray)
        };
        frame.render_widget(
            Paragraph::new(label).style(style),
            rect,
        );
        mouse
            .targets
            .push(MouseTarget::Area(rect, MouseAction::SearchFilter(filter)));
        x += width + 3;
    }
    let height = if list.height >= 4 && list.width >= 32 {
        // Keep two complete results visible when footer padding leaves five rows.
        if list.height >= 6 { 3 } else { 2 }
    } else {
        1
    };
    let visible = usize::from(list.height / height);
    app.clamp_scroll(visible);
    if app.search_items.is_empty() {
        message(
            frame,
            if app.page_loading() {
                "Searching YouTube Music…"
            } else {
                "No results in this category."
            },
            list,
        );
        return;
    }
    let accent = ambient(app);
    let use_images = app.protocol_images() && !app.overlay.is_open() && app.menu().is_none();
    let mut wanted = Vec::new();
    let mut tiles = Tiles {
        shape: CardShape::Tile,
        art: &app.art,
        wanted: &mut wanted,
        images: use_images.then_some((&mut app.images, app.graphics)),
    };
    for (slot, index) in (app.offset..app.search_items.len())
        .take(visible)
        .enumerate()
    {
        let item = &app.search_items[index];
        let row = Rect::new(list.x, list.y + slot as u16 * height, list.width, height);
        let selected = index == app.selected;
        if selected {
            frame.render_widget(
                Block::default().style(Style::default().bg(shell::SURFACE)),
                row,
            );
        }
        let thumb = if height > 1 {
            browse::square_cols(2, app.graphics)
                .min(8)
                .min(row.width / 4)
        } else {
            0
        };
        let start = if thumb > 0 { thumb + 2 } else { 2 };
        if thumb > 0 {
            browse::artwork(
                frame,
                Rect::new(row.x, row.y, thumb, 2),
                item.card.art_key(),
                item.card.art.clone(),
                &mut tiles,
            );
        } else {
            frame.render_widget(
                Paragraph::new(if selected { ">" } else { " " }).style(Style::default().fg(accent)),
                Rect::new(row.x, row.y, 1, 1),
            );
        }
        let text = Rect::new(
            row.x + start,
            row.y,
            row.width.saturating_sub(start),
            height.min(2),
        );
        let kind = item.label();
        let prefix = if item.live { format!("{LIVE} · {kind} · ") } else { format!("{kind} · ") };
        let detail = item.card.detail();
        let detail = item.track.as_ref().filter(|track| !track.additional_artists.is_empty())
            .map_or(detail.as_str(), |track| track.uploader.as_str());
        let metadata = truncate(&format!("{prefix}{detail}"), usize::from(text.width));
        let (live, rest) = metadata.split_at(if item.live && metadata.starts_with(LIVE) { LIVE.len() } else { 0 });
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    focused_text(&item.card.title, text.width as usize, selected),
                    Style::default().fg(Color::White).add_modifier(if selected {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
                )),
                Line::from(vec![
                    Span::styled(live, Style::default().fg(accent).add_modifier(Modifier::BOLD)),
                    Span::styled(rest, Style::default().fg(Color::Gray)),
                ]),
            ]),
            text,
        );
        mouse
            .targets
            .push(MouseTarget::Area(row, MouseAction::PlayTrack(index)));
        if text.height >= 2 && let Some(visible) = metadata.strip_prefix(&prefix) {
            let start = display_width(&prefix) as u16;
            for (credit, offset, width) in artist_regions(visible, item.card.artist_ref.as_ref(), &item.card.additional_artists) {
                let link = Rect::new(text.x + start + offset as u16, text.y + 1, width as u16, 1);
                underline_artist(frame, link);
                mouse.targets.push(MouseTarget::Area(link,
                    MouseAction::OpenArtistCredit(ArtistCreditSource::Search(index), credit)));
            }
        }
    }
    app.want_art(wanted);
}
