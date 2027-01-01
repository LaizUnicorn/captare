//! The menus of the tray icon and of the main window's sidebar (ShareX's), described as
//! plain data: built once here on the UI thread from the settings, so both show the same
//! entries with the same names, icons, shortcuts and check marks. Choosing an entry sends
//! its [`Command`], which lets tray hosts run it from another thread.

use captare_core::history::{HistoryEntry, HistoryQuery};
use captare_core::{AfterCaptureTask, AfterUploadTask, CaptureKind, HotkeyAction};
use captare_upload::DataKind;
use gpui::{App, AppContext as _};

use crate::command::{Command, Page, Setting};
use crate::ui::task_settings::TaskPage;
use crate::ui::tools_more::window_tools_work;
use crate::i18n::tr;
use crate::state::AppState;
use crate::ui::entry_menu::{self, Key};
use crate::ui::main_window::{action_icon, shortcut_for, shortcut_text};
use crate::ui::menu::{MenuItem, Tone};

/// One row of a menu.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Item(Item),
    Header(String),
    Separator,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub label: String,
    /// A name of Captare's own icons.
    pub icon: &'static str,
    pub detail: Option<(String, Tone)>,
    pub shortcut: Option<String>,
    /// `Some` for entries that are on or off.
    pub checked: Option<bool>,
    pub enabled: bool,
    /// What it does. With `items` too (a task that has options), see [`Item::submenu`].
    pub cmd: Option<Command>,
    /// Its submenu.
    pub items: Option<Vec<Entry>>,
}

impl Item {
    fn new(label: impl Into<String>, icon: &'static str) -> Item {
        Item { label: label.into(), icon, detail: None, shortcut: None, checked: None, enabled: true, cmd: None, items: None }
    }

    fn cmd(mut self, c: Command) -> Item {
        self.cmd = Some(c);
        self
    }

    fn set(self, s: Setting) -> Item {
        self.cmd(Command::Set { setting: s })
    }

    fn sub(mut self, items: Vec<Entry>) -> Item {
        self.items = Some(items);
        self
    }

    fn checked(mut self, on: bool) -> Item {
        self.checked = Some(on);
        self
    }

    fn detail(mut self, text: impl Into<String>, tone: Tone) -> Item {
        self.detail = Some((text.into(), tone));
        self
    }

    /// The menu stays open after it, to show what is on now and to set more: it closes with
    /// a click elsewhere. (The recording bar's frame rates are a menu of one choice.)
    pub fn keeps_open(&self) -> bool {
        matches!(&self.cmd, Some(Command::Set { setting }) if !matches!(setting, Setting::FrameRate { .. }))
    }

    /// Its submenu for menus where a row can't be a switch and open a submenu too: its own
    /// switch is the first row in there.
    pub fn submenu(&self) -> Option<Vec<Entry>> {
        let mut items = self.items.clone()?;
        if self.cmd.is_some() {
            items.insert(0, Entry::Separator);
            items.insert(0, Entry::Item(Item { items: None, detail: None, ..self.clone() }));
        }
        Some(items)
    }
}

impl From<Item> for Entry {
    fn from(i: Item) -> Entry {
        Entry::Item(i)
    }
}

/// The recording bar's frame rates for videos (`gif` false) or animations of `workflow`,
/// as Task Settings offers them. `recording`: the video has started, so a new rate is for
/// the next ones.
pub fn frame_rates(gif: bool, workflow: Option<String>, recording: bool, cx: &App) -> Vec<Entry> {
    use crate::ui::task_settings::pages::{ANIMATED_FRAME_RATES, FRAME_RATES};
    let r = crate::ui::recording::settings_for(workflow.as_deref(), cx);
    let (fixed, monitor) = if gif { (r.gif_fps, r.gif_fps_monitor) } else { (r.fps, r.fps_monitor) };
    let rates = if gif { ANIMATED_FRAME_RATES } else { FRAME_RATES };
    let set = |fps: u32, monitor: bool| Setting::FrameRate { gif, workflow: workflow.clone(), fps, monitor };
    let mut items: Vec<Entry> = Vec::new();
    if recording {
        items.push(Entry::Header(tr("For the Next Recordings").into()));
    }
    items.extend(rates.iter().map(|&hz| Item::new(trf!("{n} fps", n = hz), "timer").set(set(hz, false)).checked(!monitor && fixed == hz).into()));
    let layout = crate::ui::window::known_layout().unwrap_or_default();
    let known = layout.refresh_rates();
    if !known.is_empty() {
        items.push(Entry::Separator);
        let current = Item::new(tr("Current Monitor"), "monitor").set(set(fixed, true)).checked(monitor);
        items.push(match known.as_slice() {
            [(hz, _)] => current.detail(trf!("{n} Hz", n = hz), Tone::Muted),
            _ => current.detail(tr("The one being recorded"), Tone::Muted),
        }
        .into());
        // Monitors with different rates: each one's rate, whichever is recorded.
        if known.len() > 1 {
            for (hz, m) in known {
                let name = if m.description.is_empty() { m.name.clone() } else { m.description.clone() };
                let on = !monitor && fixed == hz && !rates.contains(&hz);
                items.push(Item::new(trf!("{name}: {n} fps", name = name, n = hz), "monitor").set(set(hz, false)).checked(on).into());
            }
        }
    }
    let chosen = |e: &Entry| matches!(e, Entry::Item(i) if i.checked == Some(true));
    if !monitor && !rates.contains(&fixed) && !items.iter().any(chosen) {
        // A rate set in the configuration file.
        let at = usize::from(recording);
        items.insert(at, Item::new(trf!("{n} fps", n = fixed), "timer").set(set(fixed, false)).checked(true).into());
    }
    items
}

