//! The player behind every preview: videos (with sound) and animated images, on Home, in the
//! History window, in the archive viewer and in the Video Player tool.
//!
//! The view that shows it draws [`Player::picture`] where it likes; the player itself, as an
//! element, is the row of controls. Only a few pictures are in memory at a time
//! ([`captare_tools::playback`]).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use captare_tools::playback::{KNOWS_HEARD, Picture, Pictures, Sound, animation_size, last_picture};
use captare_tools::video::{ProbeInfo, format_timestamp};
use gpui::{App, AppContext as _, Context, Entity, RenderImage, Subscription, Window, div, prelude::*, px};

use crate::i18n::tr;
use crate::theme::{Theme, with_alpha};
use crate::ui::widgets::{icon, tooltip_text};

/// Sound off, for every preview until Captare is closed.
static MUTED: AtomicBool = AtomicBool::new(false);

/// Pixels decoded per second at most (a full-HD video at 60 pictures a second); larger videos
/// are made smaller first, so that they play at full speed.
const MAX_RATE: f64 = 1920.0 * 1080.0 * 60.0;
/// Larger than this is never shown at full size anyway.
const MAX_SIZE: (f64, f64) = (2560.0, 1600.0);

/// The sound starts a moment after the pictures: wait for it this long.
const SOUND_WAIT: Duration = Duration::from_millis(700);

enum Media {
    Loading,
    /// A picture that doesn't move: its view draws the file itself.
    Still,
    Animation,
    /// A picture only the media helper can read, decoded already; shown once, then dropped.
    Decoded(Option<image::RgbaImage>),
    Video { helper: PathBuf, info: ProbeInfo },
    Failed(String),
}

/// Whether `file` goes through a [`Player`]: a video, an image that may be animated, or one
/// that only the media helper can read.
pub fn plays(file: &Path) -> bool {
    crate::headless::is_video(file) || has_ext(file, &["gif", "webp", "png", "apng"]) || only_helper(file)
}

/// Whether `file` is an image format that can carry animation frames (`gif`, `webp`, `apng`,
/// `png`, `avif`, `jxl`). Static files stay static once decoded.
pub fn maybe_animated(file: &Path) -> bool {
    !crate::headless::is_video(file) && has_ext(file, &["gif", "webp", "apng", "png", "avif", "jxl"])
}

/// Whether a history/archive entry represents a video format (even if stored under another kind).
pub fn is_video_entry(kind: captare_core::history::EntryKind, file_name: &str) -> bool {
    kind == captare_core::history::EntryKind::Video || crate::headless::is_video(Path::new(file_name))
}

/// Image formats gpui can't draw.
fn only_helper(file: &Path) -> bool {
    has_ext(file, &["avif", "heic", "heif", "jxl"])
}

fn has_ext(file: &Path, ext: &[&str]) -> bool {
    file.extension().and_then(|e| e.to_str()).is_some_and(|e| ext.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// The size a video is decoded at: its own unless that is too much to play; always even.
fn decode_size(w: u32, h: u32, fps: f64) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (640, 360);
    }
    let (fw, fh) = (w as f64, h as f64);
    let k = (MAX_SIZE.0 / fw).min(MAX_SIZE.1 / fh).min((MAX_RATE / (fw * fh * fps.max(1.0))).sqrt()).min(1.0);
    let even = |v: f64| ((v.round() as u32).max(2) / 2) * 2;
    (even(fw * k), even(fh * k))
}

pub struct Player {
    path: PathBuf,
    media: Media,
    /// The size of the file's pictures.
    size: Option<(u32, u32)>,
    pictures: Option<Pictures>,
    sound: Option<Sound>,
    shown: Option<Arc<RenderImage>>,
    /// Decoded, but not due yet.
    next: Option<Picture>,
    /// Pictures replaced on the screen, freed once the one after them is drawn.
    old: VecDeque<Arc<RenderImage>>,
    playing: bool,
    ended: bool,
    closed: bool,
    /// The second the decoding started at, and how far after it the shown picture is.
    from: f64,
    at: f64,
    /// When `from` was (or would have been) on the screen.
    clock: Instant,
    /// Nothing moves until the sound is heard, at most until then.
    hold: Option<Instant>,
    /// The second `sound` started at.
    sound_from: f64,
    /// Where the seek bar is being dragged to.
    scrub: Option<f64>,
    seeks: u64,
    runs: u64,
    /// Draw the controls in white, for a dark surface.
    on_dark: bool,
    _release: Subscription,
}

