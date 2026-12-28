//! Search and collection pages. Only visible rows ask for thumbnail artwork.

use ratatui::Frame;
use crate::terminal::navigation::{Icon, current as symbols};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::app::{App, ArtistCreditSource, CardShape, MouseAction};
use crate::terminal::graphics::Graphics;
use crate::source::Track;
use crate::source::catalog::collection::{Details, PAGE_SIZE};
use crate::ui::shell;
use crate::ui::cards::{Tiles, artist_regions, render_tile, underline_artist};
use crate::ui::mouse::{MouseMap, MouseTarget};
use crate::ui::palette::{ACCENT, row_title, select_row};
use crate::ui::text::{clock, display_width, focused_text, truncate};

#[cfg(test)]
use std::time::Duration;

#[cfg(test)]
use crate::app::{Mode, View};
#[cfg(test)]
use crate::terminal::graphics::art::ArtCache;
#[cfg(test)]
use crate::source::cover::Cover;

struct Page<'a> {
    title: &'a str,
    art_key: &'a str,
    details: Option<&'a Details>,
    error: Option<&'a str>,
    busy: bool,
    tracks: &'a [Track],
    selected: usize,
    offset: usize,
}

#[derive(Clone, Copy)]
struct Regions {
    header: Rect,
    list: Rect,
    row_height: u16,
}

fn regions(area: Rect, collection: bool, has_results: bool) -> Regions {
    let desired = if collection {
        if area.width >= 56 { 8 } else { 5 }
    } else if has_results && area.width >= 64 && area.height >= 20 {
        7
    } else {
        2
    };
    // Even a small window keeps a song beneath the heading.
    let header_height = desired.min(area.height.saturating_sub(2));
    let [header, list] =
        Layout::vertical([Constraint::Length(header_height), Constraint::Min(0)]).areas(area);
    Regions {
        header,
        list,
        row_height: if list.height >= 4 && list.width >= 30 {
            3
        } else {
            1
        },
    }
}

pub(super) fn render(frame: &mut Frame, app: &mut App, area: Rect, mouse: &mut MouseMap) {
    if area.height <= 7 && app.browsing.is_none() {
        super::results::render_compact_results(frame, app, area, mouse);
        return;
    }
    let inner = shell::inset(area);
    let layout = regions(inner, app.browsing.is_some(), !app.results.is_empty());
    let visible = usize::from(layout.list.height / layout.row_height.max(1));
    app.clamp_scroll(visible);
    let art_key = app.collection_art_key().unwrap_or("").to_owned();
    let mut wanted = Vec::new();
    let busy = app.page_loading();
    let title = app.browsing.as_deref().unwrap_or(&app.query);
    draw(
        frame,
        layout,
        Page {
            title,
            art_key: &art_key,
            details: app.collection.as_ref(),
            error: app.collection_error.as_deref(),
            busy,
            tracks: &app.results,
            selected: app.selected,
            offset: app.offset,
        },
        &mut Tiles {
            shape: CardShape::Tile,
            art: &app.art,
            wanted: &mut wanted,
        },
        mouse,
        app.graphics,
    );
    app.want_art(wanted);
}

