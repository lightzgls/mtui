//! A solid, readable artwork palette applied to UI surfaces, never image pixels.
use ratatui::Frame;
use ratatui::buffer::CellDiffOption;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::Block;

use crate::app::App;
use crate::runtime::config::Theme;
use crate::source::cover::Cover;

use super::shell;
use super::mouse::contains;

fn tint(level: u8, accent: (u8, u8, u8)) -> Color {
    let channel = |value: u8| {
        // Keep blacks dark and text readable even for saturated red/blue covers.
        (u16::from(level) + u16::from(value) * 18 / 100).min(255) as u8
    };
    Color::Rgb(channel(accent.0), channel(accent.1), channel(accent.2))
}

/// High contrast uses real black, so every bit of brightness is text.
const HIGH_CONTRAST_SURFACE: Color = Color::Rgb(24, 24, 24);
const HIGH_CONTRAST_SELECTED: Color = Color::Rgb(92, 92, 92);
/// WCAG's minimum for ordinary text.
const READABLE: f32 = 4.5;
const BLACK: (u8, u8, u8) = (0, 0, 0);
const WHITE: (u8, u8, u8) = (255, 255, 255);
/// What white text becomes on a tinted page.
const INK: (u8, u8, u8) = (245, 245, 245);

/// The interface color where nobody passes one along: [`apply`] swaps it for
/// the real one, and it is what shows before the first cover lands.
pub(super) const ACCENT: Color = Color::Cyan;

/// The accent of a theme that does not follow the cover.
fn fixed_accent(theme: Theme) -> Option<(u8, u8, u8)> {
    match theme {
        Theme::Cover => None,
        Theme::Mint => Some((110, 220, 180)),
        Theme::Blue => Some((110, 170, 255)),
        Theme::Amber => Some((245, 185, 90)),
        Theme::Neutral => Some((205, 205, 205)),
        Theme::HighContrast => Some((255, 221, 0)),
    }
}

/// What colors the surfaces, or `None` to leave them as drawn.
fn surface_tint(theme: Theme, cover: Option<&Cover>) -> Option<(u8, u8, u8)> {
    match theme {
        Theme::Cover => cover.map(|cover| cover.accent),
        // A bright gray accent would wash the whole canvas out.
        Theme::Neutral => Some((60, 60, 60)),
        theme => fixed_accent(theme),
    }
}

#[cfg(windows)]
pub(super) fn background(theme: Theme, cover: Option<&Cover>) -> (u8, u8, u8) {
    // Native pixels beyond the last full terminal cell extend the footer.
    let color = match surface_tint(theme, cover) {
        _ if theme == Theme::HighContrast => HIGH_CONTRAST_SURFACE,
        Some(accent) => tint(22, accent),
        None => return (26, 26, 26),
    };
    rgb(color).unwrap_or((26, 26, 26))
}

pub(super) fn apply(frame: &mut Frame, theme: Theme, cover: Option<&Cover>, artwork: Option<Rect>) {
    let tint = surface_tint(theme, cover);
    let accent = accent_of(theme, cover);
    let bounds = frame.area();
    // Neighbors mostly share their colors, so the last answer usually fits.
    let mut last = None;
    for y in bounds.y..bounds.bottom() {
        for x in bounds.x..bounds.right() {
            if artwork.is_some_and(|area| contains(area, x, y)) {
                continue;
            }
            let cell = &mut frame.buffer_mut()[(x, y)];
            // Covers drawn with characters are made of nothing but this one.
            if cell.symbol() == "▀" || cell.diff_option == CellDiffOption::Skip {
                continue;
            }
            let drawn = (cell.fg, cell.bg, is_text(cell.symbol()));
            let painted = match last {
                Some((before, painted)) if before == drawn => painted,
                _ => paint(theme, tint, accent, drawn),
            };
            last = Some((drawn, painted));
            (cell.fg, cell.bg) = painted;
        }
    }
}

/// Lines, bars and the dots between words may stay faint; words may not.
fn is_text(symbol: &str) -> bool {
    symbol.chars().next().is_some_and(|c| !matches!(c, ' ' | '•' | '·' | '\u{2500}'..='\u{259f}'))
}

