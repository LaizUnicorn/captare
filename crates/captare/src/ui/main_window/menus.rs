//! Flyout menus of the sidebar and the history context menu.

use super::*;

impl MainWindow {
    pub(super) fn capture_menu(&self, cx: &mut Context<Self>) -> Vec<MenuItem> {
        use CaptureKind as C;
        use HotkeyAction as A;
        let c = AppState::config(cx);
        let (show_cursor, delay) = (c.capture.show_cursor, c.task.capture_delay);
        // `Monitor(i)` indexes the capture backend's monitor order, which can differ from
        // gpui's display order; use the backend layout when it is known.
        let mut monitors: Vec<MenuItem> = match crate::ui::window::known_layout() {
            Some(l) => l
                .monitors
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    let label = trf!("Monitor {n} ({width}×{height}, {name})", n = i + 1, width = m.physical_width, height = m.physical_height, name = m.name);
                    run_item(&label, A::Capture(C::Monitor(i as u32)), "monitor", cx)
                })
                .collect(),
            None => cx
                .displays()
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    let s = d.bounds().size;
                    let label = trf!("Monitor {n} ({width}×{height})", n = i + 1, width = f32::from(s.width).round() as i64, height = f32::from(s.height).round() as i64);
                    run_item(&label, A::Capture(C::Monitor(i as u32)), "monitor", cx)
                })
                .collect(),
        };
        if !monitors.is_empty() {
            monitors.push(MenuItem::Separator);
        }
        monitors.push(run_item(tr("Active Monitor"), A::Capture(C::ActiveMonitor), "monitor", cx));
        let delays = [0u32, 1, 2, 3, 5, 10]
            .into_iter()
            .map(|d| {
                MenuItem::action(format!("{d} s"), move |_, cx| {
                    AppState::update_config(cx, |c| c.task.capture_delay = d as f32);
                    cx.refresh_windows();
                })
                .checked((delay - d as f32).abs() < 0.01)
            })
            .collect();
        vec![
            run_item(tr("Fullscreen"), A::Capture(C::Fullscreen), "fullscreen", cx),
            MenuItem::submenu(
                tr("Window"),
                vec![run_item(tr("Active Window"), A::Capture(C::ActiveWindow), "window", cx), run_item(tr("Pick Window…"), A::Capture(C::WindowPick), "select", cx)],
            )
            .icon("window"),
            MenuItem::submenu(tr("Monitor"), monitors).icon("monitor"),
            run_item(tr("Region…"), A::Capture(C::Region), "region", cx),
            run_item(tr("Region (Transparent)…"), A::Capture(C::RegionTransparent), "region", cx),
            run_item(tr("Region (Freehand)…"), A::Capture(C::RegionFreehand), "freehand", cx),
            run_item(tr("Last Region"), A::Capture(C::LastRegion), "last", cx),
            run_item(tr("Custom Region"), A::Capture(C::CustomRegion), "crop", cx),
            MenuItem::Separator,
            run_item(tr("Screen Recording…"), A::ScreenRecord, "record", cx),
            run_item(tr("Screen Recording (GIF)…"), A::ScreenRecordGif, "gif", cx),
            run_item(tr("Record Active Window"), A::ScreenRecordActiveWindow, "window", cx),
            run_item(tr("Record Entire Screen"), A::ScreenRecordFullscreen, "fullscreen", cx),
            run_item(tr("Stop Recording"), A::StopRecording, "stop", cx),
            MenuItem::Separator,
            run_item(tr("Scrolling Capture…"), A::ScrollingCapture, "scroll", cx),
            run_item(tr("Auto Capture…"), A::AutoCapture, "timer", cx),
            run_item(tr("Text Capture (OCR)…"), A::Ocr, "ocr", cx),
            MenuItem::Separator,
            MenuItem::action(tr("Show Cursor"), |_, cx| {
                AppState::update_config(cx, |c| c.capture.show_cursor = !c.capture.show_cursor);
                cx.refresh_windows();
            })
            .icon("cursor")
            .checked(show_cursor)
            .keep_open(true),
            MenuItem::submenu(trf!("Screenshot Delay: {delay} s", delay), delays).icon("timer"),
        ]
    }

    pub(super) fn upload_menu(&self, cx: &mut Context<Self>) -> Vec<MenuItem> {
        use HotkeyAction as A;
        vec![
            run_item(tr("Upload File…"), A::UploadFile, "file", cx),
            run_item(tr("Upload Folder…"), A::UploadFolder, "folder", cx),
            run_item(tr("Upload Clipboard…"), A::UploadClipboard, "clipboard", cx),
            run_item(tr("Upload Clipboard (Preview First)…"), A::UploadClipboardWithViewer, "clipboard", cx),
            run_item(tr("Upload Text…"), A::UploadText, "text", cx),
            run_item(tr("Upload URL…"), A::UploadUrl, "link", cx),
            run_item(tr("Drag and Drop Upload…"), A::DragDropUpload, "drop", cx),
            run_item(tr("Shorten URL…"), A::ShortenUrl, "link", cx),
            MenuItem::Separator,
            run_item(tr("Stop All Uploads"), A::StopUploads, "stop", cx),
        ]
    }

    pub(super) fn after_capture_menu(&self, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let c = AppState::config(cx);
        let after_capture = c.task.after_capture.clone();
        // A deleted preset falls back to the first one, as in the pipeline.
        let cur = c.task.effects_preset.clone().filter(|n| c.effect_preset(n).is_some()).or_else(|| c.effect_presets.first().map(|p| p.name.clone()));
        let preset_names: Vec<String> = c.effect_presets.iter().map(|p| p.name.clone()).collect();
        let mut v = Vec::new();
        for task in AfterCaptureTask::all() {
            let task = *task;
            let on = after_capture.contains(&task);
            let toggle = move |_: &mut Window, cx: &mut App| {
                let mut list = AppState::config(cx).task.after_capture.clone();
                crate::tray::toggle_task(&mut list, task);
                AppState::get(cx).commands.send(Command::SetAfterCapture { tasks: list });
            };
            if task == AfterCaptureTask::AddImageEffects {
                let mut presets: Vec<MenuItem> = preset_names
                    .iter()
                    .map(|p| {
                        let name = p.clone();
                        MenuItem::action(p.clone(), move |_, cx| {
                            let n = name.clone();
                            AppState::update_config(cx, |c| c.task.effects_preset = Some(n));
                            cx.refresh_windows();
                        })
                        .checked(cur.as_deref() == Some(p.as_str()))
                    })
                    .collect();
                if !presets.is_empty() {
                    presets.push(MenuItem::Separator);
                }
                presets.push(self.page_item(tr("Edit Presets…"), Page::Effects, "effects", cx));
                let mut row = MenuItem::submenu(tr(task.label()), presets).checked(on).on_click(toggle);
                if let Some(cur) = &cur {
                    row = row.detail(cur.clone());
                }
                v.push(row);
            } else {
                v.push(MenuItem::action(tr(task.label()), toggle).checked(on).keep_open(true));
            }
        }
        v.push(MenuItem::Separator);
        v.push(self.page_item(tr("After Capture Settings…"), Page::Tasks, "settings", cx));
        v
    }

    pub(super) fn after_upload_menu(&self, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let c = AppState::config(cx);
        let mut v: Vec<MenuItem> = AfterUploadTask::all()
            .iter()
            .map(|task| {
                let task = *task;
                MenuItem::action(tr(task.label()), move |_, cx| {
                    AppState::update_config(cx, |c| {
                        let l = &mut c.task.after_upload;
                        if let Some(i) = l.iter().position(|x| *x == task) {
                            l.remove(i);
                        } else {
                            l.push(task);
                        }
                    });
                    cx.refresh_windows();
                })
                .checked(c.task.after_upload.contains(&task))
                .keep_open(true)
            })
            .collect();
        v.push(MenuItem::Separator);
        v.push(self.page_item(tr("After Upload Settings…"), Page::AfterUpload, "settings", cx));
        v
    }

    pub(super) fn dest_submenu(&self, label: &str, ic: &'static str, kind: DataKind, cx: &App) -> MenuItem {
        let st = AppState::get(cx);
        let c = &st.config;
        let current = match kind {
            DataKind::Image => c.task.image_destination.clone(),
            DataKind::Text => c.task.text_destination.clone(),
            DataKind::File => c.task.file_destination.clone(),
            DataKind::Url => c.task.url_shortener.clone(),
        };
        let mut ups = st.registry.list(kind);
        ups.sort_by_key(|u| (category(u.category()).0, u.name().to_lowercase()));
        let mut items = Vec::new();
        let mut last = None;
        for u in ups {
            let cat = u.category();
            if last != Some(cat) {
                last = Some(cat);
                items.push(MenuItem::header(category(cat).1));
            }
            let id = u.id();
            let configured = u.is_configured(&c.uploader_options(&id), &st.secrets);
            let sel = id == current;
            let mut it = MenuItem::action(u.name().to_string(), move |_, cx| {
                let id = id.clone();
                AppState::update_config(cx, |c| match kind {
                    DataKind::Image => c.task.image_destination = id,
                    DataKind::Text => c.task.text_destination = id,
                    DataKind::File => c.task.file_destination = id,
                    DataKind::Url => c.task.url_shortener = id,
                });
                cx.refresh_windows();
            })
            .checked(sel);
            if !configured {
                it = it.detail_tone(tr("Needs setup"), Tone::Warning);
            }
            items.push(it);
        }
        let name = st.registry.get(&current).map(|u| u.name().to_string()).unwrap_or(current);
        MenuItem::submenu(label.to_string(), items).icon(ic).detail_tone(name, Tone::Accent)
    }

    pub(super) fn destinations_menu(&self, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let cur = AppState::config(cx).share_service.clone();
        let services = AppState::get(cx).registry.share_targets();
        let cur_name = services.iter().find(|s| s.id == cur).map(|s| s.name.to_string()).unwrap_or_else(|| cur.clone());
        let shares = services
            .iter()
            .map(|s| {
                let id = s.id.to_string();
                let sel = id == cur;
                MenuItem::action(s.name.to_string(), move |_, cx| {
                    let v = id.clone();
                    AppState::update_config(cx, |c| c.share_service = v);
                    cx.refresh_windows();
                })
                .checked(sel)
            })
            .collect();
        vec![
            self.dest_submenu(tr("Image Uploader"), "image", DataKind::Image, cx),
            self.dest_submenu(tr("Text Uploader"), "text", DataKind::Text, cx),
            self.dest_submenu(tr("File Uploader"), "file", DataKind::File, cx),
            self.dest_submenu(tr("URL Shortener"), "link", DataKind::Url, cx),
            MenuItem::submenu(tr("URL Sharing Service"), shares).icon("share").detail_tone(cur_name, Tone::Accent),
            MenuItem::Separator,
            self.page_item(tr("Destination Settings…"), Page::Destinations, "settings", cx),
            self.page_item(tr("Custom Uploader Settings…"), Page::CustomUploaders, "file", cx),
        ]
    }

    pub(super) fn tools_menu(&self, cx: &mut Context<Self>) -> Vec<MenuItem> {
        use HotkeyAction as A;
        let r = |l: &str, a: A, ic: &'static str| run_item(l, a, ic, cx);
        let screen = vec![
            MenuItem::header(tr("Screen & Color")),
            r(tr("Color Picker…"), A::ColorPicker, "palette"),
            r(tr("Measure…"), A::Ruler, "ruler"),
            r(tr("Mouse Highlighter…"), A::MouseHighlighter, "cursor"),
            r(tr("Pin to Screen…"), A::PinToScreen, "pin"),
            r(tr("Ruler…"), A::ClassicRuler, "ruler"),
            r(tr("Screen Color Picker…"), A::ScreenColorPicker, "color"),
            r(tr("Pin Clipboard Image"), A::PinToScreenFromClipboard, "clipboard"),
            r(tr("Pin Image File…"), A::PinToScreenFromFile, "pin"),
            r(tr("Close All Pinned Images"), A::PinToScreenCloseAll, "close"),
            r(tr("Scan QR Code on Screen…"), A::QrCodeScanScreen, "qr"),
            r(tr("Scan QR Code in Region…"), A::QrCodeScanRegion, "qr"),
            MenuItem::header(tr("System")),
            r(tr("Borderless Window…"), A::BorderlessWindow, "window"),
            r(tr("Clipboard Viewer…"), A::ClipboardViewer, "clipboard"),
            r(tr("Inspect Window…"), A::InspectWindow, "search"),
            r(tr("Monitor Test…"), A::MonitorTest, "test"),
        ];
        let images = vec![
            MenuItem::header(tr("Images")),
            r(tr("Background Remover…"), A::BackgroundRemover, "eraser"),
            r(tr("Icon Converter…"), A::IconConverter, "image"),
            r(tr("Image Beautifier…"), A::ImageBeautifier, "effects"),
            r(tr("Image Combiner…"), A::ImageCombiner, "combine"),
            r(tr("Image Comparer…"), A::ImageComparer, "split"),
            r(tr("Image Converter…"), A::ImageConverter, "image"),
            r(tr("Image Editor…"), A::ImageEditor, "edit"),
            r(tr("Image Effects…"), A::ImageEffects, "effects"),
            r(tr("Image Resizer…"), A::ImageResizer, "fit"),
            r(tr("Image Splitter…"), A::ImageSplitter, "split"),
            r(tr("Image Thumbnailer…"), A::ImageThumbnailer, "grid"),
            r(tr("Image Viewer…"), A::ImageViewer, "image"),
            r(tr("Image Watermark…"), A::ImageWatermark, "text"),
            r(tr("Photo Editor…"), A::PhotoEditor, "palette"),
            r(tr("Pixel Editor…"), A::PixelEditor, "pixelate"),
            r(tr("Image Metadata…"), A::ImageMetadata, "info"),
            r(tr("Strip Metadata…"), A::StripMetadata, "clear"),
        ];
        let other = vec![
            MenuItem::header(tr("Video")),
            r(tr("Animated GIF Maker…"), A::AnimatedGifMaker, "gif"),
            r(tr("Animated GIF Trimmer…"), A::AnimatedGifTrimmer, "cut"),
            r(tr("Video Converter…"), A::VideoConverter, "video"),
            r(tr("Video Player…"), A::VideoPlayer, "video"),
            r(tr("Video Thumbnailer…"), A::VideoThumbnailer, "grid"),
            r(tr("Video Trimmer…"), A::VideoTrimmer, "cut"),
            MenuItem::header(tr("Data & Text")),
            r(tr("Analyze Image…"), A::AnalyzeImage, "search"),
            r(tr("Hash Checker…"), A::HashChecker, "hash"),
            r(tr("Index Folder…"), A::DirectoryIndexer, "folder"),
            r(tr("OCR…"), A::Ocr, "ocr"),
            r(tr("QR Code…"), A::QrCode, "qr"),
            r(tr("Remote Storage Browser…"), A::RemoteStorageBrowser, "cloud"),
        ];
        vec![MenuItem::Columns(vec![screen, images, other])]
    }

    pub(super) fn workflows_menu(&self, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let mut v: Vec<MenuItem> = AppState::config(cx)
            .workflows
            .iter()
            .filter(|w| w.enabled)
            .map(|w| {
                let name = w.name.clone();
                MenuItem::action(w.name.clone(), move |_, cx| AppState::get(cx).commands.send(Command::run(HotkeyAction::RunWorkflow(name.clone()))))
                    .icon("workflow")
                    .shortcut(w.shortcut.clone())
            })
            .collect();
        if !v.is_empty() {
            v.push(MenuItem::Separator);
        }
        v.push(self.page_item(tr("Add Workflows from Hotkey Settings…"), Page::Workflows, "keyboard", cx));
        v
    }

    /// ShareX-style history context menu. Entries whose data is missing are omitted.
    pub(super) fn history_menu(&self, id: i64, cx: &mut Context<Self>) -> Option<Vec<MenuItem>> {
        let e = self.history.iter().find(|e| e.id == id)?.clone();
        let file = e.file_path.clone().filter(|p| p.exists());
        let folder = file.as_ref().and_then(|p| p.parent().map(|p| p.to_path_buf()));
        let is_image = e.kind == EntryKind::Image && file.is_some();
        let urls = [(tr("URL"), e.url.clone()), (tr("Short URL"), e.short_url.clone()), (tr("Thumbnail URL"), e.thumbnail_url.clone()), (tr("Deletion URL"), e.deletion_url.clone())];
        let copy = |label: &str, ic: &'static str, text: String| send_item(label, ic, Command::CopyText { text });

        let mut open = Vec::new();
        for (l, u) in &urls {
            if let Some(u) = u {
                open.push(send_item(l, "link", Command::OpenUrl { url: u.clone() }));
            }
        }
        if let Some(f) = &file {
            open.push(send_item(tr("File"), "open", Command::OpenPath { path: f.clone() }));
        }
        if let Some(d) = &folder {
            open.push(send_item(tr("Folder"), "folder", Command::OpenPath { path: d.clone() }));
        }

        let mut copies = Vec::new();
        for (l, u) in &urls {
            if let Some(u) = u {
                copies.push(copy(l, "link", u.clone()));
            }
        }
        if !copies.is_empty() {
            copies.push(MenuItem::Separator);
        }
        if let Some(f) = file.clone().filter(|_| is_image) {
            copies.push(
                MenuItem::action(tr("Image"), move |_, cx| {
                    let f = f.clone();
                    cx.background_spawn(async move {
                        let r = captare_image::encode::open(&f).and_then(|img| captare_image::encode::encode_png(&img)).and_then(captare_capture::clipboard::set_image_png);
                        if let Err(e) = r {
                            log::error!("copy image: {e:#}");
                        }
                    })
                    .detach();
                })
                .icon("image"),
            );
        }
        if let Some(f) = file.clone() {
            let f2 = f.clone();
            copies.push(
                MenuItem::action(tr("File"), move |_, cx| {
                    let f = f2.clone();
                    cx.background_spawn(async move {
                        if let Err(e) = captare_capture::clipboard::set_files(vec![f]) {
                            log::error!("copy file: {e:#}");
                        }
                    })
                    .detach();
                })
                .icon("file"),
            );
            copies.push(copy(tr("File Path"), "file", f.display().to_string()));
        }
        copies.push(copy(tr("File Name"), "file", e.file_name.clone()));
        if let Some(d) = &folder {
            copies.push(copy(tr("Folder Path"), "folder", d.display().to_string()));
        }
        if let Some(u) = e.url.clone().or(e.short_url.clone()) {
            let name = e.file_name.replace(']', "\\]");
            let hname = html_escape(&e.file_name);
            let hu = html_escape(&u);
            copies.push(MenuItem::Separator);
            copies.push(copy(tr("Markdown Image"), "text", format!("![{name}]({u})")));
            copies.push(copy(tr("Markdown Link"), "text", format!("[{name}]({u})")));
            copies.push(copy(tr("HTML Image"), "text", format!("<img src=\"{hu}\" alt=\"{hname}\">")));
            copies.push(copy(tr("HTML Link"), "text", format!("<a href=\"{hu}\">{hname}</a>")));
            copies.push(copy(tr("BBCode Image"), "text", format!("[img]{u}[/img]")));
            copies.push(copy(tr("BBCode Link"), "text", format!("[url={u}]{}[/url]", e.file_name)));
        }

        let mut items = Vec::new();
        if !open.is_empty() {
            items.push(MenuItem::submenu(tr("Open"), open).icon("open"));
        }
        items.push(MenuItem::submenu(tr("Copy"), copies).icon("copy"));
        if let Some(f) = &file {
            let f2 = f.clone();
            items.push(MenuItem::action(tr("Upload File"), move |_, cx| crate::pipeline::upload_files(vec![f2.clone()], None, cx)).icon("upload"));
            if is_image {
                items.push(send_item(tr("Edit Image"), "edit", Command::EditImage { path: f.clone() }));
                items.push(send_item(tr("Pin to Screen"), "pin", Command::PinImage { path: f.clone() }));
            }
            items.push(send_item(tr("Show in Folder"), "folder", Command::RevealPath { path: f.clone() }));
        }
        let fav = !e.favorite;
        items.push(
            MenuItem::action(if e.favorite { tr("Remove from Favorites") } else { tr("Add to Favorites") }, move |_, cx| {
                let hist = AppState::get(cx).history.clone();
                cx.spawn(async move |cx| {
                    cx.background_spawn(async move {
                        if let Ok(h) = hist.lock()
                            && let Err(e) = h.set_favorite(id, fav)
                        {
                            log::error!("history: {e:#}");
                        }
                    })
                    .await;
                    cx.update(refresh_history);
                })
                .detach();
            })
            .icon("star"),
        );
        items.push(MenuItem::Separator);
        let mut del = vec![MenuItem::action(tr("Remove from History"), move |_, cx| delete_entry(id, None, cx)).icon("close")];
        if let Some(f) = file {
            let confirm = self.delete_confirm;
            let ent = cx.entity();
            del.push(
                MenuItem::action(if confirm { tr("Click again to confirm") } else { tr("Delete File and Remove from History") }, move |_, cx| {
                    if confirm {
                        delete_entry(id, Some(f.clone()), cx);
                    } else {
                        ent.update(cx, |mw, _| mw.delete_confirm = true);
                    }
                })
                .icon("trash")
                .danger(true)
                .keep_open(!confirm),
            );
        }
        items.push(MenuItem::submenu(tr("Delete"), del).icon("trash"));
        Some(items)
    }
}