pub(super) fn render_offline(frame: &mut Frame, app: &mut App, area: Rect, mouse: &mut MouseMap) {
    let layout = regions(area, true, !app.listening_history.rows.is_empty());
    let (cover, text) = collection_header_regions(layout.header, app.graphics);
    if text.is_empty() {
        return;
    }
    let visible = usize::from(layout.list.height / layout.row_height);
    app.listening_history.viewport(visible);
    let history = &app.listening_history;
    let albums = history.album_list();
    let row = |index| match albums {
        Some(albums) => albums.get(index).map(album_row),
        None => history.track(index),
    };
    let current = row(history.selected);
    let tracks: Vec<_> = (history.offset..(history.offset + visible).min(history.len()))
        .filter_map(|index| Some((index, row(index)?)))
        .collect();
    let open_row = |index| if albums.is_some() { MouseAction::OpenOfflineAlbum(index) }
        else { MouseAction::PlayHistoryTrack(index) };
    let filtered = history.editing || !history.query.is_empty();
    let detail = if filtered {
        format!("Filter · {}{}", history.query, if history.editing { "▏" } else { "" })
    } else if let Some(album) = history.opened_album() {
        let length = clock(history.rows.iter().filter_map(|play| play.duration)
            .map(std::time::Duration::from_secs).sum());
        let artist = if album.artist.is_empty() { String::new() } else { format!("{} · ", album.artist) };
        format!("{artist}{} · {length}", songs_label(history.rows.len()))
    } else {
        let albums = albums.map_or_else(String::new, |albums| format!("{} albums · ", albums.len()));
        format!("{albums}{} · {:.1} MB downloaded", songs_label(history.rows.len()), app.download_size() as f64 / 1e6)
    };
    let heading = history.opened_album().map_or("Offline music", |album| &album.title);
    let lines = vec![
        Line::styled(truncate(heading, usize::from(text.width)), Style::default().fg(Color::White).add_modifier(Modifier::BOLD)),
        Line::styled(detail, Style::default().fg(Color::Gray)),
    ];
    frame.render_widget(Paragraph::new(lines), text);
    if text.height >= 4 {
        let mut x = text.x;
        let sort = format!(" Sort: {} ", history.sort.label());
        let opened = history.opened_album().is_some();
        let buttons = [
            (if albums.is_some() { " Play album " } else { " Play " }, current.as_ref().map(|_| {
                if albums.is_some() { MouseAction::PlayOfflineAlbum(history.selected) } else { MouseAction::PlayHistoryTrack(0) }
            })),
            (" All albums ", opened.then_some(MouseAction::CloseOfflineAlbum)),
            (sort.as_str(), (!opened).then_some(MouseAction::SortOfflineMusic)),
            (" Filter ", Some(MouseAction::FilterOfflineMusic)),
            (" Refresh ", Some(MouseAction::RefreshOfflineMusic)),
        ];
        for (label, action) in buttons {
            let Some(action) = action else { continue };
            let width = display_width(label) as u16;
            if width > text.right().saturating_sub(x) { break; }
            let button = Rect::new(x, text.bottom() - 2, width, 1);
            frame.render_widget(Paragraph::new(label)
                .style(Style::default().fg(Color::White).bg(shell::BUTTON_SURFACE)), button);
            mouse.targets.push(MouseTarget::Area(button, action));
            x += width + 1;
        }
    }
    let empty = if let Some(error) = history.error.as_deref() {
        Some(error)
    } else if history.rows.is_empty() {
        Some(if app.scanning_music() {
            "Scanning offline music…"
        } else if filtered {
            "No matches. Esc clears the filter."
        } else {
            "Put MP3, FLAC, WAV or M4A files in Music/MTUI and press r to refresh."
        })
    } else { None };
    if let Some(message) = empty {
        frame.render_widget(Paragraph::new(message).wrap(ratatui::widgets::Wrap { trim: true }), layout.list);
        return;
    }

    let mut tiles = Tiles {
        shape: CardShape::Tile, art: &app.art, wanted: &mut Vec::new(),
    };
    let mut wanted = Vec::new();
    if let Some(track) = current && !cover.is_empty() {
        artwork(frame, cover, &track.id, None, &mut tiles);
        wanted.push(track.id);
    }
    for (slot, (index, track)) in tracks.iter().enumerate() {
        let row = Rect::new(layout.list.x, layout.list.y + slot as u16 * layout.row_height,
            layout.list.width, layout.row_height);
        // An album row borrows the id of its first song, and is not that song.
        let playing = albums.is_none() && track.id == tiles.art.playing;
        let song = SongRow { track, marker: (index + 1).to_string(), selected: *index == history.selected, playing, album: None };
        draw_song_row(frame, row, song, &mut tiles, app.graphics);
        mouse.targets.push(MouseTarget::Area(row, open_row(*index)));
        if row.height >= 2 && row.width >= 40 {
            wanted.push(track.id.clone());
        }
    }
    app.want_offline_covers(wanted);
}

fn songs_label(count: usize) -> String {
    format!("{count} {}", if count == 1 { "song" } else { "songs" })
}