/// The same entry for the main window's menus.
pub fn menu_item(e: Entry) -> MenuItem {
    let i = match e {
        Entry::Separator => return MenuItem::Separator,
        Entry::Header(h) => return MenuItem::header(h),
        Entry::Item(i) => i,
    };
    let keep = i.keeps_open();
    let run = i.cmd.map(|c| move |_: &mut gpui::Window, cx: &mut App| AppState::get(cx).commands.send(c.clone()));
    let mut m = match (i.items, run) {
        (Some(items), Some(f)) => MenuItem::submenu(i.label, items.into_iter().map(menu_item).collect()).on_click(f),
        (Some(items), None) => MenuItem::submenu(i.label, items.into_iter().map(menu_item).collect()),
        (None, Some(f)) => MenuItem::action(i.label, f).shortcut(i.shortcut).keep_open(keep),
        (None, None) => MenuItem::action(i.label, |_, _| {}),
    }
    .icon(i.icon)
    .enabled(i.enabled);
    if let Some((text, tone)) = i.detail {
        m = m.detail_tone(text, tone);
    }
    match i.checked {
        Some(on) => m.checked(on),
        None => m,
    }
}

/// An entry that runs an action, with its shortcut. Those that end a recording work only
/// while one runs.
fn run(label: impl Into<String>, a: HotkeyAction, cx: &App) -> Entry {
    let enabled = (!matches!(a, HotkeyAction::StopRecording | HotkeyAction::PauseRecording | HotkeyAction::RestartRecording | HotkeyAction::AbortRecording) || crate::ui::recording::is_recording(cx))
        && !(a.uploads() && AppState::config(cx).upload.off());
    Item { shortcut: shortcut_for(&a, cx), enabled, ..Item::new(label, action_icon(&a)) }.cmd(Command::run(a)).into()
}

fn page(label: &str, p: Page, icon: &'static str) -> Entry {
    Item::new(label, icon).cmd(Command::ShowMain { page: Some(p) }).into()
}

fn task_page(label: &str, page: Option<TaskPage>, icon: &'static str) -> Entry {
    Item::new(label, icon).cmd(Command::ShowTaskSettings { page }).into()
}

