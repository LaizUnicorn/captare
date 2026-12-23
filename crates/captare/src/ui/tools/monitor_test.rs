//! Monitor test (ShareX "Monitor test"): a full-screen pattern on every monitor with a
//! floating control panel to pick the pattern, its colors, size and direction.
//!
//! Keys: ←/→ previous/next pattern · H show/hide the controls · Esc closes.
//! Settings are shared by all monitors; each surface renders the pattern at its own
//! physical resolution, in the background.

use std::sync::Arc;
use std::time::{Duration, Instant};

use captare_core::geometry::Monitor;
use captare_tools::monitor_test::{Kind, MAX_SIZE, MIN_SIZE, PALETTE, Pattern};
use gpui::{AnyWindowHandle, App, Context, Entity, FocusHandle, KeyDownEvent, MouseButton, RenderImage, Window, canvas, div, prelude::*, px};

use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::ui::widgets::*;

/// Shared state of one monitor-test session.
struct Model {
    pattern: Pattern,
    controls: bool,
    windows: Vec<AnyWindowHandle>,
}

impl Model {
    fn step(&mut self, d: isize) {
        let n = Kind::ALL.len() as isize;
        let i = Kind::ALL.iter().position(|k| *k == self.pattern.kind).unwrap_or(0) as isize;
        self.pattern.kind = Kind::ALL[((i + d).rem_euclid(n)) as usize];
    }
}

/// Open the test on every monitor. The monitor layout comes from the capture backend
/// (as for the capture overlay): it reports true logical sizes on mixed-DPI setups.
pub fn monitor_test(cx: &mut App) {
    let (cap, backend) = (AppState::get(cx).capturer.clone(), AppState::config(cx).capture.backend);
    cx.spawn(async move |cx| {
        let layout = cx.background_spawn(async move { AppState::with_capturer(&cap, backend, |c| c.layout()) }).await;
        cx.update(|cx| {
            if let Ok(l) = &layout {
                crate::ui::window::remember_layout(l);
            }
            let monitors = match layout {
                Ok(l) if !l.monitors.is_empty() => l.monitors,
                other => {
                    let why = other.map_or_else(|e| format!("{e:#}"), |_| "no monitors listed".into());
                    log::warn!("monitor test: the layout is unavailable ({why}); using the window system's displays");
                    fallback_monitors(cx)
                }
            };
            log::debug!("monitor test on {} monitor(s)", monitors.len());
            open(monitors, cx);
        });
    })
    .detach();
}

fn fallback_monitors(cx: &App) -> Vec<Monitor> {
    cx.displays()
        .iter()
        .map(|d| {
            let b = d.bounds();
            let (w, h) = (f32::from(b.size.width) as i32, f32::from(b.size.height) as i32);
            Monitor {
                name: format!("{:?}", d.id()),
                description: String::new(),
                logical: captare_core::geometry::Rect::new(f32::from(b.origin.x) as i32, f32::from(b.origin.y) as i32, w, h),
                physical_width: w as u32,
                physical_height: h as u32,
                scale: 1.0,
                refresh_mhz: 0,
                primary: false,
            }
        })
        .collect()
}

fn open(monitors: Vec<Monitor>, cx: &mut App) {
    let model = cx.new(|_| Model { pattern: Pattern::default(), controls: true, windows: Vec::new() });
    let displays = cx.displays();
    for (i, mon) in monitors.into_iter().enumerate() {
        let bounds = crate::ui::window::monitor_area(&mon);
        let mut opts = crate::ui::overlay::overlay_window_options(bounds, crate::ui::overlay::match_display(&displays, &mon));
        opts.app_id = Some(format!("{}.MonitorTest", captare_core::APP_ID));
        let model2 = model.clone();
        let res = cx.open_window(opts, move |window, cx| {
            // Focus in every window, so the keys work on whichever monitor Windows or the
            // compositor activates, not only the first one.
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            // Closing any one window (Alt+F4, the window manager) ends the whole test:
            // closing the first would otherwise leave patterns without their controls.
            let model3 = model2.clone();
            window.on_window_should_close(cx, move |_, cx| {
                close_all(&model3, cx);
                false
            });
            cx.new(|cx| {
                cx.observe(&model2, |_, _, cx| cx.notify()).detach();
                MonitorTest { model: model2, image: None, pending: None, focus, primary: i == 0, last_move: Instant::now(), hint_timer: false }
            })
        });
        match res {
            Ok(h) => {
                // Over the whole monitor and its taskbar, as the capture overlay (outside the
                // window's update: it moves the window).
                #[cfg(windows)]
                if let Some(hwnd) = h.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten() {
                    cx.spawn(async move |_| captare_capture::raise_overlay(hwnd)).detach();
                }
                model.update(cx, |m, _| m.windows.push(h.into()))
            }
            Err(e) => {
                log::error!("cannot open monitor test on {}", mon.name);
                crate::pipeline::error(tr("Cannot open the window"), &e, cx);
            }
        }
    }
}

