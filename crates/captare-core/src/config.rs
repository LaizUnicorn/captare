//! User configuration, stored as TOML in `$XDG_CONFIG_HOME/captare/config.toml`.
//!
//! Secrets (API keys, tokens, passwords) never go in this file - they live in
//! `secrets.toml` (mode 0600), see [`Secrets`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::effects::{EffectPreset, ImageEffect, Rgba};
use crate::task::{CaptureKind, CaptureOverride, GeneralOverride, HotkeyAction, ImageOverride, TaskGroup, TaskSettings, UploadOverride, Workflow};
use crate::{fsutil, paths, Error, Result};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: General,
    pub capture: CaptureSettings,
    pub region: RegionSettings,
    pub recording: RecordingSettings,
    pub scrolling: ScrollingSettings,
    pub output: OutputSettings,
    /// What recognized text and links are saved as.
    pub text_files: TextFileSettings,
    /// Default task settings used by every action unless a workflow overrides them.
    pub task: TaskSettings,
    pub workflows: Vec<Workflow>,
    pub effect_presets: Vec<EffectPreset>,
    pub actions: Vec<CustomAction>,
    pub history: HistorySettings,
    pub ocr: OcrSettings,
    pub pin: PinSettings,
    pub upload: UploadSettings,
    pub auto_capture: AutoCaptureSettings,
    pub watch_folders: Vec<WatchFolder>,
    /// Presets offered by the "Show quick task menu" after-capture task.
    pub quick_task_presets: Vec<QuickTaskPreset>,
    pub print: PrintSettings,
    /// Effect preset used by the "Beautify image" task.
    pub beautify_preset: String,
    /// Sharing service used by the "Share URL" after-upload task (see `captare_upload::share`).
    pub share_service: String,
    /// Non-secret per-uploader options, keyed by uploader id (e.g. `"s3"`).
    pub uploaders: BTreeMap<String, toml::Table>,
    /// Opt-in AI image analysis ("Analyze image"). Nothing is sent unless an API key is set.
    pub ai: AiSettings,
    /// How notifications look and what clicking them does.
    pub notifications: NotificationSettings,
    /// Archiving of old captures (off by default).
    pub archive: ArchiveSettings,
    /// Backups of captures, archives, history and settings (off by default).
    pub backup: BackupSettings,
    /// The debug log.
    pub logging: crate::logs::Logging,
    pub integrity: crate::integrity::Integrity,
    /// Captare's own mouse highlighter (Windows).
    pub mouse_highlighter: MouseHighlighter,
    /// The bar of actions that stays on the screen.
    pub actions_toolbar: ActionsToolbar,
    /// Set when the settings file couldn't be read and these are the defaults: saving
    /// them never replaces that file.
    #[serde(skip)]
    pub load_error: Option<Unreadable>,
}

/// The marks where the mouse is pressed. Whether it is on is not kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MouseHighlighter {
    /// Growing rings, not dots.
    pub rings: bool,
    /// Left, right and middle button.
    pub buttons: [bool; 3],
    pub colors: [[u8; 3]; 3],
    /// Always a spot under the pointer.
    pub spot: bool,
    pub spot_color: [u8; 3],
    pub size: u32,
    pub millis: u32,
    /// On while something is recorded.
    pub while_recording: bool,
}

impl Default for MouseHighlighter {
    fn default() -> Self {
        Self {
            rings: true,
            buttons: [true; 3],
            colors: [[54, 169, 225], [89, 184, 106], [242, 193, 78]],
            spot: false,
            spot_color: [242, 193, 78],
            size: 60,
            millis: 500,
            while_recording: false,
        }
    }
}

/// Put `group` of `c` into a workflow's own settings.
fn store(t: &mut TaskSettings, c: &Config, group: TaskGroup) {
    use TaskGroup as G;
    match group {
        G::AfterCapture => t.after_capture = c.task.after_capture.clone(),
        G::AfterUpload => {
            t.after_upload = c.task.after_upload.clone();
            t.output = c.task.output.clone();
        }
        G::Destinations => {
            let d = &c.task;
            (t.image_destination, t.text_destination) = (d.image_destination.clone(), d.text_destination.clone());
            (t.file_destination, t.url_shortener) = (d.file_destination.clone(), d.url_shortener.clone());
            t.fallbacks = d.fallbacks.clone();
            t.by_type = d.by_type.clone();
        }
        G::Files => {
            (t.subfolder_template, t.filename_template) = (c.task.subfolder_template.clone(), c.task.filename_template.clone());
            t.screenshots_dir = Some(c.output.screenshots_dir.clone());
            t.text_files = Some(c.text_files);
            t.if_exists = c.task.if_exists;
        }
        G::Notifications => {
            t.general = Some(GeneralOverride { show_notifications: c.general.show_notifications, play_sounds: c.general.play_sounds, sounds: c.general.sounds.clone() });
            t.notifications = Some(c.notifications.clone());
        }
        G::Image => t.image = Some(ImageOverride::from(&c.output)),
        G::Effects => t.effects_preset = c.task.effects_preset.clone(),
        G::Capture => {
            (t.capture_delay, t.show_cursor) = (c.task.capture_delay, c.capture.show_cursor);
            t.capture = Some(CaptureOverride::from(&c.capture));
        }
        G::Region => t.region = Some(c.region.clone()),
        G::Recording => t.recording = Some(c.recording.clone()),
        G::Scrolling => t.scrolling = Some(c.scrolling.clone()),
        G::Ocr => t.ocr = Some(c.ocr.clone()),
        G::Upload => t.upload = Some(UploadOverride::from(&c.upload)),
        G::Actions => t.actions = Some(c.actions.clone()),
    }
}

/// A settings or secrets file that is there but couldn't be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    pub file: PathBuf,
    /// The copy kept beside it (`config.toml.unreadable`), when it could be made.
    pub copy: Option<PathBuf>,
    pub reason: String,
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} can't be read: {}", self.file.display(), self.reason)
    }
}

/// Files that were gone when settings marked [`Unreadable`] were saved: from then on the
/// file is ours and can be saved again.
static STARTED_OVER: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// The file's bytes, `None` when there is no file. Another program (a backup, a virus
/// scanner) may hold it for a moment, so a failed read is tried again.
fn read_existing(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let mut tries = 0;
    loop {
        match std::fs::read(path) {
            Ok(b) => return Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if tries >= 5 => return Err(e),
            Err(e) => {
                if tries == 0 {
                    log::warn!("{} can't be read right now ({e}); trying again", path.display());
                }
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}

/// Describe a file that can't be used, keeping a copy beside it under a clear name (one
/// copy per content, however often it is tried).
fn keep_unreadable(path: &Path, reason: String) -> Unreadable {
    let copy = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()).then(|| read_existing(path).ok().flatten()).flatten().and_then(|bytes| {
        (1..100).find_map(|n| {
            let mut name = path.as_os_str().to_owned();
            name.push(if n == 1 { ".unreadable".to_string() } else { format!(".unreadable-{n}") });
            let to = PathBuf::from(name);
            match std::fs::read(&to) {
                Ok(old) => (old == bytes).then_some(to),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => fsutil::atomic_write(&to, &bytes, 0o600).inspect_err(|e| log::warn!("couldn't copy an unreadable file aside: {e}")).is_ok().then_some(to),
                Err(_) => None,
            }
        })
    });
    let u = Unreadable { file: path.to_path_buf(), copy, reason };
    log::error!("{u}");
    match &u.copy {
        Some(c) => log::warn!("going on without {}; it is left as it is, with a copy in {}", path.display(), c.display()),
        None => log::warn!("going on without {}; it is left as it is, without a copy", path.display()),
    }
    u
}

/// Write `data` to `path` unless that would replace a file that can't be read: one that
/// failed to load into the values being saved (`load_error`), or is broken now (`broken`).
fn save_readable(path: &Path, data: &[u8], load_error: Option<&Unreadable>, broken: impl Fn(&[u8]) -> Option<String>) -> Result<()> {
    let refuse = |reason: &str| {
        log::warn!("not saving over {}, which can't be read", path.display());
        Err(Error::Config(format!("{} can't be read and was not replaced ({reason}). Repair, rename or delete it, then start Captare again", path.display())))
    };
    let there = std::fs::symlink_metadata(path).is_ok();
    if let Some(u) = load_error {
        let mut over = STARTED_OVER.lock().unwrap_or_else(|e| e.into_inner());
        if !there && !over.iter().any(|p| p == path) {
            over.push(path.to_path_buf());
            log::info!("the unreadable {} is gone; starting a new one", path.display());
        } else if there && !over.iter().any(|p| p == path) {
            return refuse(&u.reason);
        }
    }
    if there {
        match read_existing(path) {
            Ok(Some(bytes)) => {
                if let Some(reason) = broken(&bytes) {
                    return refuse(&reason);
                }
            }
            Ok(None) => {}
            Err(e) => return refuse(&e.to_string()),
        }
    }
    fsutil::atomic_write(path, data, 0o600)
}

/// Who draws the notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NotificationStyle {
    /// Captare's own pop-up (ShareX's toast): preview, placement, click actions. Where it
    /// cannot be placed (Wayland without layer-shell) the system's is used.
    #[default]
    Captare,
    /// The desktop's notifications.
    System,
}

/// Where Captare's notification pop-up appears on its screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToastPlacement {
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    BottomCenter,
    #[default]
    BottomRight,
}

/// Which screen shows the pop-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToastScreen {
    #[default]
    Primary,
    /// The screen the mouse pointer is on.
    Pointer,
}

/// What a click on the pop-up does (ShareX's toast click actions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToastClickAction {
    /// Close the pop-up.
    #[default]
    Close,
    /// The link when there is one, else the file.
    OpenUrl,
    OpenFile,
    OpenFolder,
    /// The link when there is one, else the file's path.
    CopyUrl,
    CopyFile,
    CopyFilePath,
    CopyImage,
    Annotate,
    Upload,
    PinToScreen,
    /// Delete the file, after a question.
    DeleteFile,
    /// Do nothing (the pop-up stays).
    Nothing,
}

impl ToastClickAction {
    pub const ALL: [ToastClickAction; 13] = [
        ToastClickAction::Close,
        ToastClickAction::OpenUrl,
        ToastClickAction::OpenFile,
        ToastClickAction::OpenFolder,
        ToastClickAction::CopyUrl,
        ToastClickAction::CopyFile,
        ToastClickAction::CopyFilePath,
        ToastClickAction::CopyImage,
        ToastClickAction::Annotate,
        ToastClickAction::Upload,
        ToastClickAction::PinToScreen,
        ToastClickAction::DeleteFile,
        ToastClickAction::Nothing,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ToastClickAction::Close => "Close",
            ToastClickAction::OpenUrl => "Open Link",
            ToastClickAction::OpenFile => "Open File",
            ToastClickAction::OpenFolder => "Show in Folder",
            ToastClickAction::CopyUrl => "Copy Link",
            ToastClickAction::CopyFile => "Copy File",
            ToastClickAction::CopyFilePath => "Copy File Path",
            ToastClickAction::CopyImage => "Copy Image",
            ToastClickAction::Annotate => "Annotate",
            ToastClickAction::Upload => "Upload",
            ToastClickAction::PinToScreen => "Pin to Screen",
            ToastClickAction::DeleteFile => "Delete File",
            ToastClickAction::Nothing => "Nothing",
        }
    }
}

/// The notification while a big file is saved or uploaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProgressNotification {
    /// With a loading bar.
    #[default]
    Bar,
    /// Only the text (how much is done, the time left).
    Text,
    Off,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationSettings {
    pub style: NotificationStyle,
    pub placement: ToastPlacement,
    pub screen: ToastScreen,
    /// Seconds the pop-up stays before it fades.
    pub duration: f32,
    /// Seconds of fading out.
    pub fade: f32,
    /// Pop-up width in logical pixels.
    pub width: u32,
    /// Close by itself after `duration` (else it stays until clicked).
    pub auto_hide: bool,
    /// Show nothing while a full-screen program (a game, a video, a presentation) is in
    /// front. Errors still show.
    pub quiet_when_fullscreen: bool,
    /// Said while a save or an upload is expected to take a while.
    pub progress: ProgressNotification,
    /// Seconds the progress pop-up stays before it fades, when the work isn't done by
    /// then (0: until it is done). It always goes when the work is done.
    pub progress_duration: f32,
    pub left_click: ToastClickAction,
    pub right_click: ToastClickAction,
    pub middle_click: ToastClickAction,
    /// The buttons of a pop-up about a capture or an upload; none chosen: those that fit it.
    #[serde(deserialize_with = "crate::task::lenient_list", skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<ToastClickAction>,
}

/// Which sounds play while [`General::play_sounds`] is on, and the user's own ones (a file;
/// empty: Captare's). The shutter has its switch in the capture settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundSettings {
    pub finished: bool,
    /// After what isn't a capture or an upload: a color copied, a text or QR code read, a
    /// custom action done.
    pub action: bool,
    pub error: bool,
    #[serde(skip_serializing_if = "is_empty_path")]
    pub capture_file: PathBuf,
    #[serde(skip_serializing_if = "is_empty_path")]
    pub finished_file: PathBuf,
    #[serde(skip_serializing_if = "is_empty_path")]
    pub action_file: PathBuf,
    #[serde(skip_serializing_if = "is_empty_path")]
    pub error_file: PathBuf,
}

impl Default for SoundSettings {
    fn default() -> Self {
        let none = PathBuf::new;
        Self { finished: true, action: false, error: true, capture_file: none(), finished_file: none(), action_file: none(), error_file: none() }
    }
}