fn paint(
    theme: Theme,
    surface: Option<(u8, u8, u8)>,
    accent: Option<(u8, u8, u8)>,
    (fg, bg, text): (Color, Color, bool),
) -> (Color, Color) {
    let fg = match (fg, accent) {
        (ACCENT, Some((r, g, b))) => Color::Rgb(r, g, b),
        _ => fg,
    };
    if theme == Theme::HighContrast {
        return high_contrast(fg, bg);
    }
    let (fg, bg) = match surface {
        Some(surface) => tinted(fg, bg, surface),
        None => (fg, bg),
    };
    (if text { legible(fg, bg) } else { fg }, bg)
}

fn tinted(fg: Color, bg: Color, accent: (u8, u8, u8)) -> (Color, Color) {
    let bg = match bg {
        Color::Reset | Color::Black => tint(10, accent),
        shell::BACKGROUND => tint(10, accent),
        shell::SURFACE => tint(22, accent),
        Color::Rgb(r, g, b) if r == g && g == b && r < 100 => tint(r, accent),
        other => other,
    };
    let fg = match fg {
        Color::DarkGray => tint(115, accent),
        shell::EDGE => tint(74, accent),
        Color::Gray => tint(175, accent),
        Color::White => Color::Rgb(INK.0, INK.1, INK.2),
        other => other,
    };
    (fg, bg)
}

/// The mark under an open tab says which one is open, so it has to be as easy to
/// see as the words. Other lines keep the accent as it is.
pub(super) fn tab_mark(accent: Color) -> Color {
    rgb(accent).map_or(accent, |numbers| legible(accent, tint(10, numbers)))
}

/// Moves text away from what is behind it, no further than it takes to read it,
/// so a red word on a red page turns a lighter red rather than white.
fn legible(ink: Color, paper: Color) -> Color {
    let (Some(from), Some(paper)) = (rgb(ink), rgb(paper)) else {
        return ink;
    };
    if contrast(from, paper) >= READABLE {
        return ink;
    }
    let goal = if contrast(WHITE, paper) >= contrast(BLACK, paper) { WHITE } else { BLACK };
    let (r, g, b) = (1..=MIX_STEPS)
        .map(|step| mix(from, goal, step))
        .find(|ink| contrast(*ink, paper) >= READABLE)
        .unwrap_or(goal);
    Color::Rgb(r, g, b)
}

const MIX_STEPS: u16 = 20;

/// `from` with `step` parts of [`MIX_STEPS`] taken from `to`.
fn mix(from: (u8, u8, u8), to: (u8, u8, u8), step: u16) -> (u8, u8, u8) {
    let channel = |from: u8, to: u8| {
        ((u16::from(from) * (MIX_STEPS - step) + u16::from(to) * step) / MIX_STEPS) as u8
    };
    (channel(from.0, to.0), channel(from.1, to.1), channel(from.2, to.2))
}

fn high_contrast(fg: Color, bg: Color) -> (Color, Color) {
    let bg = match bg {
        Color::Reset | Color::Black | shell::BACKGROUND => Color::Rgb(0, 0, 0),
        shell::SURFACE => HIGH_CONTRAST_SURFACE,
        // The soft fill of the other themes is hard to tell from black.
        shell::SELECTED => HIGH_CONTRAST_SELECTED,
        other => other,
    };
    let fg = match fg {
        // Still dimmer than the rest, so disabled controls stay apart.
        Color::DarkGray | shell::EDGE => Color::Rgb(175, 175, 175),
        Color::Gray => Color::Rgb(225, 225, 225),
        Color::Reset | Color::White => Color::Rgb(255, 255, 255),
        other => other,
    };
    // Cards and song numbers wear the color of their own cover, and those are
    // not chosen against what is behind them.
    let (Some(ink), Some(paper)) = (rgb(fg), rgb(bg)) else {
        return (fg, bg);
    };
    if contrast(ink, paper) >= READABLE {
        return (fg, bg);
    }
    let white = contrast(WHITE, paper) >= contrast(BLACK, paper);
    (if white { Color::Rgb(255, 255, 255) } else { Color::Rgb(0, 0, 0) }, bg)
}

