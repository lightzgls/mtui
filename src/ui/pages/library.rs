//! Library chrome, compact collection cards, song rows and explicit paging.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::browse::library::OFFLINE_TAB;
use crate::app::{App, ArtistCreditSource, CardShape, MouseAction};
use crate::source::catalog::library::browse::Category;
use crate::terminal::navigation::{Icon, current as symbols};
use crate::ui::shell;
use crate::ui::cards::{Tiles, card_size, render_card_artist_link};
use crate::ui::mouse::{MouseMap, MouseTarget, button_style};
use crate::ui::palette::{ambient, highlight};
use crate::ui::text::{display_width, truncate};

use super::browse;

#[allow(clippy::too_many_arguments)]
fn button(
    frame: &mut Frame,
    mouse: &mut MouseMap,
    area: Rect,
    label: &str,
    active: bool,
    enabled: bool,
    action: MouseAction,
    accent: Color,
) {
    if area.is_empty() {
        return;
    }
    let style = if active {
        highlight(accent).add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(if enabled {
                Color::Gray
            } else {
                Color::DarkGray
            })
            .bg(shell::SURFACE)
    };
    let key = match action {
        MouseAction::LibraryTab(index) if !matches!(label.trim(), "<" | ">") => Some((index + 1).to_string()),
        MouseAction::OpenLikedMusic => Some("f".into()),
        MouseAction::LibrarySort => Some("o".into()),
        MouseAction::RefreshLibrary => Some("r".into()),
        MouseAction::LibrarySignIn => Some("M".into()),
        MouseAction::NewLibraryPlaylist => Some("N".into()),
        _ => None,
    };
    let icon = match action {
        MouseAction::OpenLikedMusic => Some(Icon::Heart),
        MouseAction::LibrarySort => Some(Icon::Sort),
        MouseAction::RefreshLibrary => Some(Icon::Refresh),
        MouseAction::LibrarySignIn => Some(Icon::SignIn),
        _ => None,
    };
    let arrow;
    let label = match label {
        " < " | " > " if symbols().nerd_enabled() => {
            let icon = if label == " < " { Icon::Back } else { Icon::Forward };
            arrow = format!(" {} ", symbols().symbol(icon));
            arrow.as_str()
        }
        _ => label,
    };
    let decorated;
    let label = if let Some(icon) = icon.filter(|_| symbols().nerd_enabled() && display_width(label) + 2 <= usize::from(area.width)) {
        decorated = format!(" {} ", symbols().nerd_label(icon, label.trim()));
        &decorated
    } else {
        label
    };
    frame.render_widget(
        Paragraph::new(button_style(mouse.hinted_label(label, key.as_deref(), area.width), style)).style(style),
        area,
    );
    if enabled {
        mouse.targets.push(MouseTarget::Area(area, action));
    }
}

fn categories(
    frame: &mut Frame,
    mouse: &mut MouseMap,
    area: Rect,
    selected: usize,
    accent: Color,
) {
    if area.is_empty() {
        return;
    }
    let name = |index: usize| Category::ALL.get(index).map_or("Offline", |c| c.label());
    let count = OFFLINE_TAB + 1;
    let plain_width = (0..count).map(|i| display_width(name(i)) + 2).sum::<usize>() + count - 1;
    let budget = usize::from(area.width);
    let hints = mouse.show_key_hints() && budget >= plain_width + count * 2;
    let icons = symbols().nerd_enabled() && budget >= plain_width + count * (if hints { 4 } else { 2 });
    if budget >= plain_width {
        let mut x = area.x;
        for i in 0..count {
            let label = if icons {
                let icon = Category::ALL.get(i).copied().map_or(Icon::Download, category_icon);
                format!(" {} ", symbols().nerd_label(icon, name(i)))
            } else {
                format!(" {} ", name(i))
            };
            let width = display_width(&label) as u16 + if hints { 2 } else { 0 };
            button(frame, mouse, Rect::new(x, area.y, width, 1), &label,
                i == selected, true, MouseAction::LibraryTab(i), accent);
            x += width + 1;
        }
        return;
    }

    let mut strip = area;
    if selected != OFFLINE_TAB && area.width >= 34 {
        let width = if mouse.show_key_hints() { 11 } else { 9 };
        button(frame, mouse, Rect::new(area.right() - width, area.y, width, 1),
            " Offline ", false, true, MouseAction::LibraryTab(OFFLINE_TAB), accent);
        strip.width -= width + 1;
    }
    let width = strip.width.saturating_sub(8);
    let key = (selected + 1).to_string();
    frame.render_widget(
        Paragraph::new(button_style(mouse.hinted_label(name(selected), Some(&key), width), highlight(accent)))
            .style(highlight(accent)).alignment(ratatui::layout::Alignment::Center),
        Rect::new(strip.x + strip.width.min(4), strip.y, width, 1),
    );
    button(frame, mouse, Rect::new(strip.x, strip.y, strip.width.min(3), 1),
        " < ", false, true, MouseAction::LibraryTab((selected + count - 1) % count), accent);
    if strip.width >= 7 {
        button(frame, mouse, Rect::new(strip.right() - 3, strip.y, 3, 1),
            " > ", false, true, MouseAction::LibraryTab((selected + 1) % count), accent);
    }
}