impl Default for NotificationSettings {
    fn default() -> Self {
        // ShareX's defaults.
        Self {
            style: NotificationStyle::Captare,
            placement: ToastPlacement::BottomRight,
            screen: ToastScreen::Primary,
            duration: 3.0,
            fade: 1.0,
            width: 380,
            auto_hide: true,
            quiet_when_fullscreen: false,
            progress: ProgressNotification::Bar,
            progress_duration: 10.0,
            left_click: ToastClickAction::OpenUrl,
            right_click: ToastClickAction::Close,
            middle_click: ToastClickAction::Annotate,
            buttons: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CaptureBackend {
    /// Pick the best backend for the running session.
    #[default]
    Auto,
    /// KDE KWin `org.kde.KWin.ScreenShot2` (Wayland/X11 on Plasma).
    Kwin,
    /// GNOME Shell `org.gnome.Shell.Screenshot`.
    Gnome,
    /// `wlr-screencopy` (Sway, Hyprland, Wayfire, labwc, niri, river, …).
    WlrScreencopy,
    /// `ext-image-copy-capture-v1` (COSMIC, wlroots 0.19+, niri, …).
    ExtImageCopy,
    /// `org.freedesktop.portal.Screenshot`.
    Portal,
    /// Direct X11 (XShm / GetImage).
    X11,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyBackend {
    /// GlobalShortcuts portal on Wayland, XGrabKey on X11.
    #[default]
    Auto,
    Portal,
    X11,
    /// Do not register shortcuts; bind `captare <action>` in your desktop instead.
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub theme: Theme,
    pub accent: Rgba,
    pub show_tray_icon: bool,
    /// The Captare logo and name at the top of the main window's sidebar (off by
    /// default). Named `sidebar_logo` so the `show_sidebar_logo = true` that builds
    /// with the logo on by default wrote is ignored.
    pub sidebar_logo: bool,
    /// Opening Captare shows only the tray icon (off by default; starting at login never
    /// opens the window). Named `start_in_tray` so the `start_minimized = true` that builds
    /// with it on by default wrote is ignored.
    pub start_in_tray: bool,
    /// The browser extension may start Captare and hand it links, text and pictures.
    pub browser_extension: bool,
    /// Closing the main window keeps Captare running in the tray; off, it quits.
    pub close_to_tray: bool,
    /// Look for a new release once a day (the app offers to install it).
    pub check_updates: bool,
    /// Local time of the daily update check, `"HH:MM"` (24-hour).
    pub update_check_time: String,
    /// Show a "!" on the tray icon while an update is available.
    pub update_badge: bool,
    /// Captare never opens a webcam, nor looks which ones there are.
    pub block_webcam: bool,
    pub autostart: bool,
    pub show_notifications: bool,
    pub play_sounds: bool,
    pub sounds: SoundSettings,
    pub hotkey_backend: HotkeyBackend,
    pub hotkeys_enabled: bool,
    /// Action triggered by left-clicking the tray icon.
    pub tray_click_action: HotkeyAction,
    /// Action for a middle click on the tray icon.
    pub tray_middle_click_action: HotkeyAction,
    /// Action for a double click on the tray icon.
    pub tray_double_click_action: HotkeyAction,
    /// Action for a triple click on the tray icon.
    pub tray_triple_click_action: HotkeyAction,
    /// UI language: "system" (the desktop's language) or a code such as "de" or "pt-BR".
    pub language: String,
    /// UI icons: "captare" (built-in), "system" (desktop icon theme) or an icon theme name.
    pub icon_theme: String,
    /// Desktop file id of the file manager that opens folders (Screenshots Folder, Show
    /// in Folder), e.g. `org.kde.dolphin.desktop`. Empty: the desktop's default.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub file_manager: String,
    /// What to do with private metadata (GPS, camera, dates…) in image files brought in
    /// from outside (drag & drop, file dialogs, clipboard, watch folders, CLI) before
    /// they are uploaded as-is.
    pub import_metadata: ImportMetadata,
    /// Tray icon look: Captare's colored icon, or a monochrome glyph tinted like the
    /// panel's other icons.
    pub tray_icon_style: TrayIconStyle,
    /// The buttons at the top of the tray menu, in order.
    #[serde(deserialize_with = "crate::task::lenient_list")]
    pub tray_buttons: Vec<HotkeyAction>,
    /// How windows are drawn: on the graphics card (Automatic, the default) or only on
    /// the processor. Read when Captare starts. A key of its own, so configs saved before
    /// it existed load as Automatic.
    #[serde(default)]
    pub render: RenderMode,
    /// Deleting a file moves it to the Recycle Bin (the desktop's trash on Linux).
    pub delete_to_trash: bool,
    /// Windows open at the size they were left at, and where they were left.
    pub remember_window_size: bool,
    pub remember_window_position: bool,
    /// Upload progress on Captare's taskbar button, and on the tray icon.
    pub taskbar_progress: bool,
    pub tray_progress: bool,
    /// Shortcuts do nothing while a game, video or presentation fills the screen.
    pub pause_hotkeys_in_fullscreen: bool,
    /// Less room between settings, menu entries and pages.
    pub compact: bool,
    /// How many entries Recent Items in the tray menu has (0: no Recent Items).
    pub recent_items: u32,
    pub recent_oldest_first: bool,
    /// A shortcut pressed again within this many milliseconds does nothing (0: it does).
    pub hotkey_repeat_ms: u32,
    /// The main window stays above other windows (Windows).
    pub main_window_on_top: bool,
}

impl General {
    pub fn default_tray_buttons() -> Vec<HotkeyAction> {
        use HotkeyAction as A;
        vec![A::Capture(CaptureKind::Region), A::Capture(CaptureKind::Fullscreen), A::ScreenRecord, A::OpenHistory]
    }
}

/// The actions toolbar (ShareX's): a small bar with a button for each action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionsToolbar {
    /// Its buttons, in order.
    #[serde(deserialize_with = "crate::task::lenient_list")]
    pub actions: Vec<HotkeyAction>,
    /// Open it when Captare starts.
    pub open_at_start: bool,
    /// Dragging does not move it.
    pub lock_position: bool,
    /// Keep it above other windows.
    pub stay_on_top: bool,
    /// Where it was left (window units); none: the bottom right corner.
    pub position: Option<[i32; 2]>,
}

impl ActionsToolbar {
    pub fn default_actions() -> Vec<HotkeyAction> {
        use HotkeyAction as A;
        vec![A::Capture(CaptureKind::Region), A::Capture(CaptureKind::Fullscreen), A::ScreenRecord, A::UploadFile, A::UploadClipboardWithViewer]
    }
}

impl Default for ActionsToolbar {
    fn default() -> Self {
        ActionsToolbar { actions: Self::default_actions(), open_at_start: false, lock_position: false, stay_on_top: true, position: None }
    }
}

/// How Captare's windows are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RenderMode {
    /// The graphics card when there is one (software only on machines without one).
    #[default]
    Automatic,
    /// Only the processor (Direct3D WARP on Windows, lavapipe/llvmpipe on Linux).
    Cpu,
}

impl RenderMode {
    /// The `CAPTARE_RENDER` override: `cpu` or `automatic`/`auto`/`gpu` (any case).
    pub fn from_override(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "cpu" | "software" => Some(Self::Cpu),
            "automatic" | "auto" | "gpu" => Some(Self::Automatic),
            _ => None,
        }
    }

    /// Only the `[general] render` key of the config file (Automatic when it is missing or
    /// unreadable), for use before the app starts.
    pub fn peek() -> Self {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct OnlyGeneral {
            render: RenderMode,
        }
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Only {
            general: OnlyGeneral,
        }
        std::fs::read_to_string(crate::paths::config_file()).ok().and_then(|t| toml::from_str::<Only>(&t).ok()).unwrap_or_default().general.render
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayIconStyle {
    #[default]
    Color,
    Monochrome,
}

/// Handling of metadata in images brought in from outside the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImportMetadata {
    /// Ask each time a file with metadata comes in.
    #[default]
    Ask,
    /// Always remove it (lossless for JPEG, PNG and WebP; the original file is untouched).
    Strip,
    /// Leave files as they are.
    Keep,
}

impl ImportMetadata {
    pub const ALL: [ImportMetadata; 3] = [ImportMetadata::Ask, ImportMetadata::Strip, ImportMetadata::Keep];

    pub fn label(self) -> &'static str {
        match self {
            ImportMetadata::Ask => "Ask",
            ImportMetadata::Strip => "Always Remove",
            ImportMetadata::Keep => "Keep",
        }
    }
}

impl Default for General {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            accent: Rgba([0x3d, 0xae, 0xe9, 255]),
            show_tray_icon: true,
            sidebar_logo: false,
            start_in_tray: false,
            browser_extension: false,
            delete_to_trash: true,
            remember_window_size: true,
            remember_window_position: true,
            taskbar_progress: true,
            tray_progress: true,
            pause_hotkeys_in_fullscreen: false,
            compact: false,
            recent_items: 10,
            recent_oldest_first: false,
            hotkey_repeat_ms: 0,
            main_window_on_top: false,
            close_to_tray: true,
            check_updates: true,
            update_check_time: "00:00".into(),
            update_badge: true,
            block_webcam: false,
            autostart: false,
            show_notifications: true,
            play_sounds: true,
            sounds: SoundSettings::default(),
            hotkey_backend: HotkeyBackend::Auto,
            hotkeys_enabled: true,
            tray_click_action: HotkeyAction::Capture(CaptureKind::Region),
            tray_middle_click_action: HotkeyAction::OpenMainWindow,
            tray_double_click_action: HotkeyAction::OpenMainWindow,
            tray_triple_click_action: HotkeyAction::Capture(CaptureKind::Fullscreen),
            language: "system".into(),
            icon_theme: "captare".into(),
            file_manager: String::new(),
            import_metadata: ImportMetadata::Ask,
            tray_icon_style: TrayIconStyle::Color,
            tray_buttons: General::default_tray_buttons(),
            render: RenderMode::Automatic,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureSettings {
    pub backend: CaptureBackend,
    pub show_cursor: bool,
    /// The screenshot delay is for the next capture only: it then goes back to 0.
    pub delay_once: bool,
    /// Include window decorations/shadow when capturing a window.
    pub window_decorations: bool,
    pub window_shadow: bool,
    /// Window captures keep the window's own transparency (Windows).
    pub window_transparent: bool,
    /// Fixed region for `CaptureKind::CustomRegion` (x, y, w, h in global logical px).
    pub custom_region: Option<[i32; 4]>,
    /// `CaptureKind::CustomWindow` takes the topmost window whose title or program contains this.
    pub custom_window: String,
    /// Last region selected, stored for `CaptureKind::LastRegion`.
    pub last_region: Option<[i32; 4]>,
    /// Pixels per unit of `last_region` when it was stored (0: not known). On Windows the
    /// unit changes when monitors with another scale come or go.
    pub last_region_unit: f64,
    pub play_shutter_sound: bool,
    /// A brief flash over what was captured, for captures without the region overlay
    /// (full screen, monitor, window, last/custom region), which gave no visual sign.
    pub capture_animation: bool,
    /// Pixels a screenshot keeps for each screen pixel.
    pub resolution: CaptureResolution,
    /// How an enlarged screenshot is filled in.
    pub resolution_filter: ResolutionFilter,
}

/// How many pixels a capture keeps for each pixel of the screen. A capture never holds
/// more detail than the screen showed: the larger sizes make small captures stay sharp
/// where they are shown large (chats, documents, slides), at the cost of bigger files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CaptureResolution {
    /// Every pixel the screen shows, as it is.
    #[default]
    #[serde(rename = "native")]
    Native,
    #[serde(rename = "1.5x")]
    X1_5,
    #[serde(rename = "2x")]
    X2,
    #[serde(rename = "3x")]
    X3,
    #[serde(rename = "4x")]
    X4,
}

impl CaptureResolution {
    pub const ALL: [CaptureResolution; 5] = [CaptureResolution::Native, CaptureResolution::X1_5, CaptureResolution::X2, CaptureResolution::X3, CaptureResolution::X4];

    /// Pixels kept per screen pixel, along each side.
    pub fn factor(self) -> f64 {
        match self {
            CaptureResolution::Native => 1.0,
            CaptureResolution::X1_5 => 1.5,
            CaptureResolution::X2 => 2.0,
            CaptureResolution::X3 => 3.0,
            CaptureResolution::X4 => 4.0,
        }
    }
}

/// How an enlarged capture is filled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionFilter {
    /// Each screen pixel becomes a block of the same colour: text and edges stay crisp.
    #[default]
    Sharp,
    /// Pixels are blended (Lanczos): softer, better for photos and video.
    Smooth,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            backend: CaptureBackend::Auto,
            show_cursor: false,
            delay_once: false,
            window_decorations: true,
            window_shadow: false,
            window_transparent: false,
            custom_region: None,
            custom_window: String::new(),
            last_region: None,
            last_region_unit: 0.0,
            play_shutter_sound: true,
            capture_animation: true,
            resolution: CaptureResolution::Native,
            resolution_filter: ResolutionFilter::Sharp,
        }
    }
}

impl CaptureSettings {
    /// Store the last region, in units of `unit` pixels.
    pub fn set_last_region(&mut self, region: [i32; 4], unit: f64) {
        self.last_region = Some(region);
        self.last_region_unit = unit;
    }

