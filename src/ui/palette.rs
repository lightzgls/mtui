//! A solid, readable artwork palette applied to UI surfaces, never image pixels.
use ratatui::Frame;
use ratatui::buffer::CellDiffOption;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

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
/// WCAG's minimum for ordinary text.
const READABLE: f32 = 4.5;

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
    let Some(accent) = surface_tint(theme, cover) else {
        return;
    };
    let bounds = frame.area();
    for y in bounds.y..bounds.bottom() {
        for x in bounds.x..bounds.right() {
            if artwork.is_some_and(|area| contains(area, x, y)) {
                continue;
            }
            let cell = &mut frame.buffer_mut()[(x, y)];
            if matches!(cell.symbol(), "▀" | "▄" | "█" | "▌" | "▐")
                || cell.diff_option == CellDiffOption::Skip
            {
                continue;
            }
            if theme == Theme::HighContrast {
                (cell.fg, cell.bg) = high_contrast(cell.fg, cell.bg);
                continue;
            }
            cell.bg = match cell.bg {
                Color::Reset | Color::Black => tint(10, accent),
                shell::BACKGROUND => tint(10, accent),
                shell::SURFACE => tint(22, accent),
                Color::Rgb(r, g, b) if r == g && g == b && r < 100 => tint(r, accent),
                other => other,
            };
            cell.fg = match cell.fg {
                Color::DarkGray => tint(115, accent),
                Color::Gray => tint(175, accent),
                Color::White => Color::Rgb(245, 245, 245),
                other => other,
            };
        }
    }
}

fn high_contrast(fg: Color, bg: Color) -> (Color, Color) {
    let bg = match bg {
        Color::Reset | Color::Black | shell::BACKGROUND => Color::Rgb(0, 0, 0),
        shell::SURFACE => HIGH_CONTRAST_SURFACE,
        other => other,
    };
    let fg = match fg {
        // Still dimmer than the rest, so disabled controls stay apart.
        Color::DarkGray => Color::Rgb(175, 175, 175),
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
    let white = contrast((255, 255, 255), paper) >= contrast((0, 0, 0), paper);
    (if white { Color::Rgb(255, 255, 255) } else { Color::Rgb(0, 0, 0) }, bg)
}

/// A color as numbers. The named ones are what terminals commonly show.
fn rgb(color: Color) -> Option<(u8, u8, u8)> {
    Some(match color {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Black => (0, 0, 0),
        Color::White => (255, 255, 255),
        Color::Red => (205, 49, 49),
        Color::Green => (13, 188, 121),
        Color::Yellow => (229, 229, 16),
        Color::Blue => (36, 114, 200),
        Color::Magenta => (188, 63, 188),
        Color::Cyan => (17, 168, 205),
        _ => return None,
    })
}

/// WCAG contrast ratio, from 1 to 21.
fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f32 {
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

/// Luma below which a fill is too dark to write black on. Chosen against the
/// terminal palette rather than derived: at 140 a mid green takes black ink and
/// a deep red takes white, which is where the eye puts the boundary too.
pub(super) const INK_FLIP: u32 = 140;

/// The colour the interface takes from whatever is playing.
///
/// One colour across the whole of the chrome -- the progress bar, the open tab,
/// the row under the cursor -- pulled from the sleeve of the track that is
/// playing, so the program is the colour of the song rather than the colour it
/// was compiled in. The cards are deliberately not included: each of those
/// wears its *own* sleeve's colour, and a page of records is the one place
/// where many colours at once is the point.
///
/// Cyan before the first cover lands and whenever nothing is playing, which is
/// exactly what the interface was before any of this. A theme chosen in Settings
/// replaces all of it with one fixed colour.
pub(super) fn ambient(app: &App) -> Color {
    fixed_accent(app.theme)
        .or_else(|| app.cover.as_ref().map(|cover| cover.accent))
        .map_or(Color::Cyan, |(r, g, b)| Color::Rgb(r, g, b))
}

/// A row under the cursor, filled in the ambient colour.
///
/// The ink is chosen against the fill rather than fixed at black. The accent is
/// lifted until its brightest *channel* clears a threshold, which is not the
/// same as its luminance clearing one: a deep red sleeve yields (170, 0, 0),
/// bright by that measure and far too dark to write black on. Fixing the ink
/// would make the selected row the one row on the page nobody can read, at the
/// moment they are looking straight at it.
pub(super) fn highlight(fill: Color) -> Style {
    let ink = match fill {
        Color::Rgb(r, g, b) if luma(r, g, b) < INK_FLIP => Color::White,
        _ => Color::Black,
    };
    Style::default()
        .fg(ink)
        .bg(fill)
        .add_modifier(Modifier::BOLD)
}

/// Rec. 601 luma, in thousandths to stay in integers. The cheap standard
/// answer, and the one the terminal palettes were themselves eyeballed against.
pub(super) fn luma(r: u8, g: u8, b: u8) -> u32 {
    (299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)) / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_contrast_keeps_every_text_color_readable() {
        let surfaces = [Color::Reset, shell::BACKGROUND, shell::SURFACE, shell::BUTTON_SURFACE,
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
