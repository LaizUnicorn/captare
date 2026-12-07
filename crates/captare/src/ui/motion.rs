//! Small state-change animations: sections that fold open and shut, the arrows beside
//! them, and the knob of a switch. All of them jump to the end when the system asks for
//! no animations (`App::reduce_motion`), and none play when a page first appears.

use std::time::{Duration, Instant};

use gpui::{AnyElement, App, ElementId, Entity, IntoElement, Pixels, RenderOnce, Rgba, Transformation, Window, div, prelude::*, px, radians};

const FOLD: Duration = Duration::from_millis(200);
const KNOB: Duration = Duration::from_millis(140);

/// Fast start, gentle stop.
fn ease(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// A value moving between 0 (off, shut) and 1 (on, open).
#[derive(Debug, Clone, Copy)]
struct Travel {
    on: bool,
    from: f32,
    since: Option<Instant>,
}

impl Travel {
    fn at_rest(on: bool) -> Self {
        Self { on, from: if on { 1.0 } else { 0.0 }, since: None }
    }

    fn value(&self, now: Instant, length: Duration) -> f32 {
        let end = if self.on { 1.0 } else { 0.0 };
        match self.since {
            Some(s) => self.from + (end - self.from) * ease(now.saturating_duration_since(s).as_secs_f32() / length.as_secs_f32()),
            None => end,
        }
    }

    /// Follow `on` (turning back from where it is when it changes half-way) and return
    /// the value for this frame and whether more frames are needed.
    fn step(&mut self, on: bool, now: Instant, length: Duration, still: bool) -> (f32, bool) {
        if on != self.on {
            self.from = self.value(now, length);
            self.on = on;
            self.since = Some(now);
        }
        if still || self.since.is_some_and(|s| now.saturating_duration_since(s) >= length) {
            self.since = None;
        }
        (self.value(now, length), self.since.is_some())
    }
}

struct FoldState {
    travel: Travel,
    /// The content's full height, measured while it is shown.
    height: Pixels,
}

/// One frame of a section that folds open and shut. See [`fold`].
pub struct Fold {
    state: Entity<FoldState>,
    pub progress: f32,
    moving: bool,
}

/// Track the section `key`. Build its content only while [`Fold::visible`], and pass it
/// through [`Fold::wrap`]:
/// ```ignore
/// let f = fold("guide", open, window, cx);
/// card.children(f.visible().then(|| f.wrap(0.0, content)))
/// ```
pub fn fold(key: impl Into<ElementId>, open: bool, window: &mut Window, cx: &mut App) -> Fold {
    let state = window.use_keyed_state(key, cx, |_, _| FoldState { travel: Travel::at_rest(open), height: px(0.0) });
    let still = cx.reduce_motion();
    let (progress, moving) = state.update(cx, |s, _| s.travel.step(open, Instant::now(), FOLD, still));
    if moving {
        window.request_animation_frame();
    }
    Fold { state, progress, moving }
}

impl Fold {
    /// Open, or still closing.
    pub fn visible(&self) -> bool {
        self.moving || self.progress > 0.0
    }

    /// `content` at its current height. `gap`: the parent's spacing between children, which
    /// grows with the section instead of appearing at once.
    pub fn wrap(&self, gap: f32, content: impl IntoElement) -> AnyElement {
        FoldBox { state: self.state.clone(), p: self.progress, moving: self.moving, gap, content: content.into_any_element() }.into_any_element()
    }
}

#[derive(IntoElement)]
struct FoldBox {
    state: Entity<FoldState>,
    p: f32,
    moving: bool,
    gap: f32,
    content: AnyElement,
}

impl RenderOnce for FoldBox {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let full = self.state.read(cx).height;
        let state = self.state.clone();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .on_children_prepainted(move |bounds, _, cx| {
                if let Some(b) = bounds.first() {
                    let h = b.size.height;
                    state.update(cx, |s, _| s.height = h);
                }
            })
            .when(self.moving, |d| d.overflow_hidden().h(full * self.p).mt(px(-self.gap * (1.0 - self.p))).opacity(self.p))
            .child(div().flex_none().w_full().min_w_0().child(self.content))
    }
}

/// An arrow that turns with a [`Fold`]: `turn` is the angle (in half turns) it has moved
/// through once open, so 1.0 takes a down arrow to up and 0.5 a right arrow to down.
pub fn fold_arrow(name: &str, turn: f32, progress: f32, color: Rgba, size: f32) -> impl IntoElement {
    crate::ui::widgets::icon_svg(name, color, size).with_transformation(Transformation::rotate(radians(std::f32::consts::PI * turn * progress)))
}

/// The track and sliding knob inside a switch.
#[derive(IntoElement)]
pub struct Knob {
    pub on: bool,
    pub track_on: Rgba,
    pub track_off: Rgba,
}

fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let m = |x: f32, y: f32| x + (y - x) * t;
    Rgba::new(m(a.red, b.red), m(a.green, b.green), m(a.blue, b.blue), m(a.alpha, b.alpha))
}

impl RenderOnce for Knob {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let on = self.on;
        let still = cx.reduce_motion();
        let state = window.use_keyed_state("knob", cx, |_, _| Travel::at_rest(on));
        let (p, moving) = state.update(cx, |s, _| s.step(on, Instant::now(), KNOB, still));
        if moving {
            window.request_animation_frame();
        }
        div()
            .size_full()
            .rounded_full()
            .p(px(2.0))
            .bg(mix(self.track_off, self.track_on, p))
            .child(div().ml(px(16.0 * p)).size(px(16.0)).rounded_full().bg(gpui::rgb(0xffffff)).shadow_sm())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: Duration = Duration::from_millis(200);

    #[test]
    fn a_section_opens_smoothly_and_stops() {
        let t0 = Instant::now();
        let mut t = Travel::at_rest(false);
        assert_eq!(t.step(false, t0, L, false), (0.0, false));
        let (a, moving) = t.step(true, t0, L, false);
        assert!(a == 0.0 && moving);
        let (b, _) = t.step(true, t0 + L / 4, L, false);
        let (c, _) = t.step(true, t0 + L / 2, L, false);
        assert!(0.0 < b && b < c && c < 1.0);
        assert_eq!(t.step(true, t0 + L, L, false), (1.0, false));
    }

    #[test]
    fn turning_back_half_way_does_not_jump() {
        let t0 = Instant::now();
        let mut t = Travel::at_rest(false);
        t.step(true, t0, L, false);
        let (open, _) = t.step(true, t0 + L / 4, L, false);
        let (back, moving) = t.step(false, t0 + L / 4, L, false);
        assert!((open - back).abs() < 1e-5 && moving);
        assert_eq!(t.step(false, t0 + L * 2, L, false), (0.0, false));
    }

    #[test]
    fn no_animation_when_the_system_wants_none() {
        let mut t = Travel::at_rest(false);
        assert_eq!(t.step(true, Instant::now(), L, true), (1.0, false));
    }
}