pub fn capture(cx: &App) -> Vec<Entry> {
    use CaptureKind as C;
    use HotkeyAction as A;
    let c = AppState::config(cx);
    // `Monitor(i)` indexes the capture backend's monitor order, which can differ from
    // gpui's display order; use the backend layout when it is known.
    let mut monitors: Vec<Entry> = match crate::ui::window::known_layout() {
        Some(l) => l
            .monitors
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let label = trf!("Monitor {n} ({width}×{height}, {name})", n = i + 1, width = m.physical_width, height = m.physical_height, name = m.name);
                run(label, A::Capture(C::Monitor(i as u32)), cx)
            })
            .collect(),
        None => cx
            .displays()
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let s = d.bounds().size;
                let label = trf!("Monitor {n} ({width}×{height})", n = i + 1, width = f32::from(s.width).round() as i64, height = f32::from(s.height).round() as i64);
                run(label, A::Capture(C::Monitor(i as u32)), cx)
            })
            .collect(),
    };
    if !monitors.is_empty() {
        monitors.push(Entry::Separator);
    }
    monitors.push(run(tr("Active Monitor"), A::Capture(C::ActiveMonitor), cx));

    let mut windows = vec![run(tr("Active Window"), A::Capture(C::ActiveWindow), cx), run(tr("Pick Window…"), A::Capture(C::WindowPick), cx)];
    if !c.capture.custom_window.trim().is_empty() {
        windows.push(run(trf!("Window \"{title}\"", title = shorten(c.capture.custom_window.trim(), 40)), A::Capture(C::CustomWindow), cx));
    }
    let open = &live(cx).windows;
    if !open.is_empty() {
        windows.push(Entry::Separator);
        windows.extend(open.iter().map(|(id, title)| Item::new(shorten(title, 60), "window").cmd(Command::CaptureWindow { id: id.clone() }).into()));
    }

    let delay = c.task.capture_delay;
    let mut delays: Vec<Entry> =
        [0u32, 1, 2, 3, 4, 5, 10].into_iter().map(|d| Item::new(format!("{d} s"), "timer").set(Setting::Delay(d)).checked((delay - d as f32).abs() < 0.01).into()).collect();
    delays.push(Entry::Separator);
    delays.push(Item::new(tr("Just Once"), "history").set(Setting::DelayOnce).checked(c.capture.delay_once).into());

    let mut items = vec![
        run(tr("Fullscreen"), A::Capture(C::Fullscreen), cx),
        Item::new(tr("Window"), "window").sub(windows).into(),
        Item::new(tr("Monitor"), "monitor").sub(monitors).into(),
        run(tr("Region…"), A::Capture(C::Region), cx),
        run(tr("Region (Transparent)…"), A::Capture(C::RegionTransparent), cx),
        run(tr("Region (Freehand)…"), A::Capture(C::RegionFreehand), cx),
        run(tr("Region (Ellipse)…"), A::Capture(C::RegionEllipse), cx),
        run(tr("Last Region"), A::Capture(C::LastRegion), cx),
        run(tr("Custom Region"), A::Capture(C::CustomRegion), cx),
        Entry::Separator,
        run(tr("Screen Recording…"), A::ScreenRecord, cx),
        run(tr("Screen Recording (GIF)…"), A::ScreenRecordGif, cx),
        run(tr("Record Active Window"), A::ScreenRecordActiveWindow, cx),
        run(tr("Record Entire Screen"), A::ScreenRecordFullscreen, cx),
        run(tr("Record Last Region"), A::StartScreenRecordLastRegion, cx),
        run(tr("Record Audio Only"), A::RecordAudio, cx),
    ];
    if crate::ui::recording::is_recording(cx) {
        items.extend([
            run(tr("Stop Recording"), A::StopRecording, cx),
            run(tr("Pause or Resume Recording"), A::PauseRecording, cx),
            run(tr("Restart Recording"), A::RestartRecording, cx),
            run(tr("Abort Recording"), A::AbortRecording, cx),
        ]);
    }
    items.extend([
        Entry::Separator,
        run(tr("Scrolling Capture…"), A::ScrollingCapture, cx),
        run(tr("Auto Capture…"), A::AutoCapture, cx),
        run(tr("Text Capture (OCR)…"), A::Ocr, cx),
        Entry::Separator,
        Item::new(trf!("Screenshot Delay: {delay} s", delay), "timer").sub(delays).into(),
    ]);
    // A screenshot on a Mac never has the pointer in it.
    if !cfg!(target_os = "macos") {
        items.insert(items.len() - 1, Item::new(tr("Show Cursor"), "cursor").set(Setting::ShowCursor).checked(c.capture.show_cursor).into());
    }
    items
}

pub fn upload(cx: &App) -> Vec<Entry> {
    use HotkeyAction as A;
    vec![
        run(tr("Upload File…"), A::UploadFile, cx),
        run(tr("Upload Folder…"), A::UploadFolder, cx),
        run(tr("Upload Clipboard…"), A::UploadClipboard, cx),
        run(tr("Upload Clipboard (Preview First)…"), A::UploadClipboardWithViewer, cx),
        run(tr("Upload Text…"), A::UploadText, cx),
        run(tr("Upload URL…"), A::UploadUrl, cx),
        run(tr("Drag and Drop Upload…"), A::DragDropUpload, cx),
        run(tr("Shorten URL…"), A::ShortenUrl, cx),
        Entry::Separator,
        run(tr("Stop All Uploads"), A::StopUploads, cx),
    ]
}

pub fn workflows(cx: &App) -> Vec<Entry> {
    let mut v: Vec<Entry> = AppState::config(cx)
        .workflows
        .iter()
        .filter(|w| w.enabled)
        .map(|w| {
            Item { shortcut: w.shortcut.as_deref().map(shortcut_text), ..Item::new(w.name.clone(), "workflow") }
                .cmd(Command::run(HotkeyAction::RunWorkflow(w.name.clone())))
                .into()
        })
        .collect();
    if !v.is_empty() {
        v.push(Entry::Separator);
    }
    v.push(page(tr("Add Workflows from Hotkey Settings…"), Page::Workflows, "keyboard"));
    v
}

