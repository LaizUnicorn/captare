//! Wayland client helpers: output layout via `wl_output` + `xdg-output`, and frame
//! capture into shared-memory buffers via `wlr-screencopy-unstable-v1` or
//! `ext-image-copy-capture-v1`.
//!
//! Every wait on the compositor has a deadline (a compositor that never answers, or an
//! output that never renders a frame, must not hang a capture).

use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, FromRawFd};
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use captare_core::{Layout, Monitor, Rect};
use image::RgbaImage;
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{wl_buffer, wl_callback, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::image_capture_source::v1::client::{ext_image_capture_source_v1, ext_output_image_capture_source_manager_v1};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1, ext_image_copy_capture_manager_v1, ext_image_copy_capture_session_v1,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};
use wayland_protocols_wlr::screencopy::v1::client::{zwlr_screencopy_frame_v1, zwlr_screencopy_manager_v1};

use crate::{MonitorShot, WaylandGlobals};

/// How long connecting + listing outputs may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// How long one output's frame may take.
const FRAME_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
struct OutputInfo {
    name: String,
    description: String,
    make: String,
    model: String,
    mode: (i32, i32),
    refresh: i32,
    transform: wl_output::Transform,
    int_scale: i32,
    logical_pos: Option<(i32, i32)>,
    logical_size: Option<(i32, i32)>,
    geometry_pos: (i32, i32),
}

impl Default for OutputInfo {
    fn default() -> Self {
        OutputInfo {
            name: String::new(),
            description: String::new(),
            make: String::new(),
            model: String::new(),
            mode: (0, 0),
            refresh: 0,
            transform: wl_output::Transform::Normal,
            int_scale: 1,
            logical_pos: None,
            logical_size: None,
            geometry_pos: (0, 0),
        }
    }
}

#[derive(Default)]
struct FrameState {
    /// (format, width, height, stride)
    format: Option<(wl_shm::Format, u32, u32, u32)>,
    /// ext-image-copy: buffer size and offered formats arrive separately.
    size: Option<(u32, u32)>,
    formats: Vec<wl_shm::Format>,
    y_invert: bool,
    transform: Option<wl_output::Transform>,
    buffer_done: bool,
    ready: bool,
    failed: Option<String>,
}

#[derive(Default)]
struct State {
    globals: Vec<(u32, String, u32)>,
    outputs: Vec<(wl_output::WlOutput, OutputInfo)>,
    frame: FrameState,
    synced: bool,
}

pub(crate) struct Wayland {
    queue: EventQueue<State>,
    state: State,
    shm: Option<wl_shm::WlShm>,
    screencopy: Option<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1>,
    ext_copy: Option<ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1>,
    ext_source: Option<ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1>,
}

impl Wayland {
    pub fn connect() -> Result<Wayland> {
        let conn = Connection::connect_to_env().context("connecting to the Wayland display")?;
        let mut queue = conn.new_event_queue::<State>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = State::default();
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        roundtrip(&conn, &mut queue, &mut state, deadline)?;

        let find = |iface: &str| state.globals.iter().find(|(_, i, _)| i == iface).map(|(n, _, v)| (*n, *v));
        let xdg_mgr = find("zxdg_output_manager_v1").map(|(n, v)| registry.bind::<zxdg_output_manager_v1::ZxdgOutputManagerV1, _, _>(n, v.min(3), &qh, ()));
        let shm = find("wl_shm").map(|(n, _)| registry.bind::<wl_shm::WlShm, _, _>(n, 1, &qh, ()));
        let screencopy = find("zwlr_screencopy_manager_v1").map(|(n, v)| registry.bind(n, v.min(3), &qh, ()));
        let ext_copy = find("ext_image_copy_capture_manager_v1").map(|(n, _)| registry.bind(n, 1, &qh, ()));
        let ext_source = find("ext_output_image_capture_source_manager_v1").map(|(n, _)| registry.bind(n, 1, &qh, ()));

        let output_globals: Vec<(u32, u32)> = state.globals.iter().filter(|(_, i, _)| i == "wl_output").map(|(n, _, v)| (*n, *v)).collect();
        for (idx, (name, version)) in output_globals.into_iter().enumerate() {
            let out: wl_output::WlOutput = registry.bind(name, version.min(4), &qh, idx);
            state.outputs.push((out, OutputInfo::default()));
        }
        roundtrip(&conn, &mut queue, &mut state, deadline)?;
        if let Some(mgr) = &xdg_mgr {
            for (idx, (out, _)) in state.outputs.iter().enumerate() {
                let _x: zxdg_output_v1::ZxdgOutputV1 = mgr.get_xdg_output(out, &qh, idx);
            }
            roundtrip(&conn, &mut queue, &mut state, deadline)?;
        }
        // Outputs without a name (wl_output < 4 and no xdg-output) still need a stable key.
        for (idx, (_, o)) in state.outputs.iter_mut().enumerate() {
            if o.name.is_empty() {
                o.name = format!("output-{idx}");
            }
        }
        Ok(Wayland { queue, state, shm, screencopy, ext_copy, ext_source })
    }

