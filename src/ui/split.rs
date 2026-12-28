//! Mouse resizing uses the same bounds as the divider drawn on screen.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};

use crate::runtime::config::Layout;

/// Drawn on the line under the tabs, below the open one.
pub(super) const TAB_MARK: &str = "━";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Split {
    SidebarWidth,
    SidebarArtwork,
    PlayerWidth,
    PlayerDetails,
}

#[derive(Default)]
pub(crate) struct Splits {
    pub(crate) layout: Layout,
    /// The line that is under the pointer or being dragged.
    pub(crate) active: Option<Split>,
}

impl Splits {
    pub(crate) fn size(&self, split: Split, extent: u16) -> Option<u16> {
        let layout = &self.layout;
        let ratio = match split {
            Split::SidebarWidth => layout.sidebar_width,
            Split::SidebarArtwork => layout.sidebar_artwork,
            Split::PlayerWidth => layout.player_width,
            Split::PlayerDetails => layout.player_details,
        };
        // The settings file may hold anything.
        ratio.map(|ratio| ((u32::from(extent) * u32::from(ratio.min(1000)) + 500) / 1000) as u16)
    }

    pub(crate) fn drag(&mut self, split: Split, bounds: Rect, x: u16, y: u16) {
        let (offset, extent) = match split {
            // The edge comes after the gap beside the page.
            Split::SidebarWidth => ((bounds.right() + 1).saturating_sub(x), bounds.width),
            Split::PlayerWidth => (bounds.right().saturating_sub(x.saturating_add(1)), bounds.width),
            Split::SidebarArtwork | Split::PlayerDetails => (y.saturating_sub(bounds.y), bounds.height),
        };
        if extent == 0 {
            return;
        }
        let ratio = Some((u32::from(offset.min(extent)) * 1000 / u32::from(extent)) as u16);
        match split {
            Split::SidebarWidth => self.layout.sidebar_width = ratio,
            Split::SidebarArtwork => self.layout.sidebar_artwork = ratio,
            Split::PlayerWidth => self.layout.player_width = ratio,
            Split::PlayerDetails => self.layout.player_details = ratio,
        }
    }
}

/// Shows that a line can be dragged, and which way, while the pointer is on it.
pub(super) fn light(frame: &mut Frame, line: Rect) {
    const LABEL: &str = " ↕ Drag to resize ";
    let buffer = frame.buffer_mut();
    let style = Style::default().fg(Color::Gray);
    // The mark under the open tab keeps its color.
    let marked = |buffer: &Buffer, at: Position| buffer[at].symbol() == TAB_MARK;
    for at in line.positions() {
        if !marked(buffer, at) { buffer[at].set_style(style); }
    }
    if line.is_empty() { return; }
    if line.width == 1 {
        buffer[(line.x, line.y + line.height / 2)].set_symbol("↔");
        return;
    }
    let width = LABEL.chars().count() as u16;
    if line.width < width + 2 {
        buffer.set_string(line.x + line.width / 2, line.y, "↕", style);
        return;
    }
    let right = Rect { x: line.right() - width - 1, width, height: 1, ..line };
    let x = if right.positions().any(|at| marked(buffer, at)) { line.x + 1 } else { right.x };
    buffer.set_string(x, line.y, LABEL, style);
}