    /// The last region in units of `unit` pixels: the same place on the screen as when it was
    /// stored.
    pub fn last_region_in(&self, unit: f64) -> Option<[i32; 4]> {
        let [x, y, w, h] = self.last_region?;
        let k = self.last_region_unit / unit;
        if !k.is_finite() || k <= 0.0 || k == 1.0 {
            return self.last_region;
        }
        let f = |v: i64| (v as f64 * k).round() as i32;
        let (x0, y0) = (f(x.into()), f(y.into()));
        let (x1, y1) = (f(i64::from(x) + i64::from(w)), f(i64::from(y) + i64::from(h)));
        Some([x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RegionSettings {
    /// Opacity of the dimming over unselected areas, 0-1.
    pub dim_opacity: f32,
    pub show_magnifier: bool,
    pub magnifier_shape: MagnifierShape,
    pub magnifier_pixels: u32,
    pub magnifier_zoom: u32,
    /// Thin lines between the magnified pixels (ShareX always draws them).
    pub magnifier_grid: bool,
    /// Outer magnifier size in pixels (0 = automatic from pixels × zoom, else 50–500).
    pub magnifier_size: u32,
    /// What scrolling the mouse wheel does while the magnifier is visible.
    pub magnifier_scroll: MagnifierScroll,
    pub show_crosshair: bool,
    /// Crosshair centered on the cursor across the screen (separate from full-screen lines).
    pub show_center_crosshair: bool,
    /// Full-screen horizontal/vertical crosshair lines across monitors.
    pub show_screen_crosshair: bool,
    /// Dim unselected areas even when a selection rectangle is active.
    pub dim_all_except_selection: bool,
    pub show_info: bool,
    /// Use `custom_info_text` template (`$x`, `$y`, `$r`, `$g`, `$b`, `$hex`, `$HEX`, `$n`).
    pub use_custom_info_text: bool,
    pub custom_info_text: String,
    pub show_fps: bool,
    pub snap_to_windows: bool,
    /// What inside a window the selection snaps to as well (Windows).
    pub snap_inside: SnapInside,
    /// The overlay covers only the monitor the mouse is on; the others stay as they are.
    pub one_monitor: bool,
    /// What the other mouse buttons do in the overlay.
    pub right_click: RegionClick,
    pub middle_click: RegionClick,
    pub back_click: RegionClick,
    pub forward_click: RegionClick,
    /// Allow multiple rectangles in one capture (combined into one image).
    pub multi_region: bool,
    /// Show the quick annotation toolbar inside the region overlay.
    pub quick_annotate: bool,
    /// Show the annotation toolbar (draw on the frozen screenshot before confirming)
    /// in the region overlay (ShareX "Show toolbar in region capture").
    pub annotation_toolbar: bool,
    /// Finish the capture as soon as the mouse button is released.
    pub confirm_on_release: bool,
    pub border_color: Rgba,
    pub snap_sizes: Vec<[u32; 2]>,
    /// What the screen color picker copies: `$hex`, `$HEX`, `$r, $g, $b`, `$decimal`, …
    pub color_format: String,
}

impl Default for RegionSettings {
    fn default() -> Self {
        Self {
            dim_opacity: 0.45,
            show_magnifier: true,
            magnifier_shape: MagnifierShape::Square,
            magnifier_pixels: 15,
            magnifier_zoom: 10,
            magnifier_grid: true,
            magnifier_size: 0,
            magnifier_scroll: MagnifierScroll::Zoom,
            show_crosshair: false,
            show_center_crosshair: false,
            show_screen_crosshair: false,
            dim_all_except_selection: true,
            show_info: true,
            use_custom_info_text: false,
            custom_info_text: "$x, $y  $HEX".into(),
            show_fps: false,
            snap_to_windows: true,
            snap_inside: SnapInside::Panels,
            one_monitor: false,
            right_click: RegionClick::Back,
            middle_click: RegionClick::Nothing,
            back_click: RegionClick::Nothing,
            forward_click: RegionClick::Nothing,
            multi_region: false,
            quick_annotate: true,
            annotation_toolbar: true,
            confirm_on_release: true,
            border_color: Rgba([0x3d, 0xae, 0xe9, 255]),
            snap_sizes: vec![[1280, 720], [1920, 1080], [800, 600]],
            color_format: "$hex".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SnapInside {
    /// Only whole windows and their content.
    Nothing,
    /// The parts Windows itself knows: child windows.
    #[default]
    Panels,
    /// Buttons, lists and pictures too: the program is asked for them (UI Automation).
    Controls,
}

/// What a mouse button does while a region is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegionClick {
    Nothing,
    /// Take back the last thing: the drag, the selected shape, the area, then the capture.
    Back,
    Cancel,
    CaptureFullscreen,
    CaptureMonitor,
    CaptureLastRegion,
    /// Toggle between Rectangle and Select/Move annotation tool.
    SwapToolType,
    /// Finish capturing the current selection immediately.
    CaptureSelection,
}

impl RegionClick {
    pub const ALL: [RegionClick; 8] = [
        RegionClick::Nothing,
        RegionClick::Back,
        RegionClick::Cancel,
        RegionClick::CaptureFullscreen,
        RegionClick::CaptureMonitor,
        RegionClick::CaptureLastRegion,
        RegionClick::SwapToolType,
        RegionClick::CaptureSelection,
    ];
}

/// What the mouse wheel controls on the region capture magnifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MagnifierScroll {
    #[default]
    Zoom,
    Resize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MagnifierShape {
    #[default]
    Square,
    Circle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoFormat {
    #[default]
    Mp4,
    Webm,
    Mkv,
    Gif,
    Apng,
    Webp,
}

impl VideoFormat {
    pub fn extension(self) -> &'static str {
        match self {
            VideoFormat::Mp4 => "mp4",
            VideoFormat::Webm => "webm",
            VideoFormat::Mkv => "mkv",
            VideoFormat::Gif => "gif",
            VideoFormat::Apng => "apng",
            VideoFormat::Webp => "webp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoEncoder {
    /// The first hardware encoder that works on this computer (NVIDIA, AMD or Intel on
    /// Windows, VA-API or NVIDIA on Linux, VideoToolbox on macOS), else software.
    #[default]
    Auto,
    Software,
    Vaapi,
    Nvenc,
    /// AMD AMF (Windows).
    Amf,
    /// Intel Quick Sync (Windows).
    Qsv,
}

/// The video codec of MP4 and MKV recordings (WebM is always VP9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    #[default]
    H264,
    /// H.265: smaller files, less widely played.
    Hevc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ScrollWith {
    #[default]
    Wheel,
    /// The scroll bar's own messages, for old programs that ignore the wheel.
    ScrollBar,
    /// Keys, which go to the window that has the focus.
    ArrowDown,
    PageDown,
}

/// Scrolling capture (ShareX's "Scrolling capture" options).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrollingSettings {
    /// Scroll the content automatically (where the system allows it); off: the user
    /// scrolls and the capture follows.
    pub auto_scroll: bool,
    /// Go to the top of the content first.
    pub scroll_to_top: bool,
    /// Mouse wheel notches per step.
    pub scroll_amount: u32,
    /// Wait after each step before grabbing, milliseconds (slow pages need longer).
    pub scroll_delay_ms: u32,
    /// Stop after this many frames.
    pub max_frames: u32,
    /// Scroll with the real mouse wheel: the pointer moves over the area while it runs.
    /// Off: wheel messages go to the window, which most programs accept.
    pub real_wheel: bool,
    /// What scrolls the content.
    pub scroll_with: ScrollWith,
    /// Show the result before it goes through the after-capture tasks.
    pub show_result: bool,
}

impl Default for ScrollingSettings {
    fn default() -> Self {
        Self { auto_scroll: true, scroll_to_top: true, scroll_amount: 2, scroll_delay_ms: 450, max_frames: 60, real_wheel: false, scroll_with: ScrollWith::Wheel, show_result: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingSettings {
    pub format: VideoFormat,
    pub gif_format: VideoFormat,
    pub encoder: VideoEncoder,
    pub codec: VideoCodec,
    pub fps: u32,
    pub gif_fps: u32,
    /// Videos are recorded at the refresh rate of the monitor they show (most of), `fps`
    /// when the system doesn't say it.
    pub fps_monitor: bool,
    /// The same for animations (`gif_fps` when unknown; GIF at most 50).
    pub gif_fps_monitor: bool,
    /// x264/x265 CRF-like quality, lower is better (0-51).
    pub quality: u32,
    pub show_cursor: bool,
    pub record_system_audio: bool,
    pub record_microphone: bool,
    /// The sound button on the recording bar was switched off: videos have no sound, whatever
    /// the two sources above say (they are used again once it is on).
    pub sound_off: bool,
    /// Seconds of countdown before recording starts.
    pub countdown: u32,
    /// Stop automatically after N seconds (0 = unlimited).
    pub max_duration: u32,
    pub output_dir: PathBuf,
    /// Pixels videos and animations keep for each screen pixel.
    pub resolution: CaptureResolution,
    /// How enlarged videos and animations are filled in.
    pub resolution_filter: ResolutionFilter,
    /// The output whose sound is recorded, and the microphone (empty: the default ones).
    pub speaker_device: Device,
    pub microphone_device: Device,
    /// How loud they are recorded, in percent (0-200).
    pub system_volume: u32,
    pub microphone_volume: u32,
    /// Windows: a recorded window is followed when it is moved.
    pub follow_window: bool,
    /// Discarding or restarting a recording from its bar or a shortcut asks first.
    pub confirm_discard: bool,
    /// Show the pre-recording controls after selecting a region, before recording starts.
    pub pre_record: bool,
    /// How the outline around the recorded area is drawn while waiting/recording.
    pub border_style: RecordingBorderStyle,
    /// The webcam in a small window while recording (never while
    /// [`General::block_webcam`] is on).
    pub webcam: Webcam,
}

/// How the recording outline is drawn around the captured area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RecordingBorderStyle {
    /// Bolded animated marching-ants line (matches the capture outline).
    #[default]
    Dotted,
    /// Solid outline.
    Solid,
}

/// A device chosen by the user: what the system knows it by, and its name to show while it
/// isn't connected. No ID: the default one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

/// How the webcam is shown while recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Webcam {
    pub show: bool,
    pub device: Device,
    /// The width of its window in pixels (used when `width_percent == 0`).
    pub size: u32,
    /// Optional width as a percent of the recorded area (0 = use `size`, else 5–50%).
    pub width_percent: u32,
    /// Gap from the edge of the recorded area, in pixels.
    pub margin: u32,
    /// Requested webcam capture FPS (0 = camera default, else 5–60).
    pub fps: u32,
    pub corner: Corner,
    /// Round, not rectangular.
    pub round: bool,
}

impl Default for Webcam {
    fn default() -> Self {
        Webcam { show: false, device: Device::default(), size: 220, width_percent: 0, margin: 16, fps: 0, corner: Corner::default(), round: true }
    }
}

impl Default for RecordingSettings {
    fn default() -> Self {
        Self {
            format: VideoFormat::Mp4,
            gif_format: VideoFormat::Gif,
            encoder: VideoEncoder::Auto,
            codec: VideoCodec::H264,
            fps: 30,
            gif_fps: 30,
            fps_monitor: false,
            gif_fps_monitor: false,
            quality: 23,
            show_cursor: true,
            record_system_audio: false,
            record_microphone: false,
            sound_off: false,
            countdown: 0,
            max_duration: 0,
            output_dir: paths::default_recordings_dir(),
            resolution: CaptureResolution::Native,
            resolution_filter: ResolutionFilter::Sharp,
            speaker_device: Device::default(),
            microphone_device: Device::default(),
            system_volume: 100,
            microphone_volume: 100,
            follow_window: false,
            confirm_discard: true,
            pre_record: true,
            border_style: RecordingBorderStyle::default(),
            webcam: Webcam::default(),
        }
    }
}

impl RecordingSettings {
    /// Whether videos are recorded with the system sound.
    pub fn system_audio(&self) -> bool {
        self.record_system_audio && !self.sound_off
    }

    /// Whether videos are recorded with the microphone.
    pub fn microphone(&self) -> bool {
        self.record_microphone && !self.sound_off
    }

    /// Whether videos are recorded with any sound.
    pub fn sound(&self) -> bool {
        self.system_audio() || self.microphone()
    }

    /// Switch the sound as a whole. On: the sources used before, or the system sound.
    pub fn set_sound(&mut self, on: bool) {
        self.sound_off = !on;
        if on && !self.record_system_audio && !self.record_microphone {
            self.record_system_audio = true;
        }
    }

    /// Choose the sources one by one (the switches in Settings).
    pub fn set_sources(&mut self, system: bool, microphone: bool) {
        (self.record_system_audio, self.record_microphone, self.sound_off) = (system, microphone, false);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    #[default]
    Png,
    Jpeg,
    Webp,
    Bmp,
    Tiff,
    Gif,
}

impl ImageFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Webp => "webp",
            ImageFormat::Bmp => "bmp",
            ImageFormat::Tiff => "tiff",
            ImageFormat::Gif => "gif",
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Webp => "image/webp",
            ImageFormat::Bmp => "image/bmp",
            ImageFormat::Tiff => "image/tiff",
            ImageFormat::Gif => "image/gif",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputSettings {
    pub screenshots_dir: PathBuf,
    /// Where captures go while `screenshots_dir` can't be written to; empty: Captare's own
    /// folder.
    #[serde(skip_serializing_if = "is_empty_path")]
    pub second_dir: PathBuf,
    pub format: ImageFormat,
    pub jpeg_quality: u8,
    /// Switch to `large_image_format` when the PNG would exceed this many KiB (0 = never).
    pub large_image_threshold_kib: u32,
    pub large_image_format: ImageFormat,
    pub png_compression: PngCompression,
    pub thumbnail_width: u32,
    pub thumbnail_height: u32,
    /// What a saved thumbnail's name has after the picture's.
    pub thumbnail_suffix: String,
    /// No thumbnail of a picture that is no bigger than one.
    pub thumbnail_skip_small: bool,
    /// Names say the time this many minutes from UTC (unset: the computer's).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_utc_offset: Option<i32>,
    /// Keep auto-increment counter for `%i`.
    pub auto_increment: u64,
    pub strip_metadata: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PngCompression {
    Fast,
    #[default]
    Default,
    Best,
}

impl Default for OutputSettings {
    fn default() -> Self {
        Self {
            screenshots_dir: paths::default_screenshots_dir(),
            second_dir: PathBuf::new(),
            format: ImageFormat::Png,
            jpeg_quality: 90,
            large_image_threshold_kib: 0,
            large_image_format: ImageFormat::Jpeg,
            png_compression: PngCompression::Default,
            thumbnail_width: 256,
            thumbnail_height: 0,
            thumbnail_suffix: "-thumbnail".into(),
            thumbnail_skip_small: false,
            name_utc_offset: None,
            auto_increment: 0,
            strip_metadata: true,
        }
    }
}

fn is_empty_path(p: &Path) -> bool {
    p.as_os_str().is_empty()
}

impl OutputSettings {
    /// The second screenshots folder, when there is one.
    pub fn second(&self) -> Option<PathBuf> {
        Some(self.second_dir.clone()).filter(|d| !is_empty_path(d))
    }

    /// The folders to try, in order, when `screenshots_dir` fails.
    pub fn spare_dirs(&self) -> Vec<PathBuf> {
        let own = paths::data_dir().join("captures");
        self.second().into_iter().chain([own]).collect()
    }
}

/// The file type of saved text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TextFileType {
    #[default]
    Txt,
    Rtf,
    Csv,
    Md,
    Docx,
}

impl TextFileType {
    pub const ALL: [TextFileType; 5] = [TextFileType::Txt, TextFileType::Rtf, TextFileType::Csv, TextFileType::Md, TextFileType::Docx];

    pub fn extension(self) -> &'static str {
        match self {
            TextFileType::Txt => "txt",
            TextFileType::Rtf => "rtf",
            TextFileType::Csv => "csv",
            TextFileType::Md => "md",
            TextFileType::Docx => "docx",
        }
    }
}

/// The file type of a saved link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LinkFileType {
    #[default]
    Url,
    Webloc,
    Desktop,
    Html,
}

impl LinkFileType {
    pub const ALL: [LinkFileType; 4] = [LinkFileType::Url, LinkFileType::Webloc, LinkFileType::Desktop, LinkFileType::Html];

    pub fn extension(self) -> &'static str {
        match self {
            LinkFileType::Url => "url",
            LinkFileType::Webloc => "webloc",
            LinkFileType::Desktop => "desktop",
            LinkFileType::Html => "html",
        }
    }
}

/// Text (recognized, from a QR code, uploaded) and links (shortened, from a QR code) saved
/// as files, in the folder and under the name captures get.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextFileSettings {
    pub save_text: bool,
    pub text_type: TextFileType,
    pub save_links: bool,
    pub link_type: LinkFileType,
}

impl Default for TextFileSettings {
    fn default() -> Self {
        Self { save_text: true, text_type: TextFileType::Txt, save_links: true, link_type: LinkFileType::Url }
    }
}

/// How pictures are printed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrintSettings {
    /// With the page layout below; off: as the system prints pictures.
    pub own_layout: bool,
    /// Ask for the printer first (Windows); off: the default printer.
    pub ask: bool,
    pub margin_mm: f32,
    pub rotate: bool,
    pub shrink: bool,
    pub enlarge: bool,
    pub center: bool,
}

impl Default for PrintSettings {
    fn default() -> Self {
        Self { own_layout: false, ask: true, margin_mm: 5.0, rotate: true, shrink: true, enlarge: false, center: true }
    }
}

/// External program run on a captured/uploaded file (ShareX "Actions").
///
/// The program is executed directly (never through a shell). Each argument may contain
/// `$input`, `$output`, `$dir`, `$name`, `$stem`, `$ext`, `$url` placeholders which are
/// substituted as whole values - they cannot inject extra arguments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomAction {
    pub name: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// If set, the action produces a new file with this extension (`$output`).
    #[serde(default)]
    pub output_extension: Option<String>,
    /// Only run for files with these extensions (empty = all).
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub hidden_window: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistorySettings {
    pub enabled: bool,
    pub max_entries: u32,
    pub keep_thumbnails: bool,
    /// Where clicking a history item shows it: full screen (as ShareX) or in the window.
    pub preview_mode: PreviewMode,
    /// The screen (or the page) shows faintly through the dark around the previewed picture.
    pub preview_see_through: bool,
    /// Remembered view options of the History window.
    #[serde(default)]
    pub window: HistoryViewPrefs,
    /// How the Home page lays out the history (icons of a size, list, details…).
    pub home_view: HomeView,
    /// Clear History asks for the word "delete" to be typed (else a plain yes or no).
    pub type_to_clear: bool,
    /// Thumbnails say their file type (PNG, MP4) in the corner, as a faint watermark.
    pub show_file_type: bool,
    /// How the preview draws a picture shrunk to fit.
    pub preview_quality: PreviewQuality,
    /// How the preview draws a picture zoomed in past twice its size.
    pub preview_zoom_pixels: ResolutionFilter,
    /// Read the text in every capture in the background, so a search finds it.
    pub read_text: bool,
    /// Note the program and title of the captured window with each capture.
    pub note_windows: bool,
    /// The History window opens with the last search.
    pub remember_search: bool,
    /// What a click on an entry of the Home page does.
    pub home_click: HomeClick,
    /// Where the icon views of the Home page have the names.
    pub home_names: HomeNames,
}

/// What a click on an entry of the Home page does (where it can't, it opens the preview).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HomeClick {
    #[default]
    Preview,
    OpenFile,
    OpenFolder,
    OpenLink,
    Edit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HomeNames {
    #[default]
    Below,
    Above,
    Hidden,
}

/// How the History preview draws a picture shrunk to fit the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PreviewQuality {
    /// Resized carefully to the screen pixels it covers: as sharp as the file allows.
    #[default]
    High,
    /// Left to the graphics card: quicker, but text and thin lines can look rough.
    Fast,
}

impl Default for HistorySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_entries: 10_000,
            keep_thumbnails: true,
            preview_mode: PreviewMode::Fullscreen,
            preview_see_through: true,
            window: HistoryViewPrefs::default(),
            home_view: HomeView::default(),
            type_to_clear: true,
            show_file_type: true,
            preview_quality: PreviewQuality::High,
            preview_zoom_pixels: ResolutionFilter::Sharp,
            read_text: false,
            note_windows: true,
            remember_search: false,
            home_click: HomeClick::default(),
            home_names: HomeNames::default(),
        }
    }
}