    pub fn has_screencopy(&self) -> bool {
        self.screencopy.is_some() && self.shm.is_some()
    }

    pub fn has_ext_image_copy(&self) -> bool {
        self.ext_copy.is_some() && self.ext_source.is_some() && self.shm.is_some()
    }

    fn interfaces(&self) -> impl Iterator<Item = &str> {
        self.state.globals.iter().map(|(_, i, _)| i.as_str())
    }

    pub fn layout(&self) -> Layout {
        let infos: Vec<OutputInfo> = self.state.outputs.iter().map(|(_, o)| o.clone()).collect();
        layout_from(&infos)
    }

    fn dispatch_until(&mut self, deadline: Instant, what: &str, done: impl Fn(&State) -> bool) -> Result<()> {
        dispatch_until(&mut self.queue, &mut self.state, deadline, what, done)
    }

    /// Capture every output with wlr-screencopy.
    pub fn screencopy_all(&mut self, cursor: bool) -> Result<Vec<MonitorShot>> {
        self.capture_all(false, cursor)
    }

    /// Capture every output with ext-image-copy-capture.
    pub fn ext_copy_all(&mut self, cursor: bool) -> Result<Vec<MonitorShot>> {
        self.capture_all(true, cursor)
    }

    /// Capture one output (`index` in layout order) with wlr-screencopy or ext-image-copy.
    pub fn capture_one(&mut self, index: usize, ext: bool, cursor: bool) -> Result<MonitorShot> {
        let layout = self.layout();
        let n = layout.monitors.len();
        let monitor = layout.monitors.into_iter().nth(index).ok_or_else(|| crate::monitor_not_found(index, n))?;
        let image = self.capture_monitor(&monitor, ext, cursor)?;
        Ok(MonitorShot { monitor, image })
    }