/// A group of tools: its name, its icon, and each tool with its name in menus.
pub struct ToolGroup {
    pub name: &'static str,
    pub icon: &'static str,
    pub tools: Vec<(&'static str, HotkeyAction)>,
}

pub fn tool_groups() -> [ToolGroup; 5] {
    use HotkeyAction as A;
    let groups = [
        ToolGroup {
            name: tr("Screen & Color"),
            icon: "color",
            tools: vec![
                (tr("Color Picker…"), A::ColorPicker),
                (tr("Measure…"), A::Ruler),
                (tr("Mouse Highlighter…"), A::MouseHighlighter),
                (tr("Pin to Screen…"), A::PinToScreen),
                (tr("Ruler…"), A::ClassicRuler),
                (tr("Screen Color Picker…"), A::ScreenColorPicker),
                (tr("Pin Clipboard Image"), A::PinToScreenFromClipboard),
                (tr("Pin Image File…"), A::PinToScreenFromFile),
                (tr("Close All Pinned Images"), A::PinToScreenCloseAll),
                (tr("Scan QR Code on Screen…"), A::QrCodeScanScreen),
                (tr("Scan QR Code in Region…"), A::QrCodeScanRegion),
            ],
        },
        ToolGroup {
            name: tr("System"),
            icon: "monitor",
            tools: vec![
                (tr("Borderless Window…"), A::BorderlessWindow),
                (tr("Clipboard Viewer…"), A::ClipboardViewer),
                (tr("Inspect Window…"), A::InspectWindow),
                (tr("Monitor Test…"), A::MonitorTest),
                (tr("Network Monitor…"), A::NetworkMonitor),
            ],
        },
        ToolGroup {
            name: tr("Images"),
            icon: "image",
            tools: vec![
                (tr("Background Remover…"), A::BackgroundRemover),
                (tr("Icon Converter…"), A::IconConverter),
                (tr("Image Beautifier…"), A::ImageBeautifier),
                (tr("Image Combiner…"), A::ImageCombiner),
                (tr("Image Comparer…"), A::ImageComparer),
                (tr("Image Converter…"), A::ImageConverter),
                (tr("Image Editor…"), A::ImageEditor),
                (tr("Image Effects…"), A::ImageEffects),
                (tr("Image Resizer…"), A::ImageResizer),
                (tr("Image Splitter…"), A::ImageSplitter),
                (tr("Image Thumbnailer…"), A::ImageThumbnailer),
                (tr("Image Viewer…"), A::ImageViewer),
                (tr("Image Watermark…"), A::ImageWatermark),
                (tr("Photo Editor…"), A::PhotoEditor),
                (tr("Pixel Editor…"), A::PixelEditor),
                (tr("Image Metadata…"), A::ImageMetadata),
                (tr("Strip Metadata…"), A::StripMetadata),
            ],
        },
        ToolGroup {
            name: tr("Video"),
            icon: "video",
            tools: vec![
                (tr("Animated GIF Maker…"), A::AnimatedGifMaker),
                (tr("Animated GIF Trimmer…"), A::AnimatedGifTrimmer),
                (tr("Video Converter…"), A::VideoConverter),
                (tr("Video Player…"), A::VideoPlayer),
                (tr("Video Thumbnailer…"), A::VideoThumbnailer),
                (tr("Video Trimmer…"), A::VideoTrimmer),
            ],
        },
        ToolGroup {
            name: tr("Data & Text"),
            icon: "hash",
            tools: vec![
                (tr("Analyze Image…"), A::AnalyzeImage),
                (tr("Hash Checker…"), A::HashChecker),
                (tr("Index Folder…"), A::DirectoryIndexer),
                (tr("OCR…"), A::Ocr),
                (tr("QR Code…"), A::QrCode),
                (tr("Remote Storage Browser…"), A::RemoteStorageBrowser),
            ],
        },
    ];
    let window_tools = window_tools_work();
    groups.map(|mut g| {
        g.tools.retain(|(_, a)| a.offered(window_tools));
        g
    })
}

/// A group's tools as menu entries.
pub fn tools(g: &ToolGroup, cx: &App) -> Vec<Entry> {
    g.tools.iter().map(|(label, a)| run(*label, a.clone(), cx)).collect()
}

/// The icon of an after-capture task, in every list of them.
pub fn after_capture_icon(t: AfterCaptureTask) -> &'static str {
    use AfterCaptureTask as T;
    match t {
        T::ShowQuickTaskMenu => "tasks",
        T::ShowAfterCaptureWindow | T::ShowBeforeUploadWindow => "window",
        T::AddImageEffects => "effects",
        T::BeautifyImage => "star",
        T::AnnotateImage => "edit",
        T::OpenInPhotoEditor => "palette",
        T::CopyImageToClipboard => "clipboard",
        T::PinToScreen => "pin",
        T::SaveImageToFile | T::SaveImageToFileAs => "save",
        T::SaveThumbnailToFile => "grid",
        T::CopyFileToClipboard | T::CopyFilePathToClipboard | T::CopyFolderPathToClipboard => "copy",
        T::ShowInFileManager => "folder",
        T::SendImageToPrinter => "print",
        T::PerformOcr => "ocr",
        T::ScanQrCode => "qr",
        T::AnalyzeImage => "search",
        T::UploadImage => "upload",
        T::RunActions => "play",
        T::DeleteFileAfterUpload => "trash",
    }
}

/// The icon of an after-upload task.
pub fn after_upload_icon(t: AfterUploadTask) -> &'static str {
    use AfterUploadTask as T;
    match t {
        T::ShowAfterUploadWindow => "window",
        T::ShortenUrl => "link",
        T::ShareUrl => "share",
        T::CopyUrlToClipboard => "clipboard",
        T::OpenUrl => "open",
        T::ShowQrCode => "qr",
        T::ShowNotification => "bell",
    }
}

