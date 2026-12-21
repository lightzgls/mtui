//! UI symbols are optional decoration. Labels remain usable with fonts
//! that have no icon glyphs, and when the terminal's font cannot be inspected.

#[derive(Debug, Clone, Copy)]
pub enum Icon {
    Home,
    Library,
    Playing,
    Menu,
    Search,
Back,
    Pause,
    Loading,
    Previous,
    Next,
    Mute,
    Volume,
    Minus,
    Plus,
    Heart,
    HeartOutline,
    Share,
    Playlist,
    SaveTrack,
    Download,
    Shuffle,
    Repeat,
    Output,
    Queue,
    Lyrics,
    Related,
    Comments,
    History,
    Account,
    Settings,
    Help,
    Copy,
    Quit,
    SignIn,
    SignOut,
    Refresh,
    Sort,
    Edit,
    Remove,
    Up,
    Down,
    Forward,
    Close,
    Stop,
    Radio,
    Artwork,
    Expand,
    Restore,
    Album,
    Video,
    Artist,
    Check,
    #[cfg(windows)]
    Tray,
}

impl Icon {
    // Font Awesome and Material Design glyphs from Nerd Fonts 3.x.
    fn nerd(self) -> &'static str {
        match self {
            Self::Back => "\u{f060}",
            Self::Home => "\u{f015}",
            Self::Library => "\u{f02d}",
            Self::Playing => "\u{f04b}",
            Self::Menu => "\u{f0c9}",
            Self::Search => "\u{f002}",
            Self::Pause => "\u{f04c}",
            Self::Loading => "\u{f110}",
            Self::Previous => "\u{f048}",
            Self::Next => "\u{f051}",
            Self::Mute => "\u{f075f}",
            Self::Volume => "\u{f057e}",
            Self::Minus => "\u{f068}",
            Self::Plus => "\u{f067}",
            Self::Heart => "\u{f004}",
            Self::HeartOutline => "\u{f08a}",
            Self::Share => "\u{f0497}",
            Self::Playlist => "\u{f03a}",
            Self::Download => "\u{f019}",
            Self::SaveTrack => "\u{f0193}",
            Self::Shuffle => "\u{f074}",
            Self::Repeat => "\u{f01e}",
            Self::Output => "\u{f02cb}",
            Self::Queue => "\u{f0ca}",
            Self::Lyrics => "\u{f0f6}",
            Self::Related => "\u{f001}",
            Self::Comments => "\u{f086}",
            Self::History => "\u{f1da}",
            Self::Account => "\u{f007}",
            Self::Settings => "\u{f013}",
            Self::Help => "\u{f059}",
            Self::Copy => "\u{f0c5}",
            Self::Quit => "\u{f011}",
            Self::SignIn => "\u{f090}",
            Self::SignOut => "\u{f08b}",
            Self::Refresh => "\u{f021}",
            Self::Sort => "\u{f0dc}",
            Self::Edit => "\u{f044}",
            Self::Remove => "\u{f1f8}",
            Self::Up => "\u{f062}",
            Self::Down => "\u{f063}",
            Self::Forward => "\u{f054}",
            Self::Close => "\u{f00d}",
            Self::Stop => "\u{f04d}",
            Self::Radio => "\u{f012}",
            Self::Artwork => "\u{f03e}",
            Self::Expand => "\u{f065}",
            Self::Restore => "\u{f066}",
            Self::Album => "\u{ede9}",
            Self::Video => "\u{f03d}",
            Self::Artist => "\u{f0c0}",
            Self::Check => "\u{f00c}",
            #[cfg(windows)]
            Self::Tray => "\u{f2d1}",
        }
    }
}

/// Bits correspond to GLYPHS, including alternatives for common console fonts.
#[derive(Debug, Clone, Copy, Default)]
pub struct Symbols(u32);

#[cfg(windows)]
pub const NERD_FONT_MASK: u32 = 1 << 31;