    fn capture_monitor(&mut self, monitor: &Monitor, ext: bool, cursor: bool) -> Result<RgbaImage> {
        let name = monitor.name.clone();
        let i = self.state.outputs.iter().position(|(_, o)| o.name == name).ok_or_else(|| anyhow!("output {name} is gone"))?;
        let t = Instant::now();
        let r = if ext { self.ext_copy_output(i, cursor) } else { self.screencopy_output(i, cursor) };
        let (raw, transform) = r.with_context(|| format!("capturing output {name}"))?;
        log::debug!(target: "captare::timing", "output {name} in {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        Ok(orient(raw, transform, (monitor.physical_width, monitor.physical_height)))
    }

    /// Every output, each with its own deadline: an output that never delivers a frame
    /// (frozen, powered off) is filled with black and logged instead of failing the grab.
    fn capture_all(&mut self, ext: bool, cursor: bool) -> Result<Vec<MonitorShot>> {
        let layout = self.layout();
        if layout.monitors.is_empty() {
            bail!("the compositor reports no outputs");
        }
        // In layout order (left to right), not registry order, so `monitor-N` matches the
        // numbering shown everywhere else.
        let mut results = Vec::new();
        for monitor in layout.monitors {
            let r = self.capture_monitor(&monitor, ext, cursor);
            results.push((monitor, r));
        }
        crate::tolerate_failed_outputs(results)
    }

    fn screencopy_output(&mut self, idx: usize, cursor: bool) -> Result<(RgbaImage, wl_output::Transform)> {
        let mgr = self.screencopy.clone().ok_or_else(|| anyhow!("compositor lacks wlr-screencopy"))?;
        let shm = self.shm.clone().ok_or_else(|| anyhow!("compositor lacks wl_shm"))?;
        let qh = self.queue.handle();
        let (output, info) = self.state.outputs[idx].clone();
        self.state.frame = FrameState::default();
        let frame = mgr.capture_output(cursor as i32, &output, &qh, ());
        let deadline = Instant::now() + FRAME_TIMEOUT;
        // Wait for buffer parameters (v3 sends buffer_done; v1/v2 only send `buffer`).
        let v3 = mgr.version() >= 3;
        let r = self.dispatch_until(deadline, "screencopy", |s| s.frame.failed.is_some() || s.frame.buffer_done || (!v3 && s.frame.format.is_some()));
        if let Err(e) = r {
            frame.destroy();
            return Err(e);
        }
        if let Some(f) = self.state.frame.failed.take() {
            frame.destroy();
            bail!("screencopy failed: {f}");
        }
        let Some((format, width, height, stride)) = self.state.frame.format else {
            frame.destroy();
            bail!("the compositor offered no shared-memory format we can read");
        };
        log::debug!("screencopy of {}: {format:?} {width}x{height}, stride {stride}, transform {:?}, v{}", info.name, info.transform, mgr.version());
        let (file, size) = match shm_file(width, height, stride) {
            Ok(f) => f,
            Err(e) => {
                frame.destroy();
                return Err(e);
            }
        };
        let pool = shm.create_pool(file.as_fd(), size as i32, &qh, ());
        let buffer = pool.create_buffer(0, width as i32, height as i32, stride as i32, format, &qh, ());
        frame.copy(&buffer);
        let r = self.dispatch_until(deadline, "screencopy", |s| s.frame.ready || s.frame.failed.is_some());
        let failed = self.state.frame.failed.take();
        buffer.destroy();
        pool.destroy();
        frame.destroy();
        let _ = self.queue.flush();
        r?;
        if let Some(f) = failed {
            bail!("screencopy failed: {f}");
        }
        let mut data = vec![0u8; size];
        file.read_exact_at(&mut data, 0)?;
        let img = convert_shm(&data, format, width, height, stride as usize)?;
        if self.state.frame.y_invert {
            log::debug!("the frame of {} is upside down: flipped", info.name);
        }
        let img = if self.state.frame.y_invert { image::imageops::flip_vertical(&img) } else { img };
        // wlr-screencopy delivers the output's framebuffer, i.e. with the output transform
        // applied.
        Ok((img, info.transform))
    }

    fn ext_copy_output(&mut self, idx: usize, cursor: bool) -> Result<(RgbaImage, wl_output::Transform)> {
        let mgr = self.ext_copy.clone().ok_or_else(|| anyhow!("compositor lacks ext-image-copy-capture"))?;
        let src_mgr = self.ext_source.clone().ok_or_else(|| anyhow!("compositor lacks ext-output-image-capture-source"))?;
        let shm = self.shm.clone().ok_or_else(|| anyhow!("compositor lacks wl_shm"))?;
        let qh = self.queue.handle();
        let output = self.state.outputs[idx].0.clone();
        self.state.frame = FrameState::default();
        let source = src_mgr.create_source(&output, &qh, ());
        let options = if cursor {
            ext_image_copy_capture_manager_v1::Options::PaintCursors
        } else {
            ext_image_copy_capture_manager_v1::Options::empty()
        };
        let session = mgr.create_session(&source, options, &qh, ());
        let deadline = Instant::now() + FRAME_TIMEOUT;
        let cleanup = |session: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, source: &ext_image_capture_source_v1::ExtImageCaptureSourceV1| {
            session.destroy();
            source.destroy();
        };
        if let Err(e) = self.dispatch_until(deadline, "image copy session", |s| s.frame.buffer_done || s.frame.failed.is_some()) {
            cleanup(&session, &source);
            return Err(e);
        }
        if let Some(f) = self.state.frame.failed.take() {
            cleanup(&session, &source);
            bail!("image copy session stopped: {f}");
        }
        let (width, height) = match self.state.frame.size {
            Some(s) => s,
            None => {
                cleanup(&session, &source);
                bail!("the compositor sent no buffer size");
            }
        };
        let offered = &self.state.frame.formats;
        let Some(format) = offered.iter().copied().find(|f| eight_bit(*f)).or_else(|| offered.iter().copied().find(|f| ten_bit(*f))) else {
            cleanup(&session, &source);
            bail!("the compositor offered no shared-memory format we can read ({:?})", self.state.frame.formats);
        };
        let stride = width.saturating_mul(4);
        log::debug!("image copy of {}: {format:?} of {:?}, {width}x{height}", self.state.outputs[idx].1.name, self.state.frame.formats);
        let (file, size) = match shm_file(width, height, stride) {
            Ok(f) => f,
            Err(e) => {
                cleanup(&session, &source);
                return Err(e);
            }
        };
        let pool = shm.create_pool(file.as_fd(), size as i32, &qh, ());
        let buffer = pool.create_buffer(0, width as i32, height as i32, stride as i32, format, &qh, ());
        let frame = session.create_frame(&qh, ());
        frame.attach_buffer(&buffer);
        frame.damage_buffer(0, 0, width as i32, height as i32);
        frame.capture();
        let r = self.dispatch_until(deadline, "image copy", |s| s.frame.ready || s.frame.failed.is_some());
        let failed = self.state.frame.failed.take();
        let transform = self.state.frame.transform.unwrap_or(wl_output::Transform::Normal);
        log::debug!("image copy: transform {transform:?}");
        frame.destroy();
        buffer.destroy();
        pool.destroy();
        cleanup(&session, &source);
        let _ = self.queue.flush();
        r?;
        if let Some(f) = failed {
            bail!("image copy failed: {f}");
        }
        let mut data = vec![0u8; size];
        file.read_exact_at(&mut data, 0)?;
        Ok((convert_shm(&data, format, width, height, stride as usize)?, transform))
    }
}

/// Logical layout from the outputs' wl_output / xdg-output data.
fn layout_from(outputs: &[OutputInfo]) -> Layout {
    let mut monitors: Vec<Monitor> = outputs
        .iter()
        .map(|o| {
            let (mut pw, mut ph) = o.mode;
            if transform_swaps(o.transform) {
                std::mem::swap(&mut pw, &mut ph);
            }
            let int_scale = o.int_scale.max(1);
            let (lx, ly) = o.logical_pos.unwrap_or(o.geometry_pos);
            let (lw, lh) = o.logical_size.filter(|(w, h)| *w > 0 && *h > 0).unwrap_or((pw / int_scale, ph / int_scale));
            let scale = if lw > 0 { pw as f64 / lw as f64 } else { int_scale as f64 };
            let description = if !o.description.is_empty() { o.description.clone() } else { format!("{} {}", o.make, o.model).trim().to_string() };
            Monitor {
                name: o.name.clone(),
                description,
                logical: Rect::new(lx, ly, lw, lh),
                physical_width: pw.max(0) as u32,
                physical_height: ph.max(0) as u32,
                scale: (scale * 1000.0).round() / 1000.0,
                refresh_mhz: o.refresh.max(0) as u32,
                primary: false,
            }
        })
        .filter(|m| m.physical_width > 0 && m.physical_height > 0)
        .collect();
    // Wayland has no "primary" concept; treat the output at the origin (else first) as primary.
    let primary = monitors.iter().position(|m| m.logical.x == 0 && m.logical.y == 0).unwrap_or(0);
    if let Some(m) = monitors.get_mut(primary) {
        m.primary = true;
    }
    monitors.sort_by_key(|m| (m.logical.x, m.logical.y));
    Layout { monitors }
}

fn transform_swaps(t: wl_output::Transform) -> bool {
    matches!(t, wl_output::Transform::_90 | wl_output::Transform::_270 | wl_output::Transform::Flipped90 | wl_output::Transform::Flipped270)
}

/// Undo `transform` (the transform the compositor applied to the buffer, in
/// wl_output terms: counter-clockwise rotation, flips before rotation) so the image shows
/// the output as the user sees it.
pub(crate) fn untransform(img: RgbaImage, transform: wl_output::Transform) -> RgbaImage {
    use image::imageops::{flip_horizontal, rotate90, rotate180, rotate270};
    use wl_output::Transform as T;
    match transform {
        T::_90 => rotate90(&img),
        T::_180 => rotate180(&img),
        T::_270 => rotate270(&img),
        T::Flipped => flip_horizontal(&img),
        T::Flipped90 => flip_horizontal(&rotate90(&img)),
        T::Flipped180 => flip_horizontal(&rotate180(&img)),
        T::Flipped270 => flip_horizontal(&rotate270(&img)),
        _ => img,
    }
}

/// Bring a captured buffer into the monitor's orientation. Compositors disagree on
/// whether the buffer is pre-rotated, so the expected (logical-orientation) size decides
/// when the buffer's size alone gives it away.
fn orient(img: RgbaImage, transform: wl_output::Transform, expected: (u32, u32)) -> RgbaImage {
    if transform == wl_output::Transform::Normal {
        return img;
    }
    let dims = (img.width(), img.height());
    if transform_swaps(transform) && dims == expected && dims.0 != dims.1 {
        // Already in the monitor's orientation.
        return img;
    }
    untransform(img, transform)
}

fn shm_file(width: u32, height: u32, stride: u32) -> Result<(File, usize)> {
    let size = stride as usize * height as usize;
    if width == 0 || height == 0 || width > 32768 || height > 32768 || stride < width * 4 || size > 1 << 30 {
        bail!("implausible capture buffer {width}x{height} stride {stride}");
    }
    Ok((memfd(size)?, size))
}

fn memfd(size: usize) -> Result<File> {
    // SAFETY: memfd_create with a static NUL-terminated name; checked return value.
    let fd = unsafe { libc::memfd_create(c"captare-shm".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("memfd_create");
    }
    // SAFETY: fd is a freshly created, owned descriptor.
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len(size as u64)?;
    Ok(file)
}

fn eight_bit(f: wl_shm::Format) -> bool {
    matches!(f, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888 | wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888)
}

/// What outputs set to 10 bits per color offer.
fn ten_bit(f: wl_shm::Format) -> bool {
    matches!(f, wl_shm::Format::Xrgb2101010 | wl_shm::Format::Xbgr2101010)
}

fn convert_shm(data: &[u8], format: wl_shm::Format, w: u32, h: u32, stride: usize) -> Result<RgbaImage> {
    use wl_shm::Format as F;
    match format {
        F::Argb8888 => crate::util::bgra_to_rgba(data, w, h, stride, true, true),
        F::Xrgb8888 => crate::util::bgra_to_rgba(data, w, h, stride, false, false),
        F::Abgr8888 | F::Xbgr8888 => {
            let alpha = format == F::Abgr8888;
            let row = w as usize * 4;
            if stride < row || data.len() < stride * (h as usize - 1) + row {
                return Err(anyhow!("short buffer"));
            }
            let mut out = Vec::with_capacity(row * h as usize);
            for y in 0..h as usize {
                for px in data[y * stride..y * stride + row].as_chunks::<4>().0 {
                    out.extend_from_slice(&[px[0], px[1], px[2], if alpha { px[3] } else { 255 }]);
                }
            }
            RgbaImage::from_raw(w, h, out)
        }
        F::Xrgb2101010 | F::Xbgr2101010 => crate::util::rgb10_to_rgba(data, w, h, stride, format == F::Xbgr2101010),
        other => bail!("unsupported shm format {other:?}"),
    }
    .ok_or_else(|| anyhow!("bad buffer size"))
}

/// Dispatch events until `done` holds, waiting at most until `deadline`.
pub(crate) fn dispatch_until<S>(queue: &mut EventQueue<S>, state: &mut S, deadline: Instant, what: &str, done: impl Fn(&S) -> bool) -> Result<()> {
    loop {
        queue.dispatch_pending(state).with_context(|| format!("{what}: Wayland protocol error"))?;
        if done(state) {
            return Ok(());
        }
        queue.flush().with_context(|| format!("{what}: Wayland connection lost"))?;
        let Some(guard) = queue.prepare_read() else { continue };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || !crate::util::poll_readable(guard.connection_fd().as_raw_fd(), left.as_millis().clamp(1, i32::MAX as u128) as i32) {
            bail!("{what}: the compositor did not answer in time");
        }
        match guard.read() {
            Ok(_) => {}
            Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e).with_context(|| format!("{what}: Wayland connection lost")),
        }
    }
}

/// `wl_display.sync` round trip with a deadline.
fn roundtrip(conn: &Connection, queue: &mut EventQueue<State>, state: &mut State, deadline: Instant) -> Result<()> {
    state.synced = false;
    let _cb = conn.display().sync(&queue.handle(), ());
    dispatch_until(queue, state, deadline, "Wayland roundtrip", |s| s.synced)
}

// ---- Dispatch impls

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(state: &mut Self, _: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            state.globals.push((name, interface, version));
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(state: &mut Self, _: &wl_callback::WlCallback, event: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_callback::Event::Done { .. } = event {
            state.synced = true;
        }
    }
}

impl Dispatch<wl_output::WlOutput, usize> for State {
    fn event(state: &mut Self, _: &wl_output::WlOutput, event: wl_output::Event, idx: &usize, _: &Connection, _: &QueueHandle<Self>) {
        let Some((_, o)) = state.outputs.get_mut(*idx) else { return };
        match event {
            wl_output::Event::Geometry { x, y, make, model, transform, .. } => {
                o.geometry_pos = (x, y);
                o.make = make;
                o.model = model;
                if let WEnum::Value(t) = transform {
                    o.transform = t;
                }
            }
            wl_output::Event::Mode { flags, width, height, refresh } => {
                let current = matches!(flags, WEnum::Value(f) if f.contains(wl_output::Mode::Current));
                if current || o.mode == (0, 0) {
                    o.mode = (width, height);
                    o.refresh = refresh;
                }
            }
            wl_output::Event::Scale { factor } => o.int_scale = factor,
            wl_output::Event::Name { name } => o.name = name,
            wl_output::Event::Description { description } => o.description = description,
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for State {
    fn event(state: &mut Self, _: &zxdg_output_v1::ZxdgOutputV1, event: zxdg_output_v1::Event, idx: &usize, _: &Connection, _: &QueueHandle<Self>) {
        let Some((_, o)) = state.outputs.get_mut(*idx) else { return };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => o.logical_pos = Some((x, y)),
            zxdg_output_v1::Event::LogicalSize { width, height } => o.logical_size = Some((width, height)),
            zxdg_output_v1::Event::Name { name } if o.name.is_empty() => o.name = name,
            zxdg_output_v1::Event::Description { description } if o.description.is_empty() => o.description = description,
            _ => {}
        }
    }
}

impl Dispatch<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1, ()> for State {
    fn event(state: &mut Self, _: &zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1, event: zwlr_screencopy_frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwlr_screencopy_frame_v1::Event as E;
        match event {
            E::Buffer { format: WEnum::Value(format), width, height, stride } => {
                // Keep the first format we can convert, 8-bit before 10-bit.
                let better = match state.frame.format {
                    None => eight_bit(format) || ten_bit(format),
                    Some((f, ..)) => ten_bit(f) && eight_bit(format),
                };
                if better {
                    state.frame.format = Some((format, width, height, stride));
                }
            }
            E::Flags { flags: WEnum::Value(f) } => state.frame.y_invert = f.contains(zwlr_screencopy_frame_v1::Flags::YInvert),
            E::BufferDone => state.frame.buffer_done = true,
            E::Ready { .. } => state.frame.ready = true,
            E::Failed => state.frame.failed = Some("the compositor refused the copy".into()),
            _ => {}
        }
    }
}

impl Dispatch<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_session_v1::Event as E;
        match event {
            E::BufferSize { width, height } => state.frame.size = Some((width, height)),
            E::ShmFormat { format: WEnum::Value(f) } => state.frame.formats.push(f),
            E::Done => state.frame.buffer_done = true,
            E::Stopped => state.frame.failed = Some("session stopped by the compositor".into()),
            _ => {}
        }
    }
}

impl Dispatch<ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(state: &mut Self, _: &ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1, event: ext_image_copy_capture_frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use ext_image_copy_capture_frame_v1::Event as E;
        match event {
            E::Transform { transform: WEnum::Value(t) } => state.frame.transform = Some(t),
            E::Ready => state.frame.ready = true,
            E::Failed { reason } => state.frame.failed = Some(format!("{reason:?}")),
            _ => {}
        }
    }
}

