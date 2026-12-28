//! Persistent player behavior exercised through real frame composition and input.

use std::time::{Duration, Instant};

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};

use crate::app::*;
use crate::player::{PlayState, Snapshot};
use crate::terminal::pointer::Pointer;
use crate::source::youtube::watch::Lyrics;
use crate::source::worker::Request;
use crate::ui::MouseMap;

fn setup() -> (App, crate::player::TestDriver, std::sync::mpsc::Receiver<Request>) {
    let (mut app, driver, requests) = crate::app::testing::scenarios::fixture();
    let mut now = NowPlaying::new(&app.results[0]);
    now.queue = app.results.clone();
    now.playing = Some(0);
    now.lyrics = Panel::Ready(Lyrics {
        text: (0..40).map(|i| format!("Lyric line {i}\n")).collect(),
        source: None, timed: Vec::new(),
    });
    app.now = Some(now);
    (app, driver, requests)
}

fn draw(app: &mut App, width: u16, height: u16, name: &str) -> (Terminal<TestBackend>, MouseMap) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut mouse = MouseMap::default();
    terminal.draw(|frame| crate::ui::render(frame, app, &mut mouse)).unwrap();
    if std::env::var_os("MTUI_PREVIEW_DIR").is_some() {
        crate::ui::preview_buffer(&format!("{name}-{width}x{height}"), terminal.backend().buffer());
    }
    (terminal, mouse)
}

fn locate(mouse: &MouseMap, width: u16, height: u16, action: MouseAction) -> (u16, u16) {
    (0..height).find_map(|y| (0..width).find_map(|x|
        (mouse.action_at(x, y) == Some(action)).then_some((x, y))))
        .unwrap_or_else(|| panic!("missing {action:?} at {width}x{height}"))
}

/// The button in the sidebar, as the top bar has one with the same action.
fn sidebar_button(mouse: &MouseMap, width: u16, height: u16) -> (u16, u16) {
    (3..height).find_map(|y| (0..width).find_map(|x|
        (mouse.action_at(x, y) == Some(MouseAction::OpenPlayer)).then_some((x, y))))
        .unwrap_or_else(|| panic!("no button in the sidebar at {width}x{height}"))
}

fn event(kind: MouseEventKind, (column, row): (u16, u16)) -> MouseEvent {
    MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE }
}

#[test]
fn queue_spacing_survives_scrolling_and_resizing_in_the_player_and_sidebar() {
    let (mut app, _, _) = setup();
    let template = app.now.as_ref().unwrap().queue[0].clone();
    app.now.as_mut().unwrap().queue = (0..30).map(|index| Track {
        id: format!("song-{index}"), title: format!("Song {index}"), ..template.clone()
    }).collect();
    for view in [View::Tracks, View::Playing] {
        app.view = view;
        for (width, height) in [(80, 24), (120, 36), (160, 42)] {
            for selected in [0, 15, 29] {
                app.now.as_mut().unwrap().cursor[Tab::UpNext.index()] = selected;
                let (terminal, mouse) = draw(&mut app, width, height, "queue-spacing");
                if view == View::Tracks && width == 80 {
                    locate(&mouse, width, height, MouseAction::OpenPlayer);
                    continue;
                }
                let (x, _) = locate(&mouse, width, height, MouseAction::OpenPageRow(selected));
                let rows: Vec<_> = (0..height).filter(|&y| mouse.queue_row_at(x, y).is_some()).collect();
                if height >= 36 {
                    assert!(rows.len() >= 2, "too few queue rows at {width}x{height}");
                }
                for pair in rows.windows(2) {
                    assert_eq!(pair[1] - pair[0], 2, "queue spacing at {width}x{height}");
                    assert_eq!(terminal.backend().buffer()[(x, pair[0] + 1)].symbol(), " ");
                    assert_eq!(mouse.action_at(x, pair[0] + 1), None);
                    assert_eq!(mouse.queue_row_at(x, pair[0] + 1), None);
                }
                let first = mouse.queue_row_at(x, rows[0]).unwrap();
                assert_eq!(app.now.as_ref().unwrap().queue_offset, first);
            }
        }
    }
}