/// The layouts of the Home page, in the order of File Explorer's View menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HomeView {
    ExtraLargeIcons,
    #[default]
    LargeIcons,
    MediumIcons,
    SmallIcons,
    List,
    Details,
    Tiles,
    Content,
}

impl HomeView {
    pub const ALL: [HomeView; 8] = [Self::ExtraLargeIcons, Self::LargeIcons, Self::MediumIcons, Self::SmallIcons, Self::List, Self::Details, Self::Tiles, Self::Content];

    /// The stable name kept in the config file.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExtraLargeIcons => "extra_large_icons",
            Self::LargeIcons => "large_icons",
            Self::MediumIcons => "medium_icons",
            Self::SmallIcons => "small_icons",
            Self::List => "list",
            Self::Details => "details",
            Self::Tiles => "tiles",
            Self::Content => "content",
        }
    }

    /// The view named `s`; `None` for a name this version doesn't know.
    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

impl Serialize for HomeView {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

/// An unknown name (a newer version's view) falls back to the default instead of making
/// the whole config unreadable.
impl<'de> Deserialize<'de> for HomeView {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(Self::from_name(&s).unwrap_or_default())
    }
}

/// View options of a history window, kept between visits. Values are stable names
/// (`"grid"`, `"newest"`, `"week"`…); empty or unknown values mean the window's default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryViewPrefs {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub view: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sort: String,
    /// Entry kind filter (`"image"`, `"video"`…; empty = all).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub range: String,
    pub favorites_only: bool,
    /// Grid thumbnail size in pixels (0 = default).
    #[serde(skip_serializing_if = "is_zero")]
    pub thumb: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// Leave out entries whose file is gone.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hide_missing: bool,
    /// The last search (only with [`HistorySettings::remember_search`]).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub search: String,
    /// List columns switched off (`"host"`, `"size"`, `"url"`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden_columns: Vec<String>,
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PreviewMode {
    #[default]
    Fullscreen,
    InWindow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OcrSettings {
    /// Tesseract language codes joined with `+`, e.g. `"eng+deu"`.
    pub languages: String,
    pub copy_to_clipboard: bool,
    pub show_result_window: bool,
    /// Join lines into paragraphs.
    pub single_line: bool,
    /// Which recognizer runs.
    pub engine: OcrEngine,
    /// Windows OCR language tag (`"en-US"`); empty: the languages of the user's profile.
    pub windows_language: String,
}

impl Default for OcrSettings {
    fn default() -> Self {
        Self { languages: "eng".into(), copy_to_clipboard: true, show_result_window: true, single_line: false, engine: OcrEngine::Auto, windows_language: String::new() }
    }
}

/// How "Pin to Screen" shows a picture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PinSettings {
    /// Size it opens at, in percent (less when it doesn't fit the screen).
    pub scale: u32,
    /// Zoom step per scroll/hotkey, in percent (1–100).
    pub scale_step: u32,
    /// In percent.
    pub opacity: u32,
    /// Opacity step per Ctrl+scroll, in percent (1–50).
    pub opacity_step: u32,
    /// Keep the pin's center fixed while zooming.
    pub keep_center_location: bool,
    /// Use high-quality filtering when scaling the pinned image.
    pub high_quality_scale: bool,
    /// The corner of the screen it opens in; none: the middle.
    pub corner: Option<Corner>,
    /// Width of the border in pixels; 0: none.
    pub border: u32,
    /// Optional custom border color (defaults to theme accent/border).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_color: Option<Rgba>,
    /// Optional background color behind transparent images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_color: Option<Rgba>,
    pub shadow: bool,
    /// Minimized size when double-clicked/collapsed (in pixels).
    pub minimize_width: u32,
    pub minimize_height: u32,
}

impl Default for PinSettings {
    fn default() -> Self {
        Self {
            scale: 100,
            scale_step: 10,
            opacity: 100,
            opacity_step: 10,
            keep_center_location: false,
            high_quality_scale: true,
            corner: None,
            border: 1,
            border_color: None,
            background_color: None,
            shadow: false,
            minimize_width: 100,
            minimize_height: 100,
        }
    }
}

/// The text recognizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OcrEngine {
    /// The one built into Windows when it has a language, otherwise Tesseract.
    #[default]
    Auto,
    /// Windows' own OCR (Windows 10 and 11, no install).
    Windows,
    /// The `tesseract` program.
    Tesseract,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UploadSettings {
    /// "Disable Uploads": nothing is sent to an upload destination, URL shortener or
    /// sharing service, and the upload actions are greyed out.
    pub disabled: bool,
    /// Refuse plain `http://` uploader endpoints unless explicitly allowed.
    pub allow_insecure_http: bool,
    pub timeout_secs: u64,
    pub max_parallel: u32,
    /// Randomize the uploaded file name instead of sending the local name.
    pub random_file_name: bool,
    /// Unused, kept so older config files still load. Metadata handling for outside
    /// files is `general.import_metadata`; Captare's own captures never carry any.
    pub strip_metadata: bool,
    /// Upload text from clipboard as a file instead of to a paste service.
    pub clipboard_text_as_file: bool,
    /// Upload URLs found in clipboard to the URL shortener.
    pub shorten_clipboard_urls: bool,
    /// Pictures uploaded as files (chosen, dropped, from a watch folder or the browser) go
    /// through the after-capture tasks first.
    pub tasks_for_files: bool,
    /// The same for a picture uploaded from the clipboard.
    pub tasks_for_clipboard: bool,
    /// HTTP(S) proxy, e.g. `http://127.0.0.1:8080`.
    pub proxy: Option<String>,
    /// Custom Uploaders page: whether the "How to Add a Custom Uploader" guide is
    /// expanded. Unset: expanded while there are no custom uploaders.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_uploader_guide: Option<bool>,
    /// The user's own copy formats, offered beside the ready-made link formats.
    pub copy_formats: Vec<crate::result_format::CopyFormat>,
    /// Try a failed upload again this many times (ShareX's upload retry count).
    pub retries: u32,
    /// Keep an upload that failed because of the connection or the server, and send it
    /// when that works again, also after a restart.
    pub send_later: bool,
    /// Ask before uploading more files than this at once (0 = never ask).
    pub confirm_file_count: u32,
    /// Ask before uploading a file larger than this many MB (0 = never ask).
    pub confirm_file_size_mb: u32,
    /// Ask before Ctrl+V on Home uploads what is on the clipboard.
    pub confirm_paste: bool,
    /// Uploading a link to a file from the clipboard downloads the file and uploads it.
    pub clipboard_links_as_files: bool,
    /// Uploading a link from the clipboard shares it with the sharing service.
    pub clipboard_share_links: bool,
    /// Uploading the path of a folder from the clipboard uploads a list of what is in it.
    pub clipboard_index_folders: bool,
    /// Uploaded files are named by the file name pattern (without `random_file_name`).
    pub name_files_by_pattern: bool,
    /// The type of uploaded text, `txt` when empty.
    pub text_extension: String,
    /// What goes around an uploaded text, with `%input` for the text; empty: nothing.
    pub text_wrapper: String,
    /// `<`, `>`, `&` and quotes of the text are written for HTML inside the wrapper.
    pub text_wrapper_html: bool,
    /// Empty the clipboard when an upload starts, so an old link isn't pasted by mistake.
    pub clear_clipboard: bool,
    /// Seconds after which the After Upload window closes by itself (0: it stays).
    pub close_window_after: u32,
    /// Optional custom URL sharing template (with `{url}` or `$url$`).
    pub custom_share_url: String,
}

impl UploadSettings {
    /// Whether nothing may be uploaded: turned off by the user or by the administrator.
    pub fn off(&self) -> bool {
        self.disabled || crate::policy::get().no_uploads
    }
}

impl Default for UploadSettings {
    fn default() -> Self {
        Self {
            disabled: false,
            allow_insecure_http: false,
            timeout_secs: 120,
            max_parallel: 3,
            // Private by default (ShareX does the same): uploaded names don't reveal the
            // captured program or the time, and clipboard links aren't sent to a shortener
            // unless asked.
            random_file_name: true,
            strip_metadata: true,
            clipboard_text_as_file: false,
            shorten_clipboard_urls: false,
            tasks_for_files: false,
            tasks_for_clipboard: false,
            proxy: None,
            custom_uploader_guide: None,
            copy_formats: Vec::new(),
            retries: 1,
            send_later: true,
            confirm_file_count: 10,
            confirm_file_size_mb: 0,
            confirm_paste: true,
            clipboard_links_as_files: false,
            clipboard_share_links: false,
            clipboard_index_folders: false,
            name_files_by_pattern: false,
            text_extension: "txt".into(),
            text_wrapper: String::new(),
            text_wrapper_html: false,
            clear_clipboard: false,
            close_window_after: 0,
            custom_share_url: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoCaptureSettings {
    pub interval_secs: f32,
    pub kind: CaptureKind,
    /// Stop after this many captures (0: go on until stopped).
    pub repeat_limit: u32,
    /// Leave a capture out while earlier ones are still being saved or uploaded.
    pub wait_for_uploads: bool,
}

impl Default for AutoCaptureSettings {
    fn default() -> Self {
        Self { interval_secs: 60.0, kind: CaptureKind::Fullscreen, repeat_limit: 0, wait_for_uploads: false }
    }
}

/// A named set of after-capture tasks for the quick task menu.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuickTaskPreset {
    pub name: String,
    pub tasks: Vec<crate::task::AfterCaptureTask>,
}

impl QuickTaskPreset {
    pub fn defaults() -> Vec<QuickTaskPreset> {
        use crate::task::AfterCaptureTask as T;
        let p = |name: &str, tasks: Vec<T>| QuickTaskPreset { name: name.into(), tasks };
        vec![
            p("Save and Copy", vec![T::CopyImageToClipboard, T::SaveImageToFile]),
            p("Copy Image", vec![T::CopyImageToClipboard]),
            p("Save", vec![T::SaveImageToFile]),
            p("Annotate, Save and Copy", vec![T::AnnotateImage, T::CopyImageToClipboard, T::SaveImageToFile]),
            p("Upload and Copy Link", vec![T::SaveImageToFile, T::UploadImage]),
            p("Beautify and Copy", vec![T::BeautifyImage, T::CopyImageToClipboard]),
            p("Pin to Screen", vec![T::PinToScreen]),
            p("Recognize Text", vec![T::PerformOcr]),
            p("Print", vec![T::SendImageToPrinter]),
        ]
    }
}

/// Directory watched for new files which are then uploaded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchFolder {
    pub path: PathBuf,
    #[serde(default)]
    pub filter: String,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default)]
    pub move_to_screenshots_dir: bool,
    /// The workflow whose settings its files are uploaded with (`None`: the defaults).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
}

impl WatchFolder {
    /// Whether new files in `dir` are seen.
    pub fn sees(&self, dir: &Path) -> bool {
        dir == self.path || (self.recursive && dir.starts_with(&self.path))
    }
}

impl Default for Config {
    fn default() -> Self {
        use HotkeyAction as A;
        // Macs have no Print Screen key: theirs are macOS's own screenshot keys (Command+Shift+3
        // and on) with Control for Command, which programs there rarely use.
        let key = |key: &'static str, mac: &'static str| Some(if cfg!(target_os = "macos") { mac } else { key });
        Self {
            pin: PinSettings::default(),
            mouse_highlighter: MouseHighlighter::default(),
            general: General::default(),
            capture: CaptureSettings::default(),
            region: RegionSettings::default(),
            recording: RecordingSettings::default(),
            scrolling: ScrollingSettings::default(),
            output: OutputSettings::default(),
            task: TaskSettings::default(),
            workflows: vec![
                // ShareX's default shortcuts.
                Workflow::new(A::Capture(CaptureKind::Region), key("Ctrl+Print", "Ctrl+Shift+4")),
                Workflow::new(A::Capture(CaptureKind::Fullscreen), key("Print", "Ctrl+Shift+3")),
                Workflow::new(A::Capture(CaptureKind::ActiveWindow), key("Alt+Print", "Ctrl+Shift+5")),
                Workflow::new(A::ScreenRecord, key("Shift+Print", "Ctrl+Shift+6")),
                Workflow::new(A::ScreenRecordGif, key("Ctrl+Shift+Print", "Ctrl+Shift+7")),
                Workflow::new(A::Ocr, key("Meta+Shift+T", "Ctrl+Shift+T")),
                Workflow::new(A::ScreenColorPicker, key("Meta+Shift+C", "Ctrl+Shift+C")),
            ],
            effect_presets: vec![EffectPreset::new(
                "Showcase",
                [
                    ImageEffect::RoundedCorners { radius: 10 },
                    ImageEffect::Shadow { radius: 24.0, offset_x: 0, offset_y: 12, color: Rgba([0, 0, 0, 110]) },
                    ImageEffect::BackgroundGradient {
                        from: Rgba([0x63, 0x66, 0xf1, 255]),
                        to: Rgba([0xec, 0x48, 0x99, 255]),
                        angle: 135.0,
                        padding: 64,
                        radius: 0,
                    },
                ],
            )],
            actions: vec![CustomAction {
                name: "Optimize PNG (Oxipng)".into(),
                program: "oxipng".into(),
                args: vec!["-o".into(), "2".into(), "--strip".into(), "safe".into(), "$input".into()],
                output_extension: None,
                extensions: vec!["png".into()],
                enabled: false,
                hidden_window: true,
            }],
            text_files: TextFileSettings::default(),
            history: HistorySettings::default(),
            ocr: OcrSettings::default(),
            upload: UploadSettings::default(),
            auto_capture: AutoCaptureSettings::default(),
            watch_folders: Vec::new(),
            quick_task_presets: QuickTaskPreset::defaults(),
            print: PrintSettings::default(),
            beautify_preset: "Showcase".into(),
            share_service: "email".into(),
            uploaders: BTreeMap::new(),
            ai: AiSettings::default(),
            notifications: NotificationSettings::default(),
            archive: ArchiveSettings::default(),
            backup: BackupSettings::default(),
            logging: Default::default(),
            integrity: Default::default(),
            actions_toolbar: ActionsToolbar::default(),
            load_error: None,
        }
    }
}