impl Symbols {
    pub const NONE: Self = Self(0);
    pub(crate) const NERD: Self = Self(1 << 31);
    #[cfg(test)]
    pub const ALL: Self = Self(0x3f);

    #[cfg(any(windows, test))]
    pub const fn from_mask(mask: u32) -> Self {
        if mask & Self::NERD.0 != 0 {
            return Self::NERD;
        }
        if mask & 0x3f == 0 {
            Self::NONE
        } else {
            Self(mask & 0x3f)
        }
    }

    pub fn symbol(self, icon: Icon) -> &'static str {
        if self.nerd_enabled() {
            return icon.nerd();
        }
        let choices: &[(u32, &str)] = match icon {
            Icon::Home => &[(0, "⌂")],
            Icon::Library => &[],
            Icon::Playing => &[(1, "▶"), (2, "►")],
            Icon::Menu => &[(3, "☰"), (4, "≡")],
            Icon::Search => &[(5, "⌕")],
            _ => &[],
        };
        choices
            .iter()
            .find_map(|(bit, symbol)| (self.0 & (1 << bit) != 0).then_some(*symbol))
            .unwrap_or("")
    }

    pub fn nerd_enabled(self) -> bool {
        self.0 == Self::NERD.0
    }

    pub fn nerd_or(self, icon: Icon, fallback: &'static str) -> &'static str {
        if self.nerd_enabled() { icon.nerd() } else { fallback }
    }

    pub fn nerd_label(self, icon: Icon, label: &str) -> String {
        if self.nerd_enabled() { self.label(icon, label) } else { label.to_owned() }
    }

    pub fn label(self, icon: Icon, label: &str) -> String {
        let symbol = self.symbol(icon);
        if symbol.is_empty() {
            label.to_owned()
        } else {
            format!("{symbol} {label}")
        }
    }

    /// Symbol-only controls still need a visible affordance on unknown fonts.
    pub fn play(self) -> &'static str {
        match self.symbol(Icon::Playing) {
            "" => ">",
            symbol => symbol,
        }
    }
}

pub fn current() -> Symbols {
    // Tests can render both symbol sets without depending on the host font.
    #[cfg(test)]
    static NERD_PREVIEW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    #[cfg(test)]
    if *NERD_PREVIEW.get_or_init(|| {
        std::env::var("MTUI_NERD_FONT_PREVIEW").as_deref() == Ok("1")
    }) {
        return Symbols::NERD;
    }
    #[cfg(windows)]
    {
        Symbols::from_mask(crate::terminal::console::navigation_icon_mask())
    }
    #[cfg(not(windows))]
    {
        Symbols::NONE
    }
}

#[cfg(windows)]
pub const GLYPHS: [u16; 9] = [
    0x2302, 0x25b6, 0x25ba, 0x2630, 0x2261, 0x2315,
    0xf015, 0xf04c, 0xede9, // Nerd Font home, pause, and compact disc.
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_glyphs_keep_labels_and_supported_alternatives_are_used() {
        for (icon, label) in [
            (Icon::Home, "Home"),
            (Icon::Playing, "Playing"),
            (Icon::Menu, "Menu"),
        ] {
            assert_eq!(Symbols::NONE.label(icon, label), label);
        }
        let common = Symbols::from_mask((1 << 0) | (1 << 2) | (1 << 4));
        assert_eq!(common.label(Icon::Home, "Home"), "⌂ Home");
        assert_eq!(common.label(Icon::Playing, "Playing"), "► Playing");
        assert_eq!(common.label(Icon::Menu, "Menu"), "≡ Menu");
        assert_eq!(common.symbol(Icon::Search), "");
        assert_eq!(Symbols::ALL.symbol(Icon::Playing), "▶");
        assert_eq!(Symbols::NONE.play(), ">");
        assert_eq!(common.play(), "►");
        assert_eq!(Symbols::ALL.play(), "▶");
        assert_eq!(Symbols::NERD.play(), "\u{f04b}");
        assert_eq!(Symbols::NERD.nerd_label(Icon::Library, "Library"), "\u{f02d} Library");
    }
}