#[test]
fn sidebar_lyrics_have_space_between_lines_in_a_medium_window() {
    let (mut app, _, _) = setup();
    app.now.as_mut().unwrap().open(Tab::Lyrics);
    let (terminal, _) = draw(&mut app, 120, 32, "sidebar-lyric-spacing");
    let buffer = terminal.backend().buffer();
    let rows: Vec<String> = (0..32)
        .map(|y| (0..120).map(|x| buffer[(x, y)].symbol()).collect())
        .collect();
    let first = rows.iter().position(|row| row.contains("Lyric line 0")).unwrap();
    assert!(rows[first + 2].contains("Lyric line 1"));
}

#[test]
fn dragging_each_divider_moves_its_rendered_boundary() {
    use crate::ui::Split;
    let (mut app, _, _) = setup();
    let mut pointer = Pointer::default();
    for (view, split, dx, dy) in [
        (View::Tracks, Split::SidebarWidth, -8, 0),
        (View::Tracks, Split::SidebarArtwork, 0, 4),
        (View::Playing, Split::PlayerWidth, -8, 0),
        (View::Playing, Split::PlayerDetails, 0, 4),
    ] {
        app.view = view;
        // The line itself, rather than the free columns beside it.
        let find = |terminal: &Terminal<TestBackend>, mouse: &MouseMap| {
            (0..36).find_map(|y| (0..120).find_map(|x| {
                (mouse.divider_at(x, y).is_some_and(|(found, _)| found == split)
                    && terminal.backend().buffer()[(x, y)].symbol() != " ").then_some((x, y))
            })).unwrap()
        };
        let (terminal, mouse) = draw(&mut app, 120, 36, "divider-before");
        let start = find(&terminal, &mouse);
        let end = (start.0.saturating_add_signed(dx), start.1.saturating_add_signed(dy));
        for (kind, point) in [
            (MouseEventKind::Down(MouseButton::Left), start),
            (MouseEventKind::Drag(MouseButton::Left), end),
            (MouseEventKind::Up(MouseButton::Left), end),
        ] {
            pointer.handle(&mut app, &mouse, event(kind, point)).unwrap();
        }
        let (terminal, mouse) = draw(&mut app, 120, 36, "divider-after");
        let moved = find(&terminal, &mouse);
        if dx != 0 { assert_eq!(moved.0, end.0, "{split:?}"); }
        if dy != 0 { assert_eq!(moved.1, end.1, "{split:?}"); }
        assert_eq!(app.now.as_ref().unwrap().video_id, "song-0");
    }
}

#[test]
fn every_line_that_can_be_dragged_says_so_under_the_pointer() {
    use crate::ui::Split;
    let (mut app, _, _) = setup();
    let mut pointer = Pointer::default();
    for (view, split, tab) in [
        (View::Tracks, Split::SidebarWidth, Tab::UpNext), (View::Tracks, Split::SidebarArtwork, Tab::UpNext),
        (View::Tracks, Split::SidebarArtwork, Tab::Lyrics), (View::Tracks, Split::SidebarArtwork, Tab::Related),
        (View::Tracks, Split::SidebarArtwork, Tab::Comments),
        (View::Playing, Split::PlayerWidth, Tab::UpNext), (View::Playing, Split::PlayerDetails, Tab::UpNext),
    ] {
        app.view = view;
        app.now.as_mut().unwrap().tab = tab;
        for (width, height) in [(120, 36), (213, 50), (80, 24), (120, 20)] {
            app.splits.active = None;
            let (terminal, mouse) = draw(&mut app, width, height, "lines");
            let line: Vec<_> = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)))
                .filter(|&(x, y)| mouse.divider_at(x, y).is_some_and(|(found, _)| found == split)).collect();
            if line.is_empty() {
                assert!(height < 36, "{split:?} can be dragged at {width}x{height}");
                continue;
            }
            let shown = |terminal: &Terminal<TestBackend>| -> String {
                line.iter().map(|&at| terminal.backend().buffer()[at].symbol()).collect()
            };
            let hint = if matches!(split, Split::SidebarWidth | Split::PlayerWidth) { "↔" } else { "↕ Drag to resize" };
            let quiet = shown(&terminal);
            assert!(!quiet.contains(hint), "only a line until it is pointed at");
            pointer.handle(&mut app, &mouse, event(MouseEventKind::Moved, line[0])).unwrap();
            let (terminal, mouse) = draw(&mut app, width, height, "line-lit");
            let lit = shown(&terminal);
            assert!(lit.contains(hint), "{split:?} at {width}x{height}: {lit}");
            assert_eq!(lit.matches('━').count(), quiet.matches('━').count(), "it leaves the open tab marked: {lit}");
            pointer.handle(&mut app, &mouse, event(MouseEventKind::Moved, (0, 0))).unwrap();
            assert_eq!(app.splits.active, None, "it goes out again");
        }
    }
}

