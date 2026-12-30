//! Scroll bars and middle-button scrolling. The bar lies over the content, so it takes no
//! room: it shows while the content scrolls or the pointer is at the right edge, then
//! fades. Middle-drag scrolls by how far the pointer is from where it was pressed; a plain
//! middle click keeps that going until the next click, as browsers do.
//!
//! [`scrolls`] makes a scrolling area of a div; [`bar`] adds the bar to one that already
//! has a [`ScrollHandle`] (pass a list's `base_handle`).
//!
//! [`vertical`] and [`shift_pan`] read a wheel or touchpad scroll for views that zoom or pan.

use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, CursorStyle, DispatchPhase, Div, ElementId, Entity, EntityId, HitboxBehavior, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderOnce, ScrollHandle,
    ScrollWheelEvent, Stateful, Window, canvas, div, point, prelude::*, px, size,
};

use crate::theme::{Theme, with_alpha};

/// The strip at the right edge that shows the bar and takes its clicks.
const STRIP: f32 = 12.0;
const THUMB: f32 = 6.0;
const THUMB_HOVER: f32 = 8.0;
const THUMB_MIN: f32 = 28.0;
const INSET: f32 = 2.0;
/// How long the bar stays after scrolling, then fades.
const STAY: Duration = Duration::from_millis(900);
const FADE: Duration = Duration::from_millis(250);
/// Middle-button scrolling rests while the pointer is this close to where it was pressed.
const DEAD_ZONE: f32 = 10.0;

/// Middle-button scrolling under way.
#[derive(Clone, Copy)]
struct Pan {
    from: Point<Pixels>,
    at: Point<Pixels>,
    /// The button is still held, and the pointer left the dead zone meanwhile.
    held: bool,
    moved: bool,
    last: Instant,
}

#[derive(Default)]
struct Bar {
    offset: Option<Pixels>,
    /// When it last scrolled or was left by the pointer.
    active: Option<Instant>,
    near: bool,
    /// Dragging the thumb: where in it the pointer holds it.
    drag: Option<f32>,
    pan: Option<Pan>,
    /// A timer will redraw when the bar starts to fade.
    waiting: bool,
}

impl Bar {
    fn opacity(&self, now: Instant) -> f32 {
        if self.near || self.drag.is_some() || self.pan.is_some() {
            return 1.0;
        }
        let Some(since) = self.active else { return 0.0 };
        let past = now.saturating_duration_since(since).saturating_sub(STAY);
        (1.0 - past.as_secs_f32() / FADE.as_secs_f32()).max(0.0)
    }
}

/// The thumb's top (from the track's top) and length, for a view of height `view` over
/// content that can scroll `max` further and is scrolled by `at`.
fn thumb(view: f32, max: f32, at: f32) -> (f32, f32) {
    let track = (view - 2.0 * INSET).max(0.0);
    let len = (track * view / (view + max).max(1.0)).max(THUMB_MIN).min(track);
    ((track - len) * (at / max.max(0.01)).clamp(0.0, 1.0), len)
}

/// How far the content is scrolled when the thumb's top is at `top`.
fn scrolled_at(view: f32, max: f32, top: f32) -> f32 {
    let room = (view - 2.0 * INSET).max(0.0) - thumb(view, max, 0.0).1;
    if room <= 0.0 { 0.0 } else { (top / room).clamp(0.0, 1.0) * max }
}

/// Middle-button scrolling speed in pixels a second, `distance` from the starting point.
fn pan_speed(distance: f32) -> f32 {
    let d = (distance.abs() - DEAD_ZONE).max(0.0);
    distance.signum() * (d * 4.0 + d * d * 0.05).min(12_000.0)
}

/// The vertical movement of a scroll that is mostly vertical. Zooming goes by this: a
/// sideways swipe drifts up and down a little, Shift+wheel arrives sideways, and the event
/// that ends a touchpad gesture can be empty.
pub fn vertical(delta: Point<Pixels>) -> Option<f32> {
    let (x, y) = (f32::from(delta.x), f32::from(delta.y));
    (y.abs() > x.abs()).then_some(y)
}

/// How far a Shift+scroll pans sideways. Shift+wheel arrives as a sideways scroll, but a
/// touchpad on Windows or a Mac stays vertical.
pub fn shift_pan(delta: Point<Pixels>) -> f32 {
    vertical(delta).unwrap_or(f32::from(delta.x))
}