pub fn after_capture(cx: &App) -> Vec<Entry> {
    let c = AppState::config(cx);
    // A deleted preset falls back to the first one, as in the pipeline.
    let preset = c.task.effects_preset.clone().filter(|n| c.effect_preset(n).is_some()).or_else(|| c.effect_presets.first().map(|p| p.name.clone()));
    let mut v: Vec<Entry> = AfterCaptureTask::all()
        .iter()
        .map(|&task| {
            let mut i = Item::new(tr(task.label()), after_capture_icon(task)).set(Setting::AfterCapture(task)).checked(c.task.after_capture.contains(&task));
            if task == AfterCaptureTask::AddImageEffects {
                let mut presets: Vec<Entry> = c
                    .effect_presets
                    .iter()
                    .map(|p| Item::new(p.name.clone(), "effects").set(Setting::EffectsPreset(p.name.clone())).checked(preset.as_deref() == Some(p.name.as_str())).into())
                    .collect();
                if !presets.is_empty() {
                    presets.push(Entry::Separator);
                }
                presets.push(page(tr("Edit Presets…"), Page::Effects, "settings"));
                i = i.sub(presets);
                if let Some(p) = &preset {
                    i = i.detail(p.clone(), Tone::Muted);
                }
            }
            i.into()
        })
        .collect();
    v.push(Entry::Separator);
    v.push(task_page(tr("After Capture Settings…"), Some(TaskPage::AfterCapture), "settings"));
    v
}

pub fn after_upload(cx: &App) -> Vec<Entry> {
    let on = &AppState::config(cx).task.after_upload;
    let mut v: Vec<Entry> =
        AfterUploadTask::all().iter().map(|&t| Item::new(tr(t.label()), after_upload_icon(t)).set(Setting::AfterUpload(t)).checked(on.contains(&t)).into()).collect();
    v.push(Entry::Separator);
    v.push(task_page(tr("After Upload Settings…"), Some(TaskPage::AfterUpload), "settings"));
    v
}

fn destination(label: &str, icon: &'static str, kind: DataKind, cx: &App) -> Entry {
    let st = AppState::get(cx);
    let c = &st.config;
    let current = match kind {
        DataKind::Image => &c.task.image_destination,
        DataKind::Text => &c.task.text_destination,
        DataKind::File => &c.task.file_destination,
        DataKind::Url => &c.task.url_shortener,
    };
    let category = crate::ui::main_window::category;
    let mut ups = st.registry.list(kind);
    ups.sort_by_key(|u| (category(u.category()).0, u.name().to_lowercase()));
    let mut items = Vec::new();
    let mut last = None;
    for u in ups {
        let cat = u.category();
        if last != Some(cat) {
            last = Some(cat);
            items.push(Entry::Header(category(cat).1.into()));
        }
        let id = u.id();
        let mut i = Item::new(u.name(), icon).checked(&id == current);
        if !u.is_configured(&c.uploader_options(&id), &st.secrets) {
            i = i.detail(tr("Needs setup"), Tone::Warning);
        }
        items.push(i.set(Setting::Destination(kind, id)).into());
    }
    let name = if current.is_empty() { tr("None").to_string() } else { st.registry.get(current).map(|u| u.name().to_string()).unwrap_or_else(|| current.clone()) };
    Item::new(label, icon).sub(items).detail(name, Tone::Accent).into()
}

pub fn destinations(cx: &App) -> Vec<Entry> {
    let current = &AppState::config(cx).share_service;
    let services = AppState::get(cx).registry.share_targets();
    let name = if current.is_empty() { tr("None").to_string() } else { services.iter().find(|s| s.id == *current).map(|s| s.name.to_string()).unwrap_or_else(|| current.clone()) };
    let shares = services.iter().map(|s| Item::new(s.name.to_string(), "share").set(Setting::ShareService(s.id.to_string())).checked(s.id == *current).into()).collect();
    vec![
        destination(tr("Image Uploader"), "image", DataKind::Image, cx),
        destination(tr("Text Uploader"), "text", DataKind::Text, cx),
        destination(tr("File Uploader"), "file", DataKind::File, cx),
        destination(tr("URL Shortener"), "link", DataKind::Url, cx),
        Item::new(tr("URL Sharing Service"), "share").sub(shares).detail(name, Tone::Accent).into(),
        Entry::Separator,
        page(tr("Destination Settings…"), Page::Destinations, "settings"),
        page(tr("Custom Uploaders…"), Page::CustomUploaders, "file"),
    ]
}

/// The latest captures and uploads, each with what can be done with it.
fn recent(cx: &App) -> Vec<Entry> {
    live(cx)
        .recent
        .iter()
        .map(|r| {
            let items = r.keys.iter().map(|&(key, label, icon)| Item::new(label, icon).cmd(Command::Entry { id: r.id, key }).into()).collect();
            Item::new(r.name.clone(), r.icon).sub(items).into()
        })
        .collect()
}

