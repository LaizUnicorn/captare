//! The text recognition result: the picture with a box around every line of text, and the
//! text beside it.

use super::*;
use crate::i18n::tr;
use captare_tools::ocr::{Line, text_of};

#[derive(Default)]
pub(super) struct Recognized {
    lines: Vec<Line>,
    /// The boxes clicked, one flag per line. None: all of the text counts.
    picked: Vec<bool>,
    hover: Option<usize>,
    single_line: bool,
    size: (f32, f32),
    bounds: Bounds<gpui::Pixels>,
}

impl Recognized {
    fn text(&self) -> String {
        let any = self.picked.contains(&true);
        text_of(self.lines.iter().zip(&self.picked).filter(|(_, p)| **p || !any).map(|(l, _)| l), self.single_line)
    }

    /// The line at a point of the picture: the smallest box around it.
    fn line_at(&self, x: f32, y: f32) -> Option<usize> {
        let hit = |a: &[f32; 4]| x >= a[0] - 2.0 && y >= a[1] - 2.0 && x <= a[0] + a[2] + 2.0 && y <= a[1] + a[3] + 2.0;
        let boxes = self.lines.iter().enumerate().filter(|(_, l)| hit(&l.area));
        boxes.min_by(|(_, a), (_, b)| (a.area[2] * a.area[3]).total_cmp(&(b.area[2] * b.area[3]))).map(|(i, _)| i)
    }
}

/// Where a picture of `size` is drawn in `b`: centred, not enlarged; and its scale.
fn fitted(b: Bounds<gpui::Pixels>, (w, h): (f32, f32)) -> (Bounds<gpui::Pixels>, f32) {
    let k = (f32::from(b.size.width) / w.max(1.0)).min(f32::from(b.size.height) / h.max(1.0)).min(1.0);
    (Bounds::centered_at(b.center(), size(px(w * k), px(h * k))), k)
}

/// `text` for a link. Browsers and Windows take only so long ones: the beginning then.
fn for_link(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().chars() {
        let mut b = [0; 4];
        let c: String = c.encode_utf8(&mut b).bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        if out.len() + c.len() > 1900 {
            break;
        }
        out.push_str(&c);
    }
    out
}

pub fn open_recognized(image: RgbaImage, lines: Vec<Line>, single_line: bool, cx: &mut App) {
    cx.spawn(async move |cx| {
        let dims = (image.width() as f32, image.height() as f32);
        let render = cx.background_spawn(async move { render_to_fit(&image) }).await;
        cx.update(|cx| {
            open_with(
                Tool::Recognized,
                move |v| {
                    v.s.image = Some(render);
                    v.s.recognized = Recognized { picked: vec![false; lines.len()], lines, single_line, size: dims, ..Default::default() };
                },
                cx,
            )
        });
    })
    .detach();
}

impl ToolView {
    fn recognized_at(&self, p: gpui::Point<gpui::Pixels>) -> Option<usize> {
        let r = &self.s.recognized;
        let (b, k) = fitted(r.bounds, r.size);
        r.line_at(f32::from(p.x - b.origin.x) / k, f32::from(p.y - b.origin.y) / k)
    }

