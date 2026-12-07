//! Built-in video player (no audio). ffmpeg decodes BGRA frames at a preview size into a
//! pipe on a background thread; the UI shows them at the video frame rate. Seeking
//! restarts the decoder with `-ss`, and the decoder is killed when the window closes.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use captare_tools::video::{ProbeInfo, format_timestamp};
use gpui::{App, Context, FocusHandle, KeyDownEvent, RenderImage, Window, canvas, div, prelude::*};

use super::*;
use crate::ui::widgets::*;

const VIDEO_FILTER: &[(&str, &[&str])] = &[(crate::i18n::n_("Videos"), &["mp4", "mkv", "webm", "mov", "avi", "m4v", "flv", "wmv", "gif", "ogv", "ts"])];
const MAX_PREVIEW_W: u32 = 1280;
const MAX_PREVIEW_H: u32 = 800;

/// Preview size: fits in 1280×800, even dimensions (required by most pixel formats).
fn preview_size(w: u32, h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (640, 360);
    }
    let k = (MAX_PREVIEW_W as f64 / w as f64).min(MAX_PREVIEW_H as f64 / h as f64).min(1.0);
    let even = |v: f64| ((v.round() as u32).max(2) / 2) * 2;
    (even(w as f64 * k), even(h as f64 * k))
}

fn decode_args(input: &Path, t: f64, (w, h): (u32, u32), fps: f64) -> anyhow::Result<Vec<String>> {
    let abs = std::path::absolute(input)?;
    Ok(vec![
        "-hide_banner".into(),
        "-nostdin".into(),
        "-v".into(),
        "error".into(),
        "-protocol_whitelist".into(),
        "file,pipe".into(),
        "-ss".into(),
        format!("{:.3}", t.max(0.0)),
        "-i".into(),
        // `file:` so names starting with `-` or containing `:` are never options/protocols.
        format!("file:{}", abs.display()),
        "-an".into(),
        "-sn".into(),
        "-vf".into(),
        format!("fps={fps:.4},scale={w}:{h}:flags=bilinear"),
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "bgra".into(),
        "pipe:1".into(),
    ])
}