fn close_all(model: &Entity<Model>, cx: &mut App) {
    let windows = model.update(cx, |m, _| std::mem::take(&mut m.windows));
    // Later: the window whose click or key this is can't be reached while it handles it.
    cx.defer(move |cx| {
        for h in windows {
            let _ = h.update(cx, |_, window, _| window.remove_window());
        }
    });
}

struct MonitorTest {
    model: Entity<Model>,
    /// Rendered pattern: settings and physical size it was made for.
    image: Option<(Pattern, (u32, u32), Arc<RenderImage>)>,
    /// Render in progress for these settings/size.
    pending: Option<(Pattern, (u32, u32))>,
    focus: FocusHandle,
    /// Shows the control panel (the first monitor).
    primary: bool,
    last_move: Instant,
    /// A repaint is due when the hint shown after a mouse move is to go away.
    hint_timer: bool,
}

/// How long the hint stays after the mouse last moved (with the controls hidden).
const HINT_FOR: Duration = Duration::from_secs(2);

impl MonitorTest {
    /// Render the pattern for the current settings in the background (latest wins).
    fn ensure_image(&mut self, pattern: Pattern, want: (u32, u32), cx: &mut Context<Self>) {
        let have = self.image.as_ref().is_some_and(|(p, s, _)| *p == pattern && *s == want);
        if have || self.pending == Some((pattern, want)) || want.0 == 0 || want.1 == 0 {
            return;
        }
        self.pending = Some((pattern, want));
        cx.spawn(async move |this, cx| {
            let img = cx.background_spawn(async move { crate::images::into_render(captare_tools::monitor_test::render(&pattern, want.0.min(8192), want.1.min(8192))) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.pending == Some((pattern, want)) {
                    v.pending = None;
                    if let Some((_, _, old)) = v.image.replace((pattern, want, img)) {
                        cx.drop_image(old, None);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn update(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut Model)) {
        self.model.update(cx, |m, cx| {
            f(m);
            cx.notify();
        });
    }
}

impl Render for MonitorTest {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let vs = window.viewport_size();
        let sf = window.scale_factor();
        let want = ((f32::from(vs.width) * sf).round() as u32, (f32::from(vs.height) * sf).round() as u32);
        let (pattern, controls) = {
            let m = self.model.read(cx);
            (m.pattern, m.controls)
        };
        self.ensure_image(pattern, want, cx);
        let img = self.image.as_ref().map(|(_, _, i)| i.clone());
        let theme = Theme::get(cx).clone();

        let mut root = div()
            .id("monitor-test")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .bg(gpui::rgb(0x000000))
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| {
                let model = v.model.clone();
                match ev.keystroke.key.as_str() {
                    "escape" | "q" => close_all(&model, cx),
                    "left" | "up" | "pageup" => v.update(cx, |m| m.step(-1)),
                    "right" | "down" | "pagedown" | "space" => v.update(cx, |m| m.step(1)),
                    "h" => v.update(cx, |m| m.controls = !m.controls),
                    _ => {}
                }
            }))
            .on_mouse_move(cx.listener(|v, _, _, cx| {
                let shown = v.last_move.elapsed() < HINT_FOR;
                v.last_move = Instant::now();
                // Show the hint now (nothing else repaints the window while the mouse moves).
                if v.primary && !shown && !v.model.read(cx).controls {
                    cx.notify();
                }
            }))
            // Clicking the pattern itself (not the panel) shows hidden controls.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _, w, cx| {
                    v.focus.focus(w, cx);
                    if !v.model.read(cx).controls {
                        v.update(cx, |m| m.controls = true);
                    }
                }),
            )
            .on_mouse_down(MouseButton::Right, cx.listener(|v, _, _, cx| v.update(cx, |m| m.controls = !m.controls)))
            .children(img.map(|img| {
                canvas(
                    |_, _, _| {},
                    move |b, _, w, _| {
                        let _ = w.paint_image(b, b, Default::default(), 0.0, img.clone(), 0, false);
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full()
            }));
        if self.primary && controls {
            root = root.child(div().absolute().top(px(24.0)).left_0().w_full().flex().justify_center().child(self.panel(pattern, &theme, cx)));
        } else if self.primary && self.last_move.elapsed() < HINT_FOR {
            if !self.hint_timer {
                // Paint again once it is due to go (moving on keeps it: checked then).
                self.hint_timer = true;
                let left = HINT_FOR.saturating_sub(self.last_move.elapsed()) + Duration::from_millis(50);
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(left).await;
                    let _ = this.update(cx, |v, cx| {
                        v.hint_timer = false;
                        cx.notify();
                    });
                })
                .detach();
            }
            root = root.child(
                div()
                    .absolute()
                    .bottom(px(16.0))
                    .left(px(16.0))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(with_alpha(gpui::rgb(0x000000), 0.6))
                    .text_color(gpui::rgb(0xffffff))
                    .text_xs()
                    .child(trf!("{pattern} · H or right click shows the controls · Esc closes", pattern = tr(pattern.kind.label()))),
            );
        }
        root
    }
}