/// An album drawn as a song row, under the artwork of its first song.
fn album_row(album: &crate::app::browse::listening_history::Album) -> Track {
    let songs = songs_label(album.songs);
    let (uploader, count) = if album.artist.is_empty() { (songs, None) } else { (album.artist.clone(), Some(songs)) };
    Track {
        id: album.cover.clone(),
        title: album.title.clone(),
        uploader,
        album: count,
        duration: album.duration,
        artist_ref: None,
        additional_artists: Vec::new(),
    }
}

fn draw(
    frame: &mut Frame,
    layout: Regions,
    page: Page<'_>,
    tiles: &mut Tiles<'_>,
    mouse: &mut MouseMap,
    graphics: Graphics,
) {
    if let Some(details) = page.details {
        collection_header(frame, layout.header, &page, details, tiles, mouse, graphics);
    } else {
        search_header(frame, layout.header, &page, tiles, mouse, graphics);
    }
    let list = layout.list;
    let noun = page.details.map_or("songs", Details::noun);
    if page.tracks.is_empty() {
        let text = page.error.map(str::to_owned).unwrap_or_else(|| {
            if page.busy {
                format!("Loading {noun}…")
            } else if page.details.is_some_and(|details| details.podcast) {
                "This podcast has no playable episodes yet.".to_owned()
            } else if page.details.is_some() {
                "This playlist has no playable songs yet.".to_owned()
            } else if page.title.is_empty() {
                "Search for a song, artist or album above.".to_owned()
            } else {
                format!("No songs found for “{}”. Try another search.", page.title)
            }
        });
        frame.render_widget(
            Paragraph::new(text)
                .style(Style::default().fg(Color::Gray))
                .wrap(ratatui::widgets::Wrap { trim: true }),
            list,
        );
        return;
    }
    let count = usize::from(list.height / layout.row_height.max(1));
    let count = if page.details.is_some() {
        count.min(PAGE_SIZE - page.offset % PAGE_SIZE)
    } else {
        count
    };
    for (visible, (index, track)) in page
        .tracks
        .iter()
        .enumerate()
        .skip(page.offset)
        .take(count)
        .enumerate()
    {
        let row = Rect::new(
            list.x,
            list.y + visible as u16 * layout.row_height,
            list.width,
            layout.row_height,
        );
        let mut song = SongRow::new(track, index, page.selected == index, tiles.art);
        song.album = page.details.filter(|details| details.album)
            .and_then(|details| Some((page.art_key, details.art.as_deref()?)));
        let artist = draw_song_row(frame, row, song, tiles, graphics);
        if !page.busy {
            mouse
                .targets
                .push(MouseTarget::Area(row, MouseAction::PlayTrack(index)));
            for (credit, link) in artist {
                let action = if credit == 0 { MouseAction::OpenTrackArtist(index) }
                    else { MouseAction::OpenArtistCredit(ArtistCreditSource::Tracks(index), credit) };
                mouse.targets.push(MouseTarget::Area(link, action));
            }
        }
    }
}

pub(super) fn square_cols(rows: u16, graphics: Graphics) -> u16 {
    let (w, h) = graphics.cell;
    ((u32::from(rows) * u32::from(h) + u32::from(w.max(1)) / 2) / u32::from(w.max(1)))
        .min(u32::from(u16::MAX)) as u16
}

pub(super) fn artwork(frame: &mut Frame, area: Rect, key: &str, url: Option<String>, tiles: &mut Tiles<'_>) {
    let art = tiles.art.get(key);
    if (art.is_some() || url.is_some()) && !tiles.wanted.iter().any(|(wanted, _)| wanted == key) {
        tiles.wanted.push((key.to_owned(), url));
    }
    render_tile(frame, art, area);
}

pub(super) fn song_row(
    frame: &mut Frame,
    area: Rect,
    track: &Track,
    index: usize,
    selected: bool,
    tiles: &mut Tiles<'_>,
    graphics: Graphics,
) -> Vec<(usize, Rect)> {
    draw_song_row(frame, area, SongRow::new(track, index, selected, tiles.art), tiles, graphics)
}