#[test]
fn the_sidebar_queue_has_room_for_artists() {
    let (mut app, _, _) = setup();
    for (width, height, songs) in [(120, 30, 2), (120, 36, 3), (213, 50, 4)] {
        let (terminal, mouse) = draw(&mut app, width, height, "sidebar-artists");
        for (song, track) in app.results.iter().enumerate().take(songs) {
            let (x, y) = locate(&mouse, width, height, MouseAction::SelectPageRow(song));
            let row: String = (x..width).map(|x| terminal.backend().buffer()[(x, y)].symbol()).collect();
            assert!(row.contains(&track.uploader), "{width}x{height}: {row}");
        }
    }
}

#[test]
fn one_frame_holds_the_sidebar_and_one_line_parts_the_player() {
    let (mut app, _, _) = setup();
    for view in [View::Home, View::Tracks, View::Library, View::Artist, View::ListeningHistory, View::Playing] {
        app.view = view;
        for (width, height) in [(120, 30), (120, 36), (213, 50), (120, 20)] {
            let (terminal, mouse) = draw(&mut app, width, height, "sections");
            let buffer = terminal.backend().buffer();
            let at = format!("{view:?} at {width}x{height}");
            let all = |symbol: &str| -> Vec<(u16, u16)> {
                (0..height).flat_map(|y| (0..width).map(move |x| (x, y)))
                    .filter(|&place| buffer[place].symbol() == symbol).collect()
            };
            let text = |y: u16| -> String { (0..width).map(|x| buffer[(x, y)].symbol()).collect() };
            assert!(text(2).trim().is_empty(), "no line under the top bar, {at}");
            // In line with the last button of the top bar.
            let edge = (0..width).rev().find(|&x| mouse.action_at(x, 1).is_some()).unwrap();
            let sides = all("│");
            assert!(!sides.is_empty(), "{at}");
            if view == View::Playing || height == 20 {
                assert!(all("╭").is_empty() && all("╰").is_empty(), "{at}");
                assert!(sides.iter().all(|&(x, _)| x == sides[0].0), "a single line, {at}");
                assert!(sides.windows(2).all(|pair| pair[1].1 == pair[0].1 + 1), "without a break, {at}");
            } else {
                let (top, bottom) = (all("╭"), all("╯"));
                assert_eq!((top.len(), bottom.len(), all("├").len(), all("┤").len()), (1, 1, 1, 1), "{at}");
                assert_eq!(bottom[0].0, edge, "{at}");
                assert!(bottom[0].1 < height - 6, "a gap above the footer, {at}");
                let (left, tabs) = all("├")[0];
                assert_eq!(left, top[0].0, "{at}");
                assert!(["Queue", "Lyrics", "Related", "Comments"].iter().all(|name| text(tabs - 1).contains(name)), "{at}");
                assert!((top[0].1..tabs).any(|y| text(y).contains("NOW PLAYING")), "{at}");
                assert!((top[0].1..tabs).any(|y| text(y).contains("Open player →")), "{at}");
            }
            // The open tab is marked, and on the player page Lyrics is as well.
            let marks: Vec<u16> = (3..height - 5).filter(|&y| text(y).contains("━━━━━━")).collect();
            assert_eq!(marks.len(), if view == View::Playing { 2 } else { 1 }, "{at}");
            let page = buffer[(0, 0)].bg;
            for y in marks {
                let start = (sides[0].0..width).find(|&x| buffer[(x, y)].symbol() == "━").unwrap();
                assert!(["Queue", "Lyrics"].iter().any(|name| text(y - 1).chars().skip(usize::from(start) + 1)
                    .collect::<String>().starts_with(name)), "under its name, {at}");
                assert!((start..width).all(|x| buffer[(x, y - 1)].bg == page), "no boxes around the names, {at}");
            }
        }
    }
}