impl Player {
    /// Open `path` and start playing it.
    pub fn open(path: PathBuf, on_dark: bool, cx: &mut App) -> Entity<Player> {
        cx.new(|cx: &mut Context<Player>| {
            let release = cx.on_release(|p, cx| {
                let left: Vec<_> = p.old.drain(..).chain(p.shown.take()).collect();
                // Later: this can run while a window is being drawn.
                cx.defer(move |cx| left.into_iter().for_each(|i| cx.drop_image(i, None)));
            });
            let file = path.clone();
            cx.spawn(async move |this, cx| {
                let p = file.clone();
                let read = cx.background_spawn(async move { read(&p) }).await;
                let _ = this.update(cx, |v: &mut Player, cx| {
                    if v.closed {
                        return;
                    }
                    match read {
                        Ok((media, size)) => {
                            v.size = size;
                            v.media = media;
                            v.seek(0.0, cx);
                        }
                        Err(e) => v.fail(&e),
                    }
                    cx.notify();
                });
            })
            .detach();
            Player {
                path,
                media: Media::Loading,
                size: None,
                pictures: None,
                sound: None,
                shown: None,
                next: None,
                old: VecDeque::new(),
                playing: true,
                ended: false,
                closed: false,
                from: 0.0,
                at: 0.0,
                clock: Instant::now(),
                hold: None,
                sound_from: 0.0,
                scrub: None,
                seeks: 0,
                runs: 0,
                on_dark,
                _release: release,
            }
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The picture to draw now; `None` while loading, and for a still image.
    pub fn picture(&self) -> Option<Arc<RenderImage>> {
        self.shown.clone()
    }

    /// The size of the file's pictures, once known.
    pub fn size(&self) -> Option<(f32, f32)> {
        self.size.map(|(w, h)| (w as f32, h as f32))
    }

    /// The file is a picture that doesn't move: draw the file itself.
    pub fn is_still(&self) -> bool {
        matches!(self.media, Media::Still)
    }

    /// A video whose first picture is not there yet. Its thumbnail, from the middle of the
    /// video, would jump to the start once it is.
    pub fn is_starting(&self) -> bool {
        self.shown.is_none() && (matches!(self.media, Media::Video { .. }) || (matches!(self.media, Media::Loading) && crate::headless::is_video(&self.path)))
    }

    pub fn error(&self) -> Option<&str> {
        match &self.media {
            Media::Failed(e) => Some(e),
            _ => None,
        }
    }

    pub fn info(&self) -> Option<&ProbeInfo> {
        match &self.media {
            Media::Video { info, .. } => Some(info),
            _ => None,
        }
    }

    /// Something to play and pause.
    pub fn has_controls(&self) -> bool {
        if self.closed {
            return false;
        }
        match &self.media {
            Media::Animation => true,
            Media::Video { .. } => self.duration() > 0.0,
            _ => false,
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// Let go of the file at once (dropping the player does so only a little later).
    pub fn close(&mut self) {
        self.closed = true;
        self.playing = false;
        self.pictures = None;
        self.sound = None;
        self.next = None;
        self.hold = None;
        self.scrub = None;
        self.seeks += 1;
        self.runs += 1;
    }

    fn fail(&mut self, e: &anyhow::Error) {
        crate::trail::error("cannot play a file", e);
        self.media = Media::Failed(trf!("Cannot play this file: {error}", error = format!("{e:#}")));
        self.playing = false;
        self.pictures = None;
        self.sound = None;
    }

    fn fps(&self) -> f64 {
        self.info().map(|i| i.fps).filter(|f| f.is_finite() && *f > 0.5).unwrap_or(30.0).min(60.0)
    }

    fn duration(&self) -> f64 {
        self.info().map(|i| i.duration_secs).filter(|d| d.is_finite()).unwrap_or(0.0).max(0.0)
    }

    fn position(&self) -> f64 {
        let at = if self.ended { self.duration() } else { self.from + self.at.max(0.0) };
        self.scrub.unwrap_or(at.min(self.duration()))
    }

    /// Decode from second `t` on (an animation: from its start).
    pub fn seek(&mut self, t: f64, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        if let Media::Decoded(pixels) = &mut self.media {
            if let Some(pixels) = pixels.take() {
                self.show(pixels, cx);
            }
            return;
        }
        let t = t.clamp(0.0, (self.duration() - 0.05).max(0.0));
        // The old processes go first.
        self.pictures = None;
        self.sound = None;
        let pictures = match &self.media {
            Media::Animation => Ok(Pictures::animation(&self.path, captare_image::encode::limits())),
            Media::Video { helper, info } => Pictures::video(helper, &self.path, t, decode_size(info.width, info.height, self.fps()), self.fps()),
            _ => return,
        };
        match pictures {
            Ok(p) => self.pictures = Some(p),
            Err(e) => {
                self.fail(&e);
                return cx.notify();
            }
        }
        (self.next, self.scrub, self.hold) = (None, None, None);
        self.ended = false;
        (self.from, self.at) = (t, -1.0);
        // While the first picture is decoded, so that it doesn't stand still afterwards.
        self.ready_sound(t);
        self.run(cx);
        cx.notify();
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.set_playing(!self.playing, cx);
    }

    pub fn set_playing(&mut self, on: bool, cx: &mut Context<Self>) {
        self.playing = on && self.has_controls();
        if !self.playing {
            self.sound = None;
            self.hold = None;
        } else if self.ended {
            self.seek(0.0, cx);
        } else if self.at >= 0.0 {
            self.go_on();
            self.run(cx);
        }
        cx.notify();
    }

    /// Run the clock from the picture on the screen, with the sound.
    fn go_on(&mut self) {
        self.clock = Instant::now() - Duration::from_secs_f64(self.at.max(0.0));
        self.start_sound();
    }

    /// Get the sound from second `t` on ready, if it is to be heard.
    fn ready_sound(&mut self, t: f64) {
        (self.sound, self.hold) = (None, None);
        let Media::Video { helper, info } = &self.media else { return };
        if !info.has_audio || !self.playing || MUTED.load(Ordering::Relaxed) {
            return;
        }
        self.sound_from = t;
        match Sound::ready(helper, &self.path, t) {
            Ok(s) => self.sound = Some(s),
            Err(e) => crate::trail::error("a video plays without sound", &e),
        }
    }

    fn start_sound(&mut self) {
        let from = self.from + self.at.max(0.0);
        // The sound made ready with the first picture; anything else is from another second.
        if self.at > 0.0 || self.sound.is_none() || self.sound_from != from {
            self.ready_sound(from);
        }
        if let Some(s) = &mut self.sound {
            s.play();
            self.hold = KNOWS_HEARD.then(|| Instant::now() + SOUND_WAIT);
        }
    }

    pub fn toggle_muted(&mut self, cx: &mut Context<Self>) {
        let muted = !MUTED.fetch_xor(true, Ordering::Relaxed);
        if muted {
            (self.sound, self.hold) = (None, None);
        } else if self.playing && self.at >= 0.0 {
            self.start_sound();
        }
        cx.notify();
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        self.runs += 1;
        let run = self.runs;
        cx.spawn(async move |this, cx| {
            while let Ok(Some(wait)) = this.update(cx, |p, cx| if p.runs == run { p.tick(cx) } else { None }) {
                cx.background_executor().timer(wait).await;
            }
        })
        .detach();
    }

    /// Keep the pictures with the sound, and at the speed they can be decoded at.
    fn sync_clock(&mut self) {
        let now = Instant::now();
        let heard = self.sound.as_ref().filter(|s| KNOWS_HEARD && !s.ended()).map(|s| s.heard()).filter(|h| *h > 0.0);
        if let Some(until) = self.hold {
            if heard.is_none() && now < until && self.sound.as_ref().is_some_and(|s| !s.ended()) {
                self.clock = now - Duration::from_secs_f64(self.at.max(0.0));
                return;
            }
            self.hold = None;
        }
        if let Some(h) = heard {
            let due = (self.sound_from + h - self.from).max(0.0);
            if (self.clock.elapsed().as_secs_f64() - due).abs() > 0.06 {
                self.clock = now - Duration::from_secs_f64(due);
            }
        }
    }

    fn show(&mut self, pixels: image::RgbaImage, cx: &mut Context<Self>) {
        let image = Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]));
        self.old.extend(self.shown.replace(image));
        while self.old.len() > 2 {
            if let Some(o) = self.old.pop_front() {
                cx.drop_image(o, None);
            }
        }
        cx.notify();
    }

    /// There are no pictures from `from` on: show the one before.
    fn show_last_picture(&self, cx: &mut Context<Self>) {
        let Media::Video { helper, info } = &self.media else { return };
        let (helper, path, from, fps, run) = (helper.clone(), self.path.clone(), self.from, self.fps(), self.runs);
        let size = decode_size(info.width, info.height, fps);
        cx.spawn(async move |this, cx| {
            let last = cx.background_spawn(async move { last_picture(&helper, &path, from, size, fps) }).await;
            let _ = this.update(cx, |p, cx| match last {
                // Unless it was moved elsewhere or closed meanwhile.
                Ok(Some(pixels)) if p.runs == run && !p.closed => p.show(pixels, cx),
                Ok(_) => {}
                Err(e) => log::warn!("no last picture of {}: {e:#}", p.path.display()),
            });
        })
        .detach();
    }

    /// After the last picture: whether there is still sound to play.
    fn sound_left(&self) -> bool {
        let left = self.duration() - self.from - self.at;
        match &self.sound {
            // The end in the file may not be exact.
            Some(s) => !s.ended() && left > -1.0,
            None => left > 0.0 && (!self.playing || MUTED.load(Ordering::Relaxed)) && self.info().is_some_and(|i| i.has_audio),
        }
    }

    /// Show the picture that is due. Returns when to look again; `None` when there is
    /// nothing to wait for.
    fn tick(&mut self, cx: &mut Context<Self>) -> Option<Duration> {
        let first = self.at < 0.0;
        if self.closed || (!first && !self.playing) {
            return None;
        }
        // Keep active audio in sync with global mute toggled from another player.
        if self.sound.is_some() && MUTED.load(Ordering::Relaxed) {
            self.sound = None;
            self.hold = None;
        }
        if !first {
            self.sync_clock();
        }
        let due = if first { 0.0 } else { self.clock.elapsed().as_secs_f64() };
        let mut latest: Option<Picture> = None;
        let (mut behind, mut over) = (false, false);
        while self.next.as_ref().is_none_or(|n| n.at <= due + 0.002) {
            // Late pictures are skipped, so playing keeps its speed.
            if let Some(n) = self.next.take() {
                latest = Some(n);
            }
            match self.pictures.as_ref()?.rx.try_recv() {
                Ok(p) => self.next = Some(p),
                Err(TryRecvError::Empty) => {
                    behind = true;
                    break;
                }
                Err(TryRecvError::Disconnected) => {
                    over = true;
                    break;
                }
            }
        }
        if let Some(p) = latest {
            self.at = p.at;
            self.show(p.pixels, cx);
            if first {
                self.go_on();
            }
        }
        if over {
            cx.notify();
            if let Some(err) = self.pictures.as_ref().and_then(|p| p.error()) {
                self.fail(&anyhow::anyhow!("{err}"));
                return None;
            }
            if self.at < 0.0 && self.from > 0.0 {
                // Moved to behind the last picture.
                self.at = 0.0;
                self.show_last_picture(cx);
                self.go_on();
            }
            if self.at >= 0.0 && self.sound_left() {
                // The last picture stays while the sound goes on.
                if !self.playing {
                    return None;
                }
                self.at = self.at.max(self.clock.elapsed().as_secs_f64());
                return Some(Duration::from_millis(50));
            }
            self.ended = true;
            self.playing = false;
            self.sound = None;
            if self.at < 0.0 {
                self.fail(&anyhow::anyhow!(tr("it has no pictures that can be read")));
            }
            return None;
        }
        if behind {
            // Decoded slower than it plays: go on from here instead of rushing after it.
            if self.sound.is_none() && due - self.at > 0.5 {
                self.clock = Instant::now() - Duration::from_secs_f64(self.at.max(0.0));
            }
            return Some(Duration::from_millis(4));
        }
        let left = self.next.as_ref().map_or(0.0, |n| n.at - self.clock.elapsed().as_secs_f64());
        Some(Duration::from_secs_f64(left.clamp(0.002, 0.05)))
    }

    fn scrub_to(&mut self, t: f64, cx: &mut Context<Self>) {
        self.scrub = Some(t.clamp(0.0, self.duration()));
        self.seeks += 1;
        let this_one = self.seeks;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(120)).await;
            let _ = this.update(cx, |p, cx| {
                if p.seeks == this_one
                    && let Some(t) = p.scrub
                {
                    p.seek(t, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Keyboard shortcuts; `false` for keys that aren't the player's.
    pub fn key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if !self.has_controls() {
            return false;
        }
        match key {
            "space" | "k" => self.toggle(cx),
            "m" => self.toggle_muted(cx),
            "j" | "l" if self.duration() > 0.0 => {
                let t = self.position() + if key == "j" { -5.0 } else { 5.0 };
                self.seek(t, cx);
            }
            _ => return false,
        }
        true
    }
}

/// What `path` is, and the size of its pictures.
fn read(path: &Path) -> anyhow::Result<(Media, Option<(u32, u32)>)> {
    if !crate::headless::is_video(path) && !only_helper(path) {
        // A file neither the image library nor gpui (SVG) knows would show as a blank picture.
        if !has_ext(path, &["svg"]) && image::ImageReader::open(path)?.with_guessed_format()?.format().is_none() {
            anyhow::bail!("unsupported or unrecognized image format");
        }
        return Ok(match animation_size(path, &captare_image::encode::limits())? {
            Some(size) => (Media::Animation, Some(size)),
            None => (Media::Still, None),
        });
    }
    // Both can take a while: never on the UI thread.
    let helper = captare_core::programs::media().map_err(anyhow::Error::msg)?;
    if only_helper(path) {
        let pixels = decode_still(&helper, path)?;
        let size = pixels.dimensions();
        return Ok((Media::Decoded(Some(pixels)), Some(size)));
    }
    let info = captare_tools::video::probe(path)?;
    if info.width == 0 || info.height == 0 {
        anyhow::bail!(tr("it has no pictures that can be read"));
    }
    let size = (info.width, info.height);
    Ok((Media::Video { helper, info }, Some(size)))
}

/// A stuck media helper is ended after this long.
const STILL_WAIT: Duration = Duration::from_secs(60);

/// `captare-media still`: a picture only the media helper can read (AVIF, HEIF, JPEG XL),
/// as BGRA, within Captare's image limits.
fn decode_still(helper: &Path, path: &Path) -> anyhow::Result<image::RgbaImage> {
    use anyhow::Context as _;
    use std::io::Read;
    use std::process::Stdio;
    let abs = std::path::absolute(path)?;
    let mut cmd = captare_tools::proc::tool_command(helper);
    cmd.args(["still", "--max-pixels", &captare_image::MAX_PIXELS.to_string(), "--"]).arg(&abs);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().context("Captare's media helper did not start")?;
    let mut out = child.stdout.take().context("no output from the media helper")?;
    let err = child.stderr.take().context("no messages from the media helper")?;
    let messages = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.take(64 * 1024).read_to_string(&mut s);
        s
    });
    let child = Arc::new(std::sync::Mutex::new(child));
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let watch = child.clone();
    std::thread::spawn(move || {
        if finished.recv_timeout(STILL_WAIT) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            log::warn!("the media helper took longer than {} s to decode a picture and was ended", STILL_WAIT.as_secs());
            let _ = watch.lock().map(|mut c| c.kill());
        }
    });
    let read = (|| -> anyhow::Result<image::RgbaImage> {
        let mut head = [0u8; 8];
        out.read_exact(&mut head)?;
        let (w, h) = (u32::from_le_bytes([head[0], head[1], head[2], head[3]]), u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
        let limits = captare_image::encode::limits();
        let len = still_byte_len(w, h, &limits)?;
        let mut px = Vec::new();
        px.try_reserve_exact(len).map_err(|_| anyhow::anyhow!("not enough memory for a {w}x{h} picture"))?;
        px.resize(len, 0);
        out.read_exact(&mut px)?;
        image::RgbaImage::from_raw(w, h, px).context("the picture's size doesn't match its pixels")
    })();
    drop(out);
    let status = child.lock().map_err(|_| anyhow::anyhow!("the media helper was lost"))?.wait()?;
    let _ = done.send(());
    let messages = messages.join().unwrap_or_default();
    if !status.success() {
        // Its own words say best what is wrong with the file.
        match messages.lines().rev().map(str::trim).find(|l| !l.is_empty()) {
            Some(last) => anyhow::bail!("{}", last.strip_prefix("captare-media: ").unwrap_or(last)),
            None => anyhow::bail!("the media helper ended with {status}"),
        }
    }
    read
}

/// The round play button drawn over a picture that can be played.
pub fn play_badge(size: f32) -> gpui::Div {
    div().absolute().inset_0().flex().items_center().justify_center().child(
        div().p_3().rounded_full().bg(with_alpha(gpui::rgb(0x000000), 0.55)).child(icon("play", gpui::rgb(0xffffff), size)),
    )
}

/// Compact translucent play watermark sized proportionally to a thumbnail card.
pub fn video_watermark(icon_size: f32) -> gpui::Div {
    let pad = (icon_size * 0.42).clamp(2.5, 12.0);
    div().absolute().inset_0().flex().items_center().justify_center().child(
        div().p(px(pad)).rounded_full().bg(with_alpha(gpui::rgb(0x000000), 0.5)).child(icon("play", with_alpha(gpui::rgb(0xffffff), 0.92), icon_size)),
    )
}

/// The controls: play/pause, time, seek bar, sound.
impl Render for Player {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut t = Theme::get(cx).clone();
        if self.on_dark {
            t.text = gpui::rgb(0xeeeeee);
            t.border = with_alpha(gpui::rgb(0xffffff), 0.25);
            t.surface_hover = with_alpha(gpui::rgb(0xffffff), 0.12);
        }
        let hover = t.surface_hover;
        let btn = |id: &'static str, ic: &'static str, tip: &'static str| {
            div()
                .id(id)
                .size(px(30.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .tooltip(tooltip_text(tip))
                .child(icon(ic, t.text, 18.0))
        };
        let (pos, dur) = (self.position(), self.duration());
        let muted = MUTED.load(Ordering::Relaxed);
        let sound = self.info().map(|i| i.has_audio);
        div().w_full().when(self.has_controls(), |d| {
            d.flex()
                .items_center()
                .gap_2()
                .text_color(t.text)
                .child(btn("player-play", if self.playing { "pause" } else { "play" }, tr("Play / Pause (Space)")).on_click(cx.listener(|p, _, _, cx| p.toggle(cx))))
                .when(dur > 0.0, |d| {
                    d.child(div().flex_none().text_xs().child(format!("{} / {}", format_timestamp(pos), format_timestamp(dur))))
                        .child(div().flex_1().min_w_0().child(crate::ui::tools_more::slider("player-seek", pos as f32, 0.0, dur as f32, 0.0, &t, cx, |p: &mut Player, v, cx| p.scrub_to(v as f64, cx))))
                })
                .when(sound == Some(true), |d| {
                    d.child(btn("player-sound", if muted { "sound-off" } else { "sound" }, if muted { tr("Sound On (M)") } else { tr("Sound Off (M)") }).on_click(cx.listener(|p, _, _, cx| p.toggle_muted(cx))))
                })
        })
    }
}

fn still_byte_len(w: u32, h: u32, limits: &image::Limits) -> anyhow::Result<usize> {
    let len = (w as u64).checked_mul(h as u64).and_then(|n| n.checked_mul(4)).ok_or_else(|| anyhow::anyhow!("the picture is too large: {w}x{h}"))?;
    if w == 0 || h == 0 || limits.max_image_width.is_some_and(|m| w > m) || limits.max_image_height.is_some_and(|m| h > m) || limits.max_alloc.is_some_and(|m| len > m) {
        anyhow::bail!("the picture is too large: {w}x{h}");
    }
    Ok(usize::try_from(len)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_videos_are_made_smaller_to_play_at_full_speed() {
        assert_eq!(decode_size(1920, 1080, 30.0), (1920, 1080));
        assert_eq!(decode_size(1920, 1080, 60.0), (1920, 1080));
        let (w, h) = decode_size(3840, 2160, 60.0);
        assert!(w as f64 * h as f64 * 60.0 <= MAX_RATE * 1.01 && w % 2 == 0 && h % 2 == 0, "{w}x{h}");
        assert_eq!(decode_size(3840, 1080, 30.0), (2560, 720));
        assert_eq!(decode_size(333, 101, 30.0), (332, 100));
        assert_eq!(decode_size(0, 0, 30.0), (640, 360));
    }

    #[test]
    fn a_file_nothing_can_show_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.jp2");
        std::fs::write(&file, b"\0\0\0\x0cjP  \r\n\x87\n").unwrap();
        assert_eq!(read(&file).err().expect("refused").to_string(), "unsupported or unrecognized image format");
    }

    #[test]
    fn what_goes_through_the_player() {
        assert!(plays(Path::new("a.GIF")) && plays(Path::new("a.png")) && plays(Path::new("a.avif")));
        assert!(!plays(Path::new("a.jpg")) && !plays(Path::new("a.txt")) && !plays(Path::new("gif")));
    }

    #[test]
    fn still_dimensions_reject_overflow() {
        let limits = captare_image::encode::limits();
        assert!(still_byte_len(u32::MAX, u32::MAX, &limits).is_err());
        assert!(still_byte_len(0, 10, &limits).is_err());
        assert_eq!(still_byte_len(10, 20, &limits).unwrap(), 800);
    }
}