/// Make `area` scroll up and down with a bar. `key` must be unique among its siblings.
pub fn scrolls(key: impl Into<ElementId>, area: Stateful<Div>) -> Scrolls {
    Scrolls { key: key.into(), area }
}

#[derive(IntoElement)]
pub struct Scrolls {
    key: ElementId,
    area: Stateful<Div>,
}

impl RenderOnce for Scrolls {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(ElementId::NamedChild(std::sync::Arc::new(self.key.clone()), "scroll".into()), cx, |_, _| ScrollHandle::new());
        let handle = state.read(cx).clone();
        self.area.overflow_y_scroll().track_scroll(&handle).child(bar(self.key, &handle))
    }
}

/// The bar of the area `handle` belongs to: the last child of that area, or beside it.
pub fn bar(key: impl Into<ElementId>, handle: &ScrollHandle) -> ScrollBar {
    ScrollBar { key: key.into(), handle: handle.clone() }
}

#[derive(IntoElement)]
pub struct ScrollBar {
    key: ElementId,
    handle: ScrollHandle,
}

/// Redraw when the bar is due to fade.
fn wake_to_fade(state: &Entity<Bar>, view: EntityId, cx: &mut App) {
    if state.update(cx, |s, _| std::mem::replace(&mut s.waiting, true)) {
        return;
    }
    let state = state.downgrade();
    cx.spawn(async move |cx| {
        loop {
            let left = state.update(cx, |s, _| s.active.map(|a| (STAY + Duration::from_millis(10)).saturating_sub(a.elapsed())).unwrap_or_default());
            match left {
                Ok(d) if !d.is_zero() => cx.background_executor().timer(d).await,
                Ok(_) => break,
                Err(_) => return,
            }
        }
        let _ = state.update(cx, |s, _| s.waiting = false);
        cx.update(|cx| cx.notify(view));
    })
    .detach();
}