#[test]
fn the_sidebar_frame_holds_the_status_the_cover_and_the_title_in_that_order() {
    let (mut app, driver, _) = setup();
    app.view = View::Tracks;
    app.cover = Some(crate::source::cover::Cover::from_rgb(2, 2, [180, 90, 60].repeat(4)));
    app.now.as_mut().unwrap().album = Some("An album".into());
    let title = app.now.as_ref().unwrap().title.clone();
    for (state, status) in [(PlayState::Playing, None), (PlayState::Paused, Some("PAUSED")), (PlayState::Buffering, Some("LOADING…"))] {
        *driver.snapshot.lock().unwrap() = Snapshot { state, ..Default::default() };
        for (width, height, artwork) in [(120, 30, None), (120, 36, None), (213, 50, None), (213, 50, Some(700))] {
            app.splits.layout.sidebar_artwork = artwork;
            let (terminal, mouse) = draw(&mut app, width, height, "sidebar-order");
            let buffer = terminal.backend().buffer();
            let edge = (0..width).find(|&x| buffer[(x, 3)].symbol() == "╭").unwrap();
            let rows: Vec<String> = (0..height).map(|y| (edge..width).map(|x| buffer[(x, y)].symbol()).collect()).collect();
            let find = |text: &str, from: u16| -> u16 {
                (from..height).find(|&y| rows[usize::from(y)].contains(text)).unwrap_or_else(|| panic!("no {text} at {width}x{height}"))
            };
            let heading = find("NOW PLAYING", 3);
            assert_eq!(sidebar_button(&mouse, width, height).1, heading, "the button is on the same row");
            let cover = find("▀", heading + 1);
            let below = (cover..height).find(|&y| !rows[usize::from(y)].contains('▀')).unwrap();
            let name = find(&title, below);
            assert_eq!(find("An album", below), name + 1);
            assert!(name > below, "a free row, or the status, above the title");
            if let Some(status) = status { assert_eq!(find(status, below), name - 1); }
            assert!(find("├", below) > name + 2, "a free row below it");
        }
    }
}

#[test]
fn the_sidebar_keeps_its_button_at_every_size() {
    let (mut app, _, _) = setup();
    app.view = View::Tracks;
    app.now.as_mut().unwrap().album = Some("An album".into());
    for cover in [None, Some((2, 2)), Some((16, 9))] {
        app.cover = cover.map(|(width, height)| crate::source::cover::Cover::from_rgb(width, height, vec![90; (width * height * 3) as usize]));
        for size in [None, Some(0), Some(1000)] {
            (app.splits.layout.sidebar_width, app.splits.layout.sidebar_artwork) = (size, size);
            for width in [120, 160, 240] {
                for height in (12..60).step_by(3) {
                    let (_, mouse) = draw(&mut app, width, height, "sidebar-sizes");
                    if (0..height).any(|y| (0..width).any(|x| mouse.player_panel_at(x, y).is_some())) {
                        sidebar_button(&mouse, width, height);
                    }
                }
            }
        }
    }
}

#[test]
fn sidebar_survives_navigation_pause_and_missing_artwork_and_disappears_after_stop() {
    let (mut app, driver, _) = setup();
    for state in [PlayState::Playing, PlayState::Paused, PlayState::Buffering] {
        *driver.snapshot.lock().unwrap() = Snapshot { state, ..Default::default() };
        for view in [View::Home, View::Tracks, View::Library, View::Artist] {
            app.view = view;
            for (width, height) in [(120, 36), (80, 24), (48, 18)] {
                let (terminal, mouse) = draw(&mut app, width, height, "sidebar");
                if width < 120 {
                    assert!(!(0..height).any(|y| (0..width).any(|x| mouse.player_panel_at(x, y).is_some())));
                    let point = locate(&mouse, width, height, MouseAction::OpenPlayer);
                    let mut pointer = Pointer::default();
                    for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
                        pointer.handle(&mut app, &mouse, event(kind, point)).unwrap();
                    }
                    assert_eq!(app.view, View::Playing);
                    assert_eq!(app.now.as_ref().unwrap().tab, Tab::UpNext);
                    let (_, player_mouse) = draw(&mut app, width, height, "sidebar-open-queue");
                    locate(&player_mouse, width, height, MouseAction::OpenTab(Tab::UpNext));
                    assert!((0..height).any(|y| (0..width).any(|x|
                        player_mouse.player_panel_at(x, y) == Some(Tab::Lyrics))));
                    app.return_from_player();
                    assert_eq!(app.view, view);
                    continue;
                }
                locate(&mouse, width, height, MouseAction::OpenTab(Tab::UpNext));
                locate(&mouse, width, height, MouseAction::OpenTab(Tab::Lyrics));
                let (x, y) = locate(&mouse, width, height, MouseAction::SelectPageRow(0));
                let row: String = (x..width).map(|x| terminal.backend().buffer()[(x, y)].symbol()).collect();
                assert!(row.contains("Song 0"), "a narrow queue must retain its song title: {row}");
                assert!((0..height).any(|y| (width / 2..width).any(|x|
                    mouse.player_panel_at(x, y).is_some())));
            }
        }
    }
    app.stop();
    let (_, mouse) = draw(&mut app, 120, 36, "sidebar-stopped");
    assert!(app.now.is_none());
    assert!((0..36).all(|y| (0..120).all(|x| mouse.player_panel_at(x, y).is_none())));
}

