//! Settings state and semantic choices, independent of terminal geometry.

use crossterm::event::{KeyCode, KeyEvent};

use crate::runtime::config;
use crate::source::local;
use crate::runtime::config::{CoverStyle, ImageRenderer};
use crate::player::{Command, OutputDevice};

use crate::app::{App, Overlay};
use crate::app::controls::menu::MenuPage;
use crate::app::browse::navigation::moved_cursor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    Output,
    PrecisionVolume,
    AgeRestrictedSongs,
    Theme,
    Cover,
    Renderer,
    Layout,
    KeyHints,
    Discord,
    Tray,
    TrayClick,
    DownloadFolder,
    AutoUpdate,
    Updates,
    Terminal,
}

impl Setting {
    pub const ALL: [Self; 15] = [
        Self::Output,
        Self::PrecisionVolume,
        Self::AgeRestrictedSongs,
        Self::Theme,
        Self::Cover,
        Self::Renderer,
        Self::Layout,
        Self::KeyHints,
        Self::Discord,
        Self::Tray,
        Self::TrayClick,
        Self::DownloadFolder,
        Self::AutoUpdate,
        Self::Updates,
        Self::Terminal,
    ];

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|setting| *setting == self)
            .unwrap_or(0)
    }

    pub fn section(self) -> &'static str {
        match self {
            Self::Output | Self::PrecisionVolume | Self::AgeRestrictedSongs => "Playback",
            Self::Theme | Self::Cover | Self::Renderer | Self::Layout | Self::KeyHints => "Appearance",
            Self::Discord | Self::Tray | Self::TrayClick => "Integrations",
            Self::DownloadFolder | Self::AutoUpdate | Self::Updates | Self::Terminal => "App",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Output => "Audio output",
            Self::PrecisionVolume => "Precision volume",
            Self::AgeRestrictedSongs => "Play age-restricted songs",
            Self::Theme => "Colors",
            Self::Layout => "Panel sizes",
            Self::Cover => "Cover style",
            Self::Renderer => "Artwork display",
            Self::KeyHints => "Show key hints",
            Self::Discord => "Discord presence",
            Self::Tray => "Keep tray icon visible",
            Self::TrayClick => "Click tray icon to pause / resume",
            Self::AutoUpdate => "Automatic updates",
            Self::Updates => "Updates",
            Self::DownloadFolder => "Download folder",
            Self::Terminal => "Open MTUI with",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Output => "System default follows your operating system's audio output.",
            Self::PrecisionVolume => "Scroll over the current song's cover to change volume by 1% per wheel step.",
            Self::AgeRestrictedSongs => "Asks YouTube for them with your account once you sign in, at your own risk. Other songs and downloads never use it.",
            Self::Theme => "Follow the current song's cover, or keep one color. High contrast makes all text easy to read.",
            Self::Layout => "Drag the lines between panels to resize them. Press Enter here to restore the original sizes.",
            Self::Cover => "Choose detailed artwork or a cover drawn with text.",
            Self::Renderer => "Automatic detects support; Kitty and SIXEL need a compatible terminal.",
            Self::KeyHints => "Show subtle shortcuts beside buttons and in menus. The keyboard reference remains available in Help.",
            Self::Discord => "Share your current song and playback state on Discord.",
            Self::Tray => "Keep tray controls available while the terminal is open.",
            Self::TrayClick => "Left-click pauses or resumes the same song. Right-click and choose Show the player to open MTUI.",
            Self::AutoUpdate => "Download new versions in the background and install them when you close MTUI.",
            Self::Updates => "Check for new versions and install them here.",
            Self::DownloadFolder => "Choose where to save downloads and scan for offline music. Existing files stay in their current folder.",
            Self::Terminal => "Choose the window used next time MTUI opens. Windows Terminal falls back to the native console if unavailable.",
        }
    }

    pub fn is_toggle(self) -> bool {
        matches!(self, Self::PrecisionVolume | Self::AgeRestrictedSongs | Self::KeyHints | Self::Discord | Self::Tray | Self::TrayClick | Self::AutoUpdate)
    }

    pub fn enabled(self) -> bool {
        cfg!(windows) || (!self.windows_only() && (!matches!(self, Self::Updates | Self::AutoUpdate) || cfg!(target_os = "linux")))
    }

    pub fn windows_only(self) -> bool {
        matches!(self, Self::Tray | Self::TrayClick | Self::Terminal)
    }

    pub fn platforms(self) -> &'static str {
        if self.windows_only() {
            "Windows only"
        } else if matches!(self, Self::Updates | Self::AutoUpdate) {
            "Win + Linux"
        } else {
            "All platforms"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChoiceValue {
    Output(Option<String>),
    Cover(CoverStyle),
    Renderer(ImageRenderer),
    Terminal(config::TerminalHost),
    Theme(config::Theme),
}

#[derive(Debug, Clone)]
pub struct Choice {
    pub label: String,
    pub value: ChoiceValue,
    pub current: bool,
}

pub struct SettingRow {
    pub setting: Setting,
    pub value: String,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct Picker {
    pub setting: Setting,
    pub choices: Vec<Choice>,
    pub selected: usize,
}

#[derive(Default)]
pub struct State {
    pub folder: Option<FolderEditor>,
    pub selected: usize,
    pub picker: Option<Picker>,
    pub return_to_menu: bool,
    pub notice: Option<(String, bool)>,
}

pub struct FolderEditor {
    pub text: String,
    pub cursor: usize,
    pub default_path: String,
    pub chooser: Option<std::thread::JoinHandle<anyhow::Result<Option<std::path::PathBuf>>>>,
}

pub const CAN_BROWSE: bool = cfg!(any(windows, target_os = "linux"));

#[derive(Debug, PartialEq, Eq)]
pub enum Intent {
    BrowseFolder,
    SaveFolder,
    Activate(Setting),
    Step(Setting, bool),
    Apply(ChoiceValue),
    Close,
}

impl State {
    pub fn selected_setting(&self) -> Setting {
        Setting::ALL[self.selected.min(Setting::ALL.len() - 1)]
    }

    pub fn open(&mut self, return_to_menu: bool) {
        self.folder = None;
        self.picker = None;
        self.notice = None;
        self.return_to_menu = return_to_menu;
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Intent> {
        if let Some(editor) = &mut self.folder {
            if editor.chooser.is_some() && key.code != KeyCode::Esc {
                return None;
            }
            match key.code {
                KeyCode::Char('b') if CAN_BROWSE && key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL) => {
                    return Some(Intent::BrowseFolder);
                }
                KeyCode::Enter => return Some(Intent::SaveFolder),
                KeyCode::Esc => self.folder = None,
                _ => {
                    crate::app::browse::search_input::edit(&mut editor.text, &mut editor.cursor, key);
                }
            }
            self.notice = None;
            return None;
        }
        if let Some(picker) = self.picker.as_mut() {
            match key.code {
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                    picker.selected = moved_cursor(picker.selected, 1, picker.choices.len())
                }
                KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                    picker.selected = moved_cursor(picker.selected, -1, picker.choices.len())
                }
                KeyCode::Home | KeyCode::Char('g') => picker.selected = 0,
                KeyCode::End | KeyCode::Char('G') => {
                    picker.selected = picker.choices.len().saturating_sub(1)
                }
                KeyCode::Esc | KeyCode::Char('q') => self.picker = None,
                KeyCode::Enter | KeyCode::Char(' ') => {
                    let intent = picker
                        .choices
                        .get(picker.selected)
                        .map(|choice| Intent::Apply(choice.value.clone()));
                    self.picker = None;
                    return intent;
                }
                _ => {}
            }
            return None;
        }
        let previous = self.selected;
        match key.code {
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                self.selected = moved_cursor(self.selected, 1, Setting::ALL.len())
            }
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                self.selected = moved_cursor(self.selected, -1, Setting::ALL.len())
            }
            KeyCode::Home | KeyCode::Char('g') => self.selected = 0,
            KeyCode::End | KeyCode::Char('G') => self.selected = Setting::ALL.len() - 1,
            KeyCode::Enter | KeyCode::Char(' ') => {
                return Some(Intent::Activate(self.selected_setting()));
            }
            KeyCode::Left | KeyCode::Char('h') => {
                return Some(Intent::Step(self.selected_setting(), false));
            }
            KeyCode::Right | KeyCode::Char('l') => {
                return Some(Intent::Step(self.selected_setting(), true));
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('S') => return Some(Intent::Close),
            _ => {}
        }
        if previous != self.selected {
            self.notice = None;
        }
        None
    }

    pub fn choose(&mut self, index: usize) -> Option<Intent> {
        let choice = self.picker.as_ref()?.choices.get(index)?.value.clone();
        self.picker = None;
        Some(Intent::Apply(choice))
    }
}