struct SongRow<'a> {
    track: &'a Track,
    marker: String,
    selected: bool,
    playing: bool,
    /// The cover of the album this page is about, by key and address. Its rows
    /// all show it, and leave out the album name.
    album: Option<(&'a str, &'a str)>,
}

impl<'a> SongRow<'a> {
    fn new(track: &'a Track, index: usize, selected: bool, art: &crate::terminal::graphics::art::ArtCache) -> Self {
        let marker = if art.downloaded.contains(&track.id) {
            symbols().nerd_or(Icon::Download, "DL").to_owned()
        } else {
            (index + 1).to_string()
        };
        Self { track, marker, selected, playing: track.id == art.playing, album: None }
    }
}

fn draw_song_row(
    frame: &mut Frame,
    area: Rect,
    SongRow { track, marker, selected, playing, album }: SongRow<'_>,
    tiles: &mut Tiles<'_>,
    graphics: Graphics,
) -> Vec<(usize, Rect)> {
    frame.render_widget(Block::default().style(Style::default().bg(shell::BACKGROUND)), area);
    if selected {
        select_row(frame, Rect { height: area.height.min(2), ..area });
    }
    let (marker, ink) = if playing { (symbols().play().to_owned(), ACCENT) } else { (marker, Color::DarkGray) };
    frame.render_widget(
        Paragraph::new(marker).style(Style::default().fg(ink)),
        Rect::new(area.x, area.y, area.width.min(4), 1),
    );
    let thumb_width = if area.height >= 2 && area.width >= 40 {
        square_cols(2, graphics).min(8)
    } else {
        0
    };
    if thumb_width > 0 {
        let (key, url) = album.map_or_else(
            || (track.id.as_str(), format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", track.id)),
            |(key, url)| (key, url.to_owned()),
        );
        artwork(frame, Rect::new(area.x + 4, area.y, thumb_width, 2), key, Some(url), tiles);
    }
    let start = (4 + thumb_width + u16::from(thumb_width > 0)).min(area.width);
    let room = area.width.saturating_sub(start);
    let duration_width = room.min(8);
    let text = Rect::new(
        area.x + start,
        area.y,
        room.saturating_sub(duration_width),
        area.height.min(2),
    );
    let title = focused_text(&track.title, usize::from(text.width), selected);
    let metadata = match track.album.as_deref().filter(|name| !name.is_empty() && album.is_none()) {
        Some(album) => format!("{} • {album}", track.uploader),
        None => track.uploader.clone(),
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(Span::styled(title, row_title(selected, playing, ACCENT))),
            Line::from(Span::styled(
                truncate(&metadata, text.width as usize),
                Style::default().fg(Color::Gray),
            )),
        ]),
        text,
    );
    frame.render_widget(
        Paragraph::new(track.duration_str())
            .alignment(ratatui::layout::Alignment::Right)
            .style(Style::default().fg(Color::DarkGray)),
        Rect::new(
            area.right().saturating_sub(duration_width),
            area.y,
            duration_width,
            1,
        ),
    );
    if text.height < 2 { return Vec::new(); }
    let visible = truncate(&metadata, usize::from(text.width));
    let credit_end = visible.floor_char_boundary(visible.len().min(track.uploader.len()));
    artist_regions(&visible[..credit_end], track.artist_ref.as_ref(), &track.additional_artists)
        .into_iter().map(|(credit, x, width)| {
            let link = Rect::new(text.x + x as u16, text.y + 1, width as u16, 1);
            underline_artist(frame, link);
            (credit, link)
        }).collect()
}

fn collection_header_regions(area: Rect, graphics: Graphics) -> (Rect, Rect) {
    let art_rows = area.height.saturating_sub(1).min(7);
    let art_cols = if area.width >= 56 && art_rows >= 4 {
        square_cols(art_rows, graphics).min(area.width / 3)
    } else {
        0
    };
    let left = art_cols + if art_cols > 0 { 2 } else { 0 };
    (
        Rect::new(area.x, area.y, art_cols, art_rows),
        Rect::new(area.x + left, area.y, area.width - left, area.height),
    )
}