#[test]
fn sidebar_tabs_and_wheel_preserve_the_search_draft_and_main_selection() {
    let (mut app, _, _) = setup();
    app.mode = Mode::Editing;
    app.query = "unfinished search".into();
    app.query_cursor = app.query.len();
    app.selected = 2;
    app.handle_mouse_action(MouseAction::OpenTab(Tab::Lyrics)).unwrap();
    let (_, mouse) = draw(&mut app, 120, 36, "sidebar-lyrics");
    let point = (0..36).find_map(|y| (0..120).find_map(|x|
        (mouse.player_panel_at(x, y) == Some(Tab::Lyrics)).then_some((x, y)))).unwrap();
    Pointer::default().handle(&mut app, &mouse, event(MouseEventKind::ScrollDown, point)).unwrap();
    let now = app.now.as_ref().unwrap();
    assert_eq!(now.cursor[Tab::Lyrics.index()], 1);
    assert!(!now.follow_lyrics);
    assert_eq!(app.mode, Mode::Editing);
    assert_eq!(app.view, View::Tracks);
    assert_eq!(app.query, "unfinished search");
    assert_eq!(app.selected, 2);
}

#[test]
fn sidebar_queue_double_click_plays_without_leaving_the_browsing_page() {
    let (mut app, driver, requests) = setup();
    app.query = "retained query".into();
    app.selected = 1;
    let (_, mouse) = draw(&mut app, 120, 36, "sidebar-queue");
    let point = locate(&mouse, 120, 36, MouseAction::SelectPageRow(2));
    let mut pointer = Pointer::default();
    let start = Instant::now();
    for (delay, kind) in [(0, MouseEventKind::Down(MouseButton::Left)),
        (20, MouseEventKind::Up(MouseButton::Left)),
        (100, MouseEventKind::Down(MouseButton::Left)),
        (120, MouseEventKind::Up(MouseButton::Left))]
    {
        pointer.handle_at(&mut app, &mouse, event(kind, point), start + Duration::from_millis(delay)).unwrap();
    }
    assert_eq!(app.now.as_ref().unwrap().video_id, "song-2");
    assert_eq!(app.view, View::Tracks);
    assert_eq!(app.query, "retained query");
    assert_eq!(app.selected, 1);
    assert_eq!(driver.commands.try_iter().filter(|cmd| matches!(cmd, crate::player::Command::Load { .. })).count(), 1);
    assert_eq!(requests.try_iter().filter(|req| matches!(req, Request::Resolve { .. })).count(), 1);
}

#[test]
fn queue_collaborators_open_their_own_artist_pages() {
    let (mut app, _, requests) = setup();
    app.view = View::Playing;
    let track = &mut app.now.as_mut().unwrap().queue[0];
    track.uploader = "First & Second".into();
    track.artist_ref = Some(crate::source::ArtistRef {
        name: "First".into(), endpoint: BrowseEndpoint::new("UCfirst"),
    });
    track.additional_artists.push(crate::source::ArtistRef {
        name: "Second".into(), endpoint: BrowseEndpoint::new("UCsecond"),
    });
    let (terminal, mouse) = draw(&mut app, 160, 42, "artist-credits");
    let first = locate(&mouse, 160, 42, MouseAction::OpenQueueArtist(0));
    let action = MouseAction::OpenArtistCredit(ArtistCreditSource::Queue(0), 1);
    let second = locate(&mouse, 160, 42, action);
    assert_eq!((second.0 - first.0, second.1), (8, first.1));
    assert_eq!(terminal.backend().buffer()[second].symbol(), "S");
    assert_eq!(mouse.action_at(first.0 + 6, first.1), Some(MouseAction::SelectPageRow(0)));
    app.handle_mouse_action(action).unwrap();
    assert_eq!(app.view, View::Artist);
    assert!(requests.try_iter().any(|request|
        matches!(request, Request::OpenArtist { artist, .. } if artist.endpoint.browse_id == "UCsecond")));
}