/// A color as numbers. The named ones are what terminals commonly show.
fn rgb(color: Color) -> Option<(u8, u8, u8)> {
    Some(match color {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Black => (0, 0, 0),
        Color::White => (255, 255, 255),
        Color::Gray => (204, 204, 204),
        Color::DarkGray => (118, 118, 118),
        Color::Red => (205, 49, 49),
        Color::Green => (13, 188, 121),
        Color::Yellow => (229, 229, 16),
        Color::Blue => (36, 114, 200),
        Color::Magenta => (188, 63, 188),
        // The darkest of the usual ones, so that text on the others is safe too.
        Color::Cyan => (58, 150, 221),
        _ => return None,
    })
}

/// WCAG contrast ratio, from 1 to 21.
pub(super) fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f32 {
    let luminance = |(r, g, b): (u8, u8, u8)| {
        let linear = |value: u8| {
            let value = f32::from(value) / 255.0;
            if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The accent as numbers, or `None` before the first cover lands.
fn accent_of(theme: Theme, cover: Option<&Cover>) -> Option<(u8, u8, u8)> {
    fixed_accent(theme).or_else(|| cover.map(|cover| cover.accent))
}

/// The colour the interface takes from whatever is playing.
///
/// One colour across the whole of the chrome -- the progress bar, the open tab,
/// the song that is playing -- pulled from the sleeve of the track that is
/// playing, so the program is the colour of the song rather than the colour it
/// was compiled in. The cards are deliberately not included: each of those
/// wears its *own* sleeve's colour, and a page of records is the one place
/// where many colours at once is the point.
///
/// Cyan before the first cover lands and whenever nothing is playing, which is
/// exactly what the interface was before any of this. A theme chosen in Settings
/// replaces all of it with one fixed colour.
pub(super) fn ambient(app: &App) -> Color {
    accent_of(app.theme, app.cover.as_ref()).map_or(ACCENT, |(r, g, b)| Color::Rgb(r, g, b))
}

/// A button that is on: the open tab, the library category, play and pause.
///
/// The ink is chosen against the fill rather than fixed. A saturated red reads
/// best under white, but only once it is a little darker than the cover made
/// it; a pale fill takes black as it is.
pub(super) fn highlight(fill: Color) -> Style {
    let (ink, fill) = match fill {
        // White at 3:1 is close enough to reach [`READABLE`] without turning
        // the fill into another color.
        Color::Rgb(r, g, b) if contrast(INK, (r, g, b)) >= 3.0 => {
            let (r, g, b) = (0..=MIX_STEPS)
                .map(|step| mix((r, g, b), BLACK, step))
                .find(|fill| contrast(INK, *fill) >= READABLE)
                .unwrap_or(BLACK);
            (Color::White, Color::Rgb(r, g, b))
        }
        fill => (Color::Black, fill),
    };
    Style::default().fg(ink).bg(fill).add_modifier(Modifier::BOLD)
}

/// The title of a song in a list. The cursor and the song that is playing never
/// look alike: one is a soft fill, the other wears the accent.
pub(super) fn row_title(selected: bool, playing: bool, accent: Color) -> Style {
    let style = row_detail(selected, if playing { accent } else { Color::White });
    if selected || playing { style.add_modifier(Modifier::BOLD) } else { style }
}

/// The rest of the row, on the same fill.
pub(super) fn row_detail(selected: bool, ink: Color) -> Style {
    let style = Style::default().fg(ink);
    if selected { style.bg(shell::SELECTED) } else { style }
}

/// The colored edge of the row under the cursor, or a blank as wide.
pub(super) fn row_edge(selected: bool, accent: Color) -> Span<'static> {
    Span::styled(if selected { EDGE } else { " " }, row_detail(selected, accent))
}

const EDGE: &str = "▌";

/// Fills the row under the cursor. The edge goes in the page margin, so nothing
/// in the row moves to make space for it.
pub(super) fn select_row(frame: &mut Frame, row: Rect) {
    let margin = row.x.min(1);
    let row = Rect::new(row.x - margin, row.y, row.width + margin, row.height).intersection(frame.area());
    frame.render_widget(Block::default().style(Style::default().bg(shell::SELECTED)), row);
    if row.width > 0 {
        for y in row.y..row.bottom() {
            frame.buffer_mut()[(row.x, y)].set_symbol(EDGE).set_fg(ACCENT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_contrast_keeps_every_text_color_readable() {
        let surfaces = [Color::Reset, shell::BACKGROUND, shell::SURFACE, shell::BUTTON_SURFACE, shell::SELECTED,
            Color::Rgb(58, 58, 58), Color::Rgb(120, 60, 60), Color::Rgb(255, 221, 0), Color::Rgb(230, 230, 230)];
        let inks = [Color::Reset, Color::DarkGray, Color::Gray, Color::White, Color::Black, Color::Red, Color::Blue,
            Color::Cyan, Color::Rgb(70, 0, 0), Color::Rgb(200, 180, 40)];
        for bg in surfaces {
            for fg in inks {
                let (ink, paper) = high_contrast(fg, bg);
                let ratio = contrast(rgb(ink).unwrap(), rgb(paper).unwrap());
                assert!(ratio >= READABLE, "{fg:?} on {bg:?} became {ink:?} on {paper:?}: {ratio}");
            }
        }
    }

    /// The promise every theme makes, checked on what reaches the screen.
    #[test]
    fn every_theme_keeps_words_readable_on_every_cover() {
        let papers = [shell::BACKGROUND, shell::SURFACE, shell::BUTTON_SURFACE, shell::SELECTED, Color::Rgb(58, 58, 58)];
        let covers = [None, Some((255, 0, 0)), Some((170, 0, 0)), Some((0, 0, 255)), Some((90, 60, 200)),
            Some((0, 255, 0)), Some((255, 230, 120)), Some((255, 255, 255)), Some((90, 90, 90))];
        for theme in Theme::ALL {
            for accent in covers {
                let cover = accent.map(|accent| {
                    let mut cover = Cover::solid(4, 4);
                    cover.accent = accent;
                    cover
                });
                let own = accent.map_or(ACCENT, |(r, g, b)| Color::Rgb(r, g, b));
                let inks = [Color::DarkGray, Color::Gray, Color::White, ACCENT, own, Color::Rgb(68, 68, 68)];
                let mut terminal = ratatui::Terminal::new(
                    ratatui::backend::TestBackend::new(inks.len() as u16, papers.len() as u16)).unwrap();
                terminal.draw(|frame| {
                    for (y, bg) in papers.into_iter().enumerate() {
                        for (x, fg) in inks.into_iter().enumerate() {
                            frame.buffer_mut()[(x as u16, y as u16)].set_symbol("a").set_fg(fg).set_bg(bg);
                        }
                    }
                    apply(frame, theme, cover.as_ref(), None);
                }).unwrap();
                for (at, cell) in terminal.backend().buffer().content.iter().enumerate() {
                    let ratio = contrast(rgb(cell.fg).unwrap(), rgb(cell.bg).unwrap());
                    assert!(ratio >= READABLE, "{theme:?} with {accent:?}, cell {at}: {:?} on {:?} is {ratio}:1", cell.fg, cell.bg);
                }
            }
        }
    }

    /// Readable must not mean gray: a red word on a red page stays red.
    #[test]
    fn readable_text_keeps_the_color_of_its_cover() {
        let Color::Rgb(r, g, b) = legible(Color::Rgb(200, 30, 30), tint(26, (200, 30, 30))) else { unreachable!() };
        assert!(r > g + 60 && r > b + 60, "({r},{g},{b})");
    }

    #[test]
    fn a_fixed_theme_ignores_the_cover() {
        let paint = |theme, accent| {
            let mut cover = Cover::solid(4, 4);
            cover.accent = accent;
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(2, 1)).unwrap();
            terminal.draw(|frame| apply(frame, theme, Some(&cover), None)).unwrap();
            terminal.backend().buffer()[(0, 0)].bg
        };
        let (red, blue) = ((255, 0, 0), (0, 0, 255));
        assert_ne!(paint(Theme::Cover, red), paint(Theme::Cover, blue));
        for theme in Theme::ALL.into_iter().filter(|theme| *theme != Theme::Cover) {
            assert_eq!(paint(theme, red), paint(theme, blue));
        }
    }
    #[test]
    fn saturated_covers_keep_the_canvas_dark_and_body_text_readable() {
        for accent in [(255, 0, 0), (0, 255, 0), (0, 0, 255), (255, 255, 255)] {
            let Color::Rgb(r, g, b) = tint(10, accent) else {
                unreachable!()
            };
            assert!(r <= 56 && g <= 56 && b <= 56);
            let Color::Rgb(r, g, b) = tint(175, accent) else {
                unreachable!()
            };
            assert!(r >= 175 && g >= 175 && b >= 175);
        }
    }
}
