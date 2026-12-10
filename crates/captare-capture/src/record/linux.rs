//! Linux recording: Wayland via ScreenCast portal + GStreamer, X11 via ffmpeg x11grab.

use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Context, Result};
use ashpd::desktop::screencast::{CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType, StartCastOptions};
use ashpd::desktop::{PersistMode, Session};
use captare_core::config::{VideoEncoder, VideoFormat};
use captare_core::{Layout, Rect};

use super::area::{monitor_of, on_screen, remember_token, stream_area, stream_fits};
use super::{even, ffmpeg, ffmpeg_output_args, is_animated_image, Recorder, RecordingOptions, StopMode};
use crate::util::which;

pub(super) fn start(opts: RecordingOptions, prepared: Option<Prepared>) -> Result<Recorder> {
    if opts.codec == captare_core::config::VideoCodec::Hevc && matches!(opts.format, VideoFormat::Mp4 | VideoFormat::Mkv) {
        log::warn!("recordings on Linux are always H.264: the HEVC setting is ignored");
    }
    match crate::session_kind() {
        crate::SessionKind::Wayland => start_wayland(opts, prepared),
        _ => start_x11(opts),
    }
}

/// Wayland: ask the portal for the screen or window to record (its dialog shows unless the
/// permission is remembered). X11 needs nothing in advance.
pub(super) fn prepare(opts: &RecordingOptions) -> Result<Option<Prepared>> {
    match crate::session_kind() {
        crate::SessionKind::Wayland => prepare_wayland(opts).map(Some),
        _ => Ok(None),
    }
}

/// A screen cast the user agreed to, waiting for the recording to start.
pub(super) struct Prepared {
    cast: Cast,
    layout: Layout,
    /// Where the shared screen or window is (logical).
    stream_rect: Rect,
    window: bool,
}

impl Prepared {
    /// The shared screen (logical); unknown for a window, which can move.
    pub(super) fn area(&self) -> Option<Rect> {
        (!self.window).then_some(self.stream_rect)
    }
}

