//! Analyze image (ShareX "Analyze image"): opt-in description of an image by a
//! user-configured AI provider.

use super::*;

/// Describe an image with the configured AI provider (opt-in; network on the background executor).
pub async fn analyze_image(png: Vec<u8>, cx: &mut gpui::AsyncApp) -> anyhow::Result<String> {
    let (settings, key, http) = cx.update(|cx| {
        let st = AppState::get(cx);
        (st.config.ai.clone(), st.secrets.get(SECRET_KEY).map(str::to_string), st.config.upload.clone())
    });
    if http.off() {
        let how = if captare_core::policy::get().no_uploads { tr("The administrator of this computer turned it off.") } else { tr("Turn it back on in Settings, under Uploads & Privacy.") };
        anyhow::bail!("{} {how}", tr("Uploads are turned off."));
    }
    let Some(key) = key else {
        anyhow::bail!("{}", tr("AI image analysis is not configured: set an API key in Tools → Analyze Image…"));
    };
    let prompt = settings.prompt.clone();
    cx.background_spawn(async move { captare_upload::ai::describe_image(&settings, &key, &http, &png, &prompt) }).await
}

/// Whether `sent` is still the image in the window: an answer about another is not shown.
fn is_shown(shown: Option<&Arc<Vec<u8>>>, sent: &Arc<Vec<u8>>) -> bool {
    shown.is_some_and(|s| Arc::ptr_eq(s, sent))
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
    provider: String,
    has_key: bool,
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
            let ai = st.config.ai.clone();
            let has_key = st.secrets.get(SECRET_KEY).is_some();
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
                provider: ai.provider.clone(),
                has_key,
                result: String::new(),
                busy: false,
                status: String::new(),
                error: false,
            };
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

    fn current_settings(&self, cx: &App) -> AiSettings {
        let mut s = AppState::config(cx).ai.clone();
        s.provider = self.provider.clone();
        s.base_url = text_of(&self.base_url, cx).trim().to_string();
        s.model = text_of(&self.model, cx).trim().to_string();
        s.prompt = text_of(&self.prompt, cx);
        s
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let s = self.current_settings(cx);
        AppState::update_config(cx, |c| c.ai = s);
        let key = text_of(&self.api_key, cx).trim().to_string();
        if !key.is_empty() {
            let st = AppState::get_mut(cx);
            st.secrets.set(SECRET_KEY, key);
            let saved = st.secrets.save();
            crate::app::report_save(&saved, cx);
            self.has_key = true;
            self.api_key.update(cx, |t, cx| t.emplace("", cx));
        }
        self.error = false;
        self.status = tr("Settings saved").into();
        cx.notify();
    }

    fn clear_key(&mut self, cx: &mut Context<Self>) {
        let st = AppState::get_mut(cx);
        st.secrets.set(SECRET_KEY, "");
        let saved = st.secrets.save();
        crate::app::report_save(&saved, cx);
        self.has_key = false;
        self.error = false;
        self.status = tr("API key removed").into();
        cx.notify();
    }

    fn set_provider(&mut self, p: String, cx: &mut Context<Self>) {
        if p == self.provider {
            return;
        }
        let old = std::mem::replace(&mut self.provider, p.clone());
        // Swap defaults only when the user has not customised them.
        let base = text_of(&self.base_url, cx);
        if base.trim().is_empty() || base.trim() == AiSettings::default_base_url(&old) {
            self.base_url.update(cx, |t, cx| t.emplace(AiSettings::default_base_url(&p), cx));
        }
        let model = text_of(&self.model, cx);
        if model.trim().is_empty() || model.trim() == AiSettings::default_model(&old) {
            self.model.update(cx, |t, cx| t.emplace(AiSettings::default_model(&p), cx));
        }
        cx.notify();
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
        let typed_key = text_of(&self.api_key, cx).trim().to_string();
        let key = if typed_key.is_empty() { AppState::get(cx).secrets.get(SECRET_KEY).map(str::to_string) } else { Some(typed_key) };
        let Some(key) = key else {
            self.error = true;
            self.status = tr("Set an API key in the settings below first (nothing has been sent)").into();
            cx.notify();
            return;
        };
        let settings = self.current_settings(cx);
        let http = AppState::config(cx).upload.clone();
        if http.off() {
            let how = if captare_core::policy::get().no_uploads { tr("The administrator of this computer turned it off.") } else { tr("Turn it back on in Settings, under Uploads & Privacy.") };
            self.error = true;
            self.status = format!("{} {how}", tr("Uploads are turned off."));
            cx.notify();
            return;
        }
        let prompt = settings.prompt.clone();
        let host = host_of(&settings.base_url);
        self.busy = true;
        self.error = false;
        log::info!("image analysis: sending {} bytes to {host} ({}, model {})", png.len(), settings.provider, settings.model);
        self.status = trf!("Sending image to {host}…", host);
        cx.notify();
        let at = std::time::Instant::now();
        cx.spawn(async move |this, cx| {
            let sent = png.clone();
            let r = cx.background_spawn(async move { captare_upload::ai::describe_image(&settings, &key, &http, &png, &prompt) }).await;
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
        let provider_name = if self.provider == AiSettings::ANTHROPIC { "Anthropic" } else { tr("OpenAI-compatible") };
        let model = text_of(&self.model, cx);
        let base = text_of(&self.base_url, cx);
        let summary = format!("{provider_name} · {}", if model.trim().is_empty() { tr("default model") } else { model.trim() });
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

        let ent = cx.entity();
        let providers = segmented(
            "an-provider",
            &[(AiSettings::OPENAI.to_string(), tr("OpenAI-compatible")), (AiSettings::ANTHROPIC.to_string(), "Anthropic")],
            &self.provider,
            move |p, cx| ent.update(cx, |v, cx| v.set_provider(p, cx)),
            t,
        );
        let field = |label: &'static str, el: gpui::AnyElement| div().flex().flex_col().gap_1().child(div().text_xs().text_color(t.text_muted).child(label)).child(el);
        let key_placeholder = if self.has_key { tr("•••••••• (stored - type to replace)") } else { tr("Paste your API key") };
        let host = host_of(&base);
        let settings = card(Some(tr("AI Image Analysis Settings")), t)
            .flex_none()
            .gap_3()
            .child(providers.self_start())
            .child(field(tr("Base URL"), line_input(&self.base_url, "https://api.openai.com/v1", t).into_any_element()))
            .child(field(tr("Model"), line_input(&self.model, "gpt-4o-mini", t).into_any_element()))
            .child(field(tr("API key (stored in secrets.toml, never in the config)"), line_input(&self.api_key, key_placeholder, t).into_any_element()))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(button("an-save", tr("Save Settings"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.save_settings(cx))))
                    .when(self.has_key, |d| d.child(button("an-clear", tr("Remove Key"), ButtonKind::Ghost, t).on_click(cx.listener(|v, _, _, cx| v.clear_key(cx))))),
            )
            .child(div().flex().gap_2().p_2().rounded(px(t.radius)).bg(with_alpha(t.warning, 0.10)).child(icon("info", t.warning, 14.0)).child(
                div().flex_1().min_w_0().text_xs().text_color(t.text).child(crate::ui::tools::breakable(&if host.is_empty() {
                    tr("Privacy: when you click Analyze, the image and prompt are sent to the configured provider. Nothing is sent before that, and nothing at all without an API key.").to_string()
                } else {
                    trf!("Privacy: when you click Analyze, the image and prompt are sent to {host}. Nothing is sent before that, and nothing at all without an API key.", host)
                })),
            ));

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
    fn answers_belong_to_the_image_that_was_sent() {
        let (a, b) = (Arc::new(b"PNG".to_vec()), Arc::new(b"PNG".to_vec()));
        assert!(is_shown(Some(&a.clone()), &a));
        assert!(!is_shown(Some(&b), &a));
        assert!(!is_shown(None, &a));
    }
}