fn collection_header(
    frame: &mut Frame,
    area: Rect,
    page: &Page<'_>,
    details: &Details,
    tiles: &mut Tiles<'_>,
    mouse: &mut MouseMap,
    graphics: Graphics,
) {
    if area.height == 0 {
        return;
    }
    let (cover, text) = collection_header_regions(area, graphics);
    if !cover.is_empty() {
        artwork(frame, cover, page.art_key, details.art.clone(), tiles);
    }
    let title = if details.title.is_empty() {
        page.title
    } else {
        &details.title
    };
    let noun = details.noun();
    let count = if let Some(error) = page.error {
        error.to_owned()
    } else if page.busy {
        format!("Loading {noun}…")
    } else if details.truncated {
        format!(
            "{} {noun} loaded • incomplete • r to retry",
            page.tracks.len()
        )
    } else if details.more.is_some() {
        format!("{} {noun} loaded • more load as you scroll", page.tracks.len())
    } else {
        format!(
            "{} {noun} • {}",
            page.tracks.len(),
            clock(page.tracks.iter().filter_map(|track| track.duration).sum())
        )
    };
    let pages = page.tracks.len().div_ceil(PAGE_SIZE);
    let mut title_width = text.width;
    if details.has_pages(page.tracks.len()) && !page.busy {
        let current = page.selected / PAGE_SIZE + 1;
        let more = details.more.is_some();
        let counter = format!(" {current}/{pages}{} ", if more { "+" } else { "" });
        let width = counter.len() as u16 + 6;
        if text.width >= width {
            title_width = text.width.saturating_sub(width + 1);
            let left = text.right() - width;
            let y = text.y;
            frame.render_widget(Paragraph::new(counter), Rect::new(left + 3, y, width - 6, 1));
            for (x, label, forward, enabled) in [
                (left, " < ", false, current > 1),
                (text.right() - 3, " > ", true, current < pages || more),
            ] {
                let rect = Rect::new(x, y, 3, 1);
                let style = if enabled {
                    mouse.targets.push(MouseTarget::Area(rect, MouseAction::CollectionPage(forward)));
                    Style::default().fg(Color::White).bg(Color::from_u32(0x0030_3030))
                } else {
                    Style::default().fg(Color::DarkGray)
                };
                frame.render_widget(Paragraph::new(label).style(style), rect);
            }
        }
    }
    let mut lines = vec![
        Line::from(Span::styled(
            truncate(title, title_width as usize),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            truncate(&details.subtitle, text.width as usize),
            Style::default().fg(Color::Gray),
        )),
        Line::from(Span::styled(
            truncate(&count, text.width as usize),
            Style::default().fg(Color::DarkGray),
        )),
    ];
    if text.height >= 6 && !details.description.is_empty() {
        lines.push(Line::from(Span::styled(
            truncate(&details.description.replace('\n', " "), text.width as usize),
            Style::default().fg(Color::Gray),
        )));
    }
    frame.render_widget(Paragraph::new(lines), text);
    if text.height < 4 {
        return;
    }
    let y = text.y + text.height.saturating_sub(2);
    let ready = !page.busy && !page.tracks.is_empty() && page.error.is_none();
    let mut x = text.x;
    for (label, icon, key, action, enabled) in [
        (" Play ", Icon::Playing, "a", MouseAction::PlayCollection, ready),
        (" Shuffle ", Icon::Shuffle, "z", MouseAction::ShuffleCollection, ready),
        (" Download ", Icon::Download, "", MouseAction::DownloadCollection, ready),
        (" Edit ", Icon::Edit, ".", MouseAction::OpenPageActions, !page.busy && page.error.is_none()),
        (
            if page.error.is_some() {
                " Retry "
            } else {
                " Refresh "
            },
            Icon::Refresh, "r", MouseAction::RetryCollection,
            !page.busy,
        ),
    ] {
        if action == MouseAction::OpenPageActions && details.editable_entries.is_none() { continue; }
        if action == MouseAction::DownloadCollection && details.podcast { continue; }
        if display_width(label) > usize::from(text.right().saturating_sub(x)) { break; }
        let decorated;
        let label = if symbols().nerd_enabled() && text.width >= 64 {
            decorated = symbols().nerd_label(icon, label.trim());
            decorated.as_str()
        } else {
            label
        };
        let label = mouse.hinted_label(label, (!key.is_empty()).then_some(key), text.right().saturating_sub(x));
        let width = label.width() as u16;
        if x + width > text.right() {
            break;
        }
        let button = Rect::new(x, y, width, 1);
        frame.render_widget(
            Paragraph::new(label).style(if enabled {
                Style::default()
                    .fg(Color::White)
                    .bg(Color::from_u32(0x0030_3030))
            } else {
                Style::default().fg(Color::DarkGray)
            }),
            button,
        );
        if enabled {
            mouse.targets.push(MouseTarget::Area(button, action));
        }
        x += width + 1;
    }
}

