//! Mouse resizing uses the same bounds as the divider drawn on screen.

use ratatui::layout::Rect;

use crate::runtime::config::Layout;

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
            Split::SidebarWidth => (bounds.right().saturating_sub(x), bounds.width),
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
