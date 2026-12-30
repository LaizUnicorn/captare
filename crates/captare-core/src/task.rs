//! Task, workflow and hotkey action definitions (ShareX "tasks", "workflows" and
//! "hotkey settings").

use serde::{Deserialize, Serialize};

/// What kind of capture a task performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureKind {
    /// Interactive region selection (rectangle, with window snapping).
    Region,
    /// Interactive freehand / polygon region.
    RegionFreehand,
    /// Interactive elliptical region.
    RegionEllipse,
    /// Region selected over the live (not frozen) desktop.
    RegionTransparent,
    /// Re-capture the last selected region.
    LastRegion,
    /// A fixed region from settings.
    CustomRegion,
    /// All monitors.
    Fullscreen,
    /// Monitor under the cursor.
    ActiveMonitor,
    /// A specific monitor by index.
    Monitor(u32),
    /// Focused window.
    ActiveWindow,
    /// Pick a window interactively.
    WindowPick,
    /// The window whose title or program contains the text set for it.
    CustomWindow,
}

/// Everything a hotkey / tray entry / CLI command can trigger. Mirrors ShareX's
/// `HotkeyType` list, minus Windows-only items.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "action", content = "arg")]
pub enum HotkeyAction {
    // ---- Capture
    Capture(CaptureKind),
    /// Capture every N seconds until stopped.
    StartAutoCapture,
    StopAutoCapture,
    AutoCapture,
    /// Scrolling capture (stitch frames while the user scrolls).
    ScrollingCapture,
    /// Capture text with OCR from a region.
    Ocr,
    // ---- Recording
    ScreenRecord,
    ScreenRecordGif,
    ScreenRecordActiveWindow,
    ScreenRecordFullscreen,
    StopRecording,
    ScreenRecordCustomRegion,
    ScreenRecordGifCustomRegion,
    ScreenRecordGifActiveWindow,
    StartScreenRecordLastRegion,
    AbortRecording,
    /// Pause the recording, or resume it when paused.
    PauseRecording,
    ScreenRecordGifLastRegion,
    /// Record only the sound.
    RecordAudio,
    /// Throw the recording away and start again with the same area.
    RestartRecording,
    // ---- Upload
    UploadFile,
    UploadFolder,
    UploadClipboardWithViewer,
    StopUploads,
    UploadClipboard,
    UploadText,
    UploadUrl,
    DragDropUpload,
    ShortenUrl,
    // ---- Tools
    ColorPicker,
    ScreenColorPicker,
    Ruler,
    PinToScreen,
    PinToScreenFromFile,
    PinToScreenCloseAll,
    MouseHighlighter,
    ClassicRuler,
    PinToScreenFromClipboard,
    ImageEditor,
    ImageEffects,
    ImageViewer,
    ImageCombiner,
    ImageSplitter,
    ImageResizer,
    ImageConverter,
    ImageWatermark,
    ImageBeautifier,
    ImageComparer,
    IconConverter,
    ImageMetadata,
    StripMetadata,
    BackgroundRemover,
    PhotoEditor,
    PixelEditor,
    AnimatedGifTrimmer,
    VideoPlayer,
    AnalyzeImage,
    RemoteStorageBrowser,
    BorderlessWindow,
    InspectWindow,
    AnimatedGifMaker,
    ImageThumbnailer,
    VideoConverter,
    VideoThumbnailer,
    QrCode,
    QrCodeScanRegion,
    QrCodeScanScreen,
    HashChecker,
    DirectoryIndexer,
    MonitorTest,
    NetworkMonitor,
    VideoTrimmer,
    ClipboardViewer,
    // ---- Application
    OpenMainWindow,
    OpenHistory,
    /// Kept so shortcuts and workflows saved before Image History was merged into
    /// History still work; opens History. Not offered anywhere.
    OpenImageHistory,
    OpenScreenshotsFolder,
    OpenSettings,
    /// Show or close the bar of actions that stays on the screen.
    ActionsToolbar,
    /// Open the tray icon's menu at the pointer, or close it.
    ToggleTrayMenu,
    /// Between the light and the dark theme.
    ToggleTheme,
    /// Take the border off the window in front, or put it back.
    ActiveWindowBorderless,
    /// Keep the window in front above the others, or stop that.
    ActiveWindowOnTop,
    ToggleHotkeys,
    RunWorkflow(String),
    Exit,
}

impl HotkeyAction {
    /// Whether the action sends something to an upload destination or URL shortener
    /// (off while "Disable Uploads" is on). Stopping uploads is not one.
    pub fn uploads(&self) -> bool {
        use HotkeyAction as A;
        matches!(self, A::UploadFile | A::UploadFolder | A::UploadClipboardWithViewer | A::UploadClipboard | A::UploadText | A::UploadUrl | A::DragDropUpload | A::ShortenUrl | A::AnalyzeImage)
    }

