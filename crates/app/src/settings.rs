//! Settings page actions: default installation path and default Proton.

use std::fmt;
use std::path::PathBuf;

use crate::task::Task;
use slatty_core::install::Platform;
use slatty_core::secret::Secret;
use slatty_core::{credentials, settings, steamgriddb};

use crate::{App, Message, err, look};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtonChoice(pub PathBuf);

impl fmt::Display for ProtonChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = self
            .0
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        f.write_str(&name)
    }
}

/// Cover sizes offered, in percent of the usual width.
pub const COVER_SIZES: [u16; 7] = [75, 85, 100, 115, 130, 145, 160];
/// Width of a cover at 100%, in pixels.
const COVER_WIDTH: f32 = 150.0;

/// A cover size, in percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoverSize(pub u16);

impl CoverSize {
    pub fn width(self) -> f32 {
        COVER_WIDTH * f32::from(self.0) / 100.0
    }

    /// The size offered nearest to `width`.
    pub fn of(width: f32) -> CoverSize {
        let percent = width / COVER_WIDTH * 100.0;
        CoverSize(
            COVER_SIZES
                .into_iter()
                .min_by_key(|p| (f32::from(*p) - percent).abs() as u32)
                .unwrap_or(100),
        )
    }
}

impl fmt::Display for CoverSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}%", self.0)
    }
}

/// A font family to pick, or the system's default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontChoice {
    Default,
    Family(String),
}

impl fmt::Display for FontChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FontChoice::Default => write!(f, "{} (default)", crate::look::DEFAULT_FAMILY),
            FontChoice::Family(name) => f.write_str(name),
        }
    }
}

/// The parts of the Settings page, listed beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    #[default]
    Account,
    Library,
    Steam,
    Installs,
    Runners,
    Emulators,
    Appearance,
    Notifications,
    Privacy,
    Advanced,
    About,
}

impl Section {
    pub const ALL: [Section; 11] = [
        Section::Account,
        Section::Library,
        Section::Steam,
        Section::Installs,
        Section::Runners,
        Section::Emulators,
        Section::Appearance,
        Section::Notifications,
        Section::Privacy,
        Section::Advanced,
        Section::About,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Section::Account => "Account",
            Section::Library => "Library",
            Section::Steam => "Steam",
            Section::Emulators => "Emulators",
            Section::Installs => "Installs",
            Section::Runners => "Runners",
            Section::Appearance => "Appearance",
            Section::Notifications => "Notifications",
            Section::Privacy => "Privacy",
            Section::Advanced => "Advanced",
            Section::About => "About",
        }
    }

    /// The id of its card, to find where it is.
    pub fn id(self) -> &'static str {
        match self {
            Section::Account => "settings-account",
            Section::Library => "settings-library",
            Section::Steam => "settings-steam",
            Section::Emulators => "settings-emulators",
            Section::Installs => "settings-installs",
            Section::Runners => "settings-runners",
            Section::Appearance => "settings-appearance",
            Section::Notifications => "settings-notifications",
            Section::Privacy => "settings-privacy",
            Section::Advanced => "settings-advanced",
            Section::About => "settings-about",
        }
    }
}

/// Which part of the Settings page is highlighted in its side list, and what that follows.
#[derive(Debug, Clone, Default)]
pub struct SettingsView {
    pub section: Section,
    /// Where each part starts, measured once and again after the window changed size.
    pub tops: [Option<f32>; Section::ALL.len()],
    /// The offset an entry of the side list asked for: until the page leaves it, that entry
    /// stays highlighted, even when its part cannot reach the top.
    pub target: Option<f32>,
}

impl SettingsView {
    /// The part at the top of the page: the last one that reached it, or the last of all once the
    /// page is scrolled to its end.
    fn at(&self, offset: f32, max: f32) -> Section {
        if max > 0.0 && offset >= max - 1.0 {
            return Section::About;
        }
        Section::ALL
            .into_iter()
            .zip(self.tops)
            .filter(|(_, top)| top.is_some_and(|t| t <= offset + 24.0))
            .map(|(s, _)| s)
            .next_back()
            .unwrap_or(Section::Account)
    }
}