impl MonitorTest {
    fn panel(&self, p: Pattern, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.clone();
        let kinds: Vec<(Kind, &'static str)> = Kind::ALL.iter().map(|k| (*k, tr(k.label()))).collect();
        let m1 = model.clone();
        let mut body = div().flex().flex_col().gap_3().child(segmented(
            "mt-kind",
            &kinds,
            &p.kind,
            move |k, cx| {
                m1.update(cx, |m, cx| {
                    m.pattern.kind = k;
                    cx.notify();
                })
            },
            t,
        ));

        let swatches = |id: &'static str, sel: [u8; 3], set: fn(&mut Pattern, [u8; 3]), model: Entity<Model>| {
            let mut row = div().flex().items_center().gap_1p5();
            for (i, (name, c)) in PALETTE.iter().enumerate() {
                let model = model.clone();
                let c = *c;
                let col = gpui::rgb(u32::from_be_bytes([0, c[0], c[1], c[2]]));
                row = row.child(
                    color_swatch(gpui::ElementId::Name(format!("{id}-{i}").into()), col, 22.0, sel == c, if sel == c { t.accent } else { t.border })
                        .tooltip(tooltip_text(tr(name)))
                        .on_click(move |_, _, cx| {
                            model.update(cx, |m, cx| {
                                set(&mut m.pattern, c);
                                cx.notify();
                            })
                        }),
                );
            }
            row
        };
        let field = |label: &'static str, control: gpui::AnyElement| {
            div().flex().items_center().gap_3().child(div().w(px(84.0)).text_sm().text_color(t.text_muted).child(label)).child(control)
        };

        if !matches!(p.kind, Kind::ColorBars | Kind::RgbRamps | Kind::Sharpness) {
            let first = if p.kind.two_colors() { if p.kind == Kind::Gradient { tr("From") } else { tr("Foreground") } } else { tr("Color") };
            body = body.child(field(first, swatches("mt-a", p.a, |p, c| p.a = c, model.clone()).into_any_element()));
        }
        if p.kind.two_colors() {
            let second = if p.kind == Kind::Gradient { tr("To") } else { tr("Background") };
            body = body.child(field(second, swatches("mt-b", p.b, |p, c| p.b = c, model.clone()).into_any_element()));
        }
        if p.kind.directional() {
            let m2 = model.clone();
            body = body.child(field(
                tr("Direction"),
                segmented(
                    "mt-dir",
                    &[(false, tr("Horizontal")), (true, tr("Vertical"))],
                    &p.vertical,
                    move |v, cx| {
                        m2.update(cx, |m, cx| {
                            m.pattern.vertical = v;
                            cx.notify();
                        })
                    },
                    t,
                )
                .into_any_element(),
            ));
        }
        if p.kind.sized() {
            let shown = format!("{} px", p.size);
            body = body.child(field(
                tr("Size"),
                stepper("mt-size", shown, 64.0, false, t, cx, |v: &mut MonitorTest, d, shift, cx| {
                    let step = if shift { 10 } else { 1 } as i64;
                    v.update(cx, |m| m.pattern.size = (m.pattern.size as i64 + d * step).clamp(MIN_SIZE as i64, MAX_SIZE as i64) as u32);
                })
                .into_any_element(),
            ));
        }
        let (mp, mn, mh, mc) = (model.clone(), model.clone(), model.clone(), model.clone());
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .pt_1()
                .border_t_1()
                .border_color(t.border)
                .child(icon_text_button("mt-prev", "chevron-left", tr("Previous"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
                    mp.update(cx, |m, cx| {
                        m.step(-1);
                        cx.notify();
                    })
                }))
                .child(icon_text_button("mt-next", "chevron-right", tr("Next"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
                    mn.update(cx, |m, cx| {
                        m.step(1);
                        cx.notify();
                    })
                }))
                .child(div().flex_1())
                .child(button("mt-hide", tr("Hide Controls (H)"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
                    mh.update(cx, |m, cx| {
                        m.controls = false;
                        cx.notify();
                    })
                }))
                .child(button("mt-close", tr("Close (Esc)"), ButtonKind::Primary, t).on_click(move |_, _, cx| close_all(&mc, cx))),
        );
        div()
            .id("mt-panel")
            .w(px(820.0))
            .max_w_full()
            .p_4()
            .rounded_lg()
            .bg(with_alpha(t.bg, 0.94))
            .border_1()
            .border_color(t.border)
            .shadow_lg()
            .text_color(t.text)
            .theme_font(t)
            .text_size(px(t.font_size))
            // Clicks on the panel must not reach the pattern underneath.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .pb_2()
                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(tr("Monitor Test")))
                    .child(div().flex_1())
                    .child(div().text_xs().text_color(t.text_muted).child(tr("← → Pattern · H Controls · Esc Close"))),
            )
            .child(body)
    }
}