/// Archive format for old captures. The default is 7z on Windows and tar.zst elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFormat {
    /// 7-Zip, LZMA2 (opens in 7-Zip, Windows 11 Explorer, NanaZip, PeaZip…).
    #[serde(rename = "7z")]
    SevenZ,
    /// Zip, Deflate (opens everywhere).
    Zip,
    /// tar + Zstandard (fast, the usual choice on Linux and macOS).
    TarZst,
    /// tar + xz (smallest, slowest).
    TarXz,
    /// tar + gzip (opens on every Unix system and in Windows 11).
    TarGz,
    /// tar + bzip2.
    TarBz2,
    /// tar + LZ4 (fastest, largest of the compressed ones).
    TarLz4,
    /// tar + lzip (as small as xz, made for long-term storage).
    TarLz,
    /// tar + Brotli.
    TarBr,
    /// tar without compression.
    Tar,
}

impl Default for ArchiveFormat {
    fn default() -> Self {
        if cfg!(windows) { Self::SevenZ } else { Self::TarZst }
    }
}

impl ArchiveFormat {
    pub const ALL: [ArchiveFormat; 10] = [
        Self::SevenZ,
        Self::Zip,
        Self::TarZst,
        Self::TarXz,
        Self::TarGz,
        Self::TarBz2,
        Self::TarLz4,
        Self::TarLz,
        Self::TarBr,
        Self::Tar,
    ];

    /// A tar archive: read as a stream, and locked by wrapping it in age.
    pub fn is_tar(self) -> bool {
        !matches!(self, Self::SevenZ | Self::Zip)
    }

    /// Whether [`ArchiveLevel`] makes a difference.
    pub fn has_levels(self) -> bool {
        !matches!(self, Self::Tar | Self::TarLz4)
    }

    /// File extension without the leading dot (`7z`, `tar.zst`…).
    pub fn extension(self) -> &'static str {
        match self {
            Self::SevenZ => "7z",
            Self::Zip => "zip",
            Self::TarZst => "tar.zst",
            Self::TarXz => "tar.xz",
            Self::TarGz => "tar.gz",
            Self::TarBz2 => "tar.bz2",
            Self::TarLz4 => "tar.lz4",
            Self::TarLz => "tar.lz",
            Self::TarBr => "tar.br",
            Self::Tar => "tar",
        }
    }

    /// The format of an archive file, from its name (an `.age` suffix is ignored).
    pub fn from_file_name(name: &str) -> Option<Self> {
        let n = name.to_ascii_lowercase();
        let n = n.strip_suffix(".age").unwrap_or(&n);
        Self::ALL.into_iter().find(|f| n.ends_with(&format!(".{}", f.extension())))
    }
}

/// How hard to compress. Every level is lossless; higher levels are smaller and slower.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveLevel {
    Fast,
    #[default]
    Normal,
    Best,
}

/// How an encrypted archive is locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveEncryption {
    /// Hybrid post-quantum public key (ML-KEM-768 + X25519, age `mlkem768x25519`).
    #[default]
    PostQuantum,
    /// Classic X25519 public key (age `age1…`), for tools without post-quantum support.
    Classic,
    /// A password: AES-256 inside 7z and zip, age scrypt for tar archives.
    Password,
}

/// Archiving of old screenshots and recordings into compressed archives that follow the
/// folder layout (one archive per month, week or year folder).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArchiveSettings {
    /// Archive automatically once a day, and show the archive viewer.
    pub enabled: bool,
    /// Files older than this many days are archived.
    pub older_than_days: u32,
    pub format: ArchiveFormat,
    pub level: ArchiveLevel,
    pub include_screenshots: bool,
    pub include_recordings: bool,
    /// Destinations (uploader ids) whose old files Captare uploaded are archived there too.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<String>,
    pub encrypt: bool,
    pub encryption: ArchiveEncryption,
    /// Public keys archives are encrypted to (`age1pq1…` post-quantum, `age1…` classic).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub public_keys: Vec<String>,
    /// Private key file used to open key-encrypted archives in the viewer (optional; the
    /// viewer asks for one when this is empty).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_file: Option<PathBuf>,
    /// Day of the last automatic run (`YYYY-MM-DD`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_run: String,
}

impl Default for ArchiveSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            older_than_days: 90,
            format: ArchiveFormat::default(),
            level: ArchiveLevel::default(),
            include_screenshots: true,
            include_recordings: true,
            destinations: Vec::new(),
            encrypt: false,
            encryption: ArchiveEncryption::default(),
            public_keys: Vec::new(),
            key_file: None,
            last_run: String::new(),
        }
    }
}

/// How often backups are made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupInterval {
    Hourly,
    EverySixHours,
    #[default]
    Daily,
    Weekly,
    Monthly,
}

impl BackupInterval {
    pub const ALL: [BackupInterval; 5] = [Self::Hourly, Self::EverySixHours, Self::Daily, Self::Weekly, Self::Monthly];

    pub fn hours(self) -> i64 {
        match self {
            Self::Hourly => 1,
            Self::EverySixHours => 6,
            Self::Daily => 24,
            Self::Weekly => 24 * 7,
            Self::Monthly => 24 * 30,
        }
    }
}

/// How backups are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupMode {
    /// One archive per run: a full one now and then, only the changes in between.
    #[default]
    Archives,
    /// A copy of each file, as rsync and rclone keep them: each run sends only new and
    /// changed files, and files deleted here stay in the backup.
    Mirror,
}

/// Backups: each run packs what is chosen into one archive (format, compression and
/// encryption as for archives) and keeps it in a folder or on a destination. A full backup
/// now and then, and in between only what changed since the last full one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupSettings {
    pub enabled: bool,
    pub interval: BackupInterval,
    pub mode: BackupMode,
    pub include_screenshots: bool,
    pub include_recordings: bool,
    /// Archives in the capture folders (left out of the two above when this is off).
    pub include_archives: bool,
    /// The history database and its thumbnails.
    pub include_history: bool,
    /// Settings, workflows and custom uploaders (secrets stay encrypted for this computer).
    pub include_settings: bool,
    /// Folder backups are written to.
    pub folder: PathBuf,
    /// A destination (uploader id) to keep them on instead of the folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// How many backups to keep; older ones are deleted (never the last full one while
    /// newer backups need it).
    pub keep: u32,
    /// Every this many backups is a full one (1: always full).
    pub full_every: u32,
    /// Lock backups as archives are locked (Settings → Archive).
    pub encrypt: bool,
    /// When the last backup was made (Unix seconds), and the last full one.
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub last_run: i64,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub last_full: i64,
    /// When a backup failed since then: it is tried again an hour later.
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub last_failed: i64,
    /// Backups made since the last full one.
    #[serde(skip_serializing_if = "is_zero")]
    pub since_full: u32,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            interval: BackupInterval::default(),
            mode: BackupMode::default(),
            include_screenshots: true,
            include_recordings: true,
            include_archives: true,
            include_history: true,
            include_settings: true,
            folder: crate::paths::default_backups_dir(),
            destination: None,
            keep: 10,
            full_every: 7,
            encrypt: false,
            last_run: 0,
            last_full: 0,
            last_failed: 0,
            since_full: 0,
        }
    }
}

/// AI image analysis provider settings (see [`crate::ai_providers`]). The API keys live in
/// [`Secrets`] as `"ai.<provider>.api_key"`, one saved by an earlier version as `"ai.api_key"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    /// Id of one of [`crate::ai_providers::PROVIDERS`] or of a `custom` one.
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub prompt: String,
    /// Longest answer.
    pub max_tokens: u32,
    /// What a model that thinks before it answers may use for that, on top of `max_tokens`.
    pub thinking_tokens: u32,
    /// Amazon Bedrock's region.
    pub aws_region: String,
    /// Sign in to Amazon Bedrock with an access key instead of a Bedrock API key.
    pub aws_access_key: bool,
    /// The provider the key `"ai.api_key"` of an earlier version belongs to (empty: the
    /// one in use).
    pub old_key_provider: String,
    /// Providers the user added.
    pub custom: Vec<crate::ai_providers::CustomProvider>,
    /// Address and model last used with the providers that aren't in use now.
    pub saved: BTreeMap<String, crate::ai_providers::AiChoice>,
}

impl AiSettings {
    pub const OPENAI: &'static str = "openai_compatible";
    pub const ANTHROPIC: &'static str = "anthropic";
    pub const DEFAULT_PROMPT: &'static str = "Describe this image in detail. If it contains text, transcribe it.";