impl App {
    pub fn preferences(&self) -> &State {
        &self.preferences
    }

    pub fn preference_rows(&self) -> Vec<SettingRow> {
        Setting::ALL
            .into_iter()
            .map(|setting| SettingRow {
                setting,
                enabled: setting.enabled(),
                value: match setting {
                    Setting::Output => self.output_device_label().to_string(),
                    Setting::PrecisionVolume => if self.precision_volume { "On" } else { "Off" }.to_string(),
                    Setting::AgeRestrictedSongs => if self.source.age_restricted_songs() { "On" } else { "Off" }.to_string(),
                    Setting::Theme => self.theme.label().to_string(),
                    Setting::Layout => if self.splits.layout == config::Layout::default() { "Original" } else { "Custom" }.to_string(),
                    Setting::Cover => cover_label(self.cover_style).to_string(),
                    Setting::Renderer => renderer_label(self.image_renderer).to_string(),
                    Setting::KeyHints => if self.show_key_hints { "On" } else { "Off" }.to_string(),
                    Setting::Discord => {
                        if self.presence_enabled() { "On" } else { "Off" }.to_string()
                    }
                    Setting::Tray => if self.start_in_tray { "On" } else { "Off" }.to_string(),
                    Setting::TrayClick => if self.tray_click_pauses { "On" } else { "Off" }.to_string(),
                    Setting::AutoUpdate => if self.auto_update { "On" } else { "Off" }.to_string(),
                    Setting::Updates => self.updater.label(),
                    Setting::DownloadFolder => local::directory_override()
                        .or_else(|| self.download_dir.clone())
                        .map_or_else(|| "Automatic".into(), |p| p.display().to_string()),
                    Setting::Terminal => self.terminal_host.label().to_string(),
                },
            })
            .collect()
    }