fn category_icon(category: Category) -> Icon {
    match category {
        Category::All => Icon::Library,
        Category::Playlists => Icon::Playlist,
        Category::Songs => Icon::Related,
        Category::Albums => Icon::Album,
        Category::Artists => Icon::Artist,
        Category::Subscriptions => Icon::Account,
    }
}

pub(in crate::ui) fn render(frame: &mut Frame, app: &mut App, area: Rect, mouse: &mut MouseMap) {
    let inner = shell::inset(area);
    if inner.is_empty() {
        return;
    }
    let accent = ambient(app);
    let account = if app.library.connected {
        app.library.account.as_deref().unwrap_or("YouTube Music")
    } else {
        "Not signed in"
    };
    let new_button = format!(" {} ", symbols().nerd_label(Icon::Plus, "New playlist"));
    let new_width = if !app.offline_tab() && app.library.connected && inner.width >= 29 {
        mouse.hinted_label(&new_button, Some("N"), inner.width).width() as u16
    } else { 0 };
    let history_button = format!(" {} ", symbols().nerd_label(Icon::History, "History"));
    let history_width = if inner.width.saturating_sub(new_width) >= 25 { display_width(&history_button) as u16 } else { 0 };
    let title_width = inner.width.saturating_sub(new_width + history_width);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                "Library",
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    " · {}",
                    truncate(account, title_width.saturating_sub(10) as usize)
                ),
                Style::default().fg(Color::Gray),
            ),
        ])),
        Rect::new(inner.x, inner.y, title_width, 1),
    );
    if new_width > 0 {
        button(frame, mouse, Rect::new(inner.right() - new_width, inner.y, new_width, 1),
            &new_button, false, true, MouseAction::NewLibraryPlaylist, accent);
    }
    if history_width > 0 {
        button(frame, mouse, Rect::new(inner.x + title_width, inner.y, history_width, 1),
            &history_button, false, true, MouseAction::OpenListeningHistory, accent);
    }
    if inner.height < 2 {
        return;
    }
    categories(
        frame,
        mouse,
        Rect::new(inner.x, inner.y + 1, inner.width, 1),
        app.library_tab(),
        accent,
    );
    if inner.height < 3 {
        return;
    }
    if app.offline_tab() {
        let list = Rect::new(inner.x, inner.y + 2, inner.width, inner.height - 2);
        super::listening_history::render_list(frame, app, list, mouse);
        return;
    }
    let tools = Rect::new(inner.x, inner.y + 2, inner.width, 1);
    if app.library.connected {
        let liked_width = tools.width.min(17);
        button(
            frame,
            mouse,
            Rect::new(tools.x, tools.y, liked_width, 1),
            " Liked Music ",
            false,
            true,
            MouseAction::OpenLikedMusic,
            accent,
        );
        let has_sort = app.library.collection().sorts.len() > 1;
        let refresh_width = tools
            .width
            .saturating_sub(liked_width)
            .min(if tools.width >= 60 { 13 } else { 9 });
        let sort_width = tools.width.saturating_sub(liked_width + refresh_width + 2);
        if has_sort && sort_width >= 5 {
            let label = if sort_width >= 18 {
                format!(" Sort: {} ", app.library.collection().sort_label)
            } else {
                "Sort".into()
            };
            button(
                frame,
                mouse,
                Rect::new(tools.x + liked_width + 1, tools.y, sort_width, 1),
                &label,
                false,
                !app.library.loading(),
                MouseAction::LibrarySort,
                accent,
            );
        }
        if refresh_width > 0 {
            button(
                frame,
                mouse,
                Rect::new(tools.right() - refresh_width, tools.y, refresh_width, 1),
                " Refresh ",
                false,
                !app.library.loading(),
                MouseAction::RefreshLibrary,
                accent,
            );
        }
    } else {
        button(
            frame,
            mouse,
            Rect::new(tools.x, tools.y, tools.width.min(15), 1),
            " Sign in ",
            false,
            true,
            MouseAction::LibrarySignIn,
            accent,
        );
    }
    let heading = if inner.height >= 10 { 4 } else { 3 };
    let content = Rect::new(
        inner.x,
        inner.y + heading,
        inner.width,
        inner.height.saturating_sub(heading + 1),
    );
    let footer = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
    let songs = app.library.category == Category::Songs;
    let shape = if content.width >= 36 && content.height >= 5 {
        CardShape::Tile
    } else {
        CardShape::Text
    };
    let item_height = if songs {
        if content.height >= 6 { 3 } else { 1 }
    } else {
        card_size(shape).1.min(content.height.max(1))
    };
    let columns = if songs {
        1
    } else {
        usize::from((content.width / 32).max(1))
    };
    let rows = usize::from(content.height / item_height.max(1));
    let visible = columns * rows;
    app.clamp_library(columns, visible);
    let collection = app.library.collection();
    if collection.items.is_empty() {
        let message = if !app.library.connected {
            "Sign in to access your saved playlists, songs, albums and artists.".into()
        } else if let Some(error) = &collection.error {
            format!("{error}\nPress r to retry.")
        } else if app.library.loading() {
            format!("Loading {}…", app.library.category.label().to_lowercase())
        } else if collection.continuation.is_some() {
            "No music items on this page. Choose More to continue.".into()
        } else if app.library.category == Category::All {
            "Your Library is empty.".into()
        } else {
            format!(
                "No {} in your Library yet.",
                app.library.category.label().to_lowercase()
            )
        };
        frame.render_widget(
            Paragraph::new(message)
                .style(Style::default().fg(Color::Gray))
                .wrap(ratatui::widgets::Wrap { trim: true }),
            content,
        );
        if collection.continuation.is_some() && !app.library.loading() {
            let width = footer.width.min(8);
            button(
                frame,
                mouse,
                Rect::new(footer.right() - width, footer.y, width, 1),
                " More ",
                false,
                true,
                MouseAction::MoreLibrary,
                accent,
            );
        }
        app.want_art(Vec::new());
        return;
    }
    let offset = collection.offset;
    let selected = collection.selected;
    let mut wanted = Vec::new();
    let use_images = app.protocol_images() && !app.overlay.is_open() && app.menu().is_none();
    let mut tiles = Tiles {
        shape,
        art: &app.art,
        wanted: &mut wanted,
        images: use_images.then_some((&mut app.images, app.graphics)),
    };
    for (slot, item) in app
        .library
        .collection()
        .items
        .iter()
        .skip(offset)
        .take(visible)
        .enumerate()
    {
        let index = offset + slot;
        let x = slot % columns;
        let y = slot / columns;
        let slot_width = content.width / columns as u16;
        let item_area = Rect::new(
            content.x + x as u16 * slot_width,
            content.y + y as u16 * item_height,
            slot_width,
            item_height,
        );
        let artist = if songs && let Some(track) = &item.track {
            browse::song_row(
                frame,
                item_area,
                track,
                index,
                selected == index,
                &mut tiles,
                app.graphics,
            )
        } else {
            let (artist, additional) = item.track.as_ref().filter(|track| track.artist_ref.is_some())
                .map_or((item.card.artist_ref.as_ref(), item.card.additional_artists.as_slice()),
                    |track| (track.artist_ref.as_ref(), track.additional_artists.as_slice()));
            render_card_artist_link(frame, &item.card, item_area, selected == index, &mut tiles, artist, additional)
        };
        mouse.targets.push(MouseTarget::Area(
            item_area,
            MouseAction::OpenLibraryItem(index),
        ));
        for (credit, link) in artist {
            let action = if credit == 0 { MouseAction::OpenLibraryArtist(index) }
                else { MouseAction::OpenArtistCredit(ArtistCreditSource::Library(index), credit) };
            mouse.targets.push(MouseTarget::Area(link, action));
        }
    }
    let collection = app.library.collection();
    let count = collection.items.len();
    let has_more = collection.continuation.is_some();
    let count_width = footer.width.saturating_sub(18);
    let label = if app.library.loading() {
        "Loading…".into()
    } else if collection.error.is_some() {
        "r retry loading".into()
    } else {
        format!(
            "{}–{} / {}{}",
            offset + 1,
            (offset + visible).min(count),
            count,
            if has_more { "+" } else { "" }
        )
    };
    frame.render_widget(
        Paragraph::new(Span::styled(
            truncate(&label, count_width as usize),
            Style::default().fg(Color::DarkGray),
        )),
        Rect::new(footer.x, footer.y, count_width, 1),
    );
    if footer.width >= 18 {
        let next_offset = (offset + visible.max(1)).min(count.saturating_sub(1));
        button(
            frame,
            mouse,
            Rect::new(footer.right() - 17, footer.y, 3, 1),
            " < ",
            false,
            offset > 0,
            MouseAction::PageLibrary {
                offset: offset.saturating_sub(visible.max(1)),
                visible: visible.max(1),
            },
            accent,
        );
        button(
            frame,
            mouse,
            Rect::new(footer.right() - 13, footer.y, 3, 1),
            " > ",
            false,
            offset + visible < count,
            MouseAction::PageLibrary {
                offset: next_offset,
                visible: visible.max(1),
            },
            accent,
        );
        if has_more {
            button(
                frame,
                mouse,
                Rect::new(footer.right() - 8, footer.y, 8, 1),
                " More ",
                false,
                !app.library.loading(),
                MouseAction::MoreLibrary,
                accent,
            );
        }
    }
    app.want_art(wanted);
}