#[test]
fn expanded_player_keeps_three_tabs_and_independent_lyrics_visible() {
    let (mut app, _, _) = setup();
    app.view = View::Playing;
    app.now.as_mut().unwrap().cursor[Tab::UpNext.index()] = 2;
    for tab in [Tab::UpNext, Tab::Related, Tab::Comments, Tab::Lyrics] {
        app.now.as_mut().unwrap().open(tab);
        let (terminal, mouse) = draw(&mut app, 120, 36, "expanded-player");
        for tab in [Tab::UpNext, Tab::Related, Tab::Comments] {
            locate(&mouse, 120, 36, MouseAction::OpenTab(tab));
        }
        assert!((0..36).any(|y| (0..120).any(|x| mouse.player_panel_at(x, y) == Some(Tab::Lyrics))));
        let text: String = terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("Lyric line 0"));
    }
}

#[test]
fn opening_the_expanded_player_fetches_lyrics_without_switching_the_detail_tab() {
    let (mut app, _, requests) = setup();
    let now = app.now.as_mut().unwrap();
    now.lyrics = Panel::Idle;
    now.watched = true;
    app.tick_page();
    assert!(requests.try_recv().is_err(), "a hidden sidebar tab remains lazy");
    app.handle_mouse_action(MouseAction::OpenPlayer).unwrap();
    app.tick_page();
    let lyrics = requests.try_iter().filter(|req| matches!(req, Request::Lyrics { .. })).count();
    assert_eq!(lyrics, 1);
    assert_eq!(app.now.as_ref().unwrap().tab, Tab::UpNext);
}

#[test]
fn expanded_related_panel_loads_even_when_lyrics_have_keyboard_focus() {
    let (mut app, _, requests) = setup();
    app.view = View::Playing;
    let now = app.now.as_mut().unwrap();
    now.open(Tab::Related);
    now.open(Tab::Lyrics);
    now.related_id = Some("related-page".into());
    app.tick_page();
    assert_eq!(requests.try_iter().filter(|req| matches!(req, Request::Related { .. })).count(), 1);
    assert_eq!(app.now.as_ref().unwrap().tab, Tab::Lyrics);
}

#[test]
fn clicking_the_visible_lyrics_follow_control_can_resume_and_pause_following() {
    let (mut app, _, _) = setup();
    app.view = View::Playing;
    let now = app.now.as_mut().unwrap();
    now.follow_lyrics = false;
    now.lyrics = Panel::Ready(Lyrics { text: "Words".into(), source: None,
        timed: vec![crate::source::youtube::watch::TimedLine { text: "Words".into(), start: Duration::ZERO }] });
    let mut pointer = Pointer::default();
    for following in [true, false] {
        let (_, mouse) = draw(&mut app, 120, 36, "expanded-follow");
        let point = locate(&mouse, 120, 36, MouseAction::ToggleLyricsFollow);
        pointer.handle(&mut app, &mouse, event(MouseEventKind::Down(MouseButton::Left), point)).unwrap();
        pointer.handle(&mut app, &mouse, event(MouseEventKind::Up(MouseButton::Left), point)).unwrap();
        assert_eq!(app.now.as_ref().unwrap().follow_lyrics, following);
    }
}

#[test]
#[ignore = "exports actual persistent-player terminal cells for visual inspection"]
fn preview_persistent_player() {
    let (mut app, driver, _) = setup();
    *driver.snapshot.lock().unwrap() = Snapshot { state: PlayState::Playing, ..Default::default() };
    app.cover = Some(crate::source::cover::Cover::from_rgb(32, 32,
        (0..32).flat_map(|y| (0..32).flat_map(move |x| [60 + x * 4, 80 + y * 3, 140])).collect()));
    for view in [View::Tracks, View::Playing] {
        app.view = view;
        for (width, height) in [(120, 36), (80, 24), (48, 18)] {
            draw(&mut app, width, height, &format!("persistent-{view:?}"));
        }
    }
}

