//! The form of the custom uploader editor: every field of a `.sxcu` file, without its JSON.

use captare_upload::sxcu::{BODY_TYPES, BodyType, CustomUploader};
use gpui_ce_elements::editable_text::{EditableTextState, StringStorage, text_area};

use crate::i18n::n_;
use crate::ui::main_window::*;

/// The kinds of a custom uploader, as `.sxcu` files name them.
const KINDS: [(&str, &str); 5] =
    [("ImageUploader", n_("Images")), ("TextUploader", n_("Text")), ("FileUploader", n_("Files")), ("URLShortener", n_("URL Shortener")), ("URLSharingService", n_("Sharing Service"))];
const METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pairs {
    Parameters,
    Headers,
    Arguments,
}

/// An uploader while it is edited. Its lists keep their order and rows without a name.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Draft {
    u: CustomUploader,
    lists: [Vec<(String, String)>; 3],
}

impl Draft {
    pub(super) fn new(mut u: CustomUploader) -> Draft {
        if u.body.is_empty() {
            // Told from the fields that leave `u` here.
            u.body = u.body_type().as_str().into();
        }
        let take = |m: &mut std::collections::BTreeMap<String, String>| std::mem::take(m).into_iter().collect();
        let lists = [take(&mut u.parameters), take(&mut u.headers), take(&mut u.arguments)];
        Draft { u, lists }
    }

    /// The uploader as it is now.
    pub(super) fn uploader(&self) -> CustomUploader {
        let map = |l: &[(String, String)]| l.iter().filter(|(k, _)| !k.trim().is_empty()).map(|(k, v)| (k.trim().to_string(), v.clone())).collect();
        let [p, h, a] = &self.lists;
        CustomUploader { parameters: map(p), headers: map(h), arguments: map(a), ..self.u.clone() }
    }

    fn is(&self, kind: &str) -> bool {
        self.u.destination_names().contains(&kind)
    }

    fn flip(&mut self, kind: &str) {
        let on = |k: &str| self.is(k) != (k == kind);
        self.u.destination_type = KINDS.iter().map(|(k, _)| *k).filter(|k| on(k)).collect::<Vec<_>>().join(", ");
    }
}

/// A one-line field of the form.
type Field = (&'static str, &'static str, Option<&'static str>, &'static str, fn(&mut CustomUploader) -> &mut String);

impl MainWindow {
    fn draft(&mut self) -> Option<&mut Draft> {
        self.custom.draft_mut()
    }

    fn change_draft(&mut self, f: impl FnOnce(&mut Draft), cx: &mut Context<Self>) {
        if let Some(d) = self.draft() {
            f(d);
            cx.notify();
        }
    }

    fn form_line(&mut self, generation: u64, (key, label, help, placeholder, of): Field, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let current = self.draft().map(|d| of(&mut d.u).clone()).unwrap_or_default();
        let (edited, el) = edited_text_field(ElementId::Name(format!("cu-f-{generation}-{key}").into()), &current, placeholder.into(), window, cx);
        if let Some(v) = edited {
            if let Some(d) = self.draft() {
                *of(&mut d.u) = v;
            }
            notify_after_draw(cx);
        }
        div().flex().flex_col().gap_1().min_w_0().child(div().text_sm().child(label)).child(el).children(help.map(|h| muted(h, t)))
    }