/// Measures where each part of the Settings page starts.
pub fn measure_sections() -> Task<Message> {
    let ids = std::iter::once(Section::Account)
        .chain(Section::ALL)
        .map(Section::id)
        .collect();
    crate::task::tops(ids).then(|tops| {
        let first = tops[0];
        Task::batch(
            Section::ALL
                .iter()
                .zip(&tops[1..])
                .map(|(&s, card)| match first.zip(*card) {
                    Some((f, card)) => {
                        Task::done(Message::Settings(SettingsMsg::Measured(s, card - f)))
                    }
                    None => Task::none(),
                }),
        )
    })
}

/// The id of the page's scrolling area.
pub const SETTINGS_SCROLL: &str = "settings-scroll";

/// Windows or Linux, named for a pick list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformChoice(pub Platform);

impl PlatformChoice {
    pub const ALL: [PlatformChoice; 2] = [
        PlatformChoice(Platform::Windows),
        PlatformChoice(Platform::Linux),
    ];
}

impl fmt::Display for PlatformChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            Platform::Windows => "Windows",
            Platform::Linux => "Linux (native)",
        })
    }
}

/// The play time shown for a game owned on GOG and on Steam, named for a pick list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TwinPlaytimeChoice(pub settings::TwinPlaytime);

impl TwinPlaytimeChoice {
    pub const ALL: [TwinPlaytimeChoice; 3] = [
        TwinPlaytimeChoice(settings::TwinPlaytime::Both),
        TwinPlaytimeChoice(settings::TwinPlaytime::PreferSteam),
        TwinPlaytimeChoice(settings::TwinPlaytime::PreferGog),
    ];
}

impl fmt::Display for TwinPlaytimeChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            settings::TwinPlaytime::Both => "Steam + GOG",
            settings::TwinPlaytime::PreferSteam => "Prefer Steam",
            settings::TwinPlaytime::PreferGog => "Prefer GOG",
        })
    }
}

#[derive(Debug, Clone)]
pub enum SettingsMsg {
    RootInput(String),
    /// Enter in the field, or a folder chosen with Browse.
    SaveRoot,
    BrowseRoot,
    BrowsedRoot(Option<PathBuf>),
    /// The folder offline installers go into, handled as the installation path.
    InstallersRootInput(String),
    SaveInstallersRoot,
    BrowseInstallersRoot,
    BrowsedInstallersRoot(Option<PathBuf>),
    PauseWhilePlaying(bool),
    Proton(ProtonChoice),
    /// Writes the default theme to the theme file, to start a custom one from.
    CreateTheme,
    /// Opens the theme file in the desktop's editor.
    EditTheme,
    ReloadTheme,
    /// The interface font, from the families installed on the system.
    Font(FontChoice),
    /// Size of the library covers, kept for the next start.
    CoverSize(CoverSize),
    /// A built-in theme, under the theme file.
    Preset(crate::presets::Preset),
    /// Build installed when a game has both.
    Platform(PlatformChoice),
    /// Play time shown for a game owned on GOG and on Steam.
    TwinPlaytime(TwinPlaytimeChoice),
    /// Whether the library's filters are kept for the next start.
    RememberFilters(bool),
    /// A part of the page, chosen in its side list: shown at the top.
    Show(Section),
    /// Where that part starts, below the first one, once measured.
    ScrollTo(Option<f32>),
    /// The page scrolled to `offset`, of at most `max`.
    Scrolled {
        offset: f32,
        max: f32,
    },
    /// Where a part starts, below the first one.
    Measured(Section, f32),
    /// Whether a game's id may go to umu's database for its Proton fixes.
    UmuLookup(bool),
    /// Whether play sessions go to GOG.
    ReportPlaytime(bool),
    /// Whether Comet runs while a game that uses GOG's Galaxy runs.
    GameAchievements(bool),
    /// Whether Windows games installed from now on run isolated from the user's files.
    IsolateNewGames(bool),
    /// Whether an installed game runs isolated from the user's files.
    GameIsolated(String, bool),
    /// Whether this game's Proton uses SDL for controllers from the next launch.
    ControllerCompatibility(String, bool),
    /// Whether achievements can be unlocked and cleared by hand.
    ManualAchievements(bool),
    /// Whether secrets are kept in files rather than in the keyring: asked, then done or not.
    SecretsInFiles(bool),
    SecretsMoved(bool, Result<(), String>),
    /// Whether Edit game offers art from SteamGridDB.
    SteamGridDb(bool),
    SteamGridDbKeyInput(String),
    SaveSteamGridDbKey,
    RemoveSteamGridDbKey,
    /// Whether a SteamGridDB key is in the keyring, after reading, saving or removing it.
    SteamGridDbKey(Result<bool, String>),
    OpenSteamGridDbKeyPage,
    /// How one installed game is started, among its launch options.
    LaunchTask(String, String),
    /// Proton build of one installed game, used from its next launch.
    GameProton(String, ProtonChoice),
    /// Where a game added by hand was moved: asked, picked, then found there or not.
    LocateGame(String),
    PickedLocation(String, Option<PathBuf>),
    Located(String, Result<slatty_core::install::Install, String>),
}