/// The whole tray menu, in ShareX's order.
pub fn tray(cx: &App) -> Vec<Entry> {
    use HotkeyAction as A;
    let sub = |label: &str, icon: &'static str, items: Vec<Entry>| Entry::Item(Item::new(label, icon).sub(items));
    let hotkeys = AppState::config(cx).general.hotkeys_enabled;
    // Grouped like the Tools flyout: one flat list is taller than a screen.
    let tool_menu = tool_groups().iter().map(|g| sub(g.name, g.icon, tools(g, cx))).collect();
    let mut v = vec![
        sub(tr("Capture"), "region", capture(cx)),
        sub(tr("Upload"), "upload", upload(cx)),
        sub(tr("Workflows"), "workflow", workflows(cx)),
        sub(tr("Tools"), "tools", tool_menu),
        Entry::Separator,
        sub(tr("After Capture Tasks"), "tasks", after_capture(cx)),
        sub(tr("After Upload Tasks"), "share", after_upload(cx)),
        sub(tr("Destinations"), "cloud", destinations(cx)),
        Entry::Separator,
        page(tr("Application Settings…"), Page::Settings, "settings"),
        task_page(tr("Task Settings…"), None, "tasks"),
        page(tr("Hotkey Settings…"), Page::Workflows, "keyboard"),
        run(if hotkeys { tr("Disable Hotkeys") } else { tr("Enable Hotkeys") }, A::ToggleHotkeys, cx),
        page(tr("Destination Settings…"), Page::Destinations, "cloud"),
        page(tr("Custom Uploaders…"), Page::CustomUploaders, "file"),
        Entry::Separator,
        run(tr("Screenshots Folder…"), A::OpenScreenshotsFolder, cx),
        run(tr("History…"), A::OpenHistory, cx),
    ];
    if crate::ui::archive_window::available(cx) {
        v.push(Item::new(tr("Archive…"), "archive").cmd(Command::ShowArchive).into());
    }
    let recent = recent(cx);
    if !recent.is_empty() {
        v.push(sub(tr("Recent Items"), "history", recent));
    }
    v.push(Entry::Separator);
    if cfg!(windows) && !elevated() {
        v.push(Item::new(tr("Restart as Administrator"), "shield").cmd(Command::RestartAsAdmin).into());
    }
    v.push(Item::new(tr("Actions Toolbar"), action_icon(&A::ActionsToolbar)).cmd(Command::run(A::ActionsToolbar)).checked(crate::ui::actions_toolbar::is_open(cx)).into());
    v.push(run(tr("Open Captare"), A::OpenMainWindow, cx));
    v.push(run(tr("Quit Captare"), A::Exit, cx));
    v
}

/// The actions toolbar's right-click menu.
pub fn toolbar(cx: &App) -> Vec<Entry> {
    let c = &AppState::config(cx).actions_toolbar;
    vec![
        Item::new(tr("Lock Position"), "lock").set(Setting::ToolbarLock).checked(c.lock_position).into(),
        Item::new(tr("Stay on Top"), "to-front").set(Setting::ToolbarOnTop).checked(c.stay_on_top).into(),
        Item::new(tr("Open at Start"), "play").set(Setting::ToolbarAtStart).checked(c.open_at_start).into(),
        Entry::Separator,
        Item::new(tr("Edit Buttons…"), "edit").cmd(Command::ShowSetting { search: tr("Actions Toolbar").into() }).into(),
        Entry::Separator,
        Item::new(tr("Close"), "close").cmd(Command::run(HotkeyAction::ActionsToolbar)).into(),
    ]
}

/// Whether Captare runs as administrator (asked once: it can't change).
fn elevated() -> bool {
    #[cfg(windows)]
    {
        static YES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *YES.get_or_init(captare_capture::is_elevated)
    }
    #[cfg(not(windows))]
    false
}

/// The saved actions of a row of buttons that work here; the others stay saved.
pub fn offered_here(actions: &[HotkeyAction]) -> Vec<HotkeyAction> {
    let window_tools = window_tools_work();
    actions.iter().filter(|a| a.offered(window_tools)).cloned().collect()
}

/// The actions of a row of buttons as they are now: those that work here, and while a
/// recording runs, the ones that start one stop it.
pub fn buttons(actions: &[HotkeyAction], cx: &App) -> Vec<HotkeyAction> {
    let recording = crate::ui::recording::is_recording(cx);
    offered_here(actions).into_iter().map(|a| if recording && starts_recording(&a) { HotkeyAction::StopRecording } else { a }).collect()
}

fn starts_recording(a: &HotkeyAction) -> bool {
    use HotkeyAction as A;
    matches!(
        a,
        A::ScreenRecord
            | A::ScreenRecordGif
            | A::ScreenRecordActiveWindow
            | A::ScreenRecordFullscreen
            | A::ScreenRecordCustomRegion
            | A::ScreenRecordGifCustomRegion
            | A::ScreenRecordGifActiveWindow
            | A::StartScreenRecordLastRegion
            | A::ScreenRecordGifLastRegion
            | A::RecordAudio
    )
}