    /// Stable command-line / D-Bus name for the action.
    pub fn id(&self) -> String {
        match self {
            HotkeyAction::Capture(k) => match k {
                CaptureKind::Region => "region".into(),
                CaptureKind::RegionFreehand => "region-freehand".into(),
                CaptureKind::RegionTransparent => "region-transparent".into(),
                CaptureKind::RegionEllipse => "region-ellipse".into(),
                CaptureKind::CustomWindow => "custom-window".into(),
                CaptureKind::LastRegion => "last-region".into(),
                CaptureKind::CustomRegion => "custom-region".into(),
                CaptureKind::Fullscreen => "fullscreen".into(),
                CaptureKind::ActiveMonitor => "active-monitor".into(),
                CaptureKind::Monitor(i) => format!("monitor-{i}"),
                CaptureKind::ActiveWindow => "active-window".into(),
                CaptureKind::WindowPick => "window".into(),
            },
            HotkeyAction::RunWorkflow(name) => format!("workflow:{name}"),
            other => {
                // Serialize the unit variant name and convert snake_case to kebab-case.
                let v = serde_json::to_value(other).unwrap_or_default();
                v.get("action")
                    .and_then(|a| a.as_str())
                    .unwrap_or("unknown")
                    .replace('_', "-")
            }
        }
    }

    /// Parse an id produced by [`HotkeyAction::id`].
    pub fn from_id(id: &str) -> Option<Self> {
        let cap = |k| Some(HotkeyAction::Capture(k));
        match id {
            "region" => return cap(CaptureKind::Region),
            "region-freehand" => return cap(CaptureKind::RegionFreehand),
            "region-transparent" => return cap(CaptureKind::RegionTransparent),
            "region-ellipse" => return cap(CaptureKind::RegionEllipse),
            "custom-window" => return cap(CaptureKind::CustomWindow),
            "last-region" => return cap(CaptureKind::LastRegion),
            "custom-region" => return cap(CaptureKind::CustomRegion),
            "fullscreen" => return cap(CaptureKind::Fullscreen),
            "active-monitor" => return cap(CaptureKind::ActiveMonitor),
            "active-window" => return cap(CaptureKind::ActiveWindow),
            "window" => return cap(CaptureKind::WindowPick),
            _ => {}
        }
        if let Some(i) = id.strip_prefix("monitor-").and_then(|n| n.parse().ok()) {
            return Some(HotkeyAction::Capture(CaptureKind::Monitor(i)));
        }
        if let Some(name) = id.strip_prefix("workflow:") {
            return Some(HotkeyAction::RunWorkflow(name.to_string()));
        }
        let v = serde_json::json!({ "action": id.replace('-', "_") });
        serde_json::from_value(v).ok()
    }

    /// Human readable label (English; the GUI translates [`Self::label_parts`]).
    pub fn label(&self) -> String {
        let (template, n, name) = self.label_parts();
        template.replace("{n}", &n.to_string()).replace("{name}", name)
    }

