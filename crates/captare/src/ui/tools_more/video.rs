//! The Video Player tool: the player of the previews ([`crate::ui::player`]) in a window of
//! its own, with a file dialog.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{App, Context, Entity, FocusHandle, KeyDownEvent, Window, canvas, div, prelude::*};

use super::*;
use crate::ui::player::Player;
use crate::ui::widgets::*;

const VIDEO_FILTER: &[(&str, &[&str])] = &[(crate::i18n::n_("Videos"), &["mp4", "mkv", "webm", "mov", "avi", "m4v", "flv", "wmv", "gif", "webp", "apng", "ts"])];

pub(super) struct VideoPlayer {
    player: Option<Entity<Player>>,
    status: String,
    close: bool,
    focus: FocusHandle,
    /// The still pictures shown from files: freed when the window closes.
    images: Entity<crate::ui::bounded_images::BoundedImageCache>,
}

pub(super) fn open(file: Option<PathBuf>, cx: &mut App) {
    let opts = window_options(tr("Video Player"), 1000.0, 680.0, (560.0, 400.0), cx);
    let res = crate::ui::window::open(cx, opts, |window, cx| {
        let view = cx.new(|cx| {
            let mut v = VideoPlayer { player: None, status: String::new(), close: false, focus: cx.focus_handle(), images: crate::ui::bounded_images::BoundedImageCache::new(crate::ui::bounded_images::WINDOW_BUDGET, cx) };
            let Some(f) = file else {
                v.pick(cx);
                return v;
            };
            v.load(f, cx);
            // Debug builds only: close the window after N ms (decoder shutdown check).
            if let Some(ms) = crate::debug_hooks::parse::<u64>(crate::debug_hooks::CLOSE_MS) {
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(ms)).await;
                    let _ = this.update(cx, |v: &mut VideoPlayer, cx| {
                        v.close = true;
                        cx.notify();
                    });
                })
                .detach();
            }
            v
        });
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
        view
    });
    if let Err(e) = res {
        log::error!("cannot open video player: {e:#}");
    }
}

impl VideoPlayer {
    fn pick(&mut self, cx: &mut Context<Self>) {
        pick_file(tr("Open Video"), VIDEO_FILTER, cx, |v, p, cx| v.load(p, cx), |v, e| v.status = e);
    }

    fn load(&mut self, p: PathBuf, cx: &mut Context<Self>) {
        self.status.clear();
        self.player = Some(Player::open(p, false, cx));
    }

    fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        // There is no other file to step to here: the arrows move in the video.
        let key = match ev.keystroke.key.as_str() {
            "left" => "j",
            "right" => "l",
            k => k,
        };
        if let Some(p) = &self.player {
            p.update(cx, |p, cx| match key {
                "home" => p.seek(0.0, cx),
                k => {
                    p.key(k, cx);
                }
            });
        }
    }

    fn open_external(&mut self, p: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { captare_capture::portal::open_path(&p) }).await;
            if let Err(e) = r {
                crate::trail::error("cannot open the video in another app", &e);
                let _ = this.update(cx, |v, cx| {
                    v.status = trf!("Cannot open: {error}", error = format!("{e:#}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

impl Render for VideoPlayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl VideoPlayer {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        if self.close {
            window.remove_window();
        }
        let t = Theme::get(cx).clone();
        let player = self.player.clone();
        let p = player.as_ref().map(|p| p.read(cx));
        let path = p.map(|p| p.path().to_path_buf());
        let name = path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| tr("No video").into());
        let info = p.and_then(|p| p.info()).map(|i| format!("{} × {} · {:.2} fps · {}", i.width, i.height, i.fps, i.codec));
        let video = p.is_some_and(|p| p.info().is_some());
        let status = p.and_then(|p| p.error()).map(str::to_string).unwrap_or_else(|| self.status.clone());
        let has = p.is_some_and(|p| p.has_controls());
        let picture: gpui::AnyElement = match p.and_then(|p| p.picture()) {
            Some(img) => canvas(
                |_, _, _| {},
                move |b, _, w, _| {
                    let (iw, ih) = render_size(&img);
                    let r = fit(b, iw, ih, true);
                    let _ = w.paint_image(r, r, Default::default(), 0.0, img.clone(), 0, false);
                },
            )
            .size_full()
            .into_any_element(),
            None => match path.clone().filter(|_| p.is_some_and(|p| p.is_still())) {
                Some(f) => div().image_cache(self.images.clone()).size_full().child(gpui::img(f).size_full().object_fit(gpui::ObjectFit::Contain)).into_any_element(),
                None => div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(gpui::rgb(0x9a9a9a))
                    .child(match (&path, status.is_empty()) {
                        (Some(_), true) => tr("Loading…"),
                        (Some(_), false) => "",
                        _ => tr("Open a Video to Play It"),
                    })
                    .into_any_element(),
            },
        };
        let picture = div().id("video").flex_1().min_h_0().bg(gpui::rgb(0x000000)).child(picture).on_click(cx.listener(|v, _, _, cx| {
            if let Some(p) = &v.player {
                p.update(cx, |p, cx| p.toggle(cx));
            }
        }));
        let external = path.clone();
        let trim: Vec<_> = path.iter().cloned().collect();
        let controls = div()
            .flex()
            .flex_none()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(t.border)
            .children(player.filter(|_| has))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().text_sm().text_color(t.text_muted).child(name))
                    .child(icon_text_button("open", "folder", tr("Open…"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, _, cx| v.pick(cx))))
                    .when(video, |d| {
                        d.child(
                            icon_text_button("trim", "cut", tr("Trim…"), ButtonKind::Normal, &t)
                                .on_click(move |_, _, cx| crate::ui::tools_extra::open_files(crate::ui::tools_extra::ExtraTool::VideoTrimmer, trim.clone(), cx)),
                        )
                    })
                    .when_some(external, |d, f| d.child(icon_text_button("external", "open", tr("Open in Default Player"), ButtonKind::Normal, &t).on_click(cx.listener(move |v, _, _, cx| v.open_external(f.clone(), cx))))),
            )
            .children(info.map(|i| muted(i, &t)));
        window_root(&t).track_focus(&self.focus).on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| v.on_key(ev, cx))).child(picture).child(controls).children(status_bar(&status, false, &t))
    }
}