    fn setting_choices(&self, setting: Setting) -> Vec<Choice> {
        let values: Vec<(String, ChoiceValue)> = match setting {
            Setting::Output => {
                std::iter::once(("System default".to_string(), ChoiceValue::Output(None)))
                    .chain(self.output_devices.iter().map(|device| {
                        (
                            device.name.clone(),
                            ChoiceValue::Output(Some(device.id.clone())),
                        )
                    }))
                    .collect()
            }
            Setting::Theme => config::Theme::ALL
                .into_iter().map(|value| (value.label().to_string(), ChoiceValue::Theme(value))).collect(),
            Setting::Cover => [CoverStyle::Pixel, CoverStyle::ColoredAscii]
                .into_iter()
                .map(|value| (cover_label(value).to_string(), ChoiceValue::Cover(value)))
                .collect(),
            Setting::Terminal => config::TerminalHost::available()
                .into_iter().map(|value| (value.label().to_string(), ChoiceValue::Terminal(value))).collect(),
            Setting::Renderer => [
                ImageRenderer::Automatic,
                ImageRenderer::PixelArt,
                ImageRenderer::Kitty,
                ImageRenderer::Sixel,
            ]
            .into_iter()
            .map(|value| {
                (
                    renderer_label(value).to_string(),
                    ChoiceValue::Renderer(value),
                )
            })
            .collect(),
            Setting::PrecisionVolume | Setting::AgeRestrictedSongs | Setting::Layout | Setting::KeyHints | Setting::Discord | Setting::Tray | Setting::TrayClick | Setting::AutoUpdate | Setting::Updates | Setting::DownloadFolder => Vec::new(),
        };
        values
            .into_iter()
            .map(|(label, value)| {
                let current = match &value {
                    ChoiceValue::Output(output) => *output == self.output_device,
                    ChoiceValue::Cover(style) => *style == self.cover_style,
                    ChoiceValue::Renderer(renderer) => *renderer == self.image_renderer,
                    ChoiceValue::Terminal(host) => *host == self.terminal_host,
                    ChoiceValue::Theme(theme) => *theme == self.theme,
                };
                Choice {
                    label,
                    value,
                    current,
                }
            })
            .collect()
    }

