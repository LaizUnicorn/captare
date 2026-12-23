//! Full-screen history preview (the default, as in ShareX): the same preview as the
//! in-window lightbox, shown on a full-screen surface over the monitor of the main
//! window. ←/→ browse, Esc/Space or a click closes. The main window owns the state
//! (`preview`); this surface only mirrors it.

use super::*;
use gpui::{Entity, Pixels};

pub(super) struct FullscreenPreview {
    main: Entity<MainWindow>,
    focus: gpui::FocusHandle,
    _observe: gpui::Subscription,
}

impl MainWindow {
    /// Show history item `i`, full screen or in the window per the settings.
    pub(super) fn open_preview(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.preview = Some(i);
        self.view.reset();
        let full = AppState::config(cx).history.preview_mode == captare_core::config::PreviewMode::Fullscreen;
        if full && self.fullscreen.is_none() {
            self.fullscreen = Some(None);
            let main = cx.entity();
            let (cap, backend) = (AppState::get(cx).capturer.clone(), AppState::config(cx).capture.backend);
            // The monitor under the main window, with true logical bounds from the capture
            // backend (gpui's display bounds are off on fractional scaling).
            let center = window.bounds().center();
            let on = window.display(cx).map(|d| d.id());
            cx.spawn(async move |_, cx| {
                let layout = cx.background_spawn(async move { AppState::with_capturer(&cap, backend, |c| c.layout()) }).await.inspect_err(|e| log::debug!("full-screen preview: monitor layout unavailable: {e:#}")).ok();
                cx.update(|cx| open_surface(main, layout, center, on, cx));
            })
            .detach();
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    /// The preview is shown on the full-screen surface (or it is being opened).
    pub(super) fn preview_is_fullscreen(&self) -> bool {
        self.fullscreen.is_some()
    }
}

fn open_surface(main: Entity<MainWindow>, layout: Option<captare_core::geometry::Layout>, center: gpui::Point<Pixels>, on: Option<gpui::DisplayId>, cx: &mut App) {
    if let Some(l) = &layout {
        crate::ui::window::remember_layout(l);
    }
    let displays = cx.displays();
    let (bounds, display) = match layout.as_ref().and_then(|l| {
        l.monitors
            .iter()
            // Windows: by the display itself (with different scaling one position can mean a
            // place on two monitors).
            .find(|m| cfg!(windows) && on.is_some() && crate::ui::overlay::match_display(&displays, m) == on)
            .or_else(|| l.monitors.iter().find(|m| crate::ui::window::monitor_area(m).contains(&center)))
            .or_else(|| l.monitors.iter().find(|m| m.primary))
            .or(l.monitors.first())
    }) {
        Some(m) => (
            crate::ui::window::monitor_area(m),
            crate::ui::overlay::match_display(&displays, m),
        ),
        None => match cx.primary_display() {
            Some(d) => (d.bounds(), Some(d.id())),
            None => {
                main.update(cx, |mw, cx| {
                    mw.fullscreen = None;
                    cx.notify();
                });
                return;
            }
        },
    };
    let mut opts = crate::ui::overlay::overlay_window_options(bounds, display);
    opts.app_id = Some(format!("{}.Preview", captare_core::APP_ID));
    // Always able to show what is behind it: the setting can change while it is open.
    #[cfg(windows)]
    {
        opts.windows_window_background = gpui::WindowsWindowBackground::Transparent;
    }
    let main2 = main.clone();
    let res = cx.open_window(opts, move |window, cx| {
        #[cfg(windows)]
        window.set_background_appearance(gpui::WindowBackgroundAppearance::Transparent);
        let view = cx.new(|cx| {
            // Mirror the main window; close once its preview is dismissed.
            let observe = cx.observe_in(&main2, window, |_: &mut FullscreenPreview, main, window, cx| {
                if main.read(cx).preview.is_none() {
                    main.update(cx, |mw, _| mw.fullscreen = None);
                    window.remove_window();
                } else {
                    cx.notify();
                }
            });
            FullscreenPreview { main: main2.clone(), focus: cx.focus_handle(), _observe: observe }
        });
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
        let m3 = main2.clone();
        window.on_window_should_close(cx, move |_, cx| {
            m3.update(cx, |mw, cx| {
                mw.fullscreen = None;
                mw.close_preview();
                cx.notify();
            });
            true
        });
        view
    });
    match res {
        Ok(h) => main.update(cx, |mw, cx| {
            if mw.preview.is_some() {
                mw.fullscreen = Some(Some(h.into()));
            } else {
                // Dismissed while opening.
                mw.fullscreen = None;
                let _ = h.update(cx, |_, window, _| window.remove_window());
            }
            cx.notify();
        }),
        Err(e) => {
            log::error!("cannot open the full-screen preview: {e:#}");
            main.update(cx, |mw, cx| {
                mw.fullscreen = None;
                cx.notify();
            });
        }
    }
}

impl Render for FullscreenPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let shown = self.main.update(cx, |mw, cx| mw.previewed(cx));
        let sf = window.scale_factor();
        let body = shown.map(|(i, e)| self.main.update(cx, |mw, cx| mw.lightbox(i, e, sf, &t, cx).into_any_element()));
        // The main window's pictures: the same ones, within its bounds.
        let images = self.main.read(cx).images.clone();
        div()
            .image_cache(images)
            .id("fs-preview")
            .track_focus(&self.focus)
            .size_full()
            .theme_font(&t)
            .text_size(px(t.font_size))
            .on_key_down(cx.listener(|v, ev: &gpui::KeyDownEvent, window, cx| {
                v.main.update(cx, |mw, cx| {
                    if mw.history_key(ev, window, cx) || mw.preview_key(ev.keystroke.key.as_str(), cx) {
                        cx.notify();
                    }
                });
            }))
            .children(body)
    }
}