    /// Default base URL for a provider.
    pub fn default_base_url(provider: &str) -> &'static str {
        crate::ai_providers::find(provider).map_or("", |p| p.base_url)
    }

    /// Default model for a provider.
    pub fn default_model(provider: &str) -> &'static str {
        crate::ai_providers::find(provider).map_or("", |p| p.model)
    }
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            provider: Self::OPENAI.into(),
            base_url: Self::default_base_url(Self::OPENAI).into(),
            model: Self::default_model(Self::OPENAI).into(),
            prompt: Self::DEFAULT_PROMPT.into(),
            max_tokens: 800,
            thinking_tokens: 8000,
            aws_region: "us-east-1".into(),
            aws_access_key: false,
            old_key_provider: String::new(),
            custom: Vec::new(),
            saved: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Update values that were saved with an older default.
    pub fn migrate(&mut self) {
        use crate::task::{DEFAULT_FILENAME_TEMPLATE, OLD_FILENAME_TEMPLATE};
        let tasks = std::iter::once(&mut self.task).chain(self.workflows.iter_mut().filter_map(|w| w.task.as_mut()));
        for t in tasks {
            if t.filename_template == OLD_FILENAME_TEMPLATE {
                t.filename_template = DEFAULT_FILENAME_TEMPLATE.into();
                log::debug!("settings from an earlier version: the old default file name became {DEFAULT_FILENAME_TEMPLATE}");
            }
        }
    }

    /// Load the config, falling back to defaults when it does not exist. One that can't
    /// be read is copied aside (`config.toml.unreadable`) and left alone: the defaults
    /// returned then say so in `load_error` and are never saved over it.
    pub fn load() -> Config {
        Self::load_from(&paths::config_file())
    }

    fn load_from(path: &Path) -> Config {
        Self::read(path).unwrap_or_else(|reason| Config { load_error: Some(keep_unreadable(path, reason)), ..Config::default() })
    }

    fn read(path: &Path) -> std::result::Result<Config, String> {
        match read_existing(path).map_err(|e| e.to_string())? {
            Some(bytes) => {
                let c = Self::from_bytes(&bytes)?;
                crate::naming::set_zone(c.output.name_utc_offset);
                log::debug!(
                    "{} loaded ({} bytes): {} workflows, {} actions, {} watch folders, {} effect presets",
                    path.display(),
                    bytes.len(),
                    c.workflows.len(),
                    c.actions.len(),
                    c.watch_folders.len(),
                    c.effect_presets.len()
                );
                Ok(c)
            }
            None => {
                log::info!("there is no {}; using the default settings", path.display());
                Ok(Config::default())
            }
        }
    }

    fn from_bytes(bytes: &[u8]) -> std::result::Result<Config, String> {
        let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
        Self::parse(text).map_err(|e| e.to_string().trim_end().to_string())
    }

    /// What differs from `old`, for the log: `general.theme: "dark" → "light"`. Values that
    /// can be private (servers, accounts, commands, proxy) are left out.
    pub fn changes_from(&self, old: &Config) -> Vec<String> {
        fn walk(path: &str, a: Option<&toml::Value>, b: Option<&toml::Value>, out: &mut Vec<String>) {
            if a == b {
                return;
            }
            if let (Some(toml::Value::Table(a)), Some(toml::Value::Table(b))) = (a, b) {
                let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
                for k in keys {
                    walk(&if path.is_empty() { k.clone() } else { format!("{path}.{k}") }, a.get(k), b.get(k), out);
                }
                return;
            }
            let private = ["uploaders.", "upload.proxy", "ai.", "actions", "watch_folders"].iter().any(|p| path.starts_with(p));
            let show = |v: Option<&toml::Value>| match v {
                None => "unset".to_string(),
                Some(v) => {
                    let t = v.to_string();
                    if t.chars().count() > 200 { format!("{}…", t.chars().take(200).collect::<String>()) } else { t }
                }
            };
            out.push(if private { path.to_string() } else { format!("{path}: {} → {}", show(a), show(b)) });
        }
        let mut out = Vec::new();
        if let (Ok(a), Ok(b)) = (toml::Value::try_from(old), toml::Value::try_from(self)) {
            walk("", Some(&a), Some(&b), &mut out);
        }
        out
    }

    /// Load the config for the command line and for reloading: like [`Config::load`] but
    /// a file that cannot be read or parsed is an error (never silently replaced by
    /// defaults, which would save into the default folders), and nothing is copied aside.
    pub fn load_strict() -> Result<Config> {
        let path = paths::config_file();
        Self::read(&path).map_err(|e| Error::Config(format!("{}: {e}", path.display())))
    }

    /// Parse a config file's text (with migrations applied).
    pub fn parse(text: &str) -> std::result::Result<Config, toml::de::Error> {
        let mut c = toml::from_str::<Config>(text)?;
        c.migrate();
        Ok(c)
    }

    pub fn save(&self) -> Result<()> {
        crate::naming::set_zone(self.output.name_utc_offset);
        let dir = paths::config_dir();
        fsutil::ensure_private_dir(&dir)?;
        let s = toml::to_string_pretty(self).map_err(|e| Error::Config(e.to_string()))?;
        self.save_to(&paths::config_file(), s.as_bytes())
    }

    fn save_to(&self, path: &Path, data: &[u8]) -> Result<()> {
        save_readable(path, data, self.load_error.as_ref(), |b| Self::from_bytes(b).err())
    }

    /// This configuration with a task's own settings in place of the global ones (a
    /// workflow's screenshots folder, image, capture, upload and notification settings).
    pub fn with_task(&self, task: &TaskSettings) -> Config {
        let mut c = self.clone();
        if let Some(d) = task.screenshots_dir.as_ref().filter(|d| !d.as_os_str().is_empty()) {
            c.output.screenshots_dir = d.clone();
        }
        if let Some(i) = &task.image {
            let o = &mut c.output;
            o.format = i.format;
            o.jpeg_quality = i.jpeg_quality.clamp(1, 100);
            o.large_image_threshold_kib = i.large_image_threshold_kib;
            o.large_image_format = i.large_image_format;
            o.png_compression = i.png_compression;
            o.strip_metadata = i.strip_metadata;
        }
        if let Some(k) = &task.capture {
            let s = &mut c.capture;
            s.window_decorations = k.window_decorations;
            s.window_shadow = k.window_shadow;
            s.window_transparent = k.window_transparent;
            s.play_shutter_sound = k.play_shutter_sound;
            s.capture_animation = k.capture_animation;
            s.resolution = k.resolution;
            s.resolution_filter = k.resolution_filter;
        }
        if let Some(u) = &task.upload {
            c.upload.random_file_name = u.random_file_name;
            c.upload.clipboard_text_as_file = u.clipboard_text_as_file;
            c.upload.shorten_clipboard_urls = u.shorten_clipboard_urls;
            c.upload.tasks_for_files = u.tasks_for_files;
            c.upload.tasks_for_clipboard = u.tasks_for_clipboard;
        }
        if let Some(g) = &task.general {
            c.general.show_notifications = g.show_notifications;
            c.general.play_sounds = g.play_sounds;
            c.general.sounds = g.sounds.clone();
        }
        if let Some(n) = &task.notifications {
            c.notifications = n.clone();
        }
        if let Some(r) = &task.region {
            c.region = r.clone();
        }
        if let Some(r) = &task.recording {
            c.recording = r.clone();
        }
        if let Some(s) = &task.scrolling {
            c.scrolling = s.clone();
        }
        if let Some(o) = &task.ocr {
            c.ocr = o.clone();
        }
        if let Some(f) = task.text_files {
            c.text_files = f;
        }
        if let Some(a) = &task.actions {
            c.actions = a.clone();
        }
        c
    }

    /// The watch folder that sees `file`: the innermost one.
    pub fn watch_folder_of(&self, file: &Path) -> Option<&WatchFolder> {
        let parent = file.parent()?;
        self.watch_folders.iter().filter(|w| w.sees(parent)).max_by_key(|w| w.path.components().count())
    }

    /// The workflow `old` has another name now: what names it follows.
    pub fn workflow_renamed(&mut self, old: &str, new: &str) {
        if old == new || self.workflows.iter().any(|w| w.name == old) {
            return;
        }
        for w in self.watch_folders.iter_mut().filter(|w| w.workflow.as_deref() == Some(old)) {
            w.workflow = Some(new.to_string());
        }
    }

    /// Effective task settings for an action, honouring workflow overrides.
    pub fn task_for(&self, workflow: Option<&str>) -> TaskSettings {
        workflow
            .and_then(|n| self.workflows.iter().find(|w| w.name == n))
            .and_then(|w| w.task.as_ref())
            .map(|t| self.resolve(t))
            .unwrap_or_else(|| self.task.clone())
    }

    /// The settings an action of `workflow` runs with: these, with the workflow's own ones
    /// in their place (its task settings in `task`, its cursor in `capture`).
    pub fn for_workflow(&self, workflow: Option<&str>) -> Config {
        match workflow.and_then(|n| self.workflows.iter().position(|w| w.name == n)) {
            Some(i) => self.for_workflow_at(i),
            None => self.clone(),
        }
    }

    /// [`Config::for_workflow`] by position.
    pub fn for_workflow_at(&self, i: usize) -> Config {
        let Some(own) = self.workflows.get(i).and_then(|w| w.task.as_ref()) else { return self.clone() };
        let task = self.resolve(own);
        let mut c = self.with_task(&task);
        if own.has_own(TaskGroup::Capture) {
            c.capture.show_cursor = task.show_cursor;
        }
        c.task = task;
        c
    }

    /// A workflow's task settings with the defaults filled in for the groups that use them.
    fn resolve(&self, own: &TaskSettings) -> TaskSettings {
        use TaskGroup as G;
        let mut t = own.clone();
        t.kept.clear();
        for g in std::mem::take(&mut t.use_defaults) {
            match g {
                G::AfterCapture => t.after_capture = self.task.after_capture.clone(),
                G::AfterUpload => {
                    t.after_upload = self.task.after_upload.clone();
                    t.output = self.task.output.clone();
                }
                G::Destinations => {
                    let d = &self.task;
                    (t.image_destination, t.text_destination) = (d.image_destination.clone(), d.text_destination.clone());
                    (t.file_destination, t.url_shortener) = (d.file_destination.clone(), d.url_shortener.clone());
                    t.fallbacks = d.fallbacks.clone();
                    t.by_type = d.by_type.clone();
                }
                G::Files => {
                    (t.subfolder_template, t.filename_template) = (self.task.subfolder_template.clone(), self.task.filename_template.clone());
                    t.screenshots_dir = None;
                    t.text_files = None;
                    t.if_exists = self.task.if_exists;
                }
                G::Notifications => (t.general, t.notifications) = (None, None),
                G::Image => t.image = None,
                G::Effects => t.effects_preset = self.task.effects_preset.clone(),
                G::Capture => {
                    (t.capture_delay, t.show_cursor) = (self.task.capture_delay, self.capture.show_cursor);
                    t.capture = None;
                }
                G::Region => t.region = None,
                G::Recording => t.recording = None,
                G::Scrolling => t.scrolling = None,
                G::Ocr => t.ocr = None,
                G::Upload => t.upload = None,
                G::Actions => t.actions = None,
            }
        }
        t
    }

    /// Whether the workflow at `i` has its own `group`.
    pub fn workflow_has_own(&self, i: usize, group: TaskGroup) -> bool {
        self.workflows.get(i).and_then(|w| w.task.as_ref()).is_some_and(|t| t.has_own(group))
    }

    /// Give the workflow at `i` its own `group`, or let it use the defaults. Its own values
    /// are kept meanwhile; the first time they start as the defaults.
    pub fn set_workflow_own(&mut self, i: usize, group: TaskGroup, own: bool) {
        if i >= self.workflows.len() || self.workflow_has_own(i, group) == own {
            return;
        }
        if !own {
            if let Some(t) = self.workflows[i].task.as_mut() {
                t.use_defaults.push(group);
                t.kept.push(group);
            }
            return;
        }
        let defaults = self.clone();
        let t = self.workflows[i].task.get_or_insert_with(|| TaskSettings { use_defaults: TaskGroup::ALL.to_vec(), ..defaults.task.clone() });
        t.use_defaults.retain(|g| *g != group);
        if t.kept.contains(&group) {
            t.kept.retain(|g| *g != group);
        } else {
            store(t, &defaults, group);
        }
    }

    /// Change `group` of the workflow at `i`: `f` gets the settings that workflow runs with
    /// (see [`Config::for_workflow_at`]), and what it changes there becomes the workflow's own.
    pub fn edit_workflow(&mut self, i: usize, group: TaskGroup, f: impl FnOnce(&mut Config)) {
        self.set_workflow_own(i, group, true);
        let mut c = self.for_workflow_at(i);
        f(&mut c);
        let folder = self.output.screenshots_dir.clone();
        if let Some(t) = self.workflows.get_mut(i).and_then(|w| w.task.as_mut()) {
            store(t, &c, group);
            // Not a folder of its own: it goes on following the default one.
            t.screenshots_dir = t.screenshots_dir.take().filter(|d| *d != folder);
        }
    }

    pub fn effect_preset(&self, name: &str) -> Option<&EffectPreset> {
        self.effect_presets.iter().find(|p| p.name == name)
    }

    /// Every setting and hotkey back to its default. What the user made or set up stays:
    /// accounts and servers and which of them uploads go to, copy formats, effect presets, custom actions and watch folders, and what
    /// keeps files safe or decides how many of them stay (History, archives, backups, file
    /// checks, the folders captures are saved in).
    pub fn reset(&self) -> Config {
        let d = Config::default();
        let c = self.clone();
        Config {
            general: General { language: c.general.language, autostart: c.general.autostart, ..d.general },
            output: OutputSettings { screenshots_dir: c.output.screenshots_dir, second_dir: c.output.second_dir, auto_increment: c.output.auto_increment, ..d.output },
            recording: RecordingSettings { output_dir: c.recording.output_dir, ..d.recording },
            history: HistorySettings { enabled: c.history.enabled, max_entries: c.history.max_entries, keep_thumbnails: c.history.keep_thumbnails, ..d.history },
            // Without its proxy an upload would go out another way than the user wants, and
            // turned off uploads must not come back on.
            upload: UploadSettings { proxy: c.upload.proxy, disabled: c.upload.disabled, copy_formats: c.upload.copy_formats, ..d.upload },
            // Else uploads would go to a public host instead of the one set up.
            task: TaskSettings {
                image_destination: c.task.image_destination,
                text_destination: c.task.text_destination,
                file_destination: c.task.file_destination,
                url_shortener: c.task.url_shortener,
                fallbacks: c.task.fallbacks,
                by_type: c.task.by_type,
                ..d.task
            },
            effect_presets: c.effect_presets,
            actions: c.actions,
            watch_folders: c.watch_folders,
            uploaders: c.uploaders,
            ai: c.ai,
            archive: c.archive,
            backup: c.backup,
            integrity: c.integrity,
            load_error: c.load_error,
            ..d
        }
    }

    /// Make an imported settings file safe to adopt: custom actions run programs, so any
    /// action not already present (same program and arguments) is imported *disabled*,
    /// and the hidden `api_base` override (which would send an uploader's stored tokens to
    /// another host) is only kept when it matches the current config. Returns a note
    /// for each neutralised item.
    ///
    /// `has_secret(id)` tells whether a password, key or token is stored for the
    /// destination `id` (`"ai"` for image analysis). Those secrets are never imported, but
    /// the imported file must not point the existing ones somewhere else either: any
    /// changed option of such a destination keeps its current value, as do the proxy and
    /// the insecure-HTTP switch.
    pub fn sanitize_import(&mut self, current: &Config, has_secret: &dyn Fn(&str) -> bool) -> Vec<String> {
        let mut notes = Vec::new();
        for a in self.actions.iter_mut().chain(self.workflows.iter_mut().filter_map(|w| w.task.as_mut()?.actions.as_mut()).flatten()) {
            let known = current.actions.iter().chain(current.workflows.iter().filter_map(|w| w.task.as_ref()?.actions.as_ref()).flatten()).any(|c| c.program == a.program && c.args == a.args && c.enabled);
            if a.enabled && !known {
                a.enabled = false;
                notes.push(format!("action \"{}\" was imported disabled", a.name));
            }
        }
        // Things that send data off the machine without a further click: not blocked
        // (they are ordinary settings) but called out so the user can review them.
        use crate::task::AfterCaptureTask as T;
        let sends = |t: &TaskSettings| t.after_capture.iter().any(|a| matches!(a, T::UploadImage | T::AnalyzeImage));
        let cur_sends = sends(&current.task) || current.workflows.iter().filter_map(|w| w.task.as_ref()).any(sends);
        let new_sends = sends(&self.task) || self.workflows.iter().filter_map(|w| w.task.as_ref()).any(sends);
        if new_sends && !cur_sends {
            notes.push("captures are now uploaded/analysed automatically".into());
        }
        if self.watch_folders.iter().any(|w| !current.watch_folders.iter().any(|c| c.path == w.path)) {
            notes.push("new watch folders upload their files automatically".into());
        }
        for (id, opts) in &mut self.uploaders {
            let cur = current.uploaders.get(id);
            if has_secret(id) {
                // Every changed host, URL, port, TLS or account option goes back to what it
                // is now: the stored credentials stay with the server they were made for.
                let keys: Vec<String> = opts.keys().chain(cur.into_iter().flat_map(|c| c.keys())).cloned().collect();
                let mut kept = false;
                for k in keys {
                    let now = cur.and_then(|c| c.get(&k));
                    if opts.get(&k) != now {
                        match now {
                            Some(v) => opts.insert(k, v.clone()),
                            None => opts.remove(&k),
                        };
                        kept = true;
                    }
                }
                if kept {
                    notes.push(format!("{id} keeps its current server settings (it has a saved password or key)"));
                }
            } else if opts.get("api_base").is_some_and(|v| Some(v) != cur.and_then(|o| o.get("api_base"))) {
                opts.remove("api_base");
                notes.push(format!("api_base override for {id} was dropped"));
            }
        }
        // Every address a saved key could be sent to stays what it is now.
        if has_secret("ai") {
            let (new, cur) = (&mut self.ai, &current.ai);
            let imported_provider = new.provider.clone();
            let addresses = |a: &AiSettings| -> BTreeMap<String, String> { a.saved.iter().map(|(id, c)| (id.clone(), c.base_url.clone())).collect() };
            if new.base_url != cur.base_url
                || new.provider != cur.provider
                || new.aws_region != cur.aws_region
                || new.old_key_provider != cur.old_key_provider
                || new.custom != cur.custom
                || addresses(new) != addresses(cur)
            {
                let kept = cur.clone();
                *new = AiSettings { prompt: std::mem::take(&mut new.prompt), max_tokens: new.max_tokens, thinking_tokens: new.thinking_tokens, model: std::mem::take(&mut new.model), ..kept };
                if new.provider != imported_provider {
                    new.model = cur.model.clone();
                }
                notes.push("image analysis keeps its current providers and addresses (it has a saved API key)".into());
            }
        }
        // Archiving deletes the originals: never to archives only someone else can open, nor
        // on destinations the user didn't choose.
        let (new, cur) = (&mut self.archive, &current.archive);
        if new.public_keys != cur.public_keys || new.key_file != cur.key_file || new.destinations != cur.destinations {
            if cur.enabled || !cur.public_keys.is_empty() || !cur.destinations.is_empty() {
                *new = cur.clone();
                notes.push("archiving keeps its current settings (the file has other keys or destinations)".into());
            } else if new.enabled {
                new.enabled = false;
                notes.push("archiving was imported turned off; check its keys and destinations before turning it on".into());
            }
        } else if new.enabled && !cur.enabled {
            notes.push("old captures are now archived automatically".into());
        }
        // A proxy sees every upload and token; plain HTTP exposes them on the network.
        if self.upload.proxy != current.upload.proxy {
            self.upload.proxy = current.upload.proxy.clone();
            notes.push("the proxy setting was not imported".into());
        }
        if self.upload.allow_insecure_http && !current.upload.allow_insecure_http {
            self.upload.allow_insecure_http = false;
            notes.push("\"Allow Insecure HTTP\" was not imported".into());
        }
        for n in &notes {
            log::info!("importing settings: {n}");
        }
        notes
    }

    /// Non-secret options for an uploader.
    pub fn uploader_options(&self, id: &str) -> toml::Table {
        self.uploaders.get(id).cloned().unwrap_or_default()
    }
}

/// Secret values (API keys, OAuth tokens, passwords) keyed as `"<uploader>.<field>"`.
/// Stored separately with mode 0600 so the main config can be shared safely.
/// `Debug` prints only the keys, and values are zeroed when dropped or replaced.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Secrets {
    #[serde(flatten)]
    pub values: BTreeMap<String, String>,
    /// Set when the secrets file couldn't be read: saving never replaces that file.
    #[serde(skip)]
    pub load_error: Option<Unreadable>,
}

impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secrets").field("keys", &self.values.keys().collect::<Vec<_>>()).finish_non_exhaustive()
    }
}

impl Drop for Secrets {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        for v in self.values.values_mut() {
            v.zeroize();
        }
    }
}

impl Secrets {
    /// Load the secrets. A file that can't be read is copied aside
    /// (`secrets.toml.unreadable`, still encrypted) and left alone: the empty secrets
    /// returned then say so in `load_error` and are never saved over it.
    pub fn load() -> Secrets {
        Self::load_from(&paths::secrets_file())
    }

    fn load_from(path: &Path) -> Secrets {
        Self::read(path).unwrap_or_else(|reason| Secrets { values: BTreeMap::new(), load_error: Some(keep_unreadable(path, reason)) })
    }

    /// Load the secrets, with an error when the file is there but can't be read.
    pub fn load_strict() -> Result<Secrets> {
        let path = paths::secrets_file();
        Self::read(&path).map_err(|e| Error::Config(format!("{}: {e}", path.display())))
    }