    /// The label as a template with `{n}` (monitor number) and `{name}` (workflow name)
    /// placeholders, plus their values.
    pub fn label_parts(&self) -> (&'static str, u32, &str) {
        use HotkeyAction::*;
        let template = match self {
            Capture(k) => match k {
                CaptureKind::Region => "Capture Region",
                CaptureKind::RegionFreehand => "Capture Freehand Region",
                CaptureKind::RegionTransparent => "Capture Region (Transparent)",
                CaptureKind::RegionEllipse => "Capture Ellipse Region",
                CaptureKind::CustomWindow => "Capture Window by Title",
                CaptureKind::LastRegion => "Capture Last Region",
                CaptureKind::CustomRegion => "Capture Custom Region",
                CaptureKind::Fullscreen => "Capture Entire Screen",
                CaptureKind::ActiveMonitor => "Capture Active Monitor",
                CaptureKind::Monitor(_) => "Capture Monitor {n}",
                CaptureKind::ActiveWindow => "Capture Active Window",
                CaptureKind::WindowPick => "Capture Window",
            },
            AutoCapture => "Auto Capture",
            StartAutoCapture => "Start Auto Capture",
            StopAutoCapture => "Stop Auto Capture",
            ScrollingCapture => "Scrolling Capture",
            Ocr => "Text Capture (OCR)",
            ScreenRecord => "Screen Recording",
            ScreenRecordGif => "Screen Recording (GIF)",
            ScreenRecordActiveWindow => "Record Active Window",
            ScreenRecordFullscreen => "Record Entire Screen",
            StopRecording => "Stop Recording",
            AbortRecording => "Abort Recording",
            ScreenRecordCustomRegion => "Record Custom Region",
            ScreenRecordGifCustomRegion => "Record Custom Region (GIF)",
            ScreenRecordGifActiveWindow => "Record Active Window (GIF)",
            StartScreenRecordLastRegion => "Record Last Region",
            PauseRecording => "Pause or Resume Recording",
            ScreenRecordGifLastRegion => "Record Last Region (GIF)",
            RecordAudio => "Record Audio Only",
            RestartRecording => "Restart Recording",
            UploadFile => "Upload File",
            UploadFolder => "Upload Folder",
            UploadClipboard => "Upload from Clipboard",
            UploadClipboardWithViewer => "Upload Clipboard (Preview First)",
            StopUploads => "Stop All Uploads",
            UploadText => "Upload Text",
            UploadUrl => "Upload from URL",
            DragDropUpload => "Drag and Drop Upload",
            ShortenUrl => "Shorten URL",
            ColorPicker => "Color Picker",
            ScreenColorPicker => "Screen Color Picker",
            Ruler => "Measure",
            PinToScreen => "Pin to Screen",
            PinToScreenFromClipboard => "Pin Clipboard Image",
            PinToScreenFromFile => "Pin Image File to Screen",
            PinToScreenCloseAll => "Close All Pinned Images",
            ClassicRuler => "Ruler",
            MouseHighlighter => "Mouse Highlighter",
            ImageEditor => "Image Editor",
            ImageEffects => "Image Effects",
            ImageViewer => "Image Viewer",
            ImageCombiner => "Image Combiner",
            ImageSplitter => "Image Splitter",
            ImageThumbnailer => "Image Thumbnailer",
            ImageResizer => "Image Resizer",
            ImageConverter => "Image Converter",
            ImageWatermark => "Image Watermark",
            ImageBeautifier => "Image Beautifier",
            ImageComparer => "Image Comparer",
            IconConverter => "Icon Converter",
            ImageMetadata => "Image Metadata",
            StripMetadata => "Strip Image Metadata",
            AnimatedGifMaker => "Animated GIF Maker",
            BackgroundRemover => "Background Remover",
            PhotoEditor => "Photo Editor",
            PixelEditor => "Pixel Editor",
            AnimatedGifTrimmer => "Animated GIF Trimmer",
            VideoPlayer => "Video Player",
            AnalyzeImage => "Analyze Image",
            RemoteStorageBrowser => "Remote Storage Browser",
            BorderlessWindow => "Borderless Window",
            InspectWindow => "Inspect Window",
            VideoConverter => "Video Converter",
            VideoThumbnailer => "Video Thumbnailer",
            QrCode => "QR Code",
            QrCodeScanScreen => "Scan QR Code on Screen",
            QrCodeScanRegion => "Scan QR Code in Region",
            HashChecker => "Hash Checker",
            DirectoryIndexer => "Directory Indexer",
            MonitorTest => "Monitor Test",
            NetworkMonitor => "Network Monitor",
            ClipboardViewer => "Clipboard Viewer",
            VideoTrimmer => "Video Trimmer",
            OpenMainWindow => "Open Main Window",
            OpenHistory => "Open History",
            OpenImageHistory => "Open History",
            OpenScreenshotsFolder => "Open Screenshots Folder",
            OpenSettings => "Open Settings",
            ActionsToolbar => "Actions Toolbar",
            ToggleTrayMenu => "Toggle Tray Menu",
            ToggleTheme => "Toggle Light/Dark Theme",
            ActiveWindowBorderless => "Active Window: Borderless On/Off",
            ActiveWindowOnTop => "Active Window: Keep Above On/Off",
            ToggleHotkeys => "Toggle Hotkeys",
            RunWorkflow(_) => "Workflow: {name}",
            Exit => "Quit Captare",
        };
        match self {
            Capture(CaptureKind::Monitor(i)) => (template, i + 1, ""),
            RunWorkflow(name) => (template, 0, name),
            _ => (template, 0, ""),
        }
    }

    /// Whether to offer the action in menus here. `window_tools`: Borderless Window and the
    /// mouse highlighter work here (Windows and KDE Plasma).
    pub fn offered(&self, window_tools: bool) -> bool {
        use HotkeyAction as A;
        match self {
            A::MouseHighlighter | A::BorderlessWindow | A::ActiveWindowBorderless | A::ActiveWindowOnTop => window_tools,
            A::InspectWindow => !cfg!(target_os = "macos"),
            _ => true,
        }
    }

