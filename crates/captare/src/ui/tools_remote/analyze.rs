//! Analyze image (ShareX "Analyze image"): opt-in description of an image by a
//! user-configured AI provider.

use captare_core::ai_providers::{CustomProvider, MICROSOFT, PROVIDERS};
use captare_upload::ai::{self, Credentials, models};

use super::*;

/// Describe an image with the configured AI provider (opt-in; network on the background executor).
pub async fn analyze_image(png: Vec<u8>, cx: &mut gpui::AsyncApp) -> anyhow::Result<String> {
    let (settings, keys, http) = cx.update(|cx| {
        let st = AppState::get(cx);
        (st.config.ai.clone(), Credentials::saved(&st.config.ai, &st.secrets), st.config.upload.clone())
    });
    if http.off() {
        let how = if captare_core::policy::get().no_uploads { tr("The administrator of this computer turned it off.") } else { tr("Turn it back on in Settings, under Uploads & Privacy.") };
        anyhow::bail!("{} {how}", tr("Uploads are turned off."));
    }
    if let Some(why) = not_ready(&settings, &keys) {
        anyhow::bail!("{why}");
    }
    let prompt = settings.prompt.clone();
    cx.background_spawn(async move { ai::describe_image(&settings, &keys, &http, &png, &prompt) }).await
}

fn provider_removed_notice() -> &'static str {
    tr("Amazon Bedrock was removed. Choose another provider under Provider in Tools → Analyze Image, then click Save Settings.")
}

/// Why an image can't be sent with the saved settings.
fn not_ready(settings: &AiSettings, keys: &Credentials) -> Option<&'static str> {
    if settings.provider_removed() {
        return Some(provider_removed_notice());
    }
    (!keys.complete() && !ai::key_is_optional(settings)).then(|| tr("AI image analysis is not configured: set an API key in Tools → Analyze Image…"))
}

/// What the window still needs before it can send an image.
fn missing(settings: &AiSettings, keys: &Credentials) -> Option<&'static str> {
    if settings.provider_removed() {
        Some(provider_removed_notice())
    } else if !keys.complete() && !ai::key_is_optional(settings) {
        Some(tr("Set an API key in the settings below first (nothing has been sent)"))
    } else if settings.base_url.is_empty() && AiSettings::default_base_url(&settings.provider).is_empty() {
        Some(tr("Set the address in the settings below first (nothing has been sent)"))
    } else if settings.model.is_empty() && AiSettings::default_model(&settings.provider).is_empty() {
        Some(tr("Choose a model in the settings below first (nothing has been sent)"))
    } else {
        None
    }
}

/// Whether `sent` is still the image in the window: an answer about another is not shown.
fn is_shown(shown: Option<&Arc<Vec<u8>>>, sent: &Arc<Vec<u8>>) -> bool {
    shown.is_some_and(|s| Arc::ptr_eq(s, sent))
}

/// The list that is unfolded.
#[derive(Clone, Copy, PartialEq)]
enum Open {
    Nothing,
    Providers,
    Models,
}

struct Analyze {
    png: Option<Arc<Vec<u8>>>,
    preview: Option<Arc<RenderImage>>,
    stale: Vec<Arc<RenderImage>>,
    image_size: (u32, u32),
    source: String,
    prompt: Entity<EditableTextState>,
    base_url: Entity<EditableTextState>,
    model: Entity<EditableTextState>,
    api_key: Entity<EditableTextState>,
    custom_name: Entity<EditableTextState>,
    /// As shown, saved with "Save Settings". The text fields have the newest address,
    /// model and name.
    ai: AiSettings,
    has_key: bool,
    open: Open,
    /// The provider's own list of models, when there is one.
    models: Option<Vec<models::Model>>,
    models_busy: bool,
    models_error: Option<String>,
    result: String,
    busy: bool,
    status: String,
    error: bool,
}