    fn set_terminal_host(&mut self, host: config::TerminalHost) {
        let settings = config::Settings { terminal_host: host, ..self.current_settings() };
        match settings.save() {
            Ok(()) => {
                self.terminal_host = host;
                self.status = format!("{} will be used next time the player window opens", host.label());
            }
            Err(error) => self.status = format!("could not save terminal preference: {error:#}"),
        }
    }

    fn set_theme(&mut self, theme: config::Theme) {
        let settings = config::Settings { theme, ..self.current_settings() };
        match settings.save() {
            Ok(()) => {
                self.theme = theme;
                self.status = format!("colors set to {}", theme.label().to_lowercase());
            }
            Err(error) => self.status = format!("could not save colors: {error:#}"),
        }
    }

    /// Keeps dragged panel sizes for the next start.
    pub(crate) fn save_layout(&mut self) {
        self.save_view("panel sizes");
    }

    /// Saves what the pages remember by themselves, outside Settings.
    pub(in crate::app) fn save_view(&mut self, what: &str) {
        if self.remember_view
            && let Err(error) = self.current_settings().save()
        {
            crate::runtime::diagnostics::error("config", &format!("could not save the {what}: {error:#}"));
            self.status = format!("could not save the {what}");
        }
    }


    fn toggle_age_restricted_songs(&mut self) {
        let enabled = !self.source.age_restricted_songs();
        let settings = config::Settings { age_restricted_songs: enabled, ..self.current_settings() };
        match settings.save() {
            Ok(()) => {
                self.source.set_age_restricted_songs(enabled);
                self.status = if enabled {
                    "Age-restricted songs play once you are signed in"
                } else {
                    "Age-restricted songs do not play; no song uses your account"
                }.into();
            }
            Err(error) => self.status = format!("could not save the account preference: {error:#}"),
        }
    }

    fn toggle_auto_update(&mut self) {
        let enabled = !self.auto_update;
        let settings = config::Settings { auto_update: enabled, ..self.current_settings() };
        match settings.save() {
            Ok(()) => {
                self.auto_update = enabled;
                self.updater.set_automatic(enabled && self.remember_view);
                self.status = if enabled {
                    "New versions install when you close MTUI"
                } else {
                    "MTUI updates only when you choose to"
                }.into();
            }
            Err(error) => self.status = format!("could not save the update preference: {error:#}"),
        }
    }

    /// Hands a downloaded update to the installer as MTUI closes.
    pub(crate) fn install_ready_update(&mut self) {
        if let Some(package) = self.updater.take_ready()
            && let Err(error) = crate::runtime::update::prepare_restart(package)
        {
            crate::runtime::diagnostics::error("update", &format!("could not install the update: {error:#}"));
        }
    }

    fn reset_layout(&mut self) {
        self.splits.layout = config::Layout::default();
        self.status = "panel sizes restored".into();
        self.save_layout();
        self.preferences.notice = Some((self.status.clone(), self.status.starts_with("could not")));
    }