    /// All actions that make sense to list in the UI (excludes parameterised ones).
    pub fn all() -> Vec<HotkeyAction> {
        use CaptureKind as C;
        use HotkeyAction::*;
        vec![
            Capture(C::Region),
            Capture(C::RegionFreehand),
            Capture(C::RegionTransparent),
            Capture(C::LastRegion),
            Capture(C::CustomRegion),
            Capture(C::Fullscreen),
            Capture(C::ActiveMonitor),
            Capture(C::ActiveWindow),
            Capture(C::WindowPick),
            Capture(C::RegionEllipse),
            Capture(C::CustomWindow),
            StartAutoCapture,
            StopAutoCapture,
            AutoCapture,
            ScrollingCapture,
            Ocr,
            ScreenRecord,
            ScreenRecordGif,
            ScreenRecordActiveWindow,
            ScreenRecordFullscreen,
            StopRecording,
            ScreenRecordCustomRegion,
            ScreenRecordGifCustomRegion,
            ScreenRecordGifActiveWindow,
            StartScreenRecordLastRegion,
            AbortRecording,
            PauseRecording,
            ScreenRecordGifLastRegion,
            RecordAudio,
            RestartRecording,
            UploadFile,
            UploadFolder,
            UploadClipboardWithViewer,
            StopUploads,
            UploadClipboard,
            UploadText,
            UploadUrl,
            DragDropUpload,
            ShortenUrl,
            ColorPicker,
            ScreenColorPicker,
            Ruler,
            PinToScreen,
            PinToScreenFromFile,
            PinToScreenCloseAll,
            MouseHighlighter,
            ClassicRuler,
            PinToScreenFromClipboard,
            ImageEditor,
            ImageEffects,
            ImageViewer,
            ImageCombiner,
            ImageSplitter,
            ImageResizer,
            ImageConverter,
            ImageWatermark,
            ImageBeautifier,
            ImageComparer,
            IconConverter,
            ImageMetadata,
            StripMetadata,
            BackgroundRemover,
            PhotoEditor,
            PixelEditor,
            AnimatedGifTrimmer,
            VideoPlayer,
            AnalyzeImage,
            RemoteStorageBrowser,
            BorderlessWindow,
            InspectWindow,
            AnimatedGifMaker,
            ImageThumbnailer,
            VideoConverter,
            VideoThumbnailer,
            QrCode,
            QrCodeScanRegion,
            QrCodeScanScreen,
            HashChecker,
            DirectoryIndexer,
            MonitorTest,
            NetworkMonitor,
            VideoTrimmer,
            ClipboardViewer,
            OpenMainWindow,
            OpenHistory,
            OpenScreenshotsFolder,
            OpenSettings,
            ActionsToolbar,
            ToggleTrayMenu,
            ToggleTheme,
            ActiveWindowBorderless,
            ActiveWindowOnTop,
            ToggleHotkeys,
            Exit,
        ]
    }
}

/// Steps run after an image is captured, in this order (ShareX "After capture tasks").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterCaptureTask {
    /// Choose which tasks to run from a popup menu of presets.
    ShowQuickTaskMenu,
    /// Show a window with the capture and task checkboxes before continuing.
    ShowAfterCaptureWindow,
    /// Apply the configured image effects preset.
    AddImageEffects,
    /// Apply the beautifier (background, padding, shadow, rounded corners).
    BeautifyImage,
    /// Open the annotation editor before continuing.
    AnnotateImage,
    /// Open the photo editor (adjustments) before continuing.
    OpenInPhotoEditor,
    CopyImageToClipboard,
    PinToScreen,
    SaveImageToFile,
    /// Ask for a location with a save dialog.
    SaveImageToFileAs,
    SaveThumbnailToFile,
    CopyFileToClipboard,
    CopyFilePathToClipboard,
    CopyFolderPathToClipboard,
    ShowInFileManager,
    SendImageToPrinter,
    PerformOcr,
    ScanQrCode,
    /// Describe the image with an AI vision model (user-configured, opt-in).
    AnalyzeImage,
    /// Confirm destination and file name before uploading.
    ShowBeforeUploadWindow,
    UploadImage,
    /// Run every enabled custom action on the saved file.
    RunActions,
    DeleteFileAfterUpload,
}

impl AfterCaptureTask {
    /// Whether the task is part of uploading (off while "Disable Uploads" is on).
    pub fn uploads(self) -> bool {
        matches!(self, AfterCaptureTask::ShowBeforeUploadWindow | AfterCaptureTask::UploadImage | AfterCaptureTask::DeleteFileAfterUpload | AfterCaptureTask::AnalyzeImage)
    }

    /// `tasks` without the upload tasks. A capture that was only going to be uploaded is
    /// saved to the screenshots folder instead, so it isn't lost.
    pub fn without_uploads(tasks: &[AfterCaptureTask]) -> Vec<AfterCaptureTask> {
        use AfterCaptureTask as T;
        let mut v: Vec<T> = tasks.iter().copied().filter(|t| !t.uploads()).collect();
        let kept = [T::SaveImageToFile, T::SaveImageToFileAs, T::CopyFileToClipboard, T::CopyFilePathToClipboard, T::CopyFolderPathToClipboard, T::ShowInFileManager];
        if tasks.contains(&T::UploadImage) && !v.iter().any(|t| kept.contains(t)) {
            v.push(T::SaveImageToFile);
        }
        v
    }