fn kill_child(child: &Mutex<Option<Child>>) {
    if let Some(mut c) = child.lock().ok().and_then(|mut g| g.take()) {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// A running ffmpeg decoder; dropping it kills the process.
struct Decoder {
    child: Arc<Mutex<Option<Child>>>,
    stop: Arc<AtomicBool>,
    rx: Receiver<Arc<RenderImage>>,
}

impl Decoder {
    fn start(input: &Path, t: f64, size: (u32, u32), fps: f64) -> anyhow::Result<Decoder> {
        captare_tools::proc::require_file(input)?;
        let ffmpeg = captare_tools::video::ffmpeg()?;
        let mut c = captare_tools::proc::tool_command(ffmpeg);
        c.args(decode_args(input, t, size, fps)?).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = c.spawn()?;
        let mut stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("no ffmpeg stdout"))?;
        let child = Arc::new(Mutex::new(Some(child)));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = sync_channel::<Arc<RenderImage>>(4);
        let (stop2, child2) = (stop.clone(), child.clone());
        let (w, h) = size;
        std::thread::Builder::new().name("captare-video-decode".into()).spawn(move || {
            let frame_len = w as usize * h as usize * 4;
            loop {
                let mut buf = vec![0u8; frame_len];
                if stop2.load(Ordering::Relaxed) || stdout.read_exact(&mut buf).is_err() {
                    break;
                }
                // ffmpeg already produced BGRA, which is what gpui expects.
                let Some(img) = image::RgbaImage::from_raw(w, h, buf) else {
                    break;
                };
                if tx.send(Arc::new(RenderImage::new(vec![image::Frame::new(img)]))).is_err() {
                    break;
                }
            }
            kill_child(&child2);
        })?;
        Ok(Decoder { child, stop, rx })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        kill_child(&self.child);
    }
}

pub(super) struct VideoPlayer {
    path: Option<PathBuf>,
    info: Option<ProbeInfo>,
    size: (u32, u32),
    decoder: Option<Decoder>,
    frame: Option<Arc<RenderImage>>,
    stale: Stale,
    playing: bool,
    want_frame: bool,
    ended: bool,
    /// Start time of the current decoder run and frames shown from it.
    seek_t: f64,
    shown: u64,
    clock: Instant,
    /// Position shown while dragging the seek bar (before the debounced seek runs).
    scrub: Option<f64>,
    loop_gen: u64,
    seek_gen: u64,
    status: String,
    close: bool,
    focus: FocusHandle,
}

pub(super) fn open(file: Option<PathBuf>, cx: &mut App) {
    let opts = window_options(tr("Video Player"), 1000.0, 680.0, (560.0, 400.0), cx);
    let res = crate::ui::window::open(cx, opts, |window, cx| {
        let view = cx.new(|cx| {
            let mut v = VideoPlayer {
                path: None,
                info: None,
                size: (0, 0),
                decoder: None,
                frame: None,
                stale: Stale::default(),
                playing: false,
                want_frame: false,
                ended: false,
                seek_t: 0.0,
                shown: 0,
                clock: Instant::now(),
                scrub: None,
                loop_gen: 0,
                seek_gen: 0,
                status: String::new(),
                close: false,
                focus: cx.focus_handle(),
            };
            if let Some(f) = file {
                v.load(f, cx);
                // Debug builds only: close the window after N ms (decoder shutdown check).
                if let Some(ms) = crate::debug_hooks::parse::<u64>(crate::debug_hooks::CLOSE_MS) {
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(ms)).await;
                        let _ = this.update(cx, |v, cx| {
                            v.close = true;
                            cx.notify();
                        });
                    })
                    .detach();
                }
                return v;
            }
            v.pick(cx);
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
    fn fps(&self) -> f64 {
        self.info.as_ref().map(|i| i.fps).filter(|f| f.is_finite() && *f > 0.5).unwrap_or(30.0).min(120.0)
    }

    fn duration(&self) -> f64 {
        self.info.as_ref().map(|i| i.duration_secs).filter(|d| d.is_finite()).unwrap_or(0.0).max(0.0)
    }

    fn position(&self) -> f64 {
        self.scrub.unwrap_or_else(|| (self.seek_t + self.shown.saturating_sub(1) as f64 / self.fps()).min(self.duration()))
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        pick_file(tr("Open Video"), VIDEO_FILTER, cx, |v, p, cx| v.load(p, cx), |v, e| v.status = e);
    }

    fn load(&mut self, p: PathBuf, cx: &mut Context<Self>) {
        self.decoder = None;
        self.playing = false;
        self.status = tr("Reading video…").into();
        self.path = Some(p.clone());
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { captare_tools::video::probe(&p) }).await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(info) => {
                        v.status.clear();
                        v.size = preview_size(info.width, info.height);
                        v.info = Some(info);
                        v.seek(0.0, cx);
                        v.set_playing(true, cx);
                    }
                    Err(e) => {
                        crate::trail::error("video player: cannot read the video", &e);
                        v.status = trf!("Cannot read video: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Restart decoding at `t` (keeps the play/pause state).
    fn seek(&mut self, t: f64, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        if self.info.is_none() {
            return;
        }
        let t = t.clamp(0.0, (self.duration() - 0.05).max(0.0));
        self.decoder = None;
        self.scrub = None;
        self.ended = false;
        self.seek_t = t;
        self.shown = 0;
        self.clock = Instant::now();
        match Decoder::start(&path, t, self.size, self.fps()) {
            Ok(d) => self.decoder = Some(d),
            Err(e) => {
                crate::trail::error("video player: cannot decode", &e);
                self.status = trf!("Cannot decode: {error}", error = format!("{e:#}"));
                self.playing = false;
                return;
            }
        }
        self.want_frame = true;
        self.run_loop(cx);
    }

    fn set_playing(&mut self, on: bool, cx: &mut Context<Self>) {
        if on && (self.ended || self.decoder.is_none()) {
            let from = if self.ended { 0.0 } else { self.position() };
            self.playing = true;
            self.seek(from, cx);
            return;
        }
        self.playing = on;
        if on {
            // Continue the clock from the frames already shown.
            self.clock = Instant::now() - Duration::from_secs_f64(self.shown as f64 / self.fps());
            self.run_loop(cx);
        }
        cx.notify();
    }

    fn run_loop(&mut self, cx: &mut Context<Self>) {
        self.loop_gen += 1;
        let generation = self.loop_gen;
        let interval = Duration::from_secs_f64((1.0 / self.fps()).clamp(0.004, 0.05));
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                match this.update(cx, |v, cx| v.tick(generation, cx)) {
                    Ok(true) => continue,
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// Show the frames that are due. Returns whether the loop should keep running.
    fn tick(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
        if generation != self.loop_gen || !(self.playing || self.want_frame) {
            return false;
        }
        let due = if self.playing { (self.clock.elapsed().as_secs_f64() * self.fps()).floor() as u64 + 1 } else { 1 };
        let mut latest: Option<Arc<RenderImage>> = None;
        let mut skipped = Vec::new();
        let mut ended = false;
        let mut shown = self.shown;
        {
            let Some(dec) = self.decoder.as_ref() else {
                return false;
            };
            // Late frames are skipped so playback keeps real-time speed.
            while shown < due {
                match dec.rx.try_recv() {
                    Ok(img) => {
                        skipped.extend(latest.replace(img));
                        shown += 1;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        ended = true;
                        break;
                    }
                }
            }
        }
        self.shown = shown;
        for s in skipped {
            self.stale.push(Some(s));
        }
        if let Some(img) = latest {
            let old = self.frame.replace(img);
            self.stale.push(old);
            self.want_frame = false;
            cx.notify();
        }
        if ended {
            self.ended = true;
            self.playing = false;
            self.want_frame = false;
            cx.notify();
            return false;
        }
        self.playing || self.want_frame
    }

    fn scrub_to(&mut self, t: f64, cx: &mut Context<Self>) {
        self.scrub = Some(t.clamp(0.0, self.duration()));
        self.seek_gen += 1;
        let generation = self.seek_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let _ = this.update(cx, |v, cx| {
                if v.seek_gen == generation {
                    if let Some(t) = v.scrub {
                        v.seek(t, cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        match ev.keystroke.key.as_str() {
            "space" | "k" => {
                let p = !self.playing;
                self.set_playing(p, cx);
            }
            "left" => {
                let t = self.position() - 5.0;
                self.seek(t, cx);
            }
            "right" => {
                let t = self.position() + 5.0;
                self.seek(t, cx);
            }
            "home" => self.seek(0.0, cx),
            _ => return,
        }
        cx.notify();
    }

    fn open_external(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.path.clone() else { return };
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
        self.stale.drain(window);
        if self.close {
            window.remove_window();
        }
        let t = Theme::get(cx).clone();
        let dur = self.duration();
        let pos = self.position();
        let name = self.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| tr("No video").into());
        let info = self.info.as_ref().map(|i| {
            let base = format!("{} × {} · {:.2} fps · {}", i.width, i.height, i.fps, i.codec);
            if i.has_audio { trf!("{info} · audio not played", info = base) } else { base }
        });
        let frame = self.frame.clone();
        let has = self.info.is_some();
        let video = div().flex_1().min_h_0().bg(gpui::rgb(0x000000)).child(match frame {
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
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(gpui::rgb(0x9a9a9a))
                .child(if self.path.is_some() { tr("Loading…") } else { tr("Open a Video to Play It") })
                .into_any_element(),
        });
        let controls = div()
            .flex()
            .flex_none()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(t.border)
            .when(has, |d| d.child(slider("seek", pos as f32, 0.0, dur.max(0.001) as f32, 0.0, &t, cx, |v: &mut VideoPlayer, n, cx| v.scrub_to(n as f64, cx))))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .when(has, |d| {
                        let playing = self.playing;
                        d.child(
                            icon_button(if playing { "pause" } else { "play" }, tr("Play / Pause (Space)"), &t).on_click(cx.listener(move |v, _, _, cx| v.set_playing(!playing, cx))),
                        )
                        .child(div().text_sm().font_family("monospace").child(format!("{} / {}", format_timestamp(pos), format_timestamp(dur))))
                    })
                    .child(div().flex_1().min_w_0().truncate().text_sm().text_color(t.text_muted).child(name))
                    .child(icon_text_button("open", "folder", tr("Open…"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, _, cx| v.pick(cx))))
                    .when(has, |d| {
                        d.child(
                            icon_text_button("trim", "cut", tr("Trim…"), ButtonKind::Normal, &t)
                                .on_click(|_, _, cx| crate::ui::tools_extra::open(crate::ui::tools_extra::ExtraTool::VideoTrimmer, cx)),
                        )
                        .child(icon_text_button("external", "open", tr("Open in Default Player"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, _, cx| v.open_external(cx))))
                    }),
            )
            .children(info.map(|i| muted(i, &t)));
        window_root(&t).track_focus(&self.focus).on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| v.on_key(ev, cx))).child(video).child(controls).children(status_bar(
            &self.status,
            false,
            &t,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_sizes_are_even_and_bounded() {
        assert_eq!(preview_size(1920, 1080), (1280, 720));
        assert_eq!(preview_size(640, 480), (640, 480));
        assert_eq!(preview_size(1080, 1920), (450, 800));
        assert_eq!(preview_size(333, 101), (332, 100));
        assert_eq!(preview_size(0, 0), (640, 360));
        let input = Path::new("/tmp/-x.mp4");
        let args = decode_args(input, 1.5, (320, 180), 25.0).unwrap();
        // The absolute path (`C:\tmp\-x.mp4` on Windows) behind `file:`.
        assert!(args.contains(&format!("file:{}", std::path::absolute(input).unwrap().display())), "{args:?}");
        assert!(args.contains(&"1.500".to_string()));
    }

    #[test]
    fn decoder_streams_frames() {
        let Some(ffmpeg) = captare_tools::proc::find_executable("ffmpeg") else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("captare-player-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mp4");
        let st = std::process::Command::new(ffmpeg)
            .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=duration=2:size=160x120:rate=10", "-pix_fmt", "yuv420p"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(st.success());
        let d = Decoder::start(&src, 1.0, (80, 60), 10.0).unwrap();
        let mut n = 0;
        while let Ok(f) = d.rx.recv_timeout(Duration::from_secs(10)) {
            assert_eq!(render_size(&f), (80.0, 60.0));
            n += 1;
        }
        assert!((8..=12).contains(&n), "{n} frames");
        // Dropping a running decoder kills ffmpeg without hanging.
        let d = Decoder::start(&src, 0.0, (80, 60), 10.0).unwrap();
        drop(d);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