/// Export the browsing session above and below the sidebar breakpoint.
#[test]
#[ignore = "exports the sidebar layout prototype"]
fn preview_sidebar_layout() {
    use crate::source::catalog::{home::{Card, Shelf, Target}, library::browse::{Category, Item}, search};
    use crate::source::cover::Cover;

    let (mut app, driver, _) = setup();
    let songs = [
        ("Forest Mixtape", "Christina Kuong"),
        ("Sparks", "Coldplay"),
        ("Slow Dancing in the Dark", "Joji"),
        ("Says", "Nils Frahm"),
        ("Moon River", "Frank Ocean"),
        ("Soft Spot", "keshi"),
        ("Show Me How", "Men I Trust"),
        ("Night Owl", "Galimatias"),
        ("Warm Foothills", "alt-J"),
        ("Friday Morning", "Khruangbin"),
        ("Kyoto Rain", "Seycara Orchestral"),
        ("Tadow", "Masego"),
    ];
    let tracks: Vec<_> = songs.into_iter().enumerate().map(|(i, (title, artist))| Track {
        id: format!("preview-{i}"),
        title: title.into(),
        uploader: artist.into(),
        duration: Some(Duration::from_secs(140 + i as u64 * 12)),
        album: None,
        artist_ref: None, additional_artists: Vec::new(),
    }).collect();
    let cards: Vec<_> = tracks.iter().map(|track| Card {
        title: track.title.clone(),
        subtitle: format!("Song • {}", track.uploader),
        art: None,
        duration: track.duration,
        artist_ref: None, additional_artists: Vec::new(),
        target: Target::Play { video_id: track.id.clone() },
    }).collect();
    app.home = vec![
        Shelf { title: "Listen again".into(), cards: cards[..6].to_vec() },
        Shelf { title: "Quick picks".into(), cards: cards[6..].to_vec() },
    ];
    app.library.connected = true;
    app.library.category = Category::Songs;
    app.library.collection_mut().items = cards.iter().zip(&tracks).map(|(card, track)| Item {
        card: card.clone(), track: Some(track.clone()), available: true,
    }).collect();
    app.search_items = cards.iter().zip(&tracks).map(|(card, track)| search::Item {
        card: card.clone(), track: Some(track.clone()), kind: search::Filter::Songs, live: false,
    }).collect();
    app.query = "evening mix".into();
    app.results = tracks.clone();
    let mut now = NowPlaying::new(&tracks[0]);
    now.queue = tracks;
    now.playing = Some(0);
    now.queue_title = "Forest Mixtape Mix".into();
    app.now = Some(now);
    app.status = "Share link copied".into();
    *driver.snapshot.lock().unwrap() = Snapshot {
        state: PlayState::Playing,
        position: Duration::from_secs(42),
        volume: 0.45,
        ..Default::default()
    };
    let colors = [[117, 76, 56], [56, 73, 102], [104, 60, 78], [60, 95, 87]];
    let art = |index: usize| -> Cover {
        let color = colors[index % colors.len()];
        Cover::from_rgb(32, 32, (0..32).flat_map(|y| {
            (0..32).flat_map(move |x| {
                let wave = (x * 7 + y * 11 + x * y * 3) % 42;
                let glow = if (x - 17) * (x - 17) + (y - 13) * (y - 13) < 100 { 60 } else { 0 };
                [color[0] + wave as u8 + glow, color[1] + wave as u8, color[2] + glow]
            })
        }).collect())
    };
    app.cover = Some(art(0));
    let keys: Vec<_> = cards.iter().map(|card| card.art_key().to_owned()).collect();
    app.art.want_visible(keys.iter().map(String::as_str));
    for (index, key) in keys.iter().enumerate() {
        app.art.store(key.clone(), Some(art(index)));
    }

    for (page, view) in [("home", View::Home), ("search", View::Tracks), ("library", View::Library)] {
        app.view = view;
        app.query = if view == View::Tracks { "evening mix".into() } else { String::new() };
        for (width, height) in [(80, 26), (100, 36), (132, 34)] {
            {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let mut mouse = MouseMap::default();
                terminal.draw(|frame| crate::ui::render(frame, &mut app, &mut mouse)).unwrap();
                let buffer = terminal.backend().buffer();
                let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
                assert_eq!(text.contains("NOW PLAYING"), width == 132);
                let footer: String = (0..width)
                    .map(|x| buffer[(x, height - 5)].symbol())
                    .collect();
                assert_eq!(footer.contains("Forest Mixtape"), width < 132);
                if width == 132 {
                    assert!(footer.contains("Share link copied"));
                }
                crate::ui::preview_buffer(&format!("{page}-{width}"), buffer);
            }
        }
    }
}