    pub fn label(self) -> &'static str {
        use AfterCaptureTask::*;
        match self {
            ShowQuickTaskMenu => "Show Quick Task Menu",
            ShowAfterCaptureWindow => "Show After Capture Window",
            AddImageEffects => "Add Image Effects",
            BeautifyImage => "Beautify Image",
            AnnotateImage => "Open in Image Editor",
            OpenInPhotoEditor => "Open in Photo Editor",
            AnalyzeImage => "Analyze Image",
            CopyImageToClipboard => "Copy Image to Clipboard",
            PinToScreen => "Pin to Screen",
            SaveImageToFile => "Save Image to File",
            SaveImageToFileAs => "Save Image to File As…",
            SaveThumbnailToFile => "Save Thumbnail to File",
            CopyFileToClipboard => "Copy File to Clipboard",
            CopyFilePathToClipboard => "Copy File Path to Clipboard",
            CopyFolderPathToClipboard => "Copy Folder Path to Clipboard",
            SendImageToPrinter => "Print Image",
            ShowBeforeUploadWindow => "Show Before Upload Window",
            ShowInFileManager => "Show File in File Manager",
            PerformOcr => "Recognize Text (OCR)",
            ScanQrCode => "Scan QR Code",
            UploadImage => "Upload Image to Host",
            RunActions => "Run Custom Actions",
            DeleteFileAfterUpload => "Delete File Locally After Upload",
        }
    }

    pub fn all() -> &'static [AfterCaptureTask] {
        use AfterCaptureTask::*;
        &[
            ShowQuickTaskMenu,
            ShowAfterCaptureWindow,
            AddImageEffects,
            BeautifyImage,
            AnnotateImage,
            OpenInPhotoEditor,
            CopyImageToClipboard,
            PinToScreen,
            SaveImageToFile,
            SaveImageToFileAs,
            SaveThumbnailToFile,
            CopyFileToClipboard,
            CopyFilePathToClipboard,
            CopyFolderPathToClipboard,
            ShowInFileManager,
            SendImageToPrinter,
            PerformOcr,
            ScanQrCode,
            AnalyzeImage,
            ShowBeforeUploadWindow,
            UploadImage,
            RunActions,
            DeleteFileAfterUpload,
        ]
    }
}

/// Steps run after a successful upload (ShareX "After upload tasks").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterUploadTask {
    ShowAfterUploadWindow,
    ShortenUrl,
    ShareUrl,
    CopyUrlToClipboard,
    OpenUrl,
    ShowQrCode,
    ShowNotification,
}

impl AfterUploadTask {
    pub fn label(self) -> &'static str {
        match self {
            AfterUploadTask::ShowAfterUploadWindow => "Show After Upload Window",
            AfterUploadTask::ShortenUrl => "Shorten URL",
            AfterUploadTask::ShareUrl => "Share URL",
            AfterUploadTask::CopyUrlToClipboard => "Copy URL to Clipboard",
            AfterUploadTask::OpenUrl => "Open URL in Browser",
            AfterUploadTask::ShowQrCode => "Show QR Code",
            AfterUploadTask::ShowNotification => "Show Notification",
        }
    }

    pub fn all() -> &'static [AfterUploadTask] {
        use AfterUploadTask::*;
        &[ShowAfterUploadWindow, ShortenUrl, ShareUrl, CopyUrlToClipboard, OpenUrl, ShowQrCode, ShowNotification]
    }
}

impl TaskSettings {
    /// Name files as captures of a window.
    pub fn named_for_window(&mut self) {
        if !self.window_filename_template.trim().is_empty() {
            self.filename_template = self.window_filename_template.clone();
        }
        if !self.window_subfolder_template.trim().is_empty() {
            self.subfolder_template = self.window_subfolder_template.clone();
        }
    }
}

/// Default capture file name: the captured program first, as in ShareX
/// (`dolphin_2026-11-30_14-05-09`).
pub const DEFAULT_FILENAME_TEMPLATE: &str = "%pn_%y-%mo-%d_%h-%mi-%s";