/// The tray menu's buttons as entries, for menus the desktop draws (they have no buttons).
pub fn button_entries(cx: &App) -> Vec<Entry> {
    let mut v: Vec<Entry> = buttons(&AppState::config(cx).general.tray_buttons, cx).into_iter().map(|a| run(crate::i18n::action_label(&a), a, cx)).collect();
    if !v.is_empty() {
        v.push(Entry::Separator);
    }
    v
}

/// A name short enough for a button.
pub fn short_label(a: &HotkeyAction) -> String {
    use CaptureKind as C;
    use HotkeyAction as A;
    match a {
        A::Capture(C::Region) => tr("Region"),
        A::Capture(C::Fullscreen) => tr("Screen"),
        A::Capture(C::ActiveWindow | C::WindowPick) => tr("Window"),
        A::Capture(C::ActiveMonitor) => tr("Monitor"),
        A::Capture(C::LastRegion) => tr("Last Region"),
        A::Capture(C::CustomRegion) => tr("Custom Region"),
        A::ScreenRecord => tr("Record"),
        A::ScreenRecordGif => "GIF",
        A::StopRecording => tr("Stop"),
        A::OpenHistory => tr("History"),
        A::OpenScreenshotsFolder => tr("Folder"),
        A::OpenSettings => tr("Settings"),
        A::UploadFile | A::UploadFolder => tr("Upload"),
        A::Ocr => "OCR",
        A::RunWorkflow(name) => return name.clone(),
        _ => return crate::i18n::action_label(a),
    }
    .to_string()
}

/// What the menus show that isn't in the settings. Read in the background, as it takes the
/// history database and the window list.
#[derive(Default, Clone, PartialEq)]
struct Live {
    recent: Vec<Recent>,
    /// Open windows (id, title), where one can be captured without picking it.
    windows: Vec<(String, String)>,
}
impl gpui::Global for Live {}

#[derive(Clone, PartialEq)]
struct Recent {
    id: i64,
    name: String,
    icon: &'static str,
    keys: Vec<(Key, &'static str, &'static str)>,
}

fn live(cx: &App) -> &Live {
    static NONE: Live = Live { recent: Vec::new(), windows: Vec::new() };
    cx.try_global::<Live>().unwrap_or(&NONE)
}

fn shorten(s: &str, max: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= max { s } else { format!("{}…", s.chars().take(max - 1).collect::<String>().trim_end()) }
}

fn recent_of(e: HistoryEntry, archived: bool) -> Recent {
    let name = if e.file_name.is_empty() { e.best_url().unwrap_or_default() } else { &e.file_name };
    Recent { id: e.id, name: shorten(name, 50), icon: crate::ui::history_window::kind_icon(e.kind), keys: entry_menu::quick_keys(&e, archived) }
}

/// Read the recent items and the open windows again, and redraw the menus that show them.
pub fn refresh(cx: &mut App) {
    let st = AppState::get(cx);
    let (history, cap) = (st.history.clone(), st.capturer.clone());
    let (count, oldest_first) = (st.config.general.recent_items.min(50), st.config.general.recent_oldest_first);
    cx.spawn(async move |cx| {
        let new = cx
            .background_spawn(async move {
                let q = HistoryQuery { limit: count, ..Default::default() };
                let read = || -> anyhow::Result<Vec<(HistoryEntry, bool)>> {
                    if count == 0 {
                        return Ok(Vec::new());
                    }
                    let h = history.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
                    h.query(&q)?
                        .into_iter()
                        .map(|e| {
                            let archived = h.archived_for(e.id)?.is_some();
                            Ok((e, archived))
                        })
                        .collect()
                };
                let mut recent = read().unwrap_or_else(|e| {
                    log::warn!("no recent items in the menus: {e:#}");
                    Vec::new()
                });
                if oldest_first {
                    recent.reverse();
                }
                Live { recent: recent.into_iter().map(|(e, a)| recent_of(e, a)).collect(), windows: if cfg!(windows) { open_windows(&cap) } else { Vec::new() } }
            })
            .await;
        cx.update(|cx| {
            if *live(cx) != new {
                cx.set_global(new);
                crate::app::sync_tray(cx);
                crate::ui::tray_menu::redraw(cx);
                crate::ui::main_window::redraw(cx);
            }
        });
    })
    .detach();
}