    pub(in crate::app) fn handle_preferences_intent(&mut self, intent: Intent) {
        match intent {
            Intent::Close if self.preferences.folder.is_some() => {
                self.preferences.folder = None;
                self.preferences.notice = None;
            }
            Intent::BrowseFolder => {
                let Some(editor) = &mut self.preferences.folder else { return };
                if !CAN_BROWSE || editor.chooser.is_some() { return; }
                let initial = std::path::PathBuf::from(&editor.text);
                let initial = if initial.is_absolute() { initial } else { editor.default_path.clone().into() };
                self.preferences.notice = None;
                match std::thread::Builder::new().name("mtui-folder".into())
                    .spawn(move || crate::desktop::folder::choose(initial))
                {
                    Ok(job) => editor.chooser = Some(job),
                    Err(error) => self.preferences.notice = Some((error.to_string(), true)),
                }
            }
            Intent::SaveFolder => {
                if let Some(editor) = &self.preferences.folder && editor.chooser.is_none() {
                    match local::validate_directory(&editor.text).and_then(|download_dir| {
                        config::Settings { download_dir: download_dir.clone(), ..self.current_settings() }.save()?;
                        Ok(download_dir)
                    }) {
                        Ok(path) => {
                            self.download_dir = path;
                            self.preferences.folder = None;
                            self.preferences.notice = Some(("Download folder saved. Rescanning offline music.".into(), false));
                            self.switch_download_folder();
                        }
                        Err(error) => self.preferences.notice = Some((format!("{error:#}"), true)),
                    }
                }
            }
            Intent::Close => {
                self.overlay = Overlay::None;
                if self.preferences.return_to_menu {
                    self.open_menu(MenuPage::Root);
                    if let Some(menu) = self.menu.as_mut() {
                        menu.selected = menu
                            .items
                            .iter()
                            .position(|item| item.action == Some(crate::app::MenuAction::OpenSettings))
                            .unwrap_or(0);
                    }
                }
            }
            Intent::Activate(setting) if setting.enabled() => {
                self.preferences.selected = setting.index();
                self.preferences.notice = None;
                if setting == Setting::DownloadFolder {
                    self.edit_download_folder();
                } else if setting == Setting::Updates {
                    self.updater.activate();
                    self.update_notice();
                } else if setting == Setting::Layout {
                    self.reset_layout();
                } else if setting.is_toggle() {
                    self.change_setting(setting, true);
                } else {
                    if setting == Setting::Output {
                        self.refresh_output_devices();
                    }
                    let choices = self.setting_choices(setting);
                    let selected = choices
                        .iter()
                        .position(|choice| choice.current)
                        .unwrap_or(0);
                    self.preferences.picker = Some(Picker {
                        setting,
                        choices,
                        selected,
                    });
                }
            }
            Intent::Step(setting, forward) if setting.enabled() => {
                self.change_setting(setting, forward)
            }
            Intent::Apply(choice) => {
                match choice {
                    ChoiceValue::Output(output) => self.set_audio_output(output),
                    ChoiceValue::Cover(style) => self.set_cover_style(style),
                    ChoiceValue::Renderer(renderer) => self.set_image_renderer(renderer),
                    ChoiceValue::Terminal(host) => self.set_terminal_host(host),
                    ChoiceValue::Theme(theme) => self.set_theme(theme),
                }
                self.preferences.notice =
                    Some((self.status.clone(), self.status.starts_with("could not")));
            }
            _ => {}
        }
    }

    fn change_setting(&mut self, setting: Setting, forward: bool) {
        match setting {
            Setting::DownloadFolder => return self.edit_download_folder(),
            Setting::Output => self.cycle_audio_output(forward),
            Setting::PrecisionVolume => self.toggle_precision_volume(),
            Setting::AgeRestrictedSongs => self.toggle_age_restricted_songs(),
            Setting::Theme => {
                let themes = config::Theme::ALL;
                let index = themes.iter().position(|theme| *theme == self.theme).unwrap_or(0);
                let step = if forward { 1 } else { themes.len() - 1 };
                self.set_theme(themes[(index + step) % themes.len()]);
            }
            Setting::Cover => self.cycle_cover_style(forward),
            Setting::Renderer => self.cycle_image_renderer(forward),
            Setting::Terminal => {
                let hosts = config::TerminalHost::available();
                let index = hosts.iter().position(|host| *host == self.terminal_host).unwrap_or(0);
                let next = if forward { (index + 1) % hosts.len() } else { (index + hosts.len() - 1) % hosts.len() };
                self.set_terminal_host(hosts[next]);
            }
            Setting::KeyHints => {
                let enabled = !self.show_key_hints;
                let settings = config::Settings { show_key_hints: enabled, ..self.current_settings() };
                match settings.save() {
                    Ok(()) => {
                        self.show_key_hints = enabled;
                        self.status = if enabled { "Key hints shown" } else { "Key hints hidden" }.into();
                    }
                    Err(error) => self.status = format!("could not save key hints preference: {error:#}"),
                }
            }
            Setting::Discord => self.toggle_presence(),
            Setting::Tray => self.toggle_start_in_tray(),
            Setting::TrayClick => self.toggle_tray_click_pauses(),
            Setting::AutoUpdate => self.toggle_auto_update(),
            Setting::Updates | Setting::Layout => return,
        }
        self.preferences.notice = Some((self.status.clone(), self.status.starts_with("could not")));
    }

    fn update_notice(&mut self) {
        if self.preferences.selected_setting() == Setting::Updates {
            self.preferences.notice = Some((self.updater.detail(), self.updater.failed()));
        }
    }