/// Per-task settings. The global defaults live in [`crate::Config::task`]; a workflow
/// may override any of them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskSettings {
    #[serde(deserialize_with = "lenient_list")]
    pub after_capture: Vec<AfterCaptureTask>,
    #[serde(deserialize_with = "lenient_list")]
    pub after_upload: Vec<AfterUploadTask>,
    /// Uploader id for images (`"imgur"`, `"custom:<name>"`, …).
    pub image_destination: String,
    pub text_destination: String,
    pub file_destination: String,
    pub url_shortener: String,
    /// Destinations tried in order when the upload to the main one fails (ShareX's
    /// secondary uploaders).
    #[serde(skip_serializing_if = "Fallbacks::is_empty")]
    pub fallbacks: Fallbacks,
    /// File types that go to a destination of their own (ShareX's uploader filters).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub by_type: Vec<TypeRoute>,
    /// Delay before capturing, seconds.
    pub capture_delay: f32,
    pub show_cursor: bool,
    /// Name of the image effects preset applied by `AddImageEffects`.
    pub effects_preset: Option<String>,
    /// Subfolder template (relative to the output directory), e.g. `"%y-%mo"`.
    pub subfolder_template: String,
    pub filename_template: String,
    /// File name of window captures; empty: as the others.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub window_filename_template: String,
    /// Their subfolder; empty: as the others.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub window_subfolder_template: String,
    /// `AddImageEffects` picks one of the presets by chance.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub effects_random: bool,
    /// Only for captures of an area, not of windows and screens.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub effects_region_only: bool,
    /// Show the effects window first, to change or skip them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub effects_window: bool,
    /// What happens when a screenshot's name is taken in its folder.
    pub if_exists: IfExists,
    /// What is copied, opened and shown after an upload, and the link rules.
    pub output: crate::result_format::ResultOutput,
    /// A workflow's own screenshots folder (`None`: the global one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshots_dir: Option<std::path::PathBuf>,
    /// A workflow's own image file settings (`None`: the global ones).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageOverride>,
    /// A workflow's own capture settings (`None`: the global ones).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture: Option<CaptureOverride>,
    /// A workflow's own upload settings (`None`: the global ones).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upload: Option<UploadOverride>,
    /// A workflow's own notification and sound switches (`None`: the global ones).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub general: Option<GeneralOverride>,
    /// A workflow's own notification pop-up (`None`: the global one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notifications: Option<crate::config::NotificationSettings>,
    /// A workflow's own region selection (`None`: the global one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<crate::config::RegionSettings>,
    /// A workflow's own recording settings (`None`: the global ones).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording: Option<crate::config::RecordingSettings>,
    /// A workflow's own scrolling capture settings (`None`: the global ones).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scrolling: Option<crate::config::ScrollingSettings>,
    /// A workflow's own text recognition settings (`None`: the global ones).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr: Option<crate::config::OcrSettings>,
    /// What a workflow saves text and links as (`None`: the global settings).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_files: Option<crate::config::TextFileSettings>,
    /// A workflow's own custom actions (`None`: the global ones).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<crate::config::CustomAction>>,
    /// Groups of a workflow that use the default settings, whatever is stored above.
    #[serde(deserialize_with = "lenient_list", skip_serializing_if = "Vec::is_empty")]
    pub use_defaults: Vec<TaskGroup>,
    /// Those of them that were switched off: the workflow's own values are still stored
    /// above, and switching the group on again brings them back.
    #[serde(deserialize_with = "lenient_list", skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<TaskGroup>,
}

/// What to do when a file with a screenshot's name is there already.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IfExists {
    /// The new one gets a number.
    #[default]
    KeepBoth,
    Ask,
    /// The old one goes to the Recycle Bin.
    Replace,
    /// The new one isn't saved.
    Skip,
}

/// The parts of the task settings a workflow can have for itself, each on its own switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskGroup {
    AfterCapture,
    AfterUpload,
    Destinations,
    /// File names and folders.
    Files,
    Notifications,
    Image,
    Effects,
    Capture,
    Region,
    Recording,
    Scrolling,
    Ocr,
    Upload,
    Actions,
}

impl TaskGroup {
    pub const ALL: [TaskGroup; 14] = {
        use TaskGroup::*;
        [AfterCapture, AfterUpload, Destinations, Files, Notifications, Image, Effects, Capture, Region, Recording, Scrolling, Ocr, Upload, Actions]
    };
}

impl TaskSettings {
    /// Whether a workflow with these settings has its own `group` rather than the defaults.
    pub fn has_own(&self, group: TaskGroup) -> bool {
        use TaskGroup as G;
        !self.use_defaults.contains(&group)
            && match group {
                // Always stored with a workflow's own settings.
                G::AfterCapture | G::AfterUpload | G::Destinations | G::Files | G::Effects | G::Capture => true,
                G::Notifications => self.general.is_some() || self.notifications.is_some(),
                G::Image => self.image.is_some(),
                G::Region => self.region.is_some(),
                G::Recording => self.recording.is_some(),
                G::Scrolling => self.scrolling.is_some(),
                G::Ocr => self.ocr.is_some(),
                G::Upload => self.upload.is_some(),
                G::Actions => self.actions.is_some(),
            }
    }
}

/// Image file settings a workflow can set for itself (ShareX's per-workflow "Image"
/// settings).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageOverride {
    pub format: crate::config::ImageFormat,
    pub jpeg_quality: u8,
    pub large_image_threshold_kib: u32,
    pub large_image_format: crate::config::ImageFormat,
    pub png_compression: crate::config::PngCompression,
}

impl Default for ImageOverride {
    fn default() -> Self {
        Self::from(&crate::config::OutputSettings::default())
    }
}

