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
    ToggleHotkeys,
    RunWorkflow(String),
    Exit,
}

impl HotkeyAction {
    /// Stable command-line / D-Bus name for the action.
    pub fn id(&self) -> String {
        match self {
            HotkeyAction::Capture(k) => match k {
                CaptureKind::Region => "region".into(),
                CaptureKind::RegionFreehand => "region-freehand".into(),
                CaptureKind::RegionTransparent => "region-transparent".into(),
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
            ClipboardViewer => "Clipboard Viewer",
            VideoTrimmer => "Video Trimmer",
            OpenMainWindow => "Open Main Window",
            OpenHistory => "Open History",
            OpenImageHistory => "Open History",
            OpenScreenshotsFolder => "Open Screenshots Folder",
            OpenSettings => "Open Settings",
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
            VideoTrimmer,
            ClipboardViewer,
            OpenMainWindow,
            OpenHistory,
            OpenScreenshotsFolder,
            OpenSettings,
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

/// Default capture file name: the captured program first, as in ShareX
/// (`dolphin_2026-11-30_14-05-09`).
pub const DEFAULT_FILENAME_TEMPLATE: &str = "%pn_%y-%mo-%d_%h-%mi-%s";
/// The default before 0.1.0-10; replaced on load.
pub const OLD_FILENAME_TEMPLATE: &str = "Captare_%y-%mo-%d_%h-%mi-%s";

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
    /// Delay before capturing, seconds.
    pub capture_delay: f32,
    pub show_cursor: bool,
    /// Name of the image effects preset applied by `AddImageEffects`.
    pub effects_preset: Option<String>,
    /// Subfolder template (relative to the output directory), e.g. `"%y-%mo"`.
    pub subfolder_template: String,
    pub filename_template: String,
}

impl Default for TaskSettings {
    fn default() -> Self {
        Self {
            after_capture: vec![
                AfterCaptureTask::CopyImageToClipboard,
                AfterCaptureTask::SaveImageToFile,
            ],
            after_upload: vec![AfterUploadTask::CopyUrlToClipboard, AfterUploadTask::ShowNotification],
            image_destination: "catbox".into(),
            text_destination: "paste_rs".into(),
            file_destination: "catbox".into(),
            url_shortener: "is_gd".into(),
            capture_delay: 0.0,
            show_cursor: false,
            effects_preset: None,
            subfolder_template: "%y-%mo".into(),
            filename_template: DEFAULT_FILENAME_TEMPLATE.into(),
        }
    }
}

/// A named workflow: an action bound to a shortcut, with optional task overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workflow {
    pub name: String,
    pub action: HotkeyAction,
    /// Shortcut in freedesktop/XDG accelerator form, e.g. `"Print"`, `"Ctrl+Shift+4"`.
    #[serde(default)]
    pub shortcut: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Overrides for this workflow; `None` uses the global task settings.
    #[serde(default)]
    pub task: Option<TaskSettings>,
}

fn yes() -> bool {
    true
}

/// A task list that skips names it does not know (a typo, or a task from a newer
/// version) instead of failing, which would reset the whole config to defaults.
fn lenient_list<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + std::fmt::Debug,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Item<T> {
        Known(T),
        Unknown(serde::de::IgnoredAny),
    }
    Ok(Vec::<Item<T>>::deserialize(d)?
        .into_iter()
        .filter_map(|i| match i {
            Item::Known(t) => Some(t),
            Item::Unknown(_) => {
                log::warn!("ignoring an unknown task in the config");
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(ac.len(), 23);
        let au = AfterUploadTask::all();
        assert!(au.iter().enumerate().all(|(i, t)| !au[..i].contains(t)));
        assert_eq!(au.len(), 7);
    }
}