impl RenderOnce for ScrollBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = self.handle;
        let view = window.current_view();
        let state = window.use_keyed_state(ElementId::NamedChild(std::sync::Arc::new(self.key), "bar".into()), cx, |_, _| Bar::default());
        let now = Instant::now();

        // Middle-button scrolling moves the content on every frame.
        let pan = state.update(cx, |s, _| {
            s.pan.as_mut().map(|p| {
                let dt = now.saturating_duration_since(p.last).as_secs_f32().min(0.1);
                p.last = now;
                (pan_speed(f32::from(p.at.y - p.from.y)) * dt, p.from)
            })
        });
        if let Some((by, _)) = pan {
            let o = handle.offset();
            let y = (o.y - px(by)).clamp(-handle.max_offset().y, px(0.0));
            if y != o.y {
                handle.set_offset(point(o.x, y));
            }
            window.request_animation_frame();
        }

        let y = handle.offset().y;
        let opacity = state.update(cx, |s, _| {
            if s.offset.replace(y).is_some_and(|old| (old - y).abs() > px(0.5)) {
                s.active = Some(now);
            }
            s.opacity(now)
        });
        if opacity > 0.0 && opacity < 1.0 {
            window.request_animation_frame();
        } else if opacity == 1.0 && state.read(cx).active.is_some() {
            wake_to_fade(&state, view, cx);
        }
        let t = Theme::get(cx);
        let (color, mark, mark_bg) = (t.text_muted, t.text, t.bg_alt);

        let h = handle.clone();
        div().absolute().top_0().left_0().size_0().child(
            canvas(
                move |_, window, _| {
                    let b = h.bounds();
                    if h.max_offset().y < px(1.0) {
                        return None;
                    }
                    let area = window.insert_hitbox(b, HitboxBehavior::Normal);
                    let strip = Bounds::new(point(b.right() - px(STRIP), b.top()), size(px(STRIP), b.size.height));
                    // While it shows, clicks at the edge are the bar's; the wheel still scrolls.
                    let strip = window.insert_hitbox(strip, if opacity > 0.0 { HitboxBehavior::BlockMouseExceptScroll } else { HitboxBehavior::Normal });
                    Some((area, strip))
                },
                move |_, hitboxes, window, cx| {
                    let Some((area, strip)) = hitboxes else {
                        state.update(cx, |s, _| (s.near, s.drag, s.pan) = (false, None, None));
                        return;
                    };
                    let b = area.bounds;
                    let (near, dragging) = {
                        let s = state.read(cx);
                        (s.near, s.drag.is_some())
                    };
                    if opacity > 0.0 {
                        let (top, len) = thumb(f32::from(b.size.height), f32::from(handle.max_offset().y), -f32::from(handle.offset().y));
                        let w = if near || dragging { THUMB_HOVER } else { THUMB };
                        let r = Bounds::new(point(b.right() - px(w + INSET), b.top() + px(INSET + top)), size(px(w), px(len)));
                        let strength = if dragging { 0.9 } else if near { 0.7 } else { 0.5 };
                        window.paint_quad(crate::ui::widgets::fill(r, with_alpha(color, strength * opacity)).corner_radii(px(w / 2.0)));
                        window.set_cursor_style(CursorStyle::Arrow, &strip);
                    }
                    if let Some((_, from)) = pan {
                        // Where middle-button scrolling started: a ring with a dot.
                        let ring = |r: f32| Bounds::centered_at(from, size(px(2.0 * r), px(2.0 * r)));
                        window.paint_quad(crate::ui::widgets::fill(ring(12.0), with_alpha(mark, 0.6)).corner_radii(px(12.0)));
                        window.paint_quad(crate::ui::widgets::fill(ring(10.5), mark_bg).corner_radii(px(10.5)));
                        window.paint_quad(crate::ui::widgets::fill(ring(2.5), mark).corner_radii(px(2.5)));
                        window.set_window_cursor_style(CursorStyle::ResizeUpDown);
                    }

                    let scroll_to = {
                        let handle = handle.clone();
                        move |pointer: Pixels, grab: f32| {
                            let (vh, max) = (f32::from(b.size.height), f32::from(handle.max_offset().y));
                            let at = scrolled_at(vh, max, f32::from(pointer - b.top()) - INSET - grab);
                            handle.set_offset(point(handle.offset().x, px(-at)));
                        }
                    };

                    // Innermost area first (they are registered before the ones around them).
                    let (st, h2, to, strip2) = (state.clone(), handle.clone(), scroll_to.clone(), strip.clone());
                    window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        // Any click ends middle-button scrolling, and does nothing else.
                        if st.read(cx).pan.is_some() {
                            st.update(cx, |s, _| (s.pan, s.active) = (None, Some(Instant::now())));
                            cx.stop_propagation();
                            cx.notify(view);
                            return;
                        }
                        if ev.button == MouseButton::Middle && area.is_hovered(window) {
                            st.update(cx, |s, _| s.pan = Some(Pan { from: ev.position, at: ev.position, held: true, moved: false, last: Instant::now() }));
                        } else if ev.button == MouseButton::Left && opacity > 0.0 && strip2.is_hovered(window) {
                            let (top, len) = thumb(f32::from(b.size.height), f32::from(h2.max_offset().y), -f32::from(h2.offset().y));
                            let on = f32::from(ev.position.y - b.top()) - INSET - top;
                            // Beside the thumb: bring its middle here.
                            let grab = if (0.0..=len).contains(&on) { on } else { len / 2.0 };
                            to(ev.position.y, grab);
                            st.update(cx, |s, _| s.drag = Some(grab));
                        } else {
                            return;
                        }
                        cx.stop_propagation();
                        cx.notify(view);
                    });

                    let (st, strip2) = (state.clone(), strip.clone());
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let (drag, panning, was_near) = {
                            let s = st.read(cx);
                            (s.drag, s.pan.is_some(), s.near)
                        };
                        if let Some(grab) = drag {
                            if ev.pressed_button == Some(MouseButton::Left) {
                                scroll_to(ev.position.y, grab);
                                cx.stop_propagation();
                            } else {
                                // Released outside the window.
                                st.update(cx, |s, _| s.drag = None);
                            }
                            cx.notify(view);
                            return;
                        }
                        if panning {
                            st.update(cx, |s, _| {
                                if let Some(p) = &mut s.pan {
                                    p.at = ev.position;
                                    p.moved |= f32::from(p.at.y - p.from.y).abs() > DEAD_ZONE;
                                    if p.held && p.moved && ev.pressed_button != Some(MouseButton::Middle) {
                                        s.pan = None;
                                    }
                                }
                            });
                            cx.stop_propagation();
                            return;
                        }
                        let near = ev.pressed_button.is_none() && strip2.is_hovered(window);
                        if near != was_near {
                            st.update(cx, |s, _| (s.near, s.active) = (near, Some(Instant::now())));
                            cx.notify(view);
                        }
                    });

                    let st = state.clone();
                    window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let used = st.update(cx, |s, _| match (ev.button, &mut s.pan) {
                            (MouseButton::Left, _) => s.drag.take().is_some(),
                            (MouseButton::Middle, Some(p)) if p.held => {
                                p.held = false;
                                if p.moved {
                                    s.pan = None;
                                }
                                true
                            }
                            _ => false,
                        });
                        if used {
                            st.update(cx, |s, _| s.active = Some(Instant::now()));
                            cx.stop_propagation();
                            cx.notify(view);
                        }
                    });

                    let st = state.clone();
                    window.on_mouse_event(move |_: &ScrollWheelEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture && st.read(cx).pan.is_some() {
                            st.update(cx, |s, _| s.pan = None);
                            cx.notify(view);
                        }
                    });
                },
            )
            .size_0(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_mostly_vertical_scroll_zooms() {
        let scroll = |x, y| vertical(point(px(x), px(y)));
        assert_eq!(scroll(0.0, 20.0), Some(20.0));
        assert_eq!(scroll(3.0, -20.0), Some(-20.0));
        // Sideways, a sideways swipe that drifts, and the end of a touchpad gesture.
        assert_eq!(scroll(20.0, 0.0), None);
        assert_eq!(scroll(40.0, -0.5), None);
        assert_eq!(scroll(0.0, 0.0), None);
    }

    #[test]
    fn shift_scroll_pans_by_either_direction() {
        let pan = |x, y| shift_pan(point(px(x), px(y)));
        assert_eq!(pan(-20.0, 0.0), -20.0);
        assert_eq!(pan(0.0, 20.0), 20.0);
        assert_eq!(pan(0.0, 0.0), 0.0);
    }

    #[test]
    fn the_thumb_spans_the_track_and_follows_the_content() {
        let (top, len) = thumb(400.0, 400.0, 0.0);
        assert_eq!(top, 0.0);
        assert!((len - 198.0).abs() < 0.01);
        let (top, len) = thumb(400.0, 400.0, 400.0);
        assert!((top + len - 396.0).abs() < 0.01, "at the end it touches the bottom");
        // Very long content: still big enough to grab. Tiny areas: never past the track.
        assert_eq!(thumb(400.0, 1e6, 0.0).1, THUMB_MIN);
        assert_eq!(thumb(20.0, 500.0, 500.0), (0.0, 16.0));
    }

    #[test]
    fn dragging_the_thumb_is_the_reverse_of_drawing_it() {
        for at in [0.0, 123.0, 900.0, 2500.0] {
            let (top, _) = thumb(300.0, 2500.0, at);
            assert!((scrolled_at(300.0, 2500.0, top) - at).abs() < 0.5);
        }
        assert_eq!(scrolled_at(300.0, 2500.0, -50.0), 0.0);
        assert_eq!(scrolled_at(300.0, 2500.0, 9999.0), 2500.0);
        assert_eq!(scrolled_at(10.0, 100.0, 5.0), 0.0);
    }

    #[test]
    fn middle_button_scrolling_speeds_up_with_distance() {
        assert_eq!(pan_speed(5.0), 0.0);
        assert!(pan_speed(40.0) > 0.0 && pan_speed(200.0) > 5.0 * pan_speed(40.0));
        assert_eq!(pan_speed(-80.0), -pan_speed(80.0));
    }

    #[test]
    fn the_bar_stays_a_moment_then_fades() {
        let now = Instant::now();
        let mut b = Bar { active: Some(now), ..Default::default() };
        assert_eq!(b.opacity(now + STAY), 1.0);
        let half = b.opacity(now + STAY + FADE / 2);
        assert!(half > 0.4 && half < 0.6);
        assert_eq!(b.opacity(now + STAY + FADE), 0.0);
        b.near = true;
        assert_eq!(b.opacity(now + STAY * 9), 1.0);
        assert_eq!(Bar::default().opacity(now), 0.0);
    }
}