pub fn open_analyze(file: Option<PathBuf>, cx: &mut App) {
    let opts = window_options(tr("Analyze Image"), 940.0, 640.0, (620.0, 460.0), cx);
    let res = crate::ui::window::open(cx, opts, |_, cx| {
        cx.new(|cx| {
            let st = AppState::get(cx);
            let mut ai = st.config.ai.clone();
            if ai.is_unused(&st.secrets) {
                // The first settings are older than the providers' own entries.
                ai.select(ai_providers::OPENAI);
            }
            let has_key = Credentials::saved(&ai, &st.secrets).complete();
            let mut a = Analyze {
                png: None,
                preview: None,
                stale: vec![],
                image_size: (0, 0),
                source: String::new(),
                prompt: new_text(&ai.prompt, cx),
                base_url: new_text(&ai.base_url, cx),
                model: new_text(&ai.model, cx),
                api_key: new_text("", cx),
                custom_name: new_text("", cx),
                ai,
                has_key,
                open: Open::Nothing,
                models: None,
                models_busy: false,
                models_error: None,
                result: String::new(),
                busy: false,
                status: String::new(),
                error: false,
            };
            a.show_settings(cx);
            if let Some(p) = file {
                a.load_file(p, cx);
            }
            a
        })
    });
    if let Err(e) = res {
        log::error!("cannot open analyze window: {e:#}");
    }
}

impl Analyze {
    fn set_image(&mut self, img: image::RgbaImage, png: Vec<u8>, source: String) {
        self.image_size = img.dimensions();
        // Shown smaller when a side is longer than one texture can be.
        if let Some(old) = self.preview.replace(crate::ui::tools::render_to_fit(&img)) {
            self.stale.push(old);
        }
        self.png = Some(Arc::new(png));
        self.source = source;
        self.result.clear();
        self.error = false;
        self.status.clear();
    }