    /// Names and values, one pair a line.
    fn form_pairs(&mut self, generation: u64, which: Pairs, label: &'static str, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let at = which as usize;
        let list = self.draft().map(|d| d.lists[at].clone()).unwrap_or_default();
        let mut c = div().flex().flex_col().gap_1().min_w_0().child(div().text_sm().child(label));
        for (i, (k, v)) in list.into_iter().enumerate() {
            let mut field = |part: &str, current: &str, placeholder: &'static str| edited_text_field(ElementId::Name(format!("cu-f-{generation}-{at}-{i}-{part}").into()), current, placeholder.into(), window, cx);
            let (name, name_el) = field("k", &k, tr("Name"));
            let (value, value_el) = field("v", &v, tr("Value"));
            if name.is_some() || value.is_some() {
                if let Some(p) = self.draft().and_then(|d| d.lists[at].get_mut(i)) {
                    *p = (name.unwrap_or(k), value.unwrap_or(v));
                }
                notify_after_draw(cx);
            }
            c = c.child(
                div().flex().items_center().gap_2().min_w_0().child(div().w(px(130.0)).flex_none().child(name_el)).child(div().flex_1().min_w_0().child(value_el)).child(
                    icon_button("trash", tr("Remove"), t).id(ElementId::Name(format!("cu-f-del-{at}-{i}").into())).on_click(cx.listener(move |mw, _, _, cx| {
                        mw.change_draft(
                            |d| {
                                if i < d.lists[at].len() {
                                    d.lists[at].remove(i);
                                }
                            },
                            cx,
                        )
                    })),
                ),
            );
        }
        c.child(div().flex().child(button(ElementId::Name(format!("cu-f-add-{at}").into()), tr("Add"), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| mw.change_draft(|d| d.lists[at].push(Default::default()), cx)))))
    }

    /// The text of a JSON or XML body.
    fn form_data(&mut self, generation: u64, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let now = self.draft().map(|d| d.u.data.clone()).unwrap_or_default();
        let init = now.clone();
        let state = EditableTextState::use_keyed_init(ElementId::Name(format!("cu-f-{generation}-data").into()), window, cx, move |_, _| StringStorage::from(init));
        let typed = state.read(cx).as_str().to_string();
        if typed != now {
            if let Some(d) = self.draft() {
                d.u.data = typed;
            }
            notify_after_draw(cx);
        }
        let area = text_area("cu-f-data").state(state.downgrade()).caret_color(hsla(t.accent)).w_full().min_w_0().flex_1().whitespace_normal().overflow_scroll().text_xs().text_color(t.text).font_family(crate::theme::mono_font());
        div()
            .flex()
            .flex_col()
            .gap_1()
            .min_w_0()
            .child(div().text_sm().child(tr("Data")))
            .child(div().h(px(140.0)).min_w_0().flex().flex_col().p_2().rounded(px(t.radius)).border_1().border_color(t.border).bg(t.surface).child(area))
    }

    pub(super) fn uploader_form(&mut self, generation: u64, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let Some(d) = self.draft().cloned() else { return div() };
        let body = d.u.body_type();
        let title = |s: &'static str| div().pt_2().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).text_color(t.text_muted).child(s);
        let chips = |c: gpui::Div| div().flex().flex_col().gap_1().child(c);
        let kinds = div().flex().flex_wrap().gap_1().children(KINDS.into_iter().map(|(k, label)| {
            button(ElementId::Name(format!("cu-f-kind-{k}").into()), tr(label), if d.is(k) { ButtonKind::Primary } else { ButtonKind::Normal }, t).on_click(cx.listener(move |mw, _, _, cx| mw.change_draft(|d| d.flip(k), cx)))
        }));
        let method = d.u.method().to_string();
        let methods = div().flex().flex_wrap().gap_1().children(METHODS.into_iter().map(|m| {
            button(ElementId::Name(format!("cu-f-method-{m}").into()), m, if m == method { ButtonKind::Primary } else { ButtonKind::Normal }, t)
                .on_click(cx.listener(move |mw, _, _, cx| mw.change_draft(|d| d.u.request_method = m.to_string(), cx)))
        }));
        let bodies = div().flex().flex_wrap().gap_1().children(BODY_TYPES.iter().map(|b| {
            let b: &'static str = b;
            let label = match b {
                "None" => tr("None"),
                "MultipartFormData" => "multipart/form-data",
                "FormURLEncoded" => "x-www-form-urlencoded",
                "Binary" => tr("The File Itself"),
                other => other,
            };
            button(ElementId::Name(format!("cu-f-body-{b}").into()), label, if b == body.as_str() { ButtonKind::Primary } else { ButtonKind::Normal }, t)
                .on_click(cx.listener(move |mw, _, _, cx| mw.change_draft(|d| d.u.body = b.to_string(), cx)))
        }));
        let mut line = |f: Field, mw: &mut Self, cx: &mut Context<Self>| mw.form_line(generation, f, t, window, cx);
        let name = line(("name", tr("Name"), None, "", |u| &mut u.name), self, cx);
        let url = line(("request", tr("Request URL"), None, "https://example.com/upload", |u| &mut u.request_url), self, cx);
        let file = (body == BodyType::MultipartFormData).then(|| line(("file", tr("File Form Name"), Some(tr("The name of the form field that takes the file")), "file", |u| &mut u.file_form_name), self, cx));
        let answer = [
            ("url", tr("URL"), Some(tr("Where the link is in the answer: {json:data.link}, {regex:…}, {header:Location}. Empty: the whole answer is the link")), "{json:url}", (|u| &mut u.url) as fn(&mut CustomUploader) -> &mut String),
            ("thumb", tr("Thumbnail URL"), None, "", |u| &mut u.thumbnail_url),
            ("del", tr("Deletion URL"), None, "", |u| &mut u.deletion_url),
            ("err", tr("Error Message"), None, "{json:error}", |u| &mut u.error_message),
        ]
        .map(|f| line(f, self, cx));
        let parameters = self.form_pairs(generation, Pairs::Parameters, tr("URL Parameters"), t, window, cx);
        let headers = self.form_pairs(generation, Pairs::Headers, tr("Headers"), t, window, cx);
        let arguments = matches!(body, BodyType::MultipartFormData | BodyType::FormUrlEncoded).then(|| self.form_pairs(generation, Pairs::Arguments, tr("Form Fields"), t, window, cx));
        let data = matches!(body, BodyType::Json | BodyType::Xml).then(|| self.form_data(generation, t, window, cx));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .child(name)
            .child(chips(div().text_sm().child(tr("Used For"))).child(kinds))
            .child(title(tr("Request")))
            .child(chips(div().text_sm().child(tr("Method"))).child(methods))
            .child(url)
            .child(parameters)
            .child(headers)
            .child(chips(div().text_sm().child(tr("Body"))).child(bodies))
            .children(file)
            .children(arguments)
            .children(data)
            .child(title(tr("Answer")))
            .children(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_upload::sxcu::{Template, export, parse};

    #[test]
    fn the_form_keeps_every_field() {
        for t in Template::ALL {
            let u = parse(&export(&t.build("My uploader"))).unwrap();
            assert_eq!(Draft::new(u.clone()).uploader(), u, "{t:?}");
        }
    }

    #[test]
    fn kinds_and_pairs_are_edited() {
        let mut d = Draft::new(Template::MultipartImage.build("a"));
        for (k, _) in KINDS {
            if d.is(k) {
                d.flip(k);
            }
        }
        assert_eq!(d.u.destination_type, "");
        d.flip("TextUploader");
        d.flip("ImageUploader");
        assert_eq!(d.u.destination_type, "ImageUploader, TextUploader");
        d.lists[1] = vec![(" X-Key ".into(), "1".into()), (String::new(), "lost".into())];
        assert_eq!(d.uploader().headers.into_iter().collect::<Vec<_>>(), [("X-Key".to_string(), "1".to_string())]);
    }
}