    pub(in crate::app) fn poll_update(&mut self) {
        let was_ready = self.updater.ready();
        self.updater.tick(std::time::Instant::now());
        if let Some(package) = self.updater.poll() {
            match crate::runtime::update::prepare_restart(package) {
                Ok(()) => self.should_quit = true,
                Err(error) => self.updater.fail(format!("Could not install the update: {error:#}")),
            }
        }
        if self.updater.ready() && !was_ready && self.status.is_empty() {
            self.status = "A new version of MTUI installs when you close it".into();
        }
        self.update_notice();
    }
}

pub fn cover_label(style: CoverStyle) -> &'static str {
    match style {
        CoverStyle::Pixel => "Artwork",
        CoverStyle::ColoredAscii => "Colored text",
    }
}

pub fn renderer_label(renderer: ImageRenderer) -> &'static str {
    match renderer {
        ImageRenderer::Automatic => "Automatic",
        ImageRenderer::Kitty => "Kitty images",
        ImageRenderer::Sixel => "SIXEL images",
        ImageRenderer::PixelArt => "Terminal cells",
    }
}

pub(in crate::app) const VOLUME_STEP: f32 = 0.05;

pub(in crate::app) const PRECISION_VOLUME_STEP: f32 = 0.01;

pub(in crate::app) const DEFAULT_UNMUTED_VOLUME: f32 = 1.0;

pub(in crate::app) fn next_output_device(
    current: Option<&str>,
    outputs: &[OutputDevice],
    forward: bool,
) -> Option<String> {
    let choices = outputs.len() + 1;
    let current = current
        .and_then(|id| outputs.iter().position(|output| output.id == id))
        .map_or(0, |index| index + 1);
    let next = if forward {
        (current + 1) % choices
    } else {
        (current + choices - 1) % choices
    };
    next.checked_sub(1)
        .and_then(|index| outputs.get(index))
        .map(|output| output.id.clone())
}

impl App {

    pub fn image_renderer(&self) -> ImageRenderer {
        self.image_renderer
    }


    pub(in crate::app) fn poll_folder_chooser(&mut self) -> bool {
        let Some(editor) = &mut self.preferences.folder else { return false };
        if !editor.chooser.as_ref().is_some_and(|job| job.is_finished()) {
            return false;
        }
        let result = editor.chooser.take().unwrap().join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Folder chooser interrupted")));
        match result {
            Ok(Some(path)) => match path.into_os_string().into_string() {
                Ok(text) if !text.chars().any(char::is_control) && text.trim() == text => {
                    editor.cursor = text.len();
                    editor.text = text;
                }
                _ => self.preferences.notice = Some(("This path cannot be displayed. Choose another folder.".into(), true)),
            },
            Ok(None) => {}
            Err(error) => self.preferences.notice = Some((format!("{error:#}"), true)),
        }
        true
    }

    fn edit_download_folder(&mut self) {
        if local::directory_override().is_some() {
            self.preferences.notice = Some(("MTUI_MUSIC_DIR controls this folder. Unset it and restart MTUI to edit here.".into(), true));
            return;
        }
        self.preferences.notice = None;
        let text = self.download_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        self.preferences.folder = Some(FolderEditor {
            chooser: None,
            cursor: text.len(),
            text,
            default_path: local::default_directory().map(|p| p.display().to_string()).unwrap_or_default(),
        });
    }

    pub(crate) fn current_settings(&self) -> config::Settings {
        config::Settings {
            download_dir: self.download_dir.clone(),
            terminal_host: self.terminal_host,
            start_in_tray: self.start_in_tray,
            tray_click_pauses: self.tray_click_pauses,
            precision_volume: self.precision_volume,
            show_key_hints: self.show_key_hints,
            cover_style: self.cover_style,
            image_renderer: self.image_renderer,
            volume: self.volume_save.map_or_else(|| self.snapshot().volume, |(_, volume)| volume),
            output_device: self.output_device.clone(),
            parallel_downloads: self.downloads.parallel,
            theme: self.theme,
            layout: self.splits.layout,
            offline_sort: self.offline_sort,
            auto_update: self.auto_update,
            age_restricted_songs: self.source.age_restricted_songs(),
        }
    }


    pub fn output_device_label(&self) -> &str {
        let Some(id) = self.output_device.as_deref() else {
            return "System default";
        };
        self.output_devices
            .iter()
            .find(|output| output.id == id)
            .map(|output| output.name.as_str())
            .unwrap_or("Unavailable output")
    }