    fn load_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.status = tr("Loading image…").into();
        cx.spawn(async move |this, cx| {
            let p = path.clone();
            let r = cx
                .background_spawn(async move {
                    let img = captare_image::encode::open(&p)?;
                    let png = captare_image::encode::encode_png(&img)?;
                    anyhow::Ok((img, png))
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok((img, png)) => v.set_image(img, png, path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
                    Err(e) => {
                        crate::trail::error("image analysis: cannot open the image", &e);
                        v.error = true;
                        v.status = trf!("Cannot open image: {error}", error = format!("{e:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_file(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(tr("Choose an image"), false, false, IMAGE_FILTER) }).await;
            let _ = this.update(cx, |v, cx| match r {
                Ok(files) => {
                    if let Some(f) = files.into_iter().next() {
                        v.load_file(f, cx);
                    }
                }
                Err(e) => {
                    crate::trail::error("file dialog failed", &e);
                    v.error = true;
                    v.status = format!("{e:#}");
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn capture_region(&mut self, cx: &mut Context<Self>) {
        if AppState::get(cx).overlay_open {
            log::info!("image analysis: no capture, an overlay is already open");
            return;
        }
        cx.spawn(async move |this, cx| {
            let (shots, windows) = match crate::pipeline::grab(cx, true).await {
                Ok(v) => v,
                Err(e) => {
                    crate::trail::error("image analysis: capture failed", &e);
                    let _ = this.update(cx, |v, cx| {
                        v.error = true;
                        v.status = trf!("Capture failed: {error}", error = format!("{e:#}"));
                        cx.notify();
                    });
                    return;
                }
            };
            let Some(res) = crate::pipeline::run_overlay(crate::ui::overlay::OverlayMode::Select, shots, windows, cx).await else {
                return;
            };
            let (shots, region) = (res.shots.clone(), res.region);
            let r = cx
                .background_spawn(async move {
                    let img = captare_capture::stitch(&shots, region);
                    let png = captare_image::encode::encode_png(&img)?;
                    anyhow::Ok((img, png))
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok((img, png)) => v.set_image(img, png, tr("Captured Region").into()),
                    Err(e) => {
                        crate::trail::error("image analysis: cannot use the captured region", &e);
                        v.error = true;
                        v.status = format!("{e:#}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The settings as they are in the window.
    fn current_settings(&self, cx: &App) -> AiSettings {
        let saved = &AppState::config(cx).ai;
        let mut s = self.ai.clone();
        s.max_tokens = saved.max_tokens;
        s.thinking_tokens = saved.thinking_tokens;
        s.base_url = text_of(&self.base_url, cx).trim().to_string();
        s.model = text_of(&self.model, cx).trim().to_string();
        s.prompt = text_of(&self.prompt, cx);
        let name = text_of(&self.custom_name, cx).trim().to_string();
        if let Some(c) = s.custom.iter_mut().find(|c| c.id == s.provider) {
            c.name = if name.is_empty() { tr("Custom Provider").to_string() } else { name };
        }
        s
    }

    /// Fill the fields for the provider in `self.ai`.
    fn show_settings(&mut self, cx: &mut Context<Self>) {
        let ai = self.ai.clone();
        let name = ai.custom(&ai.provider).map(|c| c.name.clone()).unwrap_or_default();
        for (field, text) in [(&self.base_url, ai.base_url.as_str()), (&self.model, &ai.model), (&self.custom_name, &name)] {
            field.update(cx, |t, cx| t.emplace(text, cx));
        }
        self.clear_typed_key(cx);
        self.has_key = Credentials::saved(&ai, &AppState::get(cx).secrets).complete();
        self.show_kept_models(cx);
    }

    fn clear_typed_key(&mut self, cx: &mut Context<Self>) {
        self.api_key.update(cx, |t, cx| t.emplace("", cx));
    }

    fn typed_key(&self, cx: &App) -> String {
        text_of(&self.api_key, cx).trim().to_string()
    }

    /// The saved key, or the one typed now in its place.
    fn credentials(&self, settings: &AiSettings, cx: &App) -> Credentials {
        let mut keys = Credentials::saved(settings, &AppState::get(cx).secrets);
        let typed = self.typed_key(cx);
        if !typed.is_empty() {
            keys.api_key = typed;
        }
        keys
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let s = self.current_settings(cx);
        self.ai = s.clone();
        let id = s.provider.clone();
        AppState::update_config(cx, |c| c.ai = s);
        let typed = self.typed_key(cx);
        if !typed.is_empty() {
            let st = AppState::get_mut(cx);
            st.secrets.set(ai_providers::secret(&id, "api_key"), typed);
            let saved = st.secrets.save();
            crate::app::report_save(&saved, cx);
            self.clear_typed_key(cx);
        }
        self.has_key = Credentials::saved(&self.ai, &AppState::get(cx).secrets).complete();
        self.error = false;
        self.status = tr("Settings saved").into();
        cx.notify();
    }

    fn clear_key(&mut self, cx: &mut Context<Self>) {
        let id = self.ai.provider.clone();
        let st = AppState::get_mut(cx);
        let has_own = st.secrets.get(&ai_providers::secret(&id, "api_key")).is_some();
        let old = !has_own && self.ai.owns_old_key(&id);
        st.secrets.set(ai_providers::secret(&id, "api_key"), "");
        if old {
            st.secrets.set(ai_providers::OLD_KEY, "");
        }
        let saved = st.secrets.save();
        crate::app::report_save(&saved, cx);
        self.has_key = false;
        self.error = false;
        self.status = tr("API key removed").into();
        cx.notify();
    }

    fn set_provider(&mut self, id: &str, cx: &mut Context<Self>) {
        self.open = Open::Nothing;
        if id != self.ai.provider {
            // Don't go on saying that the provider is gone once another one is chosen.
            if self.ai.provider_removed() {
                self.error = false;
                self.status = Default::default();
            }
            self.ai = self.current_settings(cx);
            self.ai.select(id);
            self.show_settings(cx);
        }
        cx.notify();
    }

    fn add_custom(&mut self, cx: &mut Context<Self>) {
        let id = self.ai.next_custom_id(&AppState::get(cx).secrets);
        self.ai.custom.push(CustomProvider { id: id.clone(), name: String::new(), anthropic: false });
        self.set_provider(&id, cx);
    }

    /// Remove the custom provider that is shown, with its key.
    fn remove_custom(&mut self, cx: &mut Context<Self>) {
        let id = self.ai.provider.clone();
        self.ai.forget_custom(&id);
        if AppState::config(cx).ai.custom(&id).is_some() {
            AppState::update_config(cx, |c| c.ai.forget_custom(&id));
        }
        let st = AppState::get_mut(cx);
        if st.secrets.has_any_for(&format!("ai.{id}")) {
            st.secrets.set(ai_providers::secret(&id, "api_key"), "");
            let saved = st.secrets.save();
            crate::app::report_save(&saved, cx);
        }
        self.show_settings(cx);
        self.error = false;
        self.status = tr("Provider removed").into();
        cx.notify();
    }

    /// Show the list of models from the last time the provider was asked. Returns whether
    /// it is still new enough.
    fn show_kept_models(&mut self, cx: &App) -> bool {
        let kept = models::cached(&self.current_settings(cx));
        let fresh = kept.as_ref().is_some_and(|(_, fresh)| *fresh);
        self.models = kept.map(|(m, _)| m);
        self.models_error = None;
        fresh
    }

    fn toggle_models(&mut self, cx: &mut Context<Self>) {
        self.open = if self.open == Open::Models { Open::Nothing } else { Open::Models };
        if self.open == Open::Models && !self.show_kept_models(cx) {
            self.load_models(cx);
        }
        cx.notify();
    }

    /// Ask the provider for its models, if there is something to ask it with.
    fn load_models(&mut self, cx: &mut Context<Self>) {
        let settings = self.current_settings(cx);
        let keys = self.credentials(&settings, cx);
        if self.models_busy || !models::can_list(&settings) || !(keys.complete() || ai::key_is_optional(&settings)) {
            return;
        }
        if settings.base_url.is_empty() {
            return;
        }
        let http = AppState::config(cx).upload.clone();
        if http.off() {
            let how = if captare_core::policy::get().no_uploads { tr("The administrator of this computer turned it off.") } else { tr("Turn it back on in Settings, under Uploads & Privacy.") };
            self.models_error = Some(format!("{} {how}", tr("Uploads are turned off.")));
            cx.notify();
            return;
        }
        self.models_busy = true;
        self.models_error = None;
        cx.spawn(async move |this, cx| {
            let asked = settings.clone();
            let r = cx
                .background_spawn(async move {
                    let found = models::list(&settings, &keys, &http)?;
                    models::keep(&settings, &found);
                    anyhow::Ok(found)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.models_busy = false;
                let now = v.current_settings(cx);
                if (&now.provider, &now.base_url, now.format()) == (&asked.provider, &asked.base_url, asked.format()) {
                    match r {
                        Ok(found) => v.models = Some(found),
                        Err(e) => {
                            crate::trail::error("image analysis: cannot load the list of models", &e);
                            v.models_error = Some(format!("{e:#}"));
                        }
                    }
                } else if v.open == Open::Models {
                    // Another provider was chosen meanwhile.
                    v.load_models(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The models to choose from: the provider's own list, else the built-in one.
    fn shown_models(&self) -> Vec<models::Model> {
        match &self.models {
            Some(m) => m.clone(),
            None => models::built_in(&self.ai.provider).iter().map(|id| models::Model { id: id.to_string(), name: String::new() }).collect(),
        }
    }

    fn analyze(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(png) = self.png.clone() else {
            self.error = true;
            self.status = tr("Choose or capture an image first").into();
            cx.notify();
            return;
        };
        let settings = self.current_settings(cx);
        let keys = self.credentials(&settings, cx);
        if let Some(missing) = missing(&settings, &keys) {
            self.error = true;
            self.status = missing.into();
            cx.notify();
            return;
        }
        let http = AppState::config(cx).upload.clone();
        if http.off() {
            let how = if captare_core::policy::get().no_uploads { tr("The administrator of this computer turned it off.") } else { tr("Turn it back on in Settings, under Uploads & Privacy.") };
            self.error = true;
            self.status = format!("{} {how}", tr("Uploads are turned off."));
            cx.notify();
            return;
        }
        let prompt = settings.prompt.clone();
        let host = destination(&settings);
        self.busy = true;
        self.error = false;
        log::info!("image analysis: sending {} bytes to {host} ({}, model {})", png.len(), settings.provider, settings.model);
        self.status = trf!("Sending image to {host}…", host);
        cx.notify();
        let at = std::time::Instant::now();
        cx.spawn(async move |this, cx| {
            let sent = png.clone();
            let r = cx.background_spawn(async move { ai::describe_image(&settings, &keys, &http, &png, &prompt) }).await;
            match &r {
                Ok(text) => log::info!("image analysis: answered with {} characters in {} ms", text.chars().count(), crate::trail::ms(at)),
                Err(e) => crate::trail::error(&format!("image analysis failed after {} ms", crate::trail::ms(at)), e),
            }
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match r {
                    _ if !is_shown(v.png.as_ref(), &sent) => log::info!("image analysis: the answer is left out, another image is shown now"),
                    Ok(text) => {
                        v.result = text;
                        v.status = tr("Done").into();
                    }
                    Err(e) => {
                        v.error = true;
                        v.status = trf!("Analysis failed: {error}", error = format!("{e:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn preview_panel(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let img = self.preview.clone();
        let (iw, ih) = (self.image_size.0 as f32, self.image_size.1 as f32);
        let caption = if self.preview.is_some() { format!("{}  ·  {} × {}", self.source, self.image_size.0, self.image_size.1) } else { String::new() };
        let area = div().flex_1().min_h_0().rounded(px(t.radius + 2.0)).border_1().border_color(t.border).bg(t.bg_alt).overflow_hidden().child(match img {
            Some(img) => canvas(
                |_, _, _| {},
                move |b: Bounds<Pixels>, _, w, _| {
                    let pad = px(12.0);
                    let inner = Bounds::new(point(b.origin.x + pad, b.origin.y + pad), size(b.size.width - pad * 2.0, b.size.height - pad * 2.0));
                    let s = (f32::from(inner.size.width) / iw.max(1.0)).min(f32::from(inner.size.height) / ih.max(1.0)).min(1.0);
                    let r = Bounds::centered_at(inner.center(), size(px(iw * s), px(ih * s)));
                    let _ = w.paint_image(b, r, Default::default(), 0.0, img.clone(), 0, false);
                },
            )
            .size_full()
            .into_any_element(),
            None => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .child(icon("image", t.text_muted, 36.0))
                .child(muted(tr("Open an image or capture a region"), t))
                .into_any_element(),
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .flex_1()
            .min_w(px(260.0))
            .h_full()
            .p_4()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(icon_text_button("an-open", "open", tr("Open Image…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick_file(cx))))
                    .child(icon_text_button("an-cap", "region", tr("Capture Region…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.capture_region(cx)))),
            )
            .child(area)
            .when(!caption.is_empty(), |d| d.child(div().text_xs().text_color(t.text_muted).truncate().child(caption)))
    }

    fn side(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let model = text_of(&self.model, cx);
        let current = self.current_settings(cx);
        let provider_name = provider_label(&current, &current.provider);
        let summary = match model.trim() {
            "" if AiSettings::default_model(&current.provider).is_empty() => provider_name,
            "" => format!("{provider_name} · {}", tr("default model")),
            model => format!("{provider_name} · {model}"),
        };
        let result = self.result.clone();
        let result_copy = result.clone();
        let can_analyze = self.png.is_some() && !self.busy;
        let prompt = text_area("an-prompt")
            .state(self.prompt.downgrade())
            .placeholder(tr("What should the model do with the image?"))
            .placeholder_color(t.text_muted)
            .caret_color(hsla(t.accent))
            .size_full()
            .whitespace_normal()
            .overflow_scroll()
            .px_3()
            .py_2()
            .rounded(px(t.radius))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .text_sm()
            .text_color(t.text);

        let analyze_btn = icon_text_button("an-go", "magnify", if self.busy { tr("Analyzing…") } else { tr("Analyze") }, ButtonKind::Primary, t);
        let analyze_btn = if can_analyze { analyze_btn.on_click(cx.listener(|v, _, _, cx| v.analyze(cx))) } else { analyze_btn.opacity(0.5).cursor_default() };

        let result_box = crate::ui::scroll::scrolls("result-bar", div()
            .id("an-result")
            .flex_none()
            .min_h(px(120.0))
            .max_h(px(260.0))
            .p_3()
            .rounded(px(t.radius))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .text_sm()
            .when(result.is_empty(), |d| d.text_color(t.text_muted).child(tr("The description will appear here.")))
            .when(!result.is_empty(), |d| d.text_color(t.text).child(crate::ui::tools::breakable(&result))));

        let settings = self.settings_card(&current, t, cx);

        div()
            .id("an-side")
            .w(px(380.0))
            .flex_none()
            .h_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .bg(t.bg_alt)
            .border_l_1()
            .border_color(t.border)
            .child(div().flex().items_center().justify_between().child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(tr("Prompt"))).child(badge(summary, t.accent)))
            // Placed absolutely: measured any other way, the text can keep the wrapping of its
            // narrowest size (one word a line).
            .child(div().relative().flex_none().w_full().h(px(96.0)).child(div().absolute().inset_0().child(prompt)))
            .child(div().flex().flex_none().gap_2().child(analyze_btn))
            .child(div().flex().items_center().justify_between().child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(tr("Result"))).when(
                !result_copy.is_empty(),
                |d| {
                    d.child(icon_text_button("an-copy", "copy", tr("Copy"), ButtonKind::Ghost, t).h(px(26.0)).on_click(move |_, _, cx| {
                        let s = result_copy.clone();
                        cx.background_spawn(async move { crate::trail::failed("cannot copy the text", captare_capture::clipboard::set_text(s)) }).detach();
                    }))
                },
            ))
            .child(result_box)
            .child(settings)
    }
}

/// The provider's name; the entry from before the others had their own is described.
fn provider_label(ai: &AiSettings, id: &str) -> String {
    if id == AiSettings::OPENAI {
        tr("OpenAI-compatible").to_string()
    } else {
        let n = ai.provider_name(id);
        if n.trim().is_empty() { tr("Custom Provider").to_string() } else { n }
    }
}

/// Where the image goes, for display. Empty when that isn't known yet.
fn destination(ai: &AiSettings) -> String {
    let raw = if ai.base_url.is_empty() { AiSettings::default_base_url(&ai.provider) } else { &ai.base_url };
    let h = host_of(raw);
    if ai.provider == MICROSOFT && ai.model.to_ascii_lowercase().contains("claude")
        && let Some(p) = h.strip_suffix(".openai.azure.com")
    {
        return format!("{p}.services.ai.azure.com");
    }
    h
}

/// Which of `all` fit what is typed. All of them do while that is one of them.
fn matching<'a>(all: &'a [models::Model], typed: &str) -> Vec<&'a models::Model> {
    let typed = typed.trim().to_lowercase();
    if typed.is_empty() || all.iter().any(|m| m.id.to_lowercase() == typed) {
        return all.iter().collect();
    }
    all.iter().filter(|m| m.id.to_lowercase().contains(&typed) || m.name.to_lowercase().contains(&typed)).collect()
}

impl Analyze {
    /// A row of an unfolded list.
    fn choice(id: String, label: String, note: &str, chosen: bool, t: &Theme) -> gpui::Stateful<gpui::Div> {
        let hover = t.surface_hover;
        div()
            .id(ElementId::Name(id.into()))
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_2()
            .py(px(5.0))
            .rounded(px(t.radius))
            .text_sm()
            .text_color(t.text)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(div().size(px(14.0)).flex_none().when(chosen, |d| d.child(icon("check", t.accent, 14.0))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(crate::ui::tools::breakable(&label))
                    .when(!note.is_empty(), |d| d.child(div().text_xs().text_color(t.text_muted).child(crate::ui::tools::breakable(note)))),
            )
    }

    fn list_box(id: &'static str, t: &Theme) -> gpui::Stateful<gpui::Div> {
        div().id(id).flex().flex_col().flex_none().max_h(px(260.0)).p_1().rounded(px(t.radius)).border_1().border_color(t.border).bg(t.surface)
    }

    fn provider_picker(&self, current: &AiSettings, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let open = self.open == Open::Providers;
        let hover = t.surface_hover;
        let shown = div()
            .id("an-provider")
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py(px(6.0))
            .rounded(px(t.radius))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .text_sm()
            .text_color(t.text)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(|v, _, _, cx| {
                v.open = if v.open == Open::Providers { Open::Nothing } else { Open::Providers };
                cx.notify();
            }))
            .child(div().flex_1().min_w_0().truncate().child(provider_label(current, &current.provider)))
            .child(icon(if open { "chevron-up" } else { "chevron-down" }, t.text_muted, 12.0));
        if !open {
            return div().child(shown);
        }
        let head = |label: &'static str| div().flex_none().px_2().pt_2().pb_1().text_xs().text_color(t.text_muted).child(label);
        let mut list = Self::list_box("an-providers", t);
        let row = |id: String, label: String, cx: &mut Context<Self>| {
            let chosen = id == current.provider;
            Self::choice(format!("an-provider-{id}"), label, "", chosen, t).on_click(cx.listener(move |v, _, _, cx| v.set_provider(&id, cx)))
        };
        for p in PROVIDERS.iter().filter(|p| !p.local && p.id != AiSettings::OPENAI) {
            list = list.child(row(p.id.into(), p.name.into(), cx));
        }
        list = list.child(head(tr("On This Computer or in Your Network")));
        for p in PROVIDERS.iter().filter(|p| p.local) {
            list = list.child(row(p.id.into(), p.name.into(), cx));
        }
        list = list.child(head(tr("Other Providers")));
        list = list.child(row(AiSettings::OPENAI.into(), provider_label(current, AiSettings::OPENAI), cx));
        for c in &current.custom {
            list = list.child(row(c.id.clone(), c.name.clone(), cx));
        }
        let add = icon_text_button("an-add", "plus", tr("Add Custom Provider"), ButtonKind::Ghost, t).on_click(cx.listener(|v, _, _, cx| v.add_custom(cx)));
        div().flex().flex_col().gap_1().child(shown).child(crate::ui::scroll::scrolls("providers-bar", list)).child(div().flex().child(add))
    }

    fn model_picker(&self, current: &AiSettings, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let open = self.open == Open::Models;
        let placeholder = if current.provider == MICROSOFT { tr("Name of your deployment") } else { tr("Choose a model or type its name") };
        let field = div()
            .flex()
            .items_center()
            .gap_1()
            .child(div().flex_1().min_w_0().child(line_input(&self.model, placeholder, t)))
            .child(icon_button(if open { "chevron-up" } else { "chevron-down" }, tr("Show Models"), t).on_click(cx.listener(|v, _, _, cx| v.toggle_models(cx))));
        if !open {
            return field;
        }
        let all = self.shown_models();
        let found = matching(&all, &current.model);
        let ready = self.credentials(current, cx).complete() || ai::key_is_optional(current);
        let can_list = models::can_list(current);
        let note = if self.models_busy {
            tr("Loading the models…").to_string()
        } else if let Some(e) = &self.models_error {
            trf!("Cannot load the models: {error}", error = e)
        } else if current.provider == MICROSOFT {
            tr("Use the name you gave your deployment. These are the usual names of the models that can read pictures.").to_string()
        } else if can_list && self.models.is_none() && !ready {
            tr("Built-in list of the models that can read pictures. With an API key, Captare loads the current one.").to_string()
        } else if all.is_empty() {
            tr("No model that can read pictures was found. You can still type a name.").to_string()
        } else if found.is_empty() {
            tr("Not in the list: the name is used as you typed it.").to_string()
        } else if current.provider == AiSettings::OPENAI || current.custom(&current.provider).is_some() {
            tr("If the server says which models can read pictures, only those are listed.").to_string()
        } else {
            tr("Only models that can read pictures are listed.").to_string()
        };
        let mut list = Self::list_box("an-models", t);
        for m in &found {
            let id = m.id.clone();
            let (label, second) = if m.name.is_empty() { (m.id.clone(), "") } else { (m.name.clone(), m.id.as_str()) };
            list = list.child(Self::choice(format!("an-model-{id}"), label, second, id == current.model, t).on_click(cx.listener(move |v, _, _, cx| {
                v.model.update(cx, |t, cx| t.emplace(id.as_str(), cx));
                v.open = Open::Nothing;
                cx.notify();
            })));
        }
        let color = if self.models_error.is_some() { t.danger } else { t.text_muted };
        let refresh = (can_list && ready && !self.models_busy).then(|| icon_button("redo", tr("Load the List Again"), t).on_click(cx.listener(|v, _, _, cx| {
            v.load_models(cx);
            cx.notify();
        })));
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(field)
            .when(!found.is_empty(), |d| d.child(crate::ui::scroll::scrolls("models-bar", list)))
            .child(div().flex().items_center().gap_1().child(div().flex_1().min_w_0().text_xs().text_color(color).child(crate::ui::tools::breakable(&note))).children(refresh))
    }

    fn settings_card(&self, current: &AiSettings, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let field = |label: &'static str, el: gpui::AnyElement| div().flex().flex_col().gap_1().child(div().text_xs().text_color(t.text_muted).child(label)).child(el);
        let line = |state: &Entity<EditableTextState>, placeholder: &'static str| line_input(state, placeholder, t).into_any_element();
        let custom = current.custom(&current.provider);
        let mut card = card(Some(tr("AI Image Analysis Settings")), t).flex_none().gap_3().child(field(tr("Provider"), self.provider_picker(current, t, cx).into_any_element()));
        let note = |text: &str| div().flex().gap_2().p_2().rounded(px(t.radius)).bg(with_alpha(t.warning, 0.10)).child(icon("info", t.warning, 14.0)).child(
            div().flex_1().min_w_0().text_xs().text_color(t.text).child(crate::ui::tools::breakable(text)),
        );
        // Nothing else to set up: the next provider brings its own fields.
        if current.provider_removed() {
            return card.child(note(provider_removed_notice()));
        }
        if let Some(c) = custom {
            let ent = cx.entity();
            let format = segmented(
                "an-format",
                &[(false, tr("OpenAI-compatible")), (true, "Anthropic")],
                &c.anthropic,
                move |anthropic, cx| {
                    ent.update(cx, |v, cx| {
                        let id = v.ai.provider.clone();
                        if let Some(c) = v.ai.custom.iter_mut().find(|c| c.id == id) {
                            c.anthropic = anthropic;
                        }
                        v.models = None;
                        v.models_error = None;
                        cx.notify();
                    })
                },
                t,
            );
            card = card.child(field(tr("Name"), line(&self.custom_name, tr("Custom Provider")))).child(field(tr("Format"), format.self_start().into_any_element()));
        }
        let example = match current.provider.as_str() {
            MICROSOFT => "https://your-resource.openai.azure.com",
            id if current.custom(id).is_some() => "http://192.168.1.20:8080/v1",
            id => AiSettings::default_base_url(id),
        };
        card = card.child(field(tr("Base URL"), line(&self.base_url, example)));
        let stored = tr("•••••••• (stored - type to replace)");
        let label = if ai::key_is_optional(current) { tr("API key (only if your server asks for one)") } else { tr("API key (stored in secrets.toml, never in the config)") };
        card = card.child(field(label, line(&self.api_key, if self.has_key { stored } else { tr("Paste your API key") })));
        let host = destination(current);
        card.child(field(tr("Model"), self.model_picker(current, t, cx).into_any_element()))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button("an-save", tr("Save Settings"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.save_settings(cx))))
                    .when(self.has_key, |d| d.child(button("an-clear", tr("Remove Key"), ButtonKind::Ghost, t).on_click(cx.listener(|v, _, _, cx| v.clear_key(cx)))))
                    .when(custom.is_some(), |d| d.child(button("an-forget", tr("Remove Provider"), ButtonKind::Ghost, t).on_click(cx.listener(|v, _, _, cx| v.remove_custom(cx))))),
            )
            .child(note(&if host.is_empty() {
                tr("Privacy: your image and prompt are sent to the configured provider when you click Analyze, never before.").to_string()
            } else {
                trf!("Privacy: your image and prompt are sent to {host} when you click Analyze, never before. Opening the list of models only asks for that list.", host)
            }))
    }
}

impl Render for Analyze {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl Analyze {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        for img in self.stale.drain(..) {
            let _ = window.drop_image(img);
        }
        let t = Theme::get(cx).clone();
        let preview = self.preview_panel(&t, cx);
        let side = crate::ui::scroll::scrolls("side-bar", self.side(&t, cx));
        let status = status_line(&self.status, self.busy, self.error, None, &t);
        window_root(&t).child(div().flex_1().min_h_0().flex().child(preview).child(side)).child(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_narrows_the_models_down() {
        let all: Vec<models::Model> = ["gpt-6-luna", "gpt-6-sol", "claude"].iter().map(|id| models::Model { id: id.to_string(), name: if *id == "claude" { "Best One".into() } else { String::new() } }).collect();
        let ids = |typed: &str| matching(&all, typed).iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids("").len(), 3);
        assert_eq!(ids("GPT-6"), ["gpt-6-luna", "gpt-6-sol"]);
        assert_eq!(ids("best"), ["claude"]);
        // The chosen one doesn't hide the others.
        assert_eq!(ids("gpt-6-sol").len(), 3);
        assert!(ids("my-deployment").is_empty());
    }

    #[test]
    fn the_window_says_where_the_image_goes() {
        let ai = |provider: &str, base: &str| AiSettings { provider: provider.into(), base_url: base.into(), ..Default::default() };
        assert_eq!(destination(&ai(ai_providers::GOOGLE, "")), "generativelanguage.googleapis.com");
        assert_eq!(destination(&ai("custom-1", "http://192.168.1.20:8080/v1")), "192.168.1.20:8080");
        assert_eq!(destination(&ai(MICROSOFT, "")), "");
    }

    #[test]
    fn bedrock_settings_say_where_to_choose_another_provider() {
        let saved = AiSettings { provider: ai_providers::REMOVED_AWS.into(), base_url: String::new(), ..Default::default() };
        // With its old key still there, too.
        let why = not_ready(&saved, &Credentials { api_key: "k".into() }).unwrap();
        assert_eq!(why, not_ready(&saved, &Credentials::default()).unwrap());
        // The window's Analyze button says the same, not that an address or model is missing.
        assert_eq!(missing(&saved, &Credentials::default()), Some(why));
        assert!(why.contains("Amazon Bedrock was removed") && why.contains("Tools → Analyze Image"), "{why}");
        assert_eq!(provider_label(&saved, &saved.provider), "Amazon Bedrock");
        assert_eq!(not_ready(&AiSettings::default(), &Credentials { api_key: "k".into() }), None);
    }

    #[test]
    fn answers_belong_to_the_image_that_was_sent() {
        let (a, b) = (Arc::new(b"PNG".to_vec()), Arc::new(b"PNG".to_vec()));
        assert!(is_shown(Some(&a.clone()), &a));
        assert!(!is_shown(Some(&b), &a));
        assert!(!is_shown(None, &a));
    }
}