    pub(super) fn recognized(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let r = &self.s.recognized;
        let text = r.text();
        let (img, dims) = (self.s.image.clone(), r.size);
        let boxes: Vec<([f32; 4], bool, bool)> = r.lines.iter().enumerate().map(|(i, l)| (l.area, r.picked[i], r.hover == Some(i))).collect();
        let (accent, view) = (t.accent, cx.entity());
        let any = r.picked.contains(&true);
        let picture = canvas(
            move |b, _, cx| view.update(cx, |v, _| v.s.recognized.bounds = b),
            move |b, _, w, _| {
                let Some(img) = img.clone() else { return };
                let (to, k) = fitted(b, dims);
                let _ = w.paint_image(b, to, Default::default(), 0.0, img, 0, false);
                for ([x, y, bw, bh], picked, hover) in boxes {
                    let at = Bounds::new(point(to.origin.x + px(x * k - 1.0), to.origin.y + px(y * k - 1.0)), size(px(bw * k + 2.0), px(bh * k + 2.0)));
                    if picked || hover {
                        w.paint_quad(fill(at, with_alpha(accent, if picked { 0.32 } else { 0.16 })));
                    }
                    w.paint_quad(outline(at, with_alpha(accent, if picked || hover { 1.0 } else { 0.6 }), gpui::BorderStyle::Solid));
                }
            },
        )
        .size_full();
        let web = |id: &'static str, ic: &'static str, label: &'static str, tip: &'static str, url: String| {
            icon_text_button(id, ic, label, ButtonKind::Normal, t)
                .tooltip(tooltip_text(tip))
                .on_click(move |_, _, cx| AppState::get(cx).commands.send(crate::command::Command::OpenUrl { url: url.clone() }))
        };
        let q = for_link(&text);
        // Google's codes: "pt-BR" is "pt" there, but the two kinds of Chinese are told apart.
        let lang = crate::i18n::current();
        let lang = if lang.starts_with("zh") { "zh-CN" } else { lang.split('-').next().unwrap_or("en") };
        let (workflow, up, copy) = (self.workflow.clone(), text.clone(), text.clone());
        div()
            .flex()
            .gap_4()
            .size_full()
            .child(
                div()
                    .id("ocr-picture")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .rounded(px(t.radius))
                    .overflow_hidden()
                    .bg(t.surface)
                    .when(self.s.recognized.hover.is_some(), |d| d.cursor_pointer())
                    .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                        let at = v.recognized_at(ev.position);
                        if v.s.recognized.hover != at {
                            v.s.recognized.hover = at;
                            // Dragging over lines takes them too.
                            if let Some(i) = at.filter(|_| ev.pressed_button == Some(MouseButton::Left)) {
                                v.s.recognized.picked[i] = true;
                            }
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, ev: &MouseDownEvent, _, cx| {
                            match v.recognized_at(ev.position) {
                                Some(i) => v.s.recognized.picked[i] = !v.s.recognized.picked[i],
                                None => v.s.recognized.picked.fill(false),
                            }
                            cx.notify();
                        }),
                    )
                    .child(picture),
            )
            .child(
                div()
                    .w(px(400.0))
                    .flex_none()
                    .h_full()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading(if any { tr("Selected Text") } else { tr("Recognized Text") }, t))
                    .child(muted(tr("Click or drag over lines in the picture to take only those."), t))
                    .child(crate::ui::scroll::scrolls(
                        "ocr-bar",
                        div()
                            .id("ocr-scroll")
                            .flex_1()
                            .min_h_0()
                            .p_3()
                            .rounded_md()
                            .bg(t.surface)
                            .border_1()
                            .border_color(t.border)
                            .text_sm()
                            .child(if text.is_empty() { tr("(no text)").to_string() } else { breakable(&text) }),
                    ))
                    .when(!text.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(web(
                                    "ocr-translate",
                                    "text",
                                    tr("Translate"),
                                    tr("Opens your browser and sends the text to Google Translate"),
                                    format!("https://translate.google.com/?sl=auto&tl={lang}&op=translate&text={q}"),
                                ))
                                .child(web("ocr-search", "search", tr("Search"), tr("Opens your browser and searches for the text with Google"), format!("https://www.google.com/search?q={q}")))
                                .child(
                                    icon_text_button("ocr-upload", "upload", tr("Upload"), ButtonKind::Normal, t)
                                        .when(AppState::config(cx).upload.disabled, |b| b.opacity(0.4))
                                        .on_click(move |_, _, cx| pipeline::upload_text(up.clone(), workflow.clone(), cx)),
                                )
                                .child(icon_text_button("ocr-copy", "copy", tr("Copy"), ButtonKind::Primary, t).on_click(move |_, _, cx| {
                                    let s = copy.clone();
                                    cx.background_spawn(async move { crate::trail::failed("cannot copy the text", captare_capture::clipboard::set_text(s)) }).detach();
                                })),
                        )
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picked_lines() {
        let l = |t: &str, area| Line { text: t.into(), area, paragraph: false };
        let mut r = Recognized { lines: vec![l("a", [0.0, 0.0, 100.0, 100.0]), l("b", [10.0, 10.0, 20.0, 10.0])], picked: vec![false; 2], ..Default::default() };
        assert_eq!((r.line_at(15.0, 15.0), r.line_at(60.0, 60.0), r.line_at(300.0, 0.0)), (Some(1), Some(0), None));
        assert_eq!(r.text(), "a\nb");
        r.picked[1] = true;
        assert_eq!(r.text(), "b");
    }

    #[test]
    fn text_in_links() {
        assert_eq!(for_link(" a b&c=\u{e9}\n1 "), "a%20b%26c%3D%C3%A9%0A1");
        let long = for_link(&"\u{4e2d}".repeat(5000));
        assert!(long.len() <= 1900 && long.len().is_multiple_of(9));
    }
}