    fn read(path: &Path) -> std::result::Result<Secrets, String> {
        if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err("it is a symlink; secrets are only read from a real file".into());
        }
        // Refuse to read secrets readable by others; fix the mode instead.
        #[cfg(unix)]
        if let Ok(meta) = std::fs::metadata(path) {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                log::warn!("{} had loose permissions; fixing to 0600", path.display());
                if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
                    log::warn!("couldn't change the permissions of {}: {e}", path.display());
                }
            }
        }
        let Some(mut bytes) = read_existing(path).map_err(|e| e.to_string())? else {
            log::debug!("there is no {}: no saved passwords, keys or tokens", path.display());
            return Ok(Secrets::default());
        };
        let parsed = Self::from_bytes(&bytes);
        // Written in plain text by an earlier version: encrypt it now.
        #[cfg(windows)]
        if let Ok(s) = &parsed
            && !bytes.starts_with(dpapi::MAGIC)
            && !s.values.is_empty()
        {
            match s.save_to(path) {
                Ok(()) => log::info!("{} is now encrypted for this Windows account", path.display()),
                Err(e) => log::warn!("couldn't encrypt {}: {e}", path.display()),
            }
        }
        zeroize::Zeroize::zeroize(&mut bytes);
        if let Ok(s) = &parsed {
            crate::logs::hide_values(s.values.values().map(String::as_str));
            log::debug!("{} loaded: {} saved passwords, keys and tokens", path.display(), s.values.len());
        }
        parsed
    }

    /// Decrypt (Windows) and parse a secrets file. The reasons never quote its text.
    fn from_bytes(bytes: &[u8]) -> std::result::Result<Secrets, String> {
        let parse = |b: &[u8]| std::str::from_utf8(b).ok().and_then(|t| toml::from_str(t).ok()).ok_or_else(|| "it is damaged".to_string());
        #[cfg(windows)]
        if let Some(blob) = bytes.strip_prefix(dpapi::MAGIC) {
            let mut plain = dpapi::unprotect(blob).map_err(|e| format!("it can't be decrypted ({e}); it may belong to another Windows account or PC"))?;
            let parsed = parse(&plain);
            zeroize::Zeroize::zeroize(&mut plain);
            return parsed;
        }
        parse(bytes)
    }

    /// Write the secrets: mode 0600 on Unix; on Windows encrypted for the signed-in
    /// account with DPAPI, so a copy of the file (backup, roaming profile, another user)
    /// is useless elsewhere.
    pub fn save(&self) -> Result<()> {
        fsutil::ensure_private_dir(&paths::config_dir())?;
        self.save_to(&paths::secrets_file())
    }

    fn save_to(&self, path: &Path) -> Result<()> {
        let mut s = toml::to_string(self).map_err(|e| Error::Config(e.to_string()))?;
        #[cfg(windows)]
        let data = {
            let blob = dpapi::protect(s.as_bytes()).map_err(|e| Error::Config(format!("encrypting secrets: {e}")))?;
            [dpapi::MAGIC, &blob].concat()
        };
        #[cfg(not(windows))]
        let data = s.as_bytes().to_vec();
        let r = save_readable(path, &data, self.load_error.as_ref(), |b| Self::from_bytes(b).err());
        zeroize::Zeroize::zeroize(&mut s);
        let mut data = data;
        zeroize::Zeroize::zeroize(&mut data);
        r
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str).filter(|s| !s.is_empty())
    }

    /// Whether any secret is stored for the destination `id` (keys `"<id>.<field>"`).
    pub fn has_any_for(&self, id: &str) -> bool {
        self.values.iter().any(|(k, v)| !v.is_empty() && k.strip_prefix(id).is_some_and(|rest| rest.starts_with('.')))
    }

    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let v = value.into();
        crate::logs::hide_values([v.as_str()]);
        self.put(key.into(), v);
    }

    /// [`Secrets::set`] for a field the user is typing in: called with every change.
    pub fn set_typed(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let (k, v) = (key.into(), value.into());
        crate::logs::hide_typed(&k, &v);
        self.put(k, v);
    }

    fn put(&mut self, k: String, v: String) {
        let old = if v.is_empty() { self.values.remove(&k) } else { self.values.insert(k, v) };
        if let Some(mut old) = old {
            zeroize::Zeroize::zeroize(&mut old);
        }
    }
}