impl App {
    pub fn update_settings(&mut self, msg: SettingsMsg) -> Task<Message> {
        let Some(core) = self.core.clone() else {
            return Task::none();
        };
        match msg {
            // Kept as typed, without a Save button: an absolute path is saved quietly, and Enter
            // says what is wrong with any other.
            SettingsMsg::RootInput(v) => {
                let path = PathBuf::from(v.trim());
                self.library_root = v;
                if path.is_absolute() {
                    let _ = settings::set_library_root(&core.db, &path);
                }
            }
            SettingsMsg::SaveRoot => {
                let path = PathBuf::from(self.library_root.trim());
                if !path.is_absolute() {
                    self.notify_error("The default installation path must be absolute.".into());
                } else if let Err(e) = settings::set_library_root(&core.db, &path) {
                    self.notify_error(e.to_string());
                }
            }
            SettingsMsg::BrowseRoot => {
                let start = PathBuf::from(self.library_root.trim());
                return Task::perform(
                    async move {
                        let mut dialog =
                            rfd::AsyncFileDialog::new().set_title("Default installation path");
                        if start.is_dir() {
                            dialog = dialog.set_directory(&start);
                        }
                        dialog.pick_folder().await.map(|f| f.path().to_path_buf())
                    },
                    |picked| Message::Settings(SettingsMsg::BrowsedRoot(picked)),
                );
            }
            SettingsMsg::BrowsedRoot(Some(folder)) => {
                self.library_root = folder.display().to_string();
                return self.update_settings(SettingsMsg::SaveRoot);
            }
            SettingsMsg::BrowsedRoot(None) => {}
            SettingsMsg::InstallersRootInput(v) => {
                let path = PathBuf::from(v.trim());
                self.installers_root = v;
                if path.is_absolute() {
                    let _ = settings::set_installers_root(&core.db, &path);
                }
            }
            SettingsMsg::SaveInstallersRoot => {
                let path = PathBuf::from(self.installers_root.trim());
                if !path.is_absolute() {
                    self.notify_error("The installers folder must be absolute.".into());
                } else if let Err(e) = settings::set_installers_root(&core.db, &path) {
                    self.notify_error(e.to_string());
                }
            }
            SettingsMsg::BrowseInstallersRoot => {
                let start = PathBuf::from(self.installers_root.trim());
                return Task::perform(
                    async move {
                        let mut dialog = rfd::AsyncFileDialog::new().set_title("Installers folder");
                        if start.is_dir() {
                            dialog = dialog.set_directory(&start);
                        }
                        dialog.pick_folder().await.map(|f| f.path().to_path_buf())
                    },
                    |picked| Message::Settings(SettingsMsg::BrowsedInstallersRoot(picked)),
                );
            }
            SettingsMsg::BrowsedInstallersRoot(Some(folder)) => {
                self.installers_root = folder.display().to_string();
                return self.update_settings(SettingsMsg::SaveInstallersRoot);
            }
            SettingsMsg::BrowsedInstallersRoot(None) => {}
            SettingsMsg::PauseWhilePlaying(on) => {
                if let Err(e) = settings::set_pause_while_playing(&core.db, on) {
                    self.notify_error(e.to_string());
                    return Task::none();
                }
                self.pause_while_playing = on;
                // Changed while a game runs: the download pauses, or goes on.
                return if on {
                    self.hold_for_play()
                } else {
                    self.start_next()
                };
            }
            SettingsMsg::Proton(choice) => {
                match settings::set_default_proton(&core.db, &choice.0) {
                    Ok(()) => self.proton = Some(choice.0),
                    Err(e) => self.notify_error(e.to_string()),
                }
            }
            SettingsMsg::CreateTheme => {
                let path = look::file(&core.dirs.config);
                if !path.exists() {
                    let written = slatty_core::fsutil::write_atomic(
                        &path,
                        look::tokens().to_toml().as_bytes(),
                    );
                    if let Err(e) = written {
                        self.notify_error(e.to_string());
                    }
                }
            }
            SettingsMsg::EditTheme => {
                let file = look::file(&core.dirs.config);
                if let Err(e) = slatty_core::auth::open_with_desktop(file.as_os_str()) {
                    self.notify_error(format!("Could not open the theme file: {e}"));
                }
            }
            SettingsMsg::Platform(choice) => {
                self.default_platform = choice.0;
                if let Err(e) = settings::set_default_platform(&core.db, choice.0) {
                    self.notify_error(e.to_string());
                }
            }
            SettingsMsg::TwinPlaytime(choice) => {
                self.twin_playtime = choice.0;
                if let Err(e) = settings::set_twin_playtime(&core.db, choice.0) {
                    self.notify_error(e.to_string());
                }
            }
            SettingsMsg::Show(section) => {
                self.settings_view.section = section;
                // Its offset in the page: how far its card is below the first one.
                return crate::task::tops(vec![section.id(), Section::Account.id()]).map(|tops| {
                    Message::Settings(SettingsMsg::ScrollTo(
                        tops[0].zip(tops[1]).map(|(c, f)| c - f),
                    ))
                });
            }
            SettingsMsg::ScrollTo(Some(y)) => {
                self.settings_view.target = Some(y);
                return Task::effect(crate::task::Effect::ScrollTo {
                    id: SETTINGS_SCROLL,
                    x: None,
                    y: Some(y),
                });
            }
            SettingsMsg::ScrollTo(None) => {}
            SettingsMsg::Scrolled { offset, max } => {
                let view = &mut self.settings_view;
                if let Some(t) = view.target {
                    if (offset - t.min(max)).abs() < 1.0 {
                        return Task::none();
                    }
                    view.target = None;
                }
                if view.tops.iter().all(Option::is_none) {
                    return measure_sections();
                }
                view.section = view.at(offset, max);
            }
            SettingsMsg::Measured(section, y) => {
                let i = Section::ALL.iter().position(|s| *s == section).unwrap_or(0);
                self.settings_view.tops[i] = Some(y);
            }
            SettingsMsg::RememberFilters(on) => {
                self.remember_filters = on;
                if let Err(e) = settings::set_remember_filters(&core.db, on) {
                    self.notify_error(e.to_string());
                }
                self.keep_filters();
            }
            SettingsMsg::UmuLookup(on) => {
                self.umu_lookup = on;
                if let Err(e) = settings::set_umu_lookup(&core.db, on) {
                    self.notify_error(e.to_string());
                }
            }
            SettingsMsg::GameAchievements(on) => {
                self.game_achievements = on;
                if let Err(e) = settings::set_game_achievements(&core.db, on) {
                    self.notify_error(e.to_string());
                }
            }
            SettingsMsg::ManualAchievements(on) => {
                self.manual_achievements = on;
                if !on {
                    self.pending_change = None;
                }
                if let Err(e) = settings::set_manual_achievements(&core.db, on) {
                    self.notify_error(e.to_string());
                }
            }
            SettingsMsg::SteamGridDb(on) => {
                self.steamgriddb = on;
                if let Err(e) = settings::set_steamgriddb(&core.db, on) {
                    self.notify_error(e.to_string());
                }
                if on && self.steamgriddb_key.is_none() {
                    return Task::perform(steamgriddb_key_saved(core.dirs.clone()), |r| {
                        Message::Settings(SettingsMsg::SteamGridDbKey(r))
                    });
                }
            }
            SettingsMsg::SteamGridDbKeyInput(v) => self.steamgriddb_key_input = v,
            SettingsMsg::SaveSteamGridDbKey => {
                let key = std::mem::take(&mut self.steamgriddb_key_input);
                let key = key.trim();
                if key.is_empty() {
                    return Task::none();
                }
                let key = Secret::new(key);
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            credentials::save_key(&core.dirs, steamgriddb::KEY, &key)
                        })
                        .await
                        .map_err(err)?
                        .map(|()| true)
                        .map_err(err)
                    },
                    |r| Message::Settings(SettingsMsg::SteamGridDbKey(r)),
                );
            }
            SettingsMsg::RemoveSteamGridDbKey => {
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            credentials::delete_key(&core.dirs, steamgriddb::KEY)
                        })
                        .await
                        .map_err(err)?
                        .map(|()| false)
                        .map_err(err)
                    },
                    |r| Message::Settings(SettingsMsg::SteamGridDbKey(r)),
                );
            }
            SettingsMsg::SteamGridDbKey(Ok(saved)) => self.steamgriddb_key = Some(saved),
            SettingsMsg::SteamGridDbKey(Err(e)) => self.notify_error(e),
            SettingsMsg::OpenSteamGridDbKeyPage => {
                if slatty_core::auth::open_in_browser(&steamgriddb::key_page()).is_err() {
                    self.notify_error(format!("Open {} in your browser.", steamgriddb::KEY_PAGE));
                }
            }
            SettingsMsg::SecretsInFiles(on) => {
                return Task::perform(
                    async move {
                        slatty_core::account::keep_secrets_in_files(&core.db, &core.dirs, on)
                            .await
                            .map_err(err)
                    },
                    move |r| Message::Settings(SettingsMsg::SecretsMoved(on, r)),
                );
            }
            SettingsMsg::SecretsMoved(on, Ok(())) => self.secrets_in_files = on,
            SettingsMsg::SecretsMoved(on, Err(e)) => {
                let way = if on { "out of" } else { "back to" };
                self.notify_error(format!(
                    "Could not move your sign-in {way} the keyring: {e}. Unlock the keyring \
                     first (on a Steam Deck, in Desktop Mode)."
                ));
            }
            SettingsMsg::ReportPlaytime(on) => {
                self.report_playtime = on;
                if let Err(e) = settings::set_report_playtime(&core.db, on) {
                    self.notify_error(e.to_string());
                }
            }
            SettingsMsg::IsolateNewGames(on) => {
                self.isolate_new_games = on;
                if let Err(e) = settings::set_isolate_new_games(&core.db, on) {
                    self.notify_error(e.to_string());
                }
            }
            SettingsMsg::GameIsolated(game_id, on) => {
                match slatty_core::install::set_isolated(&core.db, &game_id, on) {
                    Ok(install) => {
                        self.installs.insert(game_id, install);
                    }
                    Err(e) => self.notify_error(e.to_string()),
                }
            }
            SettingsMsg::LaunchTask(game_id, choice) => self.choose_launch(&game_id, choice),
            SettingsMsg::ControllerCompatibility(game_id, on) => {
                if !self.installs.get(&game_id).is_some_and(|install| {
                    install.platform == Platform::Windows
                        && matches!(install.runner, slatty_core::runner::Runner::Umu { .. })
                }) {
                    return Task::none();
                }
                match settings::set_controller_compatibility(&core.db, &game_id, on) {
                    Ok(()) => {
                        if on {
                            self.controller_compatibility.insert(game_id);
                        } else {
                            self.controller_compatibility.remove(&game_id);
                        }
                    }
                    Err(e) => self.notify_error(e.to_string()),
                }
            }
            SettingsMsg::CoverSize(size) => {
                self.card_width = size.width();
                if let Err(e) = settings::set_cover_width(&core.db, self.card_width) {
                    self.notify_error(e.to_string());
                }
                return self.resize_covers();
            }
            SettingsMsg::Preset(preset) => {
                if let Err(e) = settings::set_interface_theme(&core.db, preset.key()) {
                    self.notify_error(e.to_string());
                }
                look::set_preset(preset);
                let (tokens, mistake) = look::with_preset(&look::file(&core.dirs.config), preset);
                look::apply(tokens);
                if let Some(e) = mistake {
                    self.notify_error(format!("Theme file not used: {e}"));
                }
            }
            SettingsMsg::Font(choice) => {
                let family = match &choice {
                    FontChoice::Default => None,
                    FontChoice::Family(name) => Some(name.as_str()),
                };
                match settings::set_interface_font(&core.db, family) {
                    Ok(()) => look::set_font(family),
                    Err(e) => self.notify_error(e.to_string()),
                }
            }
            SettingsMsg::ReloadTheme => match look::load(&look::file(&core.dirs.config)) {
                Ok(()) => {
                    self.notice = Some(crate::Notice {
                        error: false,
                        text: "Theme reloaded.".into(),
                    });
                }
                Err(e) => self.notify_error(format!("Theme file not used: {e}")),
            },
            SettingsMsg::GameProton(game_id, choice) => {
                match slatty_core::install::set_proton(&core.db, &game_id, &choice.0) {
                    Ok(install) => {
                        self.installs.insert(game_id, install);
                    }
                    Err(e) => self.notify_error(e.to_string()),
                }
            }
            SettingsMsg::LocateGame(game_id) => {
                // An emulated game is found by its file, or its folder for the systems whose
                // games are folders.
                let file = self
                    .emulated
                    .get(&game_id)
                    .is_some_and(|e| !e.games_are_folders());
                return Task::perform(
                    async move {
                        let dialog = rfd::AsyncFileDialog::new();
                        match file {
                            true => dialog.set_title("Choose the game's file").pick_file().await,
                            false => {
                                dialog
                                    .set_title("Choose the game's folder")
                                    .pick_folder()
                                    .await
                            }
                        }
                        .map(|f| f.path().to_path_buf())
                    },
                    move |path| Message::Settings(SettingsMsg::PickedLocation(game_id, path)),
                );
            }
            SettingsMsg::PickedLocation(_, None) => {}
            SettingsMsg::PickedLocation(game_id, Some(folder)) => {
                let id = game_id.clone();
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            if slatty_core::store::is_emulated(&id) {
                                return slatty_core::emulated::locate(
                                    &core.db, &core.dirs, &id, &folder,
                                );
                            }
                            slatty_core::added::locate(&core.db, &core.dirs, &id, &folder)
                        })
                        .await
                        .map_err(err)?
                        .map_err(err)
                    },
                    move |r| Message::Settings(SettingsMsg::Located(game_id, r)),
                );
            }
            SettingsMsg::Located(game_id, Ok(install)) => {
                self.installs.insert(game_id, install);
            }
            SettingsMsg::Located(_, Err(e)) => self.notify_error(e),
        }
        Task::none()
    }
}

/// Whether a SteamGridDB API key is in the keyring, read off the interface thread.
pub async fn steamgriddb_key_saved(dirs: slatty_core::paths::Dirs) -> Result<bool, String> {
    tokio::task::spawn_blocking(move || credentials::load_key(&dirs, steamgriddb::KEY))
        .await
        .map_err(err)?
        .map(|key| key.is_some())
        .map_err(err)
}