    /// Turns the Discord card on or off, and remembers which.
    ///
    /// Written to disk rather than kept for the session: this decides whether
    /// what someone listens to is visible to everyone they share a server with,
    /// and a privacy switch that quietly flips back on at the next launch is
    /// not one.
    pub(in crate::app) fn toggle_presence(&mut self) {
        let enabled = self.presence.toggle();
        self.status = self.presence.status();
        // Best effort. A config directory that cannot be written costs the user
        // the setting surviving a restart, which is not worth refusing the
        // keypress over -- and the status line has already said where it landed.
        if let Err(error) = config::Presence::save(enabled) {
            crate::runtime::diagnostics::error("config", &format!("could not save presence: {error:#}"));
            self.status = "could not save Discord preference; changed for this session only".to_string();
        }
    }


    pub(in crate::app) fn toggle_start_in_tray(&mut self) {
        if !cfg!(windows) {
            self.status = "start in tray is only available on Windows".to_string();
            return;
        }
        let enabled = !self.start_in_tray;
        let settings = config::Settings { start_in_tray: enabled, ..self.current_settings() };
        match settings.save() {
            Ok(()) => {
                self.start_in_tray = enabled;
                self.status = if enabled {
                    "MTUI will keep a notification-area icon".to_string()
                } else {
                    "MTUI will show a tray icon only while backgrounded".to_string()
                };
            }
            Err(err) => {
                crate::runtime::diagnostics::error("config", &format!("could not save settings: {err:#}"));
                self.status = format!("could not save settings: {err:#}");
            }
        }
    }


    pub(in crate::app) fn toggle_tray_click_pauses(&mut self) {
        if !cfg!(windows) {
            self.status = "tray click controls are only available on Windows".to_string();
            return;
        }
        let enabled = !self.tray_click_pauses;
        let settings = config::Settings { tray_click_pauses: enabled, ..self.current_settings() };
        match settings.save() {
            Ok(()) => {
                self.tray_click_pauses = enabled;
                self.status = if enabled {
                    "tray clicks pause or resume; right-click to show the player".to_string()
                } else {
                    "tray clicks show the player".to_string()
                };
            }
            Err(err) => {
                crate::runtime::diagnostics::error("config", &format!("could not save settings: {err:#}"));
                self.status = format!("could not save settings: {err:#}");
            }
        }
    }


    pub(in crate::app) fn toggle_precision_volume(&mut self) {
        let enabled = !self.precision_volume;
        let settings = config::Settings { precision_volume: enabled, ..self.current_settings() };
        match settings.save() {
            Ok(()) => {
                self.precision_volume = enabled;
                self.status = if enabled {
                    "precision volume on: scroll over the cover to adjust by 1%".into()
                } else { "precision volume off".into() };
            }
            Err(err) => {
                crate::runtime::diagnostics::error("config", &format!("could not save settings: {err:#}"));
                self.status = format!("could not save settings: {err:#}");
            }
        }
    }


    pub(in crate::app) fn cycle_cover_style(&mut self, forward: bool) {
        let style = if forward {
            self.cover_style.next()
        } else {
            self.cover_style.previous()
        };
        self.set_cover_style(style);
    }


    pub(in crate::app) fn set_cover_style(&mut self, style: CoverStyle) {
        let settings = config::Settings { cover_style: style, ..self.current_settings() };
        match settings.save() {
            Ok(()) => {
                let previous_edge = self.cover_edge();
                self.cover_style = style;
                self.images.clear();
                self.sync_art_resolution(previous_edge);
                self.status = format!("song covers set to {}", style.label());
            }
            Err(err) => {
                crate::runtime::diagnostics::error("config", &format!("could not save settings: {err:#}"));
                self.status = format!("could not save settings: {err:#}");
            }
        }
    }


    pub(in crate::app) fn cycle_image_renderer(&mut self, forward: bool) {
        let renderer = if forward {
            self.image_renderer.next()
        } else {
            self.image_renderer.previous()
        };
        self.set_image_renderer(renderer);
    }