macro_rules! ignore_events {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for State {
            fn event(_: &mut Self, _: &$t, _: <$t as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    )*};
}
ignore_events!(
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
    ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1
);

/// Monitor layout of the running Wayland session.
pub(crate) fn layout() -> Result<Layout> {
    let wl = Wayland::connect()?;
    let l = wl.layout();
    if l.monitors.is_empty() {
        bail!("no Wayland outputs");
    }
    Ok(l)
}

/// The capture-relevant globals of the running compositor.
pub(crate) fn probe_globals() -> Result<WaylandGlobals> {
    let wl = Wayland::connect()?;
    let g = WaylandGlobals::from_interfaces(wl.interfaces());
    log::debug!("Wayland globals: {g:?}");
    Ok(g)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(name: &str, mode: (i32, i32), transform: wl_output::Transform, pos: (i32, i32), logical: Option<(i32, i32)>, int_scale: i32) -> OutputInfo {
        OutputInfo { name: name.into(), mode, transform, logical_pos: Some(pos), logical_size: logical, int_scale, ..Default::default() }
    }

    #[test]
    fn fractional_and_rotated_layout() {
        let l = layout_from(&[
            // 4K at 1.5 (xdg-output logical size 2560x1440).
            out("DP-1", (3840, 2160), wl_output::Transform::Normal, (0, 0), Some((2560, 1440)), 2),
            // Portrait 1080p at 1.0, rotated 90°.
            out("HDMI-A-1", (1920, 1080), wl_output::Transform::_90, (2560, 0), Some((1080, 1920)), 1),
            // No xdg-output: integer scale only.
            out("eDP-1", (2880, 1800), wl_output::Transform::Normal, (3640, 0), None, 2),
        ]);
        let m = &l.monitors;
        assert_eq!(m[0].name, "DP-1");
        assert_eq!(m[0].scale, 1.5);
        assert!(m[0].primary);
        assert_eq!((m[1].physical_width, m[1].physical_height), (1080, 1920));
        assert_eq!(m[1].logical, Rect::new(2560, 0, 1080, 1920));
        assert_eq!(m[2].logical, Rect::new(3640, 0, 1440, 900));
        assert_eq!(m[2].scale, 2.0);
    }

    #[test]
    fn disabled_outputs_are_skipped() {
        let l = layout_from(&[out("X", (0, 0), wl_output::Transform::Normal, (0, 0), None, 1)]);
        assert!(l.monitors.is_empty());
    }

    #[test]
    fn untransform_restores_orientation() {
        // A 3x2 logical image with a marker at its top-left corner.
        let mut logical = RgbaImage::new(3, 2);
        logical.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        // The compositor rotated it 90° counter-clockwise: the marker ends bottom-left.
        let buffer = image::imageops::rotate270(&logical);
        assert_eq!(buffer.get_pixel(0, 2).0[0], 255);
        let back = untransform(buffer.clone(), wl_output::Transform::_90);
        assert_eq!(back, logical);
        // Already oriented buffers (size gives it away) are left alone.
        assert_eq!(orient(logical.clone(), wl_output::Transform::_90, (3, 2)), logical);
        assert_eq!(orient(buffer, wl_output::Transform::_90, (3, 2)), logical);
        // Flipped: mirror only.
        let flipped = image::imageops::flip_horizontal(&logical);
        assert_eq!(untransform(flipped, wl_output::Transform::Flipped), logical);
        // flipped_90 = flip, then rotate 90° counter-clockwise.
        let f90 = image::imageops::rotate270(&image::imageops::flip_horizontal(&logical));
        assert_eq!(untransform(f90, wl_output::Transform::Flipped90), logical);
    }

    #[test]
    fn shm_conversion() {
        // One XBGR pixel (R,G,B,X) and one padded row.
        let img = convert_shm(&[1, 2, 3, 0, 9, 9, 9, 9], wl_shm::Format::Xbgr8888, 1, 1, 8).unwrap();
        assert_eq!(img.get_pixel(0, 0).0, [1, 2, 3, 255]);
        assert!(convert_shm(&[1, 2], wl_shm::Format::Xbgr8888, 1, 1, 4).is_err());
        assert!(convert_shm(&[0; 4], wl_shm::Format::Rgb565, 1, 1, 4).is_err());
        assert!(shm_file(0, 10, 0).is_err());
        assert!(shm_file(10, 10, 20).is_err());
    }
}