fn gst_has(element: &str) -> bool {
    Command::new("gst-inspect-1.0")
        .args(["--exists", element])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn intermediate_path(opts: &RecordingOptions) -> Result<Option<PathBuf>> {
    if !is_animated_image(opts.format) {
        return Ok(None);
    }
    let dir = crate::util::runtime_dir()?;
    Ok(Some(dir.join(format!("rec-{}.ts", super::temp_id()))))
}

// ---------------- Wayland

/// Portal objects that must stay alive while recording.
struct PortalKeepalive {
    session: Option<Session<Screencast>>,
    _proxy: Screencast,
    _fd: OwnedFd,
}

impl Drop for PortalKeepalive {
    fn drop(&mut self) {
        if let Some(s) = self.session.take() {
            let _ = smol::block_on(s.close());
        }
    }
}

fn tokens_path() -> PathBuf {
    captare_core::paths::config_dir().join("screencast-tokens.json")
}

fn load_tokens() -> BTreeMap<String, String> {
    std::fs::read_to_string(tokens_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save_tokens(t: &BTreeMap<String, String>) {
    let dir = captare_core::paths::config_dir();
    if captare_core::fsutil::ensure_private_dir(&dir).is_ok()
        && let Ok(s) = serde_json::to_string(t)
        && captare_core::fsutil::atomic_write(&tokens_path(), s.as_bytes(), 0o600).is_ok()
    {
        return;
    }
    log::warn!("the screen-cast permission could not be remembered: the desktop will ask again");
}

/// Log the last lines `child` writes to its (piped) stderr once it ends.
fn log_messages(child: &mut std::process::Child, name: &'static str) {
    use std::io::BufRead;
    let Some(err) = child.stderr.take() else { return };
    let _ = std::thread::Builder::new().name("captare-rec-messages".into()).spawn(move || {
        let mut last = std::collections::VecDeque::new();
        for line in std::io::BufReader::new(err).split(b'\n').map_while(Result::ok) {
            if last.len() == 5 {
                last.pop_front();
            }
            last.push_back(String::from_utf8_lossy(&line).trim().to_string());
        }
        if !last.is_empty() {
            log::debug!("{name}'s last messages: {}", Vec::from(last).join(" | "));
        }
    });
}

struct Cast {
    node: u32,
    position: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
    keep: PortalKeepalive,
    fd: i32,
    /// Gets the same source again without the dialog.
    token: Option<String>,
}

/// Longest wait for the screen-cast portal's Start (its source dialog included).
const START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// Ask the desktop for a monitor (with `token`, the one shared before) or a window. A window
/// is picked every time: a remembered one could be another than the one wanted now.
fn open_cast(window: bool, cursor: bool, token: Option<String>) -> Result<Cast> {
    captare_core::logs::hide_values(token.as_deref());
    log::debug!("screen-cast portal: asking for a {} (cursor: {cursor}, permission remembered: {})", if window { "window" } else { "monitor" }, token.is_some());
    let t = std::time::Instant::now();
    let session_closed = std::sync::atomic::AtomicBool::new(false);
    let r = smol::block_on(async {
        let conn = ashpd::zbus::Connection::session().await?;
        if let Ok(id) = ashpd::AppID::try_from(captare_core::APP_ID) {
            let _ = ashpd::register_host_app_with_connection(conn.clone(), id).await;
        }
        let proxy = Screencast::with_connection(conn).await?;
        let session = proxy.create_session(Default::default()).await?;
        let cursor_mode = if cursor { CursorMode::Embedded } else { CursorMode::Hidden };
        let sources = if window { SourceType::Window } else { SourceType::Monitor };
        proxy
            .select_sources(
                &session,
                SelectSourcesOptions::default()
                    .set_cursor_mode(cursor_mode)
                    .set_sources(ashpd::enumflags2::BitFlags::from(sources))
                    .set_multiple(false)
                    .set_persist_mode(if window { PersistMode::DoNot } else { PersistMode::ExplicitlyRevoked })
                    .set_restore_token(token.as_deref()),
            )
            .await?
            .response()?;
        // When the compositor cannot start the stream the backend closes the session and
        // never answers Start (xdg-desktop-portal-gnome on niri without a GBM device):
        // don't wait for that answer forever.
        let streams = {
            let mut closed_signal = session.receive_closed().await?;
            let start = async { proxy.start(&session, None, StartCastOptions::default()).await?.response() };
            let closed = async {
                futures::StreamExt::next(&mut closed_signal).await;
                session_closed.store(true, std::sync::atomic::Ordering::Relaxed);
                Err(ashpd::Error::NoResponse)
            };
            // GNOME without a working PipeWire never answers after "Share" either: give up
            // after a generous time for the dialog (and close it), so a later recording
            // is not refused as "starting" for good.
            let timeout = async {
                smol::Timer::after(START_TIMEOUT).await;
                let _ = session.close().await;
                session_closed.store(true, std::sync::atomic::Ordering::Relaxed);
                Err(ashpd::Error::NoResponse)
            };
            smol::future::or(start, smol::future::or(closed, timeout)).await?
        };
        let new_token = streams.restore_token().map(str::to_string);
        let stream = streams.streams().first().ok_or(ashpd::Error::NoResponse)?;
        let (node, position, size) = (stream.pipe_wire_node_id(), stream.position(), stream.size());
        let fd = proxy.open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default()).await?;
        Ok::<_, ashpd::Error>((proxy, session, node, position, size, fd, new_token))
    });
    if let Err(e) = &r {
        log::debug!("screen-cast portal: {e} (after {} ms, session closed: {})", t.elapsed().as_millis(), session_closed.load(std::sync::atomic::Ordering::Relaxed));
    }
    let (proxy, session, node, position, size, fd, new_token) = r.map_err(|e| match e {
        ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled) => anyhow!("recording cancelled"),
        // The backend refused (no PipeWire, compositor error) or closed the session.
        e if matches!(e, ashpd::Error::Response(ashpd::desktop::ResponseError::Other)) || session_closed.load(std::sync::atomic::Ordering::Relaxed) => anyhow!(
            "the desktop could not start the screen cast; check that PipeWire is running and that `{}` works ({})",
            crate::desktop::portal_package(crate::desktop()),
            crate::desktop().name()
        ),
        e => anyhow!("screencast portal: {e}"),
    })?;
    log::debug!("screen-cast portal: started after {} ms", t.elapsed().as_millis());
    captare_core::logs::hide_values(new_token.as_deref());
    let raw = fd.as_raw_fd();
    Ok(Cast { node, position, size, keep: PortalKeepalive { session: Some(session), _proxy: proxy, _fd: fd }, fd: raw, token: new_token })
}

/// Physical crop of `region` inside a stream whose logical rect is `stream`, using the
/// scale of the monitor under the stream. Returns (frame_w, frame_h, crop rect).
pub(crate) fn stream_crop(layout: &Layout, stream: Rect, region: Option<Rect>) -> (i32, i32, Option<Rect>) {
    let scale = layout
        .monitors
        .iter()
        .find(|m| m.logical.intersect(&stream).is_some() && m.logical.x == stream.x && m.logical.y == stream.y)
        .or_else(|| layout.monitor_at(stream.x, stream.y))
        .map(|m| m.scale_xy().0)
        .unwrap_or(1.0);
    let fw = (stream.w as f64 * scale).round() as i32;
    let fh = (stream.h as f64 * scale).round() as i32;
    let crop = region.and_then(|r| r.intersect(&stream)).map(|r| {
        let x = (((r.x - stream.x) as f64) * scale).round() as i32;
        let y = (((r.y - stream.y) as f64) * scale).round() as i32;
        let w = even(((r.w as f64) * scale).round() as i32).min(fw - x);
        let h = even(((r.h as f64) * scale).round() as i32).min(fh - y);
        Rect::new(x, y, even(w), even(h))
    });
    (fw, fh, crop)
}

fn gst_encoder(enc: VideoEncoder, quality: u32, fps: u32, lossless: bool) -> Result<String> {
    let q = quality.min(51);
    let gop = (fps * 2).max(2);
    let va = || gst_has("vah264enc");
    let x264 = || gst_has("x264enc");
    if lossless {
        if x264() {
            return Ok(format!("x264enc pass=quant quantizer=0 speed-preset=ultrafast key-int-max={gop}"));
        }
        if va() {
            return Ok(format!("vah264enc rate-control=cqp qpi=1 qpp=1 qpb=1 key-int-max={gop}"));
        }
    }
    // AMF and Quick Sync are Windows names: here they mean the hardware choice of Auto.
    let enc = if matches!(enc, VideoEncoder::Amf | VideoEncoder::Qsv) { VideoEncoder::Auto } else { enc };
    let choice = match enc {
        VideoEncoder::Vaapi if va() => "va",
        VideoEncoder::Vaapi => bail!("VA-API H.264 encoder (vah264enc) not available"),
        VideoEncoder::Nvenc if gst_has("nvh264enc") => "nv",
        VideoEncoder::Nvenc => bail!("NVENC encoder (nvh264enc) not available"),
        VideoEncoder::Software if x264() => "x264",
        VideoEncoder::Software => "openh264",
        VideoEncoder::Auto if va() => "va",
        VideoEncoder::Auto if gst_has("nvh264enc") => "nv",
        VideoEncoder::Auto if x264() => "x264",
        VideoEncoder::Auto => "openh264",
        VideoEncoder::Amf | VideoEncoder::Qsv => unreachable!("mapped to Auto above"),
    };
    Ok(match choice {
        "va" => format!("vah264enc rate-control=cqp qpi={q} qpp={q} qpb={q} key-int-max={gop}"),
        "nv" => format!("nvh264enc rc-mode=constqp qp-const={q} gop-size={gop}"),
        "x264" => format!("x264enc pass=quant quantizer={q} speed-preset=veryfast tune=zerolatency key-int-max={gop}"),
        _ => {
            if !gst_has("openh264enc") {
                bail!("no H.264 encoder found (install gst-plugins-bad, gst-plugins-ugly or the VA plugin)");
            }
            format!("openh264enc complexity=low rate-control=quality gop-size={gop}")
        }
    })
}

/// Build the gst-launch argument list (each element is one argv entry).
#[allow(clippy::too_many_arguments)]
pub(crate) fn gst_pipeline(fd: i32, node: u32, frame: (i32, i32), crop: Option<Rect>, fps: u32, encoder: &str, system_audio: bool, mic: bool) -> Vec<String> {
    let mut p = format!(
        "pipewiresrc fd={fd} path={node} do-timestamp=true keepalive-time=1000 always-copy=true ! videoconvert ! videoscale ! video/x-raw,width={},height={} ",
        frame.0, frame.1
    );
    if let Some(c) = crop {
        p.push_str(&format!(
            "! compositor background=black sink_0::xpos={} sink_0::ypos={} ! video/x-raw,width={},height={} ",
            -c.x, -c.y, c.w, c.h
        ));
    } else if frame.0 % 2 != 0 || frame.1 % 2 != 0 {
        p.push_str(&format!("! videoscale ! video/x-raw,width={},height={} ", even(frame.0), even(frame.1)));
    }
    p.push_str(&format!(
        "! videorate ! video/x-raw,framerate={fps}/1 ! videoconvert ! video/x-raw,format=NV12 ! {encoder} ! h264parse config-interval=-1 ! queue ! mux. "
    ));
    let audio_tail = "audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2 ! avenc_aac ! queue ! mux. ";
    let sys = "pipewiresrc do-timestamp=true stream-properties=\"props,media.type=Audio,media.category=Capture,stream.capture.sink=true\"";
    let micsrc = "pipewiresrc do-timestamp=true stream-properties=\"props,media.type=Audio,media.category=Capture,media.role=Communication\"";
    match (system_audio, mic) {
        (true, true) => {
            p.push_str(&format!("audiomixer name=amix ! {audio_tail}"));
            p.push_str(&format!("{sys} ! audioconvert ! audioresample ! queue ! amix. "));
            p.push_str(&format!("{micsrc} ! audioconvert ! audioresample ! queue ! amix. "));
        }
        (true, false) => p.push_str(&format!("{sys} ! {audio_tail}")),
        (false, true) => p.push_str(&format!("{micsrc} ! {audio_tail}")),
        (false, false) => {}
    }
    p.push_str("mpegtsmux name=mux ! fdsink fd=1");
    let mut args = vec!["-q".to_string(), "-e".to_string()];
    args.extend(split_launch(&p));
    args
}

/// Split a gst-launch description into argv tokens, honouring double quotes (no shell).
fn split_launch(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            ' ' if !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn gst_launch() -> Result<PathBuf> {
    which("gst-launch-1.0").ok_or_else(|| anyhow!("gst-launch-1.0 not found (install `gstreamer` and `gst-plugins-base`)"))
}

fn prepare_wayland(opts: &RecordingOptions) -> Result<Prepared> {
    gst_launch()?;
    if !gst_has("pipewiresrc") {
        bail!("the GStreamer PipeWire plugin (pipewiresrc) is not installed (install `gst-plugin-pipewire`)");
    }
    // Wayland recording goes through the ScreenCast portal: say which package provides it
    // instead of failing inside the portal call.
    let source_types = crate::linux::portal_shot::require_screencast_portal()?;
    if opts.window && source_types & 2 == 0 {
        bail!("the desktop portal on {} cannot share single windows; record a region or a screen instead", crate::desktop().name());
    }
    let layout = super::super::linux::session_layout()
        .map_err(|e| log::warn!("no monitor layout for the recording: {e:#}"))
        .unwrap_or_default();
    if let Some(r) = opts.region
        && !layout.monitors.is_empty()
    {
        on_screen(&layout, r, "the region")?;
    }
    // Which monitor do we need? The region's monitor, the requested one, or let the user pick.
    let target_monitor = opts
        .region
        .and_then(|r| monitor_of(&layout, r).cloned())
        .or_else(|| opts.monitor.as_ref().and_then(|n| layout.monitors.iter().find(|m| &m.name == n).cloned()));
    let token_key = target_monitor.as_ref().map(|m| m.name.clone()).unwrap_or_else(|| "monitor".into());
    let mut tokens = if opts.window { BTreeMap::new() } else { load_tokens() };
    let mut cast = open_cast(opts.window, opts.show_cursor, tokens.get(&token_key).cloned())?;
    log::debug!("portal stream: node {} position {:?} size {:?}", cast.node, cast.position, cast.size);
    // xdg-desktop-portal-hyprland may say 0,0 for every monitor.
    let position = cast.position.filter(|p| *p != (0, 0) || crate::desktop() != crate::Desktop::Hyprland);
    let stream_rect = stream_area(&layout, target_monitor.as_ref(), position, cast.size).ok_or_else(|| anyhow!("portal stream has no size"))?;
    let fits = stream_fits(stream_rect, target_monitor.as_ref(), opts.region);
    if !opts.window && remember_token(&mut tokens, &token_key, fits, cast.token.take()) {
        save_tokens(&tokens);
    }
    if !fits {
        bail!("the desktop shared another screen than the one to record; start again and pick {} when it asks", target_monitor.as_ref().map_or("the region's screen", |m| m.name.as_str()));
    }
    Ok(Prepared { cast, layout, stream_rect, window: opts.window })
}

fn start_wayland(opts: RecordingOptions, prepared: Option<Prepared>) -> Result<Recorder> {
    let gst = gst_launch()?;
    // Before gst-launch starts: without ffmpeg it would be left running with nothing
    // reading its output.
    let ffmpeg_path = ffmpeg()?;
    let Prepared { cast, layout, stream_rect, .. } = match prepared {
        Some(p) => p,
        None => prepare_wayland(&opts)?,
    };
    let (fw, fh, crop) = stream_crop(&layout, stream_rect, opts.region);
    log::debug!("frames of {fw}x{fh}, cut to {}", crop.as_ref().map(crate::util::rect_text).unwrap_or_else(|| "nothing (whole)".into()));
    if fw < 2 || fh < 2 {
        bail!("invalid stream size");
    }
    let intermediate = intermediate_path(&opts)?;
    let encoder = gst_encoder(opts.encoder, opts.quality, opts.fps, intermediate.is_some())?;
    log::info!("recording with GStreamer, encoder {}", encoder.split(' ').next().unwrap_or_default());
    let audio = !is_animated_image(opts.format) && (opts.system_audio || opts.microphone);
    let args = gst_pipeline(cast.fd, cast.node, (fw, fh), crop, opts.fps, &encoder, audio && opts.system_audio, audio && opts.microphone);
    log::debug!("gst-launch-1.0 {}", args.join(" "));

    let fd = cast.fd;
    let mut gst_cmd = Command::new(gst);
    gst_cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    super::end_with_us(&mut gst_cmd);
    // SAFETY: only async-signal-safe fcntl in the child, clearing CLOEXEC on the
    // PipeWire remote fd so gst-launch inherits exactly that descriptor.
    unsafe {
        gst_cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut gst_child = gst_cmd.spawn().context("starting gst-launch-1.0")?;
    log_messages(&mut gst_child, "gst-launch-1.0");
    let pipe = gst_child.stdout.take().ok_or_else(|| anyhow!("no gst stdout"))?;

    let out_path = intermediate.clone().unwrap_or_else(|| opts.output.clone());
    let mut ff = Command::new(ffmpeg_path);
    ff.args(["-hide_banner", "-loglevel", "error", "-y", "-f", "mpegts", "-i", "pipe:0"]);
    ff.args(ffmpeg_output_args(if intermediate.is_some() { VideoFormat::Gif } else { opts.format }, opts.quality, audio));
    ff.arg(super::path_arg(&out_path)).stdin(Stdio::from(pipe)).stdout(Stdio::null()).stderr(Stdio::piped());
    super::end_with_us(&mut ff);
    log::debug!("running {}", crate::util::command_text(&ff));
    let ff_child = match ff.spawn() {
        Ok(mut c) => {
            log_messages(&mut c, "ffmpeg");
            c
        }
        Err(e) => {
            let _ = gst_child.kill();
            let _ = gst_child.wait();
            return Err(e).context("starting ffmpeg");
        }
    };
    let mut rec = Recorder::from_parts(vec![gst_child, ff_child], opts, intermediate, Some(Box::new(cast.keep)), StopMode::Interrupt);
    // Catch immediate failures (bad encoder, missing plugin) instead of reporting success.
    std::thread::sleep(std::time::Duration::from_millis(400));
    if !rec.is_running() {
        rec.abort();
        bail!("recording pipeline exited immediately (check GStreamer plugins)");
    }
    Ok(rec)
}

// ---------------- X11

fn start_x11(opts: RecordingOptions) -> Result<Recorder> {
    let layout = super::super::linux::session_layout()?;
    let mon = opts
        .monitor
        .as_ref()
        .and_then(|n| layout.monitors.iter().find(|m| &m.name == n))
        .or_else(|| layout.primary())
        .cloned()
        .ok_or_else(|| anyhow!("no monitor"))?;
    let logical = match (opts.region, &opts.monitor) {
        (Some(r), _) => on_screen(&layout, r, "the region")?,
        (None, None) if opts.window => {
            let w = super::super::linux::active_window()?.ok_or_else(|| anyhow!("the window manager reports no active window (_NET_ACTIVE_WINDOW)"))?;
            w.logical
        }
        // Full screen: every monitor (x11grab records the bounding box).
        (None, None) => layout.bounds(),
        (None, Some(_)) => mon.logical,
    };
    // x11grab fails on a rectangle that leaves the screen (a window partly off-screen).
    let logical = logical.intersect(&layout.bounds()).ok_or_else(|| anyhow!("the area to record is off-screen"))?;
    // X11 logical → physical (uniform Xft scale).
    let s = mon.scale_xy().0;
    let screen = super::super::linux::x11::X11Backend::new()?.screen_rect();
    let phys = super::super::linux::x11::scale_rect(logical, s).intersect(&screen).ok_or_else(|| anyhow!("the area to record is off-screen"))?;
    let phys = Rect::new(phys.x, phys.y, even(phys.w), even(phys.h));
    let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
    if !display.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '-' | '_' | '/')) {
        bail!("unexpected DISPLAY value");
    }
    let intermediate = intermediate_path(&opts)?;
    let audio = !is_animated_image(opts.format) && (opts.system_audio || opts.microphone);
    let fps = opts.fps.to_string();
    let q = opts.quality.min(51).to_string();

    // ffmpeg's errors (`-loglevel error` keeps this small), quoted when it fails to start.
    let err_log = crate::util::runtime_dir()?.join("x11grab-errors.log");
    let build = |vaapi: bool| -> Result<Command> {
        let mut c = Command::new(ffmpeg()?);
        c.args(["-hide_banner", "-loglevel", "error", "-y", "-f", "x11grab", "-framerate", &fps]);
        c.args(["-draw_mouse", if opts.show_cursor { "1" } else { "0" }]);
        c.args(["-video_size", &format!("{}x{}", phys.w, phys.h), "-i", &format!("{display}+{},{}", phys.x, phys.y)]);
        let mut n_audio = 0;
        if audio && opts.system_audio {
            let monitor = default_sink_monitor().unwrap_or_else(|| {
                log::warn!("the default sound output is unknown (pactl): recording the default input as system sound");
                "default".into()
            });
            c.args(["-f", "pulse", "-i", &monitor]);
            n_audio += 1;
        }
        if audio && opts.microphone {
            c.args(["-f", "pulse", "-i", "default"]);
            n_audio += 1;
        }
        if n_audio == 2 {
            c.args(["-filter_complex", "[1:a][2:a]amix=inputs=2:duration=longest[a]", "-map", "0:v", "-map", "[a]"]);
        }
        if intermediate.is_some() {
            c.args(["-c:v", "libx264", "-qp", "0", "-preset", "ultrafast", "-f", "mpegts"]);
        } else {
            if vaapi {
                c.args(["-vaapi_device", "/dev/dri/renderD128", "-vf", "format=nv12,hwupload", "-c:v", "h264_vaapi", "-qp", &q]);
            } else {
                c.args(["-c:v", "libx264", "-crf", &q, "-preset", "veryfast", "-pix_fmt", "yuv420p"]);
            }
            if n_audio > 0 {
                c.args(["-c:a", "aac", "-b:a", "160k"]);
            }
            match opts.format {
                VideoFormat::Mp4 => c.args(["-movflags", "+faststart", "-f", "mp4"]),
                VideoFormat::Mkv => c.args(["-f", "matroska"]),
                VideoFormat::Webm => {
                    // Re-specify codecs for WebM.
                    c.args(["-c:v", "libvpx-vp9", "-b:v", "0", "-crf", &q, "-deadline", "realtime", "-cpu-used", "8", "-row-mt", "1"]);
                    if n_audio > 0 {
                        c.args(["-c:a", "libopus"]);
                    }
                    c.args(["-f", "webm"])
                }
                _ => &mut c,
            };
        }
        c.arg(super::path_arg(intermediate.as_ref().unwrap_or(&opts.output)));
        let stderr = std::fs::File::create(&err_log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
        c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(stderr);
        super::end_with_us(&mut c);
        log::debug!("running {}", crate::util::command_text(&c));
        Ok(c)
    };

    let want_vaapi = matches!(opts.encoder, VideoEncoder::Vaapi)
        || (matches!(opts.encoder, VideoEncoder::Auto | VideoEncoder::Amf | VideoEncoder::Qsv) && std::path::Path::new("/dev/dri/renderD128").exists() && opts.format != VideoFormat::Webm);
    if opts.encoder == VideoEncoder::Nvenc {
        log::warn!("NVENC is not used for recordings on X11: encoding in software");
    }
    log::debug!("recording {} (pixels {}) of {display}, VA-API: {want_vaapi}", crate::util::rect_text(&logical), crate::util::rect_text(&phys));
    let mut child = build(want_vaapi)?.spawn().context("starting ffmpeg")?;
    std::thread::sleep(std::time::Duration::from_millis(500));
    if !matches!(child.try_wait(), Ok(None)) && want_vaapi {
        log::info!("VA-API encoding failed; falling back to libx264");
        log::debug!("ffmpeg's last messages: {}", crate::util::last_lines(&std::fs::read_to_string(&err_log).unwrap_or_default()));
        child = build(false)?.spawn().context("starting ffmpeg")?;
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    let mut rec = Recorder::from_parts(vec![child], opts, intermediate, None, StopMode::FfmpegQ);
    rec.messages = Some(err_log.clone());
    if !rec.is_running() {
        rec.abort();
        let log = std::fs::read_to_string(&err_log).unwrap_or_default();
        match log.lines().rev().find(|l| !l.trim().is_empty()) {
            Some(last) => bail!("ffmpeg x11grab exited immediately: {}", last.trim()),
            None => bail!("ffmpeg x11grab exited immediately"),
        }
    }
    Ok(rec)
}

fn default_sink_monitor() -> Option<String> {
    let out = Command::new("pactl").arg("get-default-sink").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let name = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_graphic())).then(|| format!("{name}.monitor"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::Monitor;

    #[test]
    fn crop_mapping() {
        let layout = Layout {
            monitors: vec![Monitor {
                name: "A".into(),
                description: String::new(),
                logical: Rect::new(1920, 0, 1280, 720),
                physical_width: 2560,
                physical_height: 1440,
                scale: 2.0,
                refresh_mhz: 0,
                primary: false,
            }],
        };
        let (w, h, c) = stream_crop(&layout, Rect::new(1920, 0, 1280, 720), Some(Rect::new(2000, 100, 101, 51)));
        assert_eq!((w, h), (2560, 1440));
        assert_eq!(c, Some(Rect::new(160, 200, 202, 102)));
    }

    #[test]
    fn launch_split() {
        let v = split_launch("a b=\"x,y z\" ! c");
        assert_eq!(v, vec!["a", "b=x,y z", "!", "c"]);
        let args = gst_pipeline(5, 42, (1920, 1080), None, 30, "x264enc", true, false);
        assert!(args.iter().any(|a| a == "fd=5") && args.iter().any(|a| a == "path=42"));
        assert!(args.iter().any(|a| a.contains("stream.capture.sink=true")));
    }
}