    pub(in crate::app) fn set_image_renderer(&mut self, renderer: ImageRenderer) {
        let settings = config::Settings { image_renderer: renderer, ..self.current_settings() };
        match settings.save() {
            Ok(()) => {
                let previous_edge = self.cover_edge();
                self.image_renderer = renderer;
                self.images.clear();
                self.sync_art_resolution(previous_edge);
                self.status = format!("image renderer set to {}", renderer.label());
            }
            Err(err) => {
                crate::runtime::diagnostics::error("config", &format!("could not save settings: {err:#}"));
                self.status = format!("could not save settings: {err:#}");
            }
        }
    }


    pub(in crate::app) fn refresh_output_devices(&mut self) {
        match crate::player::available_output_devices() {
            Ok(devices) => self.output_devices = devices,
            Err(error) => crate::runtime::diagnostics::warn(
                "player",
                &format!("could not refresh audio outputs: {error:#}"),
            ),
        }
    }


    pub(in crate::app) fn cycle_audio_output(&mut self, forward: bool) {
        self.refresh_output_devices();
        let next = next_output_device(self.output_device.as_deref(), &self.output_devices, forward);
        self.set_audio_output(next);
    }


    pub(in crate::app) fn set_audio_output(&mut self, next: Option<String>) {
        if next.as_deref() == self.output_device.as_deref() {
            self.status = "this audio output is already selected".to_string();
            return;
        }
        let label = next
            .as_deref()
            .and_then(|id| self.output_devices.iter().find(|output| output.id == id))
            .map(|output| output.name.as_str())
            .unwrap_or("System default")
            .to_string();
        match self.player.send(Command::SetOutput(next)) {
            Ok(()) => self.status = format!("switching audio output to {label} ..."),
            Err(error) => self.status = format!("could not switch audio output: {error:#}"),
        }
    }


    pub(in crate::app) fn open_settings(&mut self) {
        let return_to_menu = self.menu.is_some();
        self.menu = None;
        self.refresh_output_devices();
        self.preferences.open(return_to_menu);
        self.overlay = Overlay::Settings;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn platform_labels_match_setting_availability() {
        for setting in Setting::ALL {
            match setting {
                Setting::Tray | Setting::TrayClick | Setting::Terminal => {
                    assert_eq!(setting.platforms(), "Windows only");
                    assert_eq!(setting.enabled(), cfg!(windows));
                }
                Setting::Updates | Setting::AutoUpdate => {
                    assert_eq!(setting.platforms(), "Win + Linux");
                    assert_eq!(setting.enabled(), cfg!(any(windows, target_os = "linux")));
                }
                _ => {
                    assert_eq!(setting.platforms(), "All platforms");
                    assert!(setting.enabled());
                }
            }
        }
        assert!(!Setting::Output.description().contains("Windows"));
    }

    #[test]
    fn browsing_a_picker_does_not_apply_and_escape_keeps_the_setting() {
        let mut state = State {
            selected: Setting::Cover.index(),
            ..Default::default()
        };
        state.picker = Some(Picker {
            setting: Setting::Cover,
            selected: 0,
            choices: vec![
                Choice {
                    label: "Artwork".into(),
                    value: ChoiceValue::Cover(CoverStyle::Pixel),
                    current: true,
                },
                Choice {
                    label: "Colored text".into(),
                    value: ChoiceValue::Cover(CoverStyle::ColoredAscii),
                    current: false,
                },
            ],
        });
        assert_eq!(state.key(key(KeyCode::Down)), None);
        assert_eq!(state.picker.as_ref().unwrap().selected, 1);
        assert_eq!(state.key(key(KeyCode::Esc)), None);
        assert!(state.picker.is_none());
        assert_eq!(state.selected_setting(), Setting::Cover);
        assert_eq!(state.key(key(KeyCode::Esc)), Some(Intent::Close));
    }

    #[test]
    fn confirming_a_choice_applies_only_that_value_and_invalid_clicks_do_nothing() {
        let mut state = State {
            picker: Some(Picker {
                setting: Setting::Output,
                selected: 0,
                choices: vec![Choice {
                    label: "Headphones".into(),
                    value: ChoiceValue::Output(Some("headphones".into())),
                    current: false,
                }],
            }),
            ..Default::default()
        };
        assert_eq!(state.choose(9), None);
        assert!(state.picker.is_some());
        assert_eq!(
            state.key(key(KeyCode::Enter)),
            Some(Intent::Apply(ChoiceValue::Output(Some(
                "headphones".into()
            ))))
        );
        assert!(state.picker.is_none());
    }
}