/// The windows of other programs that are on the screen, topmost first.
fn open_windows(cap: &std::sync::Mutex<Option<captare_capture::Capturer>>) -> Vec<(String, String)> {
    // Not while a capture holds it: the list is a convenience.
    let Ok(guard) = cap.try_lock() else { return Vec::new() };
    let Some(all) = guard.as_ref().and_then(|c| c.windows().ok()) else { return Vec::new() };
    let own = std::process::id();
    all.into_iter().filter(|w| w.pid != Some(own) && !matches!(w.title.as_str(), "Taskbar" | "Program Manager") && !w.title.trim().is_empty()).map(|w| (w.id, w.title)).take(20).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_submenu_that_is_also_a_switch_starts_with_the_switch() {
        let set = Setting::AfterCapture(AfterCaptureTask::AddImageEffects);
        let i = Item::new("Effects", "effects").set(set.clone()).checked(true).sub(vec![Item::new("Preset", "effects").into()]);
        let sub = i.submenu().unwrap();
        assert!(matches!(&sub[0], Entry::Item(s) if s.items.is_none() && s.checked == Some(true) && s.cmd == Some(Command::Set { setting: set })));
        assert_eq!(sub.len(), 3);
        // Without a switch of its own the submenu is just its items.
        assert_eq!(Item::new("x", "image").sub(vec![Entry::Separator]).submenu().unwrap().len(), 1);
    }

    #[test]
    fn settings_leave_the_menu_open() {
        assert!(Item::new("", "").set(Setting::ShowCursor).keeps_open());
        assert!(Item::new("", "").set(Setting::AfterUpload(AfterUploadTask::OpenUrl)).keeps_open());
        assert!(Item::new("", "").set(Setting::Delay(3)).keeps_open());
        assert!(Item::new("", "").set(Setting::Destination(DataKind::Image, "imgur".into())).keeps_open());
        assert!(!Item::new("", "").cmd(Command::ShowArchive).keeps_open());
        let rate = Setting::FrameRate { gif: false, workflow: None, fps: 60, monitor: false };
        assert!(!Item::new("", "").set(rate).keeps_open());
    }

    #[test]
    fn the_recording_bar_frame_rate_is_saved_where_task_settings_shows_it() {
        use captare_core::task::TaskGroup;
        let set = |c: &mut captare_core::Config, gif, workflow: Option<&str>, fps, monitor| {
            Setting::FrameRate { gif, workflow: workflow.map(str::to_string), fps, monitor }.apply(c)
        };
        let mut c = captare_core::Config::default();
        let (video, gif) = (c.recording.fps, c.recording.gif_fps);
        // The defaults: videos and animations each keep their own.
        set(&mut c, false, None, 120, false);
        assert_eq!((c.recording.fps, c.recording.gif_fps), (120, gif));
        set(&mut c, true, None, 15, false);
        assert_eq!((c.recording.fps, c.recording.gif_fps), (120, 15));
        set(&mut c, false, None, 120, true);
        assert!(c.recording.fps_monitor && !c.recording.gif_fps_monitor);
        // A hotkey without its own recording settings uses (and changes) the defaults.
        let name = c.workflows[0].name.clone();
        set(&mut c, false, Some(&name), 144, false);
        assert_eq!((c.recording.fps, c.recording.fps_monitor), (144, false));
        assert_eq!(c.task_for(Some(&name)).recording.map(|r| r.fps), None);
        // One with its own: only that hotkey's rate changes.
        c.set_workflow_own(0, TaskGroup::Recording, true);
        set(&mut c, false, Some(&name), 240, false);
        assert_eq!(c.recording.fps, 144);
        assert_eq!(c.task_for(Some(&name)).recording.map(|r| r.fps), Some(240));
        assert_ne!(video, 240);
    }

    #[test]
    fn every_icon_exists() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icons/ui");
        let mut icons = vec!["grid", "timer", "history", "shield", "cloud", "archive", "keyboard", "open", "copy"];
        icons.extend(AfterCaptureTask::all().iter().map(|t| after_capture_icon(*t)));
        icons.extend(AfterUploadTask::all().iter().map(|t| after_upload_icon(*t)));
        icons.extend(tool_groups().iter().map(|g| g.icon));
        icons.extend(HotkeyAction::all().iter().map(action_icon));
        for i in icons {
            assert!(dir.join(format!("{i}.svg")).is_file(), "no icon {i}");
            // The tray menu on Linux asks the desktop for it by name.
            assert!(!crate::icon_theme::names(i).is_empty(), "no desktop icon for {i}");
        }
    }

    #[test]
    fn every_tool_is_offered() {
        let offered: Vec<HotkeyAction> = tool_groups().into_iter().flat_map(|g| g.tools.into_iter().map(|(_, a)| a)).collect();
        for a in HotkeyAction::all().iter().filter(|a| crate::ui::main_window::is_tool(a) && a.offered(window_tools_work())) {
            assert!(offered.contains(a), "{} is missing from Tools", a.id());
        }
        // The window tools are there only where they work, in Tools and in saved rows of buttons.
        for a in [HotkeyAction::BorderlessWindow, HotkeyAction::MouseHighlighter] {
            assert_eq!(offered.contains(&a), window_tools_work(), "{}", a.id());
            assert_eq!(offered_here(std::slice::from_ref(&a)).contains(&a), window_tools_work(), "{}", a.id());
        }
    }

    #[test]
    fn long_names_are_cut() {
        assert_eq!(shorten("a  b\nc", 10), "a b c");
        assert_eq!(shorten("abcdefgh", 5), "abcd…");
    }
}