impl From<&crate::config::OutputSettings> for ImageOverride {
    fn from(o: &crate::config::OutputSettings) -> Self {
        Self {
            format: o.format,
            jpeg_quality: o.jpeg_quality,
            large_image_threshold_kib: o.large_image_threshold_kib,
            large_image_format: o.large_image_format,
            png_compression: o.png_compression,
        }
    }
}

/// Files of these types go to `destination`, not to the one for images, text or files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypeRoute {
    /// As typed: `mp4, .mov *.zip`.
    pub types: String,
    pub destination: String,
}

impl TaskSettings {
    /// The destination set for the type of the file `name`.
    pub fn route(&self, name: &str) -> Option<&str> {
        let ext = std::path::Path::new(name).extension()?.to_string_lossy().to_lowercase();
        let has = |t: &str| t.split([',', ';', ' ']).any(|t| t.trim().trim_start_matches('*').trim_start_matches('.').to_lowercase() == ext);
        self.by_type.iter().find(|r| !r.destination.is_empty() && has(&r.types)).map(|r| r.destination.as_str())
    }
}

/// Capture settings a workflow can set for itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureOverride {
    pub window_decorations: bool,
    pub window_shadow: bool,
    pub window_transparent: bool,
    pub play_shutter_sound: bool,
    pub capture_animation: bool,
    pub resolution: crate::config::CaptureResolution,
    pub resolution_filter: crate::config::ResolutionFilter,
}

impl Default for CaptureOverride {
    fn default() -> Self {
        Self::from(&crate::config::CaptureSettings::default())
    }
}

impl From<&crate::config::CaptureSettings> for CaptureOverride {
    fn from(c: &crate::config::CaptureSettings) -> Self {
        Self {
            window_decorations: c.window_decorations,
            window_shadow: c.window_shadow,
            window_transparent: c.window_transparent,
            play_shutter_sound: c.play_shutter_sound,
            capture_animation: c.capture_animation,
            resolution: c.resolution,
            resolution_filter: c.resolution_filter,
        }
    }
}

/// Upload settings a workflow can set for itself. The proxy, plain-http permission and
/// time-outs stay global: they protect every destination's stored keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UploadOverride {
    pub random_file_name: bool,
    pub clipboard_text_as_file: bool,
    pub shorten_clipboard_urls: bool,
    pub tasks_for_files: bool,
    pub tasks_for_clipboard: bool,
}

impl Default for UploadOverride {
    fn default() -> Self {
        Self::from(&crate::config::UploadSettings::default())
    }
}

impl From<&crate::config::UploadSettings> for UploadOverride {
    fn from(u: &crate::config::UploadSettings) -> Self {
        Self {
            random_file_name: u.random_file_name,
            clipboard_text_as_file: u.clipboard_text_as_file,
            shorten_clipboard_urls: u.shorten_clipboard_urls,
            tasks_for_files: u.tasks_for_files,
            tasks_for_clipboard: u.tasks_for_clipboard,
        }
    }
}

/// Notification and sound switches a workflow can set for itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralOverride {
    pub show_notifications: bool,
    pub play_sounds: bool,
    pub sounds: crate::config::SoundSettings,
}

impl Default for GeneralOverride {
    fn default() -> Self {
        Self { show_notifications: true, play_sounds: true, sounds: Default::default() }
    }
}

impl Default for TaskSettings {
    fn default() -> Self {
        Self {
            after_capture: vec![
                AfterCaptureTask::CopyImageToClipboard,
                AfterCaptureTask::SaveImageToFile,
            ],
            after_upload: vec![AfterUploadTask::CopyUrlToClipboard, AfterUploadTask::ShowNotification],
            by_type: Vec::new(),
            image_destination: "catbox".into(),
            text_destination: "paste_rs".into(),
            file_destination: "catbox".into(),
            url_shortener: "is_gd".into(),
            capture_delay: 0.0,
            show_cursor: false,
            effects_preset: None,
            subfolder_template: "%y-%mo".into(),
            filename_template: DEFAULT_FILENAME_TEMPLATE.into(),
            window_filename_template: String::new(),
            window_subfolder_template: String::new(),
            effects_random: false,
            effects_region_only: false,
            effects_window: false,
            if_exists: IfExists::KeepBoth,
            output: Default::default(),
            fallbacks: Default::default(),
            screenshots_dir: None,
            image: None,
            capture: None,
            upload: None,
            general: None,
            notifications: None,
            region: None,
            recording: None,
            scrolling: None,
            ocr: None,
            text_files: None,
            actions: None,
            use_defaults: Vec::new(),
            kept: Vec::new(),
        }
    }
}

/// A named workflow: an action bound to a shortcut, with optional task overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workflow {
    pub name: String,
    pub action: HotkeyAction,
    /// Shortcut in freedesktop/XDG accelerator form, e.g. `"Print"`, `"Ctrl+Shift+4"`.
    pub shortcut: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Overrides for this workflow; `None` uses the global task settings.
    pub task: Option<TaskSettings>,
}