fn search_header(
    frame: &mut Frame,
    area: Rect,
    page: &Page<'_>,
    tiles: &mut Tiles<'_>,
    mouse: &mut MouseMap,
    graphics: Graphics,
) {
    let heading = if page.title.is_empty() {
        "Search".to_owned()
    } else {
        format!("Search • {}", page.title)
    };
    frame.render_widget(
        Paragraph::new(truncate(&heading, area.width as usize)).style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Rect::new(area.x, area.y, area.width, area.height.min(1)),
    );
    if area.height >= 6
        && let Some(track) = page.tracks.first()
    {
        let rows = 4;
        let cols = square_cols(rows, graphics).min(12);
        artwork(
            frame,
            Rect::new(area.x, area.y + 2, cols, rows),
            &track.id,
            Some(format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", track.id)),
            tiles,
        );
        let text = Rect::new(
            area.x + cols + 2,
            area.y + 2,
            area.width.saturating_sub(cols + 2),
            rows,
        );
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "TOP RESULT",
                    Style::default().fg(Color::DarkGray),
                )),
                Line::from(Span::styled(
                    truncate(&track.title, text.width as usize),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    truncate(
                        &match track.duration {
                            Some(_) => format!("{} • {}", track.uploader, track.duration_str()),
                            None => track.uploader.clone(),
                        },
                        text.width as usize,
                    ),
                    Style::default().fg(Color::Gray),
                )),
                Line::from(Span::styled("Play", Style::default().fg(Color::White))),
            ]),
            text,
        );
        if !page.busy {
            mouse.targets.push(MouseTarget::Area(
                Rect::new(area.x, area.y + 2, area.width, rows),
                MouseAction::PlayTrack(0),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn pager_only_appears_above_200_and_preserves_row_numbers() {
        let tracks = vec![Track {
            id: "sample".into(), title: "Song".into(), uploader: "Artist".into(),
            duration: None, album: None, artist_ref: None, additional_artists: vec![],
        }; 201];
        for (len, offset, more, arrow, label) in [
            (200, 0, false, None, ""), (201, 0, false, Some(true), "1/2"), (201, 200, false, Some(false), "2/2"),
            (199, 0, true, None, ""), (200, 0, true, Some(true), "1/1+"),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(45, 18)).unwrap();
            let mut mouse = MouseMap::default();
            let details = Details { title: "Playlist".repeat(20), more: more.then(|| "next".into()), ..Default::default() };
            terminal.draw(|frame| {
                draw(frame, regions(frame.area(), true, true), Page {
                    title: "", art_key: "", details: Some(&details), error: None, busy: false,
                    tracks: &tracks[..len], selected: offset, offset,
                }, &mut Tiles {
                    shape: CardShape::Tile, art: &ArtCache::default(), wanted: &mut vec![],
                }, &mut mouse, Graphics::blocks());
            }).unwrap();
            let header: String = (0..45).map(|x| terminal.backend().buffer()[(x,0)].symbol()).collect();
            assert!(header.contains(label), "{header}");
            let screen: String = terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
            assert_eq!(screen.contains("songs loaded • more"), more);
            let buttons: Vec<_> = mouse.targets.iter().filter_map(|t| match t {
                MouseTarget::Area(_, MouseAction::CollectionPage(forward)) => Some(*forward),
                _ => None,
            }).collect();
            assert_eq!(buttons.as_slice(), arrow.as_slice());
            assert!(mouse.targets.iter().any(|t| matches!(t,
                MouseTarget::Area(_, MouseAction::PlayTrack(i)) if *i == offset)));
        }
    }

    #[test]
    fn every_viewport_keeps_rows_and_clicks_inside_its_bounds() {
        let tracks = vec![
            Track {
                id: "example1234".into(),
                title: "Birds of a Feather".into(),
                uploader: "Billie Eilish".into(),
                duration: Some(Duration::from_secs(210)),
                album: None,
                artist_ref: None, additional_artists: Vec::new()
            };
            20
        ];
        let art = ArtCache::default();
        for (w, h) in [(120, 35), (80, 24), (40, 12), (20, 5), (1, 1), (0, 0)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut mouse = MouseMap::default();
            let mut wanted = Vec::new();
            let details = Details {
                title: "My playlist".into(),
                subtitle: "Private • Me".into(),
                ..Default::default()
            };
            terminal
                .draw(|frame| {
                    draw(
                        frame,
                        regions(frame.area(), true, true),
                        Page {
                            title: "My playlist",
                            art_key: "VLtest",
                            details: Some(&details),
                            error: None,
                            busy: false,
                            tracks: &tracks,
                            selected: 3,
                            offset: 2,
                        },
                        &mut Tiles {
                            shape: CardShape::Tile,
                            art: &art,
                            wanted: &mut wanted,
                        },
                        &mut mouse,
                        Graphics::blocks(),
                    )
                })
                .unwrap();
            for target in &mouse.targets {
                if let MouseTarget::Area(rect, _) = target {
                    assert!(rect.right() <= w && rect.bottom() <= h, "{w}x{h}: {rect:?}");
                }
            }
            let visible = regions(Rect::new(0, 0, w, h), true, true);
            assert!(wanted.len() <= usize::from(visible.list.height / visible.row_height) + 1);
        }
    }

    #[test]
    fn album_rows_share_its_cover_and_show_only_the_artist() {
        let tracks: Vec<_> = ["first", "second", "third"].map(|id| Track {
            id: id.into(), title: format!("The {id} song"), uploader: "The Band".into(),
            duration: Some(Duration::from_secs(210)), album: Some("The Record".into()),
            artist_ref: None, additional_artists: Vec::new(),
        }).into();
        for album in [true, false] {
            let details = Details {
                title: "A page".into(), art: Some("https://example.com/cover".into()), album, ..Default::default()
            };
            let (art, mut mouse, mut wanted) = (ArtCache::default(), MouseMap::default(), Vec::new());
            let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
            terminal.draw(|frame| draw(
                frame, regions(frame.area(), true, true),
                Page {
                    title: "A page", art_key: "the-page", details: Some(&details), error: None,
                    busy: false, tracks: &tracks, selected: 0, offset: 0,
                },
                &mut Tiles { shape: CardShape::Tile, art: &art, wanted: &mut wanted },
                &mut mouse, Graphics::blocks(),
            )).unwrap();
            let text: String = terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
            assert_eq!(text.matches("The Band").count(), 3);
            assert_eq!(text.matches("The Record").count(), if album { 0 } else { 3 });
            let keys: Vec<_> = wanted.iter().map(|(key, _)| key.as_str()).collect();
            assert_eq!(keys, if album { vec!["the-page"] } else { vec!["the-page", "first", "second", "third"] });
        }
    }

    #[test]
    fn playlist_error_is_visible_and_retry_is_clickable() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut mouse = MouseMap::default();
        let mut wanted = Vec::new();
        let art = ArtCache::default();
        let details = Details {
            title: "Saved playlist".into(),
            ..Default::default()
        };
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    regions(frame.area(), true, false),
                    Page {
                        title: "Saved playlist",
                        art_key: "VLtest",
                        details: Some(&details),
                        error: Some("Sign in to open this private playlist"),
                        busy: false,
                        tracks: &[],
                        selected: 0,
                        offset: 0,
                    },
                    &mut Tiles {
                        shape: CardShape::Tile,
                        art: &art,
                        wanted: &mut wanted,
                    },
                    &mut mouse,
                    Graphics::blocks(),
                )
            })
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Sign in to open"));
        assert!(
            mouse
                .targets
                .iter()
                .any(|target| matches!(target, MouseTarget::Area(_, MouseAction::RetryCollection)))
        );
        assert!(
            !mouse
                .targets
                .iter()
                .any(|target| matches!(target, MouseTarget::Area(_, MouseAction::PlayCollection)))
        );
    }

    #[test]
    #[ignore = "exports actual search and playlist terminal cells for visual inspection"]
    fn preview_browse_pages() {
        let tracks: Vec<_> = [
            (
                "Birds of a Feather",
                "Billie Eilish",
                "HIT ME HARD AND SOFT",
                210,
            ),
            ("Nice Boys", "TEMPOREX", "Care", 180),
            ("Let It Happen", "Tame Impala", "Currents", 468),
            ("Just Forget", "FORCE OF NATURE", "Samurai Champloo", 236),
            ("Is It True", "Tame Impala", "The Slow Rush", 239),
            ("Sweet Boys", "Artist", "Album", 201),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (title, uploader, album, seconds))| Track {
            id: format!("sample{i}"),
            title: title.into(),
            uploader: uploader.into(),
            album: Some(album.into()),
            duration: Some(Duration::from_secs(seconds)),
            artist_ref: None, additional_artists: Vec::new(),
        })
        .collect();
        let mut art = ArtCache::default();
        for (i, track) in tracks.iter().enumerate() {
            art.want(&track.id);
            art.store(
                track.id.clone(),
                Some(Cover::from_rgb(
                    4,
                    4,
                    [(60 + i * 25) as u8, 100, 150].repeat(16),
                )),
            );
        }
        art.want("VLtest");
        art.store(
            "VLtest".into(),
            Some(Cover::from_rgb(4, 4, [160, 95, 70].repeat(16))),
        );
        let details = Details {
            title: "Evening favorites".into(),
            subtitle: "Playlist • Private • Your library".into(),
            description: "A few songs to keep close.".into(),
            ..Default::default()
        };
        for (width, height) in [(120, 35), (80, 24), (48, 18)] {
            for collection in [false, true] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let mut mouse = MouseMap::default();
                let mut wanted = Vec::new();
                terminal
                    .draw(|frame| {
                        frame.render_widget(
                            Block::default()
                                .style(Style::default().bg(shell::BACKGROUND).fg(Color::White)),
                            frame.area(),
                        );
                        let [header, main, footer] = shell::regions(frame.area());
                        shell::render_header(
                            frame,
                            header,
                            shell::Header {
                                query_cursor: 0,
                                can_go_back: true,
                                mode: Mode::Browse,
                                view: View::Tracks,
                                query: "birds of a feather",
                                accent: Color::Gray,
                                has_player: true,
                                accepts_input: true,
                                symbols: crate::terminal::navigation::Symbols::ALL,
                                downloads: None,
                            },
                            &mut mouse,
                        );
                        draw(
                            frame,
                            regions(shell::inset(main), collection, true),
                            Page {
                                title: if collection {
                                    "Evening favorites"
                                } else {
                                    "birds of a feather"
                                },
                                art_key: "VLtest",
                                details: collection.then_some(&details),
                                error: None,
                                busy: false,
                                tracks: &tracks,
                                selected: 1,
                                offset: 0,
                            },
                            &mut Tiles {
                                shape: CardShape::Tile,
                                art: &art,
                                wanted: &mut wanted,
                            },
                            &mut mouse,
                            Graphics::blocks(),
                        );
                        frame.render_widget(
                            Block::default().style(Style::default().bg(shell::SURFACE)),
                            footer,
                        );
                    })
                    .unwrap();
                crate::ui::tests::print_preview(
                    &format!(
                        "{}-{width}x{height}",
                        if collection { "playlist" } else { "search" }
                    ),
                    terminal.backend().buffer(),
                );
            }
        }
    }
}