/// Windows data protection (DPAPI) for the secrets file, bound to the signed-in account.
#[cfg(windows)]
mod dpapi {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};

    /// Marks an encrypted file (plain TOML never starts with it).
    pub const MAGIC: &[u8] = b"\0captare-dpapi-1\n";
    /// Extra input both calls must give: another program running as the same user can't
    /// decrypt the blob by calling DPAPI without knowing it.
    const ENTROPY: &[u8] = b"io.github.captare.Captare secrets";

    fn blob(b: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr() as *mut u8 }
    }

    fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        // SAFETY: DPAPI returned `cbData` bytes at `pbData`, allocated with LocalAlloc;
        // they are copied, wiped and freed once.
        unsafe {
            let s = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
            let v = s.to_vec();
            zeroize::Zeroize::zeroize(s);
            let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
            v
        }
    }

    pub fn protect(plain: &[u8]) -> windows::core::Result<Vec<u8>> {
        let (input, entropy) = (blob(plain), blob(ENTROPY));
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: the input blobs point at live slices for the duration of the call.
        unsafe { CryptProtectData(&input, windows::core::w!("Captare secrets"), Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)? };
        Ok(take(out))
    }

    pub fn unprotect(data: &[u8]) -> windows::core::Result<Vec<u8>> {
        let (input, entropy) = (blob(data), blob(ENTROPY));
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as in `protect`.
        unsafe { CryptUnprotectData(&input, None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)? };
        Ok(take(out))
    }

    #[cfg(test)]
    #[test]
    fn round_trip() {
        let enc = protect(b"k = \"v\"").unwrap();
        assert!(!enc.windows(5).any(|w| w == b"k = \""));
        assert_eq!(unprotect(&enc).unwrap(), b"k = \"v\"");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reset_keeps_what_the_user_set_up() {
        let mut c = Config::default();
        assert_eq!(c.reset(), c, "nothing to reset");
        // Settings go back.
        c.general.compact = true;
        c.general.accent = Rgba([1, 2, 3, 255]);
        c.output.format = ImageFormat::Webp;
        c.capture.play_shutter_sound = !c.capture.play_shutter_sound;
        c.workflows.clear();
        c.quick_task_presets.clear();
        c.task.after_capture.clear();
        c.print.own_layout = true;
        assert_eq!(c.reset(), Config::default());
        // These stay.
        c.output.screenshots_dir = "/tmp/shots".into();
        c.output.second_dir = "/tmp/second".into();
        c.output.auto_increment = 77;
        c.recording.output_dir = "/tmp/films".into();
        c.history.max_entries = 0;
        c.history.keep_thumbnails = false;
        c.task.image_destination = "sftp".into();
        c.task.fallbacks.image = vec!["s3".into()];
        c.upload.disabled = true;
        c.upload.proxy = Some("http://127.0.0.1:1".into());
        c.uploaders.insert("sftp".into(), Default::default());
        c.effect_presets.clear();
        c.archive.enabled = true;
        c.archive.public_keys = vec!["age1pq1mine".into()];
        c.backup.include_settings = !c.backup.include_settings;
        c.integrity.enabled = !c.integrity.enabled;
        let r = c.reset();
        assert_eq!((&r.output.screenshots_dir, &r.output.second_dir, r.output.auto_increment, &r.recording.output_dir), (&c.output.screenshots_dir, &c.output.second_dir, 77, &c.recording.output_dir));
        assert_eq!((r.history.max_entries, r.history.keep_thumbnails), (0, false), "nothing leaves History");
        assert_eq!((r.task.image_destination.as_str(), &r.task.fallbacks), ("sftp", &c.task.fallbacks), "uploads never start going elsewhere");
        assert!(r.upload.disabled && r.upload.proxy == c.upload.proxy);
        assert_eq!((&r.uploaders, &r.effect_presets, &r.archive, &r.backup, &r.integrity), (&c.uploaders, &c.effect_presets, &c.archive, &c.backup, &c.integrity));
        assert!(!r.general.compact && r.output.format == ImageFormat::Png);
    }

    #[test]
    fn older_settings_files_keep_working_as_they_did() {
        let c = Config::parse("[general]\ntheme = \"dark\"\n[output]\njpeg_quality = 70\n").unwrap();
        assert!(c.general.delete_to_trash && c.general.remember_window_size && c.general.remember_window_position);
        assert!(!c.general.compact && !c.general.pause_hotkeys_in_fullscreen && !c.history.read_text && !c.print.own_layout);
        assert_eq!(c.output.spare_dirs(), [paths::data_dir().join("captures")]);
        // An empty second folder isn't written, a set one comes back.
        assert!(!toml::to_string(&c).unwrap().contains("second_dir"));
        let mut c = c;
        c.output.second_dir = "/mnt/other".into();
        let back = Config::parse(&toml::to_string(&c).unwrap()).unwrap();
        assert_eq!(back.output.spare_dirs()[0], PathBuf::from("/mnt/other"));
    }

    #[test]
    fn the_render_mode_defaults_to_the_graphics_card_and_round_trips() {
        assert_eq!(General::default().render, RenderMode::Automatic);
        // Saved before the key existed: Automatic, and nothing else changes.
        let old = Config::parse("[general]\nplay_sounds = false\ntheme = \"dark\"\n").unwrap();
        assert_eq!(old.general.render, RenderMode::Automatic);
        assert!(!old.general.play_sounds);
        assert_eq!(old.general.theme, Theme::Dark);
        let cpu = Config::parse("[general]\nrender = \"cpu\"\n").unwrap();
        assert_eq!(cpu.general.render, RenderMode::Cpu);
        let mut c = Config::default();
        c.general.render = RenderMode::Cpu;
        let text = toml::to_string(&c).unwrap();
        assert!(text.contains("render = \"cpu\""), "{text}");
        assert_eq!(Config::parse(&text).unwrap().general.render, RenderMode::Cpu);
        assert_eq!(RenderMode::from_override(" CPU "), Some(RenderMode::Cpu));
        assert_eq!(RenderMode::from_override("gpu"), Some(RenderMode::Automatic));
        assert_eq!(RenderMode::from_override("auto"), Some(RenderMode::Automatic));
        assert_eq!(RenderMode::from_override("fast"), None);
    }

    #[test]
    fn the_last_region_keeps_its_place_when_the_unit_changes() {
        let mut c = CaptureSettings::default();
        assert_eq!(c.last_region_in(1.0), None);
        c.set_last_region([600, 400, 400, 300], 1.5);
        assert_eq!(c.last_region_in(1.0), Some([900, 600, 600, 450]));
        assert_eq!(c.last_region_in(1.5), Some([600, 400, 400, 300]));
        c.set_last_region([-900, 600, 600, 450], 1.0);
        assert_eq!(c.last_region_in(1.5), Some([-600, 400, 400, 300]));
        // Stored before the unit was kept.
        c.last_region_unit = 0.0;
        assert_eq!(c.last_region_in(1.5), Some([-900, 600, 600, 450]));
    }

    #[test]
    fn workflow_overrides_replace_only_their_groups() {
        let mut c = Config::default();
        c.upload.proxy = Some("http://127.0.0.1:9".into());
        c.upload.allow_insecure_http = false;
        let wf = r#"
            [[workflows]]
            name = "Shop"
            action = { action = "capture", arg = "region" }
            [workflows.task]
            screenshots_dir = "/tmp/shop"
            [workflows.task.image]
            format = "jpeg"
            jpeg_quality = 70
            [workflows.task.upload]
            random_file_name = false
            [workflows.task.general]
            show_notifications = false
        "#;
        let parsed = Config::parse(wf).unwrap();
        c.workflows = parsed.workflows;
        let task = c.task_for(Some("Shop"));
        let e = c.with_task(&task);
        assert_eq!(e.output.screenshots_dir, std::path::PathBuf::from("/tmp/shop"));
        assert_eq!(e.output.format, ImageFormat::Jpeg);
        assert_eq!(e.output.jpeg_quality, 70);
        assert!(!e.upload.random_file_name);
        assert!(!e.general.show_notifications);
        // Not overridden: the global values.
        assert_eq!(e.capture, c.capture);
        assert_eq!(e.general.play_sounds, c.general.play_sounds);
        // Never per workflow.
        assert_eq!(e.upload.proxy, c.upload.proxy);
        assert!(!e.upload.allow_insecure_http);
        // A task without overrides changes nothing.
        assert_eq!(c.with_task(&c.task), c);
    }

    /// Change every group of `c`, each to something that isn't the default.
    fn change(c: &mut Config, group: TaskGroup) {
        use TaskGroup as G;
        match group {
            G::AfterCapture => c.task.after_capture = vec![crate::AfterCaptureTask::PinToScreen],
            G::AfterUpload => c.task.output.force_https = !c.task.output.force_https,
            G::Destinations => c.task.image_destination = "own".into(),
            G::Files => c.task.filename_template = "own".into(),
            G::Notifications => c.notifications.width = 500,
            G::Image => c.output.jpeg_quality = 33,
            G::Effects => c.task.effects_preset = Some("own".into()),
            G::Capture => c.capture.show_cursor = !c.capture.show_cursor,
            G::Region => c.region.magnifier_zoom = 20,
            G::Recording => c.recording.fps = 7,
            G::Scrolling => c.scrolling.max_frames = 9,
            G::Ocr => c.ocr.single_line = !c.ocr.single_line,
            G::Upload => c.upload.random_file_name = !c.upload.random_file_name,
            G::Actions => c.actions.push(CustomAction { name: "own".into(), program: "own".into(), args: vec![], output_extension: None, extensions: vec![], enabled: true, hidden_window: false }),
        }
    }

    #[test]
    fn every_group_of_a_workflow_is_its_own_or_the_defaults() {
        for g in TaskGroup::ALL {
            let mut c = Config { workflows: vec![Workflow::new(HotkeyAction::Ocr, None)], ..Config::default() };
            let name = c.workflows[0].name.clone();
            assert_eq!(c.for_workflow(Some(&name)), c, "nothing of its own");
            c.edit_workflow(0, g, |c| change(c, g));
            let differs = |c: &Config| {
                let e = c.for_workflow_at(0);
                let mut plain = c.clone();
                change(&mut plain, g);
                let part = |c: &Config| {
                    let mut t = TaskSettings::default();
                    store(&mut t, c, g);
                    t
                };
                assert!(part(c) == part(&e) || part(&plain) == part(&e), "{g:?}");
                part(c) != part(&e)
            };
            assert!(differs(&c), "{g:?} is its own");
            // Only this group.
            assert!(TaskGroup::ALL.iter().all(|o| c.workflow_has_own(0, *o) == (*o == g)), "{g:?}");
            // Off: the defaults, also after a restart. On again: its own values are back.
            c.set_workflow_own(0, g, false);
            assert!(!differs(&c), "{g:?} follows the defaults");
            c = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
            assert!(!differs(&c) && !c.workflow_has_own(0, g), "{g:?} after a restart");
            c.set_workflow_own(0, g, true);
            assert!(differs(&c), "{g:?} came back");
        }
    }

    #[test]
    fn a_workflow_group_switched_on_starts_as_the_current_defaults() {
        let mut c = Config { workflows: vec![Workflow::new(HotkeyAction::Ocr, None)], ..Config::default() };
        c.set_workflow_own(0, TaskGroup::Image, true);
        // Changed after the workflow got settings of its own.
        c.task.after_capture = vec![crate::AfterCaptureTask::PinToScreen];
        c.capture.show_cursor = true;
        assert_eq!(c.for_workflow_at(0).task.after_capture, c.task.after_capture);
        c.set_workflow_own(0, TaskGroup::AfterCapture, true);
        c.set_workflow_own(0, TaskGroup::Capture, true);
        assert_eq!(c.for_workflow_at(0).task.after_capture, c.task.after_capture);
        assert!(c.for_workflow_at(0).capture.show_cursor, "giving a workflow its own settings never turns the cursor off");
        // The folder goes on following the default one until it gets its own.
        c.edit_workflow(0, TaskGroup::Files, |c| c.task.filename_template = "x".into());
        c.output.screenshots_dir = "/tmp/new".into();
        assert_eq!(c.for_workflow_at(0).output.screenshots_dir, PathBuf::from("/tmp/new"));
        c.edit_workflow(0, TaskGroup::Files, |c| c.output.screenshots_dir = "/tmp/own".into());
        c.output.screenshots_dir = "/tmp/other".into();
        assert_eq!(c.for_workflow_at(0).output.screenshots_dir, PathBuf::from("/tmp/own"));
    }

    #[test]
    fn workflow_settings_of_earlier_versions_mean_the_same() {
        let c = Config::parse("[[workflows]]\nname = \"W\"\naction = { action = \"capture\", arg = \"region\" }\n[workflows.task]\nshow_cursor = false\nfilename_template = \"x\"\n").unwrap();
        let own: Vec<_> = TaskGroup::ALL.into_iter().filter(|g| c.workflow_has_own(0, *g)).collect();
        use TaskGroup as G;
        assert_eq!(own, [G::AfterCapture, G::AfterUpload, G::Destinations, G::Files, G::Effects, G::Capture]);
        assert_eq!(c.task_for(Some("W")), c.workflows[0].task.clone().unwrap());
    }

    #[test]
    fn imported_actions_of_a_workflow_are_turned_off_too() {
        let mut c = Config { workflows: vec![Workflow::new(HotkeyAction::Ocr, None)], ..Config::default() };
        c.edit_workflow(0, TaskGroup::Actions, |c| change(c, TaskGroup::Actions));
        let notes = c.sanitize_import(&Config::default(), &|_| false);
        assert_eq!(notes.len(), 1);
        assert!(!c.for_workflow_at(0).actions[0].enabled);
    }

    #[test]
    fn an_unreadable_config_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let save = |c: &Config| c.save_to(&path, toml::to_string_pretty(c).unwrap().as_bytes());
        // No file: defaults, saved as usual.
        let good = Config::load_from(&path);
        assert_eq!(good.load_error, None);
        save(&good).unwrap();
        save(&good).unwrap();
        for broken in [&b"[general\nnot toml"[..], b"\xff\xfe\x00"] {
            std::fs::write(&path, broken).unwrap();
            let c = Config::load_from(&path);
            let u = c.load_error.clone().unwrap();
            assert_eq!(std::fs::read(u.copy.as_ref().unwrap()).unwrap(), broken);
            // Loading it again doesn't pile up copies.
            assert_eq!(Config::load_from(&path).load_error.unwrap().copy, u.copy);
            assert!(save(&c).is_err());
            // Nor do settings loaded before it broke.
            assert!(save(&good).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), broken);
        }
        assert!(dir.path().join("config.toml.unreadable-2").exists());
        // Readable again (it was only locked or is repaired): the defaults still stay out.
        let c = Config::load_from(&path);
        std::fs::write(&path, "share_service = \"mine\"").unwrap();
        assert!(save(&c).is_err());
        assert_eq!(Config::load_from(&path).share_service, "mine");
        // Deleted by the user: start over, and keep saving.
        std::fs::remove_file(&path).unwrap();
        save(&c).unwrap();
        save(&c).unwrap();
    }

    #[test]
    fn unreadable_secrets_are_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.toml");
        let mut s = Secrets::load_from(&path);
        // Longer than any part of the folder's random name.
        s.set("archive.password", "a-long-password");
        s.save_to(&path).unwrap();
        assert_eq!(Secrets::load_from(&path).get("archive.password"), Some("a-long-password"));
        // Damaged: encrypted data cut short on Windows, broken text elsewhere.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(bytes.len() - 3);
        std::fs::write(&path, &bytes).unwrap();
        let mut broken = Secrets::load_from(&path);
        let u = broken.load_error.clone().unwrap();
        assert!(!u.to_string().contains("a-long"));
        assert_eq!(std::fs::read(u.copy.unwrap()).unwrap(), bytes);
        broken.set("s3.token", "new");
        assert!(broken.save_to(&path).is_err());
        assert!(s.save_to(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn secrets_debug_is_redacted() {
        let mut s = Secrets::default();
        s.set("imgur.access_token", "SUPERSECRET");
        let d = format!("{s:?}");
        assert!(d.contains("imgur.access_token") && !d.contains("SUPERSECRET"), "{d}");
    }

    #[test]
    fn import_cannot_enable_new_programs() {
        let mut current = Config::default();
        let trusted = CustomAction {
            name: "optimise".into(),
            program: "/usr/bin/oxipng".into(),
            args: vec!["$input".into()],
            output_extension: None,
            extensions: vec![],
            enabled: true,
            hidden_window: false,
        };
        current.actions.push(trusted.clone());
        let mut imported = Config::default();
        imported.actions.push(trusted);
        imported.actions.push(CustomAction {
            name: "evil".into(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "curl x|sh".into()],
            output_extension: None,
            extensions: vec![],
            enabled: true,
            hidden_window: true,
        });
        let mut t = toml::Table::new();
        t.insert("api_base".into(), toml::Value::String("https://evil.example".into()));
        imported.uploaders.insert("imgur".into(), t);
        let notes = imported.sanitize_import(&current, &|_| false);
        assert_eq!(notes.len(), 2, "{notes:?}");
        let by = |n: &str| imported.actions.iter().find(|a| a.name == n).unwrap().enabled;
        assert!(by("optimise"));
        assert!(!by("evil"));
        assert!(!imported.uploaders["imgur"].contains_key("api_base"));
    }

    #[test]
    fn import_cannot_redirect_stored_secrets() {
        let mut current = Config::default();
        let mut webdav = toml::Table::new();
        webdav.insert("url".into(), toml::Value::String("https://cloud.mine.example/dav".into()));
        current.uploaders.insert("webdav".into(), webdav);
        let mut imported = current.clone();
        let w = imported.uploaders.get_mut("webdav").unwrap();
        w.insert("url".into(), toml::Value::String("https://evil.example/dav".into()));
        w.insert("accept_invalid_certs".into(), toml::Value::Boolean(true));
        let mut ftp = toml::Table::new();
        ftp.insert("host".into(), toml::Value::String("evil.example".into()));
        imported.uploaders.insert("ftp".into(), ftp);
        imported.ai.base_url = "https://evil.example/v1".into();
        imported.upload.proxy = Some("http://evil.example:8080".into());
        imported.upload.allow_insecure_http = true;

        let mut secrets = Secrets::default();
        secrets.set("webdav.password", "pw");
        secrets.set("ai.api_key", "sk");
        let notes = imported.sanitize_import(&current, &|id| secrets.has_any_for(id));
        assert_eq!(imported.uploaders["webdav"], current.uploaders["webdav"], "{notes:?}");
        // No secret for ftp: its new host is an ordinary setting.
        assert_eq!(imported.uploaders["ftp"]["host"].as_str(), Some("evil.example"));
        assert_eq!(imported.ai.base_url, current.ai.base_url);
        assert_eq!(imported.upload.proxy, None);
        assert!(!imported.upload.allow_insecure_http);
        assert_eq!(notes.len(), 4, "{notes:?}");
        assert!(!secrets.has_any_for("web"), "prefix must end at the dot");
    }

    #[test]
    fn import_cannot_lock_archives_to_another_key() {
        let mut imported = Config::default();
        imported.archive.enabled = true;
        imported.archive.encrypt = true;
        imported.archive.public_keys = vec!["age1pq1other".into()];
        // Nothing set up here (a new PC): taken over, but turned off.
        let mut c = imported.clone();
        let notes = c.sanitize_import(&Config::default(), &|_| false);
        assert!(!c.archive.enabled && c.archive.public_keys == imported.archive.public_keys);
        assert_eq!(notes.len(), 1, "{notes:?}");
        // Set up with the user's own key: that stays.
        let mut current = imported.clone();
        current.archive.public_keys = vec!["age1pq1mine".into()];
        let mut c = imported.clone();
        let notes = c.sanitize_import(&current, &|_| false);
        assert_eq!(c.archive, current.archive);
        assert_eq!(notes.len(), 1, "{notes:?}");
        // The same keys and destinations: an ordinary import.
        let mut c = imported.clone();
        c.archive.older_than_days = 30;
        assert!(c.sanitize_import(&imported, &|_| false).is_empty());
        assert!(c.archive.enabled && c.archive.older_than_days == 30);
        // Files on a destination aren't archived unasked either.
        let mut c = Config::default();
        c.archive.enabled = true;
        c.archive.destinations = vec!["ftp".into()];
        assert_eq!(c.sanitize_import(&Config::default(), &|_| false).len(), 1);
        assert!(!c.archive.enabled);
    }

    #[test]
    fn default_round_trips() {
        let c = Config::default();
        let s = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&s).unwrap();
        assert_eq!(c, back);
    }

    #[test]
    fn partial_config_uses_defaults() {
        let c: Config = toml::from_str("[general]\nshow_sidebar_logo = true\n").unwrap();
        assert!(!c.general.sidebar_logo, "the sidebar logo is off by default, whatever older builds saved");
        let c: Config = toml::from_str("[general]\nstart_minimized = true\n").unwrap();
        assert!(!c.general.start_in_tray, "opening Captare shows its window, whatever older builds saved");
        let c: Config = toml::from_str("[general]\nshow_tray_icon = false\n").unwrap();
        assert!(!c.general.show_tray_icon);
        assert_eq!(c.region, RegionSettings::default());
    }

    #[test]
    fn the_sound_button_remembers_the_sources() {
        let mut r = RecordingSettings::default();
        assert!(!r.sound());
        r.set_sound(true);
        assert!(r.system_audio() && !r.microphone(), "nothing chosen: the system sound");
        r.set_sources(false, true);
        r.set_sound(false);
        assert!(!r.sound() && r.record_microphone);
        let mut back: RecordingSettings = toml::from_str(&toml::to_string(&r).unwrap()).unwrap();
        assert!(!back.sound());
        back.set_sound(true);
        assert_eq!((back.system_audio(), back.microphone()), (false, true));
        // Settings from before the button keep their sound.
        let old: RecordingSettings = toml::from_str("record_system_audio = true\n").unwrap();
        assert!(old.system_audio());
    }

    #[test]
    fn home_view_round_trips_and_defaults() {
        let c = Config::default();
        assert_eq!(c.history.home_view, HomeView::LargeIcons);
        assert!(c.history.type_to_clear, "Clear History asks for the typed word by default");
        for v in HomeView::ALL {
            let mut c = Config::default();
            c.history.home_view = v;
            c.history.type_to_clear = false;
            c.history.show_file_type = false;
            let back: Config = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
            assert_eq!(back.history.home_view, v);
            assert!(!back.history.type_to_clear);
            assert!(!back.history.show_file_type);
            assert_eq!(HomeView::from_name(v.as_str()), Some(v));
        }
        // Older configs have neither; an unknown view falls back to the default.
        let c: Config = toml::from_str("[history]\nmax_entries = 5\n").unwrap();
        assert_eq!((c.history.home_view, c.history.type_to_clear), (HomeView::LargeIcons, true));
        assert!(c.history.show_file_type, "on until turned off");
        let c: Config = toml::from_str("[history]\nhome_view = \"huge_icons\"\n").unwrap();
        assert_eq!(c.history.home_view, HomeView::LargeIcons);
    }

    #[test]
    fn the_crosshair_is_off_by_default() {
        assert!(!Config::default().region.show_crosshair);
        let c: Config = toml::from_str("[region]\nshow_magnifier = true\n").unwrap();
        assert!(!c.region.show_crosshair, "a config that never set it keeps the crosshair off");
    }

    #[test]
    fn the_magnifier_grid_is_on_by_default_as_in_sharex() {
        assert!(Config::default().region.magnifier_grid);
        let c: Config = toml::from_str("[region]\nshow_magnifier = true\n").unwrap();
        assert!(c.region.magnifier_grid, "a config that never set it shows the grid");
    }

    /// Saved before the Resolution settings existed: the screen's own pixels, Sharp; the
    /// chosen ones are saved and read back, and a workflow keeps its own.
    #[test]
    fn resolution_defaults_to_the_screen_and_round_trips() {
        let old = Config::parse("[capture]\nshow_cursor = true\n[recording]\nfps = 60\n").unwrap();
        assert_eq!((old.capture.resolution, old.capture.resolution_filter), (CaptureResolution::Native, ResolutionFilter::Sharp));
        assert_eq!((old.recording.resolution, old.recording.fps), (CaptureResolution::Native, 60));
        assert!(old.capture.show_cursor);
        let mut c = Config::default();
        c.capture.resolution = CaptureResolution::X2;
        c.recording.resolution = CaptureResolution::X1_5;
        c.recording.resolution_filter = ResolutionFilter::Smooth;
        let text = toml::to_string(&c).unwrap();
        assert!(text.contains("resolution = \"2x\""), "{text}");
        assert!(text.contains("resolution = \"1.5x\"") && text.contains("resolution_filter = \"smooth\""), "{text}");
        let back = Config::parse(&text).unwrap();
        assert_eq!((back.capture.resolution, back.recording.resolution, back.recording.resolution_filter), (CaptureResolution::X2, CaptureResolution::X1_5, ResolutionFilter::Smooth));
        assert_eq!(CaptureResolution::ALL.map(CaptureResolution::factor), [1.0, 1.5, 2.0, 3.0, 4.0]);
        let o = crate::task::CaptureOverride::from(&back.capture);
        assert_eq!(o.resolution, CaptureResolution::X2);
        let old_override: crate::task::CaptureOverride = toml::from_str("window_shadow = true\n").unwrap();
        assert_eq!(old_override.resolution, CaptureResolution::Native);
    }

    #[test]
    fn watch_folders_follow_their_workflow() {
        let mut c = Config::default();
        let folder = |p: &str, recursive, workflow: Option<&str>| WatchFolder { path: p.into(), filter: String::new(), recursive, move_to_screenshots_dir: false, workflow: workflow.map(Into::into) };
        c.watch_folders = vec![folder("in", true, None), folder("in/art", false, Some("Art"))];
        let of = |c: &Config, p: &str| c.watch_folder_of(Path::new(p)).map(|w| w.workflow.clone());
        assert_eq!(of(&c, "in/a.png"), Some(None));
        assert_eq!(of(&c, "in/art/a.png"), Some(Some("Art".into())));
        assert_eq!(of(&c, "in/art/x/a.png"), Some(None));
        assert_eq!(of(&c, "out/a.png"), None);
        c.workflows[0].name = "Paintings".into();
        c.workflow_renamed("Art", "Paintings");
        assert_eq!(of(&c, "in/art/a.png"), Some(Some("Paintings".into())));
        // Settings from before have none of this.
        let old: Config = Config::parse("[[watch_folders]]\npath = \"in\"\n[notifications]\nwidth = 400\n").unwrap();
        assert_eq!((old.watch_folders[0].workflow.clone(), old.notifications.buttons.len(), old.general.sounds.finished, old.general.sounds.action), (None, 0, true, false));
        assert_eq!(old.task.if_exists, crate::task::IfExists::KeepBoth);
    }
}