fn yes() -> bool {
    true
}

/// A task list that skips names it does not know (a typo, or a task from a newer
/// version) instead of failing, which would reset the whole config to defaults.
pub(crate) fn lenient_list<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + std::fmt::Debug,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Item<T> {
        Known(T),
        Unknown(serde_json::Value),
    }
    Ok(Vec::<Item<T>>::deserialize(d)?
        .into_iter()
        .filter_map(|i| match i {
            Item::Known(t) => Some(t),
            Item::Unknown(v) => {
                log::warn!("ignoring a task in the settings that this version doesn't know: {v}");
                None
            }
        })
        .collect())
}

impl Workflow {
    pub fn new(action: HotkeyAction, shortcut: Option<&str>) -> Self {
        Self {
            name: action.label(),
            action,
            shortcut: shortcut.map(str::to_string),
            enabled: true,
            task: None,
        }
    }
}


/// Fallback destinations per kind of upload, tried in order after the main destination
/// failed (and used up its retries).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fallbacks {
    pub image: Vec<String>,
    pub text: Vec<String>,
    pub file: Vec<String>,
    pub url: Vec<String>,
}

impl Fallbacks {
    pub fn is_empty(&self) -> bool {
        self.image.is_empty() && self.text.is_empty() && self.file.is_empty() && self.url.is_empty()
    }

    /// Every list, for edits that apply to all of them.
    pub fn lists_mut(&mut self) -> [&mut Vec<String>; 4] {
        [&mut self.image, &mut self.text, &mut self.file, &mut self.url]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_tools_are_offered_only_where_they_work() {
        use HotkeyAction as A;
        for a in [A::MouseHighlighter, A::BorderlessWindow, A::ActiveWindowBorderless, A::ActiveWindowOnTop] {
            assert!(a.offered(true), "{}", a.id());
            assert!(!a.offered(false), "{}", a.id());
        }
        assert!(A::Ocr.offered(false));
    }

    #[test]
    fn disabled_uploads_drop_the_upload_tasks() {
        use AfterCaptureTask as T;
        // Saved and uploaded: only saved.
        assert_eq!(T::without_uploads(&[T::SaveImageToFile, T::ShowBeforeUploadWindow, T::UploadImage, T::DeleteFileAfterUpload]), [T::SaveImageToFile]);
        // Only uploaded: saved instead, so the capture isn't lost.
        assert_eq!(T::without_uploads(&[T::CopyImageToClipboard, T::UploadImage]), [T::CopyImageToClipboard, T::SaveImageToFile]);
        // Nothing to do with uploading: unchanged.
        assert_eq!(T::without_uploads(&[T::CopyImageToClipboard]), [T::CopyImageToClipboard]);
        let uploads: Vec<_> = HotkeyAction::all().into_iter().filter(HotkeyAction::uploads).collect();
        assert!(uploads.contains(&HotkeyAction::ShortenUrl) && !uploads.contains(&HotkeyAction::StopUploads));
    }

    #[test]
    fn action_ids_round_trip() {
        for a in HotkeyAction::all() {
            let id = a.id();
            assert_eq!(HotkeyAction::from_id(&id), Some(a.clone()), "id {id}");
        }
        let w = HotkeyAction::RunWorkflow("Upload to S3".into());
        assert_eq!(HotkeyAction::from_id(&w.id()), Some(w));
        assert_eq!(HotkeyAction::from_id("monitor-2"), Some(HotkeyAction::Capture(CaptureKind::Monitor(2))));
        assert_eq!(HotkeyAction::from_id("bogus"), None);
    }

    #[test]
    fn unknown_tasks_are_skipped() {
        let t: TaskSettings = toml::from_str(
            r#"
            after_capture = ["save_image_to_file", "teleport_image", "upload_image"]
            after_upload = ["copy_url_to_clipboard", "fax_url"]
            filename_template = "x"
            "#,
        )
        .unwrap();
        assert_eq!(t.after_capture, vec![AfterCaptureTask::SaveImageToFile, AfterCaptureTask::UploadImage]);
        assert_eq!(t.after_upload, vec![AfterUploadTask::CopyUrlToClipboard]);
        assert_eq!(t.filename_template, "x");
        // Missing lists keep the defaults; a round trip is lossless.
        let d: TaskSettings = toml::from_str("").unwrap();
        assert_eq!(d, TaskSettings::default());
        let back: TaskSettings = toml::from_str(&toml::to_string(&t).unwrap()).unwrap();
        assert_eq!(back, t);
    }

    #[test]
    fn every_task_is_listed_once() {
        let ac = AfterCaptureTask::all();
        assert!(ac.iter().enumerate().all(|(i, t)| !ac[..i].contains(t)));
        let au = AfterUploadTask::all();
        assert!(au.iter().enumerate().all(|(i, t)| !au[..i].contains(t)));
    }
}
