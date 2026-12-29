//! Decoding any file GStreamer can play into NV12 pictures and f32 sound, with the same
//! interface as the Windows reader: one small pipeline per kind (`uridecodebin` exposing only
//! that kind, a converter, an appsink), so a file without sound or pictures never stalls.

use std::path::Path;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};

use super::gst::*;
use crate::avc::{as_stream, packet_as_stream};
use crate::demux::cut::Cutter;
use crate::demux::es::{Format, Frames};
use crate::demux::shown::Forward;
use crate::stream_sound::StreamSound;
use crate::stuck::within;
use crate::fields::{FromZero, Pairs, Piece};
use crate::decode::{AudioTrim, OwnSound, PacketSamples};
use crate::demux::any::Demuxer;
use crate::types::{Codec, Packet, Rational, Track, TrackKind};
pub use crate::decode::{AudioInfo, Picture, Pixels, UndecodableSound, UndecodableVideo, VideoInfo};

/// How long one picture or block of sound may take to arrive before the decoder counts as
/// stuck.
const PULL_TIMEOUT: u64 = 20 * SECOND;

/// How long GStreamer may take to say what a file holds, to start or seek a pipeline, and to
/// stop one. Its own limits (15 and 10 seconds) come first, but don't cover a pipeline that
/// has locked itself up.
const LOOK_LIMIT: Duration = Duration::from_secs(20);
const START_LIMIT: Duration = Duration::from_secs(20);
const STOP_LIMIT: Duration = Duration::from_secs(10);

/// A GStreamer object used from another thread.
struct Held(Ptr);

// SAFETY: GStreamer's objects may be used from any thread.
unsafe impl Send for Held {}

impl Held {
    fn get(&self) -> Ptr {
        self.0
    }
}

/// Set a pipeline going (its first picture or sound isn't waited for).
fn play(g: &'static Gst, pipeline: Ptr) -> Result<()> {
    let held = Held(pipeline);
    within(START_LIMIT, "starting", move || {
        let p = held.get();
        // SAFETY: valid pipeline; one given up on is never freed.
        unsafe {
            if (g.gst_element_set_state)(p, STATE_PLAYING) == STATE_CHANGE_FAILURE {
                return Err(bus_error(g, p, 0));
            }
        }
        Ok(())
    })?
    .map_err(|e| anyhow!("{}", e.unwrap_or_else(|| "GStreamer cannot decode this".into())))
}

struct Pipe {
    pipeline: Ptr,
    sink: Ptr,
    done: bool,
}

impl Pipe {
    fn new(g: &'static Gst, uri: &str, raw: &str, convert: &str) -> Result<Pipe> {
        let desc = format!("uridecodebin uri=\"{uri}\" caps=\"{raw}(ANY)\" expose-all-streams=false ! {convert} ! appsink name=sink sync=false max-buffers=8");
        let p = Pipe::launch(g, &desc)?;
        p.start(g)?;
        Ok(p)
    }

    /// Make the pipeline (not started).
    fn launch(g: &'static Gst, desc: &str) -> Result<Pipe> {
        let mut err = std::ptr::null_mut();
        // SAFETY: a NUL-terminated description; the error is freed by error_text.
        let pipeline = unsafe { (g.gst_parse_launch)(cstr(desc).as_ptr(), &mut err) };
        if pipeline.is_null() {
            // SAFETY: err is a GError when set.
            bail!("GStreamer: {}", unsafe { error_text(g, err) });
        }
        if !err.is_null() {
            // A warning-level error with a pipeline anyway.
            // SAFETY: err is a GError.
            log::debug!("GStreamer: {}", unsafe { error_text(g, err) });
        }
        // SAFETY: valid pipeline (a bin).
        let sink = unsafe { (g.gst_bin_get_by_name)(pipeline, c"sink".as_ptr()) };
        let mut p = Pipe { pipeline, sink, done: false };
        if sink.is_null() {
            p.close(g);
            bail!("GStreamer made no appsink");
        }
        Ok(p)
    }

    fn start(&self, g: &'static Gst) -> Result<()> {
        play(g, self.pipeline)?;
        // SAFETY: valid pipeline.
        unsafe {
            let (mut st, mut pending) = (0, 0);
            if (g.gst_element_get_state)(self.pipeline, &mut st, &mut pending, 10 * SECOND) == STATE_CHANGE_FAILURE {
                bail!("{}", bus_error(g, self.pipeline, 0).unwrap_or_else(|| "GStreamer cannot play the file".into()));
            }
        }
        Ok(())
    }

    /// The next sample's bytes, caps structure name/fields read by `caps`, and time.
    #[allow(clippy::type_complexity)]
    fn pull<T>(&mut self, g: &'static Gst, caps: impl FnMut(Ptr) -> T) -> Result<Option<(Vec<u8>, Option<u64>, T)>> {
        self.pull_within(g, PULL_TIMEOUT, caps).map(|r| r.flatten())
    }

    /// As [`Pipe::pull`], waiting at most `timeout` ns: `Ok(None)` when nothing came in time
    /// (and the stream has not ended), `Ok(Some(None))` at the end.
    #[allow(clippy::type_complexity)]
    fn pull_within<T>(&mut self, g: &'static Gst, timeout: u64, mut caps: impl FnMut(Ptr) -> T) -> Result<Option<Option<(Vec<u8>, Option<u64>, T)>>> {
        if self.done {
            return Ok(Some(None));
        }
        // SAFETY: valid appsink; the sample is unreffed after its buffer is copied.
        unsafe {
            let mut waited = 0;
            let sample = loop {
                // A pipeline that failed (no decoder, above all) sends nothing more and the
                // appsink doesn't wake up for it: its error is looked for while waiting.
                let step = (timeout - waited).min(SECOND / 10);
                let sample = (g.gst_app_sink_try_pull_sample)(self.sink, step);
                if !sample.is_null() {
                    break sample;
                }
                waited += step;
                if let Some(e) = bus_error(g, self.pipeline, 0) {
                    bail!("decoding: {e}");
                }
                if (g.gst_app_sink_is_eos)(self.sink) != 0 {
                    self.done = true;
                    return Ok(Some(None));
                }
                if waited >= timeout {
                    if timeout < PULL_TIMEOUT {
                        return Ok(None);
                    }
                    bail!("the decoder stopped answering");
                }
            };
            let buf = (g.gst_sample_get_buffer)(sample);
            let c = caps((g.gst_sample_get_caps)(sample));
            let mut map = MapInfo::default();
            if buf.is_null() || (g.gst_buffer_map)(buf, &mut map, MAP_READ) == 0 {
                (g.gst_mini_object_unref)(sample);
                bail!("an unreadable decoded buffer");
            }
            let data = std::slice::from_raw_parts(map.data, map.size).to_vec();
            let pts = buffer_pts(buf);
            (g.gst_buffer_unmap)(buf, &mut map);
            (g.gst_mini_object_unref)(sample);
            Ok(Some(Some((data, pts, c))))
        }
    }

    fn seek(&mut self, g: &'static Gst, secs: f64) -> Result<()> {
        let held = Held(self.pipeline);
        let sought = within(START_LIMIT, "seeking", move || {
            let p = held.get();
            // SAFETY: valid pipeline; one given up on is never freed.
            unsafe {
                if (g.gst_element_seek_simple)(p, FORMAT_TIME, SEEK_FLAG_FLUSH | SEEK_FLAG_ACCURATE, (secs.max(0.0) * 1e9) as i64) == 0 {
                    return false;
                }
                let (mut st, mut pending) = (0, 0);
                (g.gst_element_get_state)(p, &mut st, &mut pending, 10 * SECOND);
            }
            true
        })?;
        if !sought {
            bail!("the file cannot seek");
        }
        self.done = false;
        Ok(())
    }

    fn close(&mut self, g: &'static Gst) {
        let (pipeline, sink) = (Held(self.pipeline), Held(std::mem::replace(&mut self.sink, std::ptr::null_mut())));
        // (One that never stops is left behind: `within` says so in the log.)
        let _ = within(STOP_LIMIT, "stopping", move || {
            // SAFETY: valid objects, released once.
            unsafe {
                (g.gst_element_set_state)(pipeline.get(), STATE_NULL);
                if !sink.get().is_null() {
                    (g.gst_object_unref)(sink.get());
                }
                (g.gst_object_unref)(pipeline.get());
            }
        });
    }
}

/// A file GStreamer demuxes itself (containers captare-media does not read).
pub struct FileReader {
    g: &'static Gst,
    vpipe: Option<Pipe>,
    apipe: Option<Pipe>,
    pub video: Option<VideoInfo>,
    pub audio: Option<AudioInfo>,
    pub duration: Option<f64>,
    /// The first picture, read while finding the picture format.
    first_picture: Option<Picture>,
    path: std::path::PathBuf,
    keys: crate::demux::es::Keys,
    first_sound: Option<(Vec<f32>, f64)>,
    /// Seconds to take off GStreamer's times: where an FLV starts.
    shift: f64,
}

/// What turns a file's pictures and its sound into what is read here.
const PICTURES: (&str, &str) = ("video/x-raw", "videoconvert ! video/x-raw,format=NV12");
const SOUND: (&str, &str) = ("audio/x-raw", "audioconvert ! audio/x-raw,format=F32LE,layout=interleaved");

// SAFETY: GStreamer objects are thread-safe; the reader is used from one thread at a time.
unsafe impl Send for FileReader {}

fn codec_name(caps_name: &str) -> String {
    crate::decode::codec_name(caps_name)
}

/// Width, height, frame rate, BT.709 and full range from raw video caps.
///
/// # Safety
/// `caps` is null or GstCaps.
#[allow(clippy::type_complexity)]
/// The width, height, rate, BT.709 or not and full range or not of pictures.
type PictureFormat = (u32, u32, Option<(u32, u32)>, bool, bool);

unsafe fn video_caps(g: &Gst, caps: Ptr) -> Option<PictureFormat> {
    if caps.is_null() {
        return None;
    }
    // SAFETY: valid caps; the structure belongs to them.
    unsafe {
        let s = (g.gst_caps_get_structure)(caps, 0);
        let (mut w, mut h, mut n, mut d) = (0, 0, 0, 0);
        (g.gst_structure_get_int)(s, c"width".as_ptr(), &mut w);
        (g.gst_structure_get_int)(s, c"height".as_ptr(), &mut h);
        let fps = ((g.gst_structure_get_fraction)(s, c"framerate".as_ptr(), &mut n, &mut d) != 0 && n > 0 && d > 0).then_some((n as u32, d as u32));
        // "bt709", "bt601", "jpeg" or "range:matrix:transfer:primaries" (matrix 3 = BT.709,
        // range 1 = full).
        let col = text((g.gst_structure_get_string)(s, c"colorimetry".as_ptr())).unwrap_or_default();
        let parts: Vec<&str> = col.split(':').collect();
        let (bt709, full) = if parts.len() == 4 { (parts[1] == "3", parts[0] == "1") } else { (col == "bt709", col == "jpeg") };
        (w > 0 && h > 0).then_some((w as u32, h as u32, fps, bt709, full))
    }
}

/// Sample rate and channels from raw audio caps.
///
/// # Safety
/// `caps` is null or GstCaps.
unsafe fn sound_caps(g: &Gst, caps: Ptr) -> Option<(u32, u16)> {
    if caps.is_null() {
        return None;
    }
    // SAFETY: valid caps; the structure belongs to them.
    unsafe {
        let s = (g.gst_caps_get_structure)(caps, 0);
        let (mut rate, mut ch) = (0, 0);
        (g.gst_structure_get_int)(s, c"rate".as_ptr(), &mut rate);
        (g.gst_structure_get_int)(s, c"channels".as_ptr(), &mut ch);
        (rate > 0 && ch > 0).then_some((rate as u32, ch as u16))
    }
}

/// The codec of a stream of this `kind` (video or audio) the discoverer found no decoder for.
///
/// # Safety
/// `info` is a GstDiscovererInfo.
unsafe fn missing(g: &Gst, info: Ptr, kind: &str) -> Option<String> {
    // SAFETY: a NULL-terminated array of strings owned by `info`, or NULL.
    unsafe {
        let mut list = (g.gst_discoverer_info_get_missing_elements_installer_details)(info);
        while !list.is_null() && !(*list).is_null() {
            // gstreamer|1.0|program|description|decoder-video/x-vp9, profile=...
            let detail = text(*list).unwrap_or_default();
            // (An MPEG program or transport stream itself, which GStreamer may have no demuxer for,
            // is "video/..., systemstream=true" whatever it holds: no codec.)
            let container = |c: &str| c.replace("(boolean)", "").contains("systemstream=true");
            if let Some(caps) = detail.split("|decoder-").nth(1).filter(|c| c.starts_with(kind) && !container(c)) {
                return Some(codec_name(caps.split([',', '(']).next().unwrap_or(caps).trim()));
            }
            list = list.add(1);
        }
    }
    None
}

/// What a file holds, as GStreamer says.
#[derive(Default)]
struct Found {
    has_v: bool,
    has_a: bool,
    duration: Option<f64>,
    vcodec: String,
    acodec: String,
    /// Video and sound for which a decoder is missing: the codec.
    missing_v: Option<String>,
    missing_a: Option<String>,
    error: Option<String>,
}

fn look_into(g: &Gst, uri: &str) -> Result<Found> {
    let mut f = Found::default();
    // SAFETY: discoverer objects are released after use; GList is { data, next, prev }.
    unsafe {
        let mut err = std::ptr::null_mut();
        let disc = (g.gst_discoverer_new)(15 * SECOND, &mut err);
        if disc.is_null() {
            bail!("GStreamer: {}", error_text(g, err));
        }
        let mut err = std::ptr::null_mut();
        let info = (g.gst_discoverer_discover_uri)(disc, cstr(uri).as_ptr(), &mut err);
        f.error = if err.is_null() { None } else { Some(error_text(g, err)) };
        if !info.is_null() {
            let d = (g.gst_discoverer_info_get_duration)(info);
            if d != CLOCK_TIME_NONE && d > 0 {
                f.duration = Some(d as f64 / 1e9);
            }
            for (list, has, codec) in [((g.gst_discoverer_info_get_video_streams)(info), &mut f.has_v, &mut f.vcodec), ((g.gst_discoverer_info_get_audio_streams)(info), &mut f.has_a, &mut f.acodec)] {
                if !list.is_null() {
                    *has = true;
                    let first = *(list as *const Ptr);
                    let caps = (g.gst_discoverer_stream_info_get_caps)(first);
                    if !caps.is_null() {
                        let s = (g.gst_caps_get_structure)(caps, 0);
                        let name = text((g.gst_structure_get_name)(s)).unwrap_or_default();
                        let mut v = 0;
                        *codec = if name == "audio/mpeg" {
                            (g.gst_structure_get_int)(s, c"mpegversion".as_ptr(), &mut v);
                            if v == 1 { "mp3".into() } else { "aac".into() }
                        } else if name == "video/mpeg" {
                            (g.gst_structure_get_int)(s, c"mpegversion".as_ptr(), &mut v);
                            ["mpeg1video", "mpeg2video", "mpeg4"][(v - 1).clamp(0, 2) as usize].into()
                        } else {
                            codec_name(&name)
                        };
                        (g.gst_mini_object_unref)(caps);
                    }
                    (g.gst_discoverer_stream_info_list_free)(list);
                }
            }
            (f.missing_v, f.missing_a) = (missing(g, info, "video/"), missing(g, info, "audio/"));
            (g.g_object_unref)(info);
        }
        (g.g_object_unref)(disc);
    }
    Ok(f)
}

impl FileReader {
    pub fn open(path: &Path, video: bool, audio: bool) -> Result<FileReader> {
        let g = gst()?;
        let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        if !abs.is_file() {
            bail!("{} does not exist", path.display());
        }
        let mut err = std::ptr::null_mut();
        // SAFETY: valid path string; the URI is freed below.
        let uri = unsafe {
            let p = (g.gst_filename_to_uri)(cstr(&abs.to_string_lossy()).as_ptr(), &mut err);
            if p.is_null() {
                bail!("GStreamer: {}", error_text(g, err));
            }
            let u = text(p).unwrap_or_default();
            (g.g_free)(p.cast());
            u
        };
        // What the file holds. GStreamer locks itself up here now and then, whatever the file:
        // then once more.
        let look = || {
            let uri = uri.clone();
            within(LOOK_LIMIT, "opening the file", move || look_into(g, &uri))
        };
        let Found { has_v, has_a, duration, vcodec, acodec, missing_v, missing_a, error } = look().or_else(|_| look())??;
        if !has_v && !has_a && !(video && missing_v.is_some()) && !(audio && missing_a.is_some()) {
            bail!("{} has nothing GStreamer can decode{}", path.display(), error.map(|e| format!(" ({e})")).unwrap_or_default());
        }
        let mut r = FileReader { g, vpipe: None, apipe: None, video: None, audio: None, duration, first_picture: None, path: path.to_path_buf(), keys: Default::default(), first_sound: None, shift: 0.0 };
        if video && has_v {
            match r.open_video(&uri, vcodec.clone()) {
                Ok(()) => {}
                Err(e) => log::debug!("no pictures from {}: {e:#}", path.display()),
            }
        }
        if audio && has_a {
            match r.open_audio(&uri, acodec.clone()) {
                Ok(()) => {}
                Err(e) => log::debug!("no sound from {}: {e:#}", path.display()),
            }
            // The channels' positions as FFmpeg's decoder gives them (Opus over two channels
            // comes here: Vorbis layouts), when our demuxers read the file and the count agrees.
            if let Some(a) = r.audio.as_mut()
                && let Ok(Some(d)) = crate::demux::any::Demuxer::open(path)
                && let Some(t) = d.tracks().iter().position(|t| matches!(t.kind, TrackKind::Audio { .. }))
                && let Ok(ours) = crate::decode::audio_output_probed(path, t)
                && ours.channels == a.channels
            {
                a.channel_mask = ours.channel_mask;
            }
        }
        if video && r.video.is_none()
            && let Some(codec) = has_v.then_some(vcodec).or(missing_v)
        {
            let e = UndecodableVideo { codec };
            if r.audio.is_none() {
                return Err(anyhow::Error::new(e).context(path.display().to_string()));
            }
            log::warn!("{}: {e}; only its sound can be used", path.display());
        }
        if audio && r.audio.is_none()
            && let Some(codec) = crate::decode::sound_codec(path).or(has_a.then_some(acodec)).or(missing_a)
        {
            let e = UndecodableSound { codec };
            if r.video.is_none() {
                return Err(anyhow::Error::new(e).context(path.display().to_string()));
            }
            log::warn!("{}: {e}; only its pictures can be used", path.display());
        }
        if r.video.is_none() && r.audio.is_none() {
            bail!("{} has nothing GStreamer can decode (a decoder may be missing)", path.display());
        }
        r.find_start(path);
        Ok(r)
    }

    /// Take the start of a stream that doesn't start at 0 off GStreamer's times.
    fn find_start(&mut self, path: &Path) {
        let Some(s) = crate::demux::start::start(path) else { return };
        self.shift = match (&self.first_picture, &self.first_sound, s.video, s.audio) {
            (Some(p), _, Some(v), _) => p.time - v,
            (_, Some(p), _, Some(a)) => p.1 - a,
            _ => return,
        };
        if let Some(p) = &mut self.first_picture {
            p.time -= self.shift;
        }
        if let Some(p) = &mut self.first_sound {
            p.1 -= self.shift;
        }
        let frame = self.video.as_ref().and_then(|v| v.fps).map_or(0.0, |f| f.1 as f64 / f.0 as f64);
        self.duration = [s.video_last.map(|t| t + frame), s.audio_last].into_iter().flatten().reduce(f64::max).or(self.duration);
    }

    fn open_video(&mut self, uri: &str, codec: String) -> Result<()> {
        let g = self.g;
        crate::decode::check_system_has(&codec)?;
        let mut p = Pipe::new(g, uri, PICTURES.0, PICTURES.1)?;
        // SAFETY: the caps belong to the sample being read.
        let first = p.pull(g, |c| unsafe { video_caps(g, c) })?;
        let Some((data, pts, Some((w, h, fps, bt709, full)))) = first else {
            p.close(g);
            bail!("no picture came out");
        };
        let stride = (w + 3) & !3;
        let rows = (h + 1) & !1;
        if data.len() < stride as usize * rows as usize * 3 / 2 {
            p.close(g);
            bail!("a picture of {} bytes for {w}x{h}", data.len());
        }
        self.video = Some(VideoInfo { width: w, height: h, coded_width: w, coded_height: rows, stride, offset_x: 0, offset_y: 0, fps, bt709, full_range: full, codec });
        self.first_picture = Some(Picture { pixels: Pixels::Nv12(data), time: pts.map_or(0.0, |t| t as f64 / 1e9), interlaced: None });
        self.vpipe = Some(p);
        Ok(())
    }

    fn open_audio(&mut self, uri: &str, codec: String) -> Result<()> {
        let g = self.g;
        crate::decode::check_system_has(&codec)?;
        let mut p = Pipe::new(g, uri, SOUND.0, SOUND.1)?;
        // SAFETY: the caps belong to the sample being read.
        let first = p.pull(g, |c| unsafe { sound_caps(g, c) })?;
        let Some((data, pts, Some((rate, ch)))) = first else {
            p.close(g);
            bail!("no sound came out");
        };
        self.audio = Some(AudioInfo { sample_rate: rate, channels: ch, channel_mask: 0, codec, mix: None });
        self.first_sound = Some((floats(&data), pts.map_or(0.0, |t| t as f64 / 1e9)));
        self.apipe = Some(p);
        Ok(())
    }

    pub fn seek(&mut self, secs: f64) -> Result<()> {
        let g = self.g;
        self.first_picture = None;
        self.first_sound = None;
        if self.vpipe.is_some() {
            // GStreamer moves the time of the picture it lands on up to the asked time, and it
            // can land too late: ask for an earlier time, and look.
            let key = self.keys.before(&self.path, secs);
            for earlier in crate::demux::start::EARLIER {
                let from = (key - earlier).max(0.0);
                let at = if from > 0.0 { from + self.shift } else { 0.0 };
                if let Some(p) = &mut self.vpipe {
                    p.seek(g, at)?;
                }
                let p = self.next_picture()?;
                if from == 0.0 || p.as_ref().is_some_and(|p| p.time <= key) {
                    self.first_picture = p;
                    break;
                }
                // Past the end there is nothing to look for.
                if p.is_none() && self.duration.is_some_and(|d| secs >= d) {
                    break;
                }
            }
        }
        let at = if secs > 0.0 { secs + self.shift } else { 0.0 };
        if let Some(p) = &mut self.apipe {
            p.seek(g, at)?;
        }
        Ok(())
    }

    pub fn next_picture(&mut self) -> Result<Option<Picture>> {
        if let Some(p) = self.first_picture.take() {
            return Ok(Some(p));
        }
        let g = self.g;
        let Some(p) = &mut self.vpipe else { return Ok(None) };
        let v = self.video.as_ref().ok_or_else(|| anyhow!("no picture stream"))?;
        let need = v.stride as usize * v.coded_height as usize * 3 / 2;
        match p.pull(g, |_| ())? {
            Some((data, pts, ())) => {
                if data.len() < need {
                    bail!("a picture of {} bytes, {need} expected (the size changed mid-file)", data.len());
                }
                Ok(Some(Picture { pixels: Pixels::Nv12(data), time: pts.map_or(0.0, |t| t as f64 / 1e9) - self.shift, interlaced: None }))
            }
            None => Ok(None),
        }
    }

    pub fn next_sound(&mut self) -> Result<Option<(Vec<f32>, f64)>> {
        if let Some(s) = self.first_sound.take() {
            return Ok(Some(s));
        }
        let g = self.g;
        let Some(p) = &mut self.apipe else { return Ok(None) };
        let shift = self.shift;
        Ok(p.pull(g, |_| ())?.map(|(d, pts, ())| (floats(&d), pts.map_or(0.0, |t| t as f64 / 1e9) - shift)))
    }
}

/// What a [`StreamDec`] decodes.
#[derive(Clone, Copy)]
enum What {
    /// A track of a file [`Demuxer`] reads.
    Track(usize),
    /// The pictures or the MPEG audio of an MPEG stream.
    Pictures,
    Sound,
}

#[allow(clippy::large_enum_variant)] // one per open file
enum Source {
    File(Demuxer),
    /// Cut into pictures where it is a stream of them; the time of the first frame read from
    /// where decoding began, stamped or not.
    Stream(Box<Frames>, Option<Cutter>, Option<f64>),
}

impl Source {
    fn next(&mut self) -> Result<Option<(Packet, u32)>> {
        Ok(match self {
            Source::File(d) => d.next()?,
            // No packet has this time: GStreamer finds it itself. The decoding time is always
            // left to it, the other one where the stream doesn't say it.
            Source::Stream(f, cutter, from) => {
                let next = match cutter {
                    None => f.next()?.map(|(data, t)| (data, Some(t))),
                    Some(c) => loop {
                        if let Some(p) = c.next(false) {
                            break Some(p);
                        }
                        match f.next()? {
                            // (What comes before the first stamp has no time.)
                            Some((data, t)) => {
                                from.get_or_insert(t);
                                c.push(&data, if f.stamped() { t } else { f64::NAN });
                            }
                            None => break c.next(true),
                        }
                    },
                };
                next.map(|(data, t)| (Packet { track: 0, pts: t.filter(|t| !t.is_nan()).map_or(i64::MIN, |t| (t * STREAM_CLOCK as f64).round() as i64), dts: i64::MIN, duration: 0, keyframe: true, data }, 0))
            }
        })
    }

    fn seek(&mut self, secs: f64) -> Result<()> {
        match self {
            Source::File(d) => d.seek(secs),
            Source::Stream(f, cutter, from) => {
                if let Some(c) = cutter {
                    c.clear();
                }
                *from = None;
                f.seek(secs)
            }
        }
    }
}

const STREAM_CLOCK: i64 = 90_000;

/// A packet, the samples to leave out at its end, the part of the edit list it belongs to and
/// whether that part hides it.
type Read = (Packet, u32, (u32, bool));

/// Packets read by our own demuxers (FFmpeg's timing: edit lists, priming, padding) and
/// decoded by GStreamer, one stream per pipeline.
struct StreamDec {
    g: &'static Gst,
    demux: Source,
    what: What,
    track: usize,
    /// The part of the edit list being decoded, the first packet of the next one, and the
    /// times of the packets in this one that are not shown.
    part: Option<u32>,
    next_part: Option<Read>,
    /// What tells the fields of a picture that come apart (H.264): the first one, waiting for
    /// the other, and a packet read already.
    pairs: Option<Pairs>,
    half: Option<Read>,
    read: Option<Read>,
    hidden: Vec<i64>,
    tb: Rational,
    /// Raw PCM is turned into floats here, without GStreamer.
    pcm: Option<Codec>,
    /// AAC is decoded here too (Captare's port of FFmpeg's decoder), without GStreamer.
    own: Option<OwnSound>,
    pipe: Option<Pipe>,
    src: Ptr,
    caps: String,
    convert: String,
    pushed: u64,
    pulled: u64,
    /// How long nothing has come out.
    waited: u64,
    eos: bool,
    /// Decoded data waiting (PCM path).
    pending: std::collections::VecDeque<(Vec<u8>, f64)>,
    /// The decoder element to use instead of decodebin's choice.
    decoder: Option<&'static str>,
    /// FFmpeg's start and end trimming of the sound.
    trim: Option<AudioTrim>,
    samples: Option<PacketSamples>,
    /// Of sound that GStreamer gives a block for every packet of: the times and lengths of the
    /// packets in the decoder.
    each: Option<std::collections::VecDeque<(f64, usize)>>,
    /// For pictures whose times go back.
    forward: Option<Forward>,
    /// The times of the pictures in the decoder, when the file only has those they are stored
    /// at: they come out in this order.
    stored: Option<std::collections::VecDeque<i64>>,
    /// H.264 that goes to the decoder as a stream: see [`as_stream`].
    stream: Option<(usize, Vec<u8>)>,
    /// OpenH264 loses the last picture before a key frame that starts everything anew, when
    /// B-pictures wait there, and shows the key frame twice: each part is decoded by itself.
    parts: bool,
    /// Whether a part was decoded already.
    later: bool,
    /// It gives nothing for a single picture either: the first one of a part, and whether it
    /// was given twice.
    only: Option<Vec<u8>>,
    /// The stream is given as MP4 stores it.
    lengths: bool,
    /// How many packets more than pictures may be inside the decoder. Not every packet is a
    /// picture: in field-coded H.264 each is half of one, so there are ever more.
    room: u64,
    /// What goes in front of the next picture.
    lead: Option<Vec<u8>>,
    /// H.264.
    h264: bool,
    /// From the start and after a seek: waiting for the first packet (`Some(None)`), then the
    /// time of a key frame that isn't an IDR (an open GOP's), pictures before which are left out.
    leading: Option<Option<f64>>,
    /// In an AVI, where that key frame is a picture of its own (I): how many B-pictures follow it
    /// before any other, which are shown before it, and whether more may. Those are left out by
    /// count, as on Windows: the times stored are not those shown.
    lead_count: Option<(usize, bool)>,
    /// Whether the decoder leaves out damaged pictures, and the file's first packet, by its time
    /// and size.
    damaged: std::sync::Arc<std::sync::atomic::AtomicBool>,
    first_packet: Option<(i64, usize)>,
    /// For a GStreamer that loses key frames otherwise.
    from_zero: Option<FromZero>,
    twice: bool,
    /// The file, the last seek (None: from the start) and the decoders made so far, to
    /// make the decoder again when it fails before giving anything.
    path: std::path::PathBuf,
    origin: Option<f64>,
    tries: u32,
}

/// Times a decoder that fails before its first output is made again. NVIDIA's decoders
/// sometimes cannot get their buffers while several decode at once ("Failed to configure
/// the buffer pool"); a new one then works.
const DECODER_TRIES: u32 = 3;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// GStreamer caps for a track's packets, or None when GStreamer is not given this codec
/// (raw PCM is handled here; the rest falls back to GStreamer's own demuxers).
fn packet_caps(t: &Track) -> Option<String> {
    let cd = |name: &str| if t.extradata.is_empty() { String::new() } else { format!(",{name}=(buffer){}", hex(&t.extradata)) };
    Some(match (&t.codec, &t.kind) {
        (Codec::H264, TrackKind::Video { width, height, .. }) => format!("video/x-h264,stream-format=avc,alignment=au,width={width},height={height}{}", cd("codec_data")),
        (Codec::Hevc, TrackKind::Video { width, height, .. }) => format!("video/x-h265,stream-format=hvc1,alignment=au,width={width},height={height}{}", cd("codec_data")),
        (Codec::Vp8, TrackKind::Video { width, height, .. }) => format!("video/x-vp8,width={width},height={height}"),
        (Codec::Vp9, TrackKind::Video { width, height, .. }) => format!("video/x-vp9,width={width},height={height}"),
        (Codec::Av1, TrackKind::Video { width, height, .. }) => format!("video/x-av1,stream-format=obu-stream,alignment=tu,width={width},height={height}{}", cd("codec_data")),
        (_, TrackKind::Audio { sample_rate, channels }) if crate::decode::is_mp2(t) => format!("audio/mpeg,mpegversion=1,layer=2,rate={sample_rate},channels={channels}"),
        (Codec::Mp3, TrackKind::Audio { sample_rate, channels }) => format!("audio/mpeg,mpegversion=1,layer=3,rate={sample_rate},channels={channels}"),
        // Without a stream header opusdec applies no pre-skip: the samples before 0 are
        // dropped here, as FFmpeg does. Over two channels needs the mapping table.
        (Codec::Opus, TrackKind::Audio { channels, .. }) if *channels <= 2 => format!("audio/x-opus,channel-mapping-family=0,rate=48000,channels={channels}"),
        // decoded here, without GStreamer
        (Codec::PcmS16le | Codec::PcmF32le, TrackKind::Audio { .. }) => String::new(),
        _ if OwnSound::takes(t) => String::new(),
        _ => return None,
    })
}

/// Whether OpenH264 is what decodes H.264 here. (GStreamer takes any other one first.)
pub(crate) fn only_openh264(g: &Gst) -> bool {
    const OTHERS: [&str; 14] = ["avdec_h264", "nvh264dec", "nvh264sldec", "nvh264device1dec", "vah264dec", "vah264lpdec", "vaapih264dec", "vaapidecodebin", "v4l2h264dec", "v4l2slh264dec", "qsvh264dec", "msdkh264dec", "omxh264dec", "vulkanh264dec"];
    is_ranked(g, "openh264dec") && !OTHERS.iter().any(|n| is_ranked(g, n))
}

/// Whether a picture of H.264 starts everything anew (an IDR picture); with the size of its
/// units' lengths, where they have those.
fn starts_anew(data: &[u8], lengths: Option<usize>) -> bool {
    let Some(size) = lengths else { return crate::types::annexb_nals(data).iter().any(|n| n.first().is_some_and(|b| b & 31 == 5)) };
    let mut at = 0;
    while let Some(len) = data.get(at..at + size) {
        let len = len.iter().fold(0usize, |l, b| l << 8 | *b as usize);
        if data.get(at + size).is_some_and(|b| b & 31 == 5) {
            return true;
        }
        at += size + len;
    }
    false
}

/// The caps of an H.264 stream that comes in whole pictures, with the profile its parameter sets
/// name, as GStreamer's parser calls it (OpenH264 asks for it).
///
/// The frame rate is `rate` or theirs: FFmpeg's decoder in GStreamer halves the one it finds.
fn h264_caps(sets: &[u8], rate: Option<(u32, u32)>) -> String {
    let profile = crate::types::annexb_nals(sets).into_iter().find(|n| n.len() > 3 && n[0] & 31 == 7).and_then(|sps| {
        let set = |n: u8| sps[2] >> (7 - n) & 1 == 1;
        Some(match sps[1] {
            66 if set(1) => "constrained-baseline",
            66 => "baseline",
            77 => "main",
            88 => "extended",
            100 if set(4) && set(5) => "constrained-high",
            100 if set(4) => "progressive-high",
            100 => "high",
            110 => "high-10",
            122 => "high-4:2:2",
            244 => "high-4:4:4",
            _ => return None,
        })
    });
    let rate = rate.or_else(|| crate::colour::h264_rate(sets));
    format!("video/x-h264,stream-format=byte-stream,alignment=au{}{}", profile.map(|p| format!(",profile={p}")).unwrap_or_default(), rate.map(|(n, d)| format!(",framerate={n}/{d}")).unwrap_or_default())
}

/// [`Frames::stamped_rate`], for a stream that doesn't say its rate.
fn stamped_rate(path: &Path) -> Option<(u32, u32)> {
    #[cfg(feature = "worker")]
    return Frames::stamped_rate(path);
    #[cfg(not(feature = "worker"))]
    {
        let _ = path;
        None
    }
}

impl StreamDec {
    fn new(g: &'static Gst, path: &Path, what: What, convert: String) -> Result<StreamDec> {
        let What::Track(track) = what else {
            let pictures = matches!(what, What::Pictures);
            let (mut cutter, mut stored, mut rate) = (None, None, None);
            let f = if !pictures {
                Frames::open(path)?
            } else if let Some(f) = Frames::open_video(path)? {
                if let Format::Video(codec) = f.format {
                    cutter = (codec == "h264").then(Cutter::default);
                }
                Some(f)
            } else if let Some((f, r)) = Frames::open_avi_video(path)? {
                (stored, rate) = (Some(Default::default()), Some(r));
                Some(f)
            } else {
                Frames::open_flv_video(path)?
            };
            let mut f = f.ok_or_else(|| anyhow!("not an MPEG stream"))?;
            // A bare file's sound is counted from its beginning, without the encoder's padding.
            let mut trim = None;
            if f.alone() && matches!(f.format, Format::Mpeg(_)) {
                if let Some((first, _)) = f.next()?
                    && let Some((rate, channels)) = crate::stream_sound::mp3_header(&first)
                {
                    trim = Some(AudioTrim::new(rate, channels, None, 0, false));
                }
                f.seek(0.0)?;
            }
            let h264 = matches!(f.format, Format::Video("h264"));
            let parts = h264 && only_openh264(g);
            // GStreamer's parser takes the fields of a picture in a stream apart, and NVIDIA's
            // decoder then mixes up the pictures' times; not so when it comes as in an MP4.
            let sets = (h264 && !parts && has_element(g, "h264parse")).then(|| crate::fields::sets_at_start(path, false)).flatten();
            let avcc = sets.filter(|s| crate::fields::may_have_fields(s)).and_then(|s| crate::avc::avcc(&s).ok()).filter(|a| a.first() == Some(&1));
            let lengths = avcc.is_some();
            let caps = match &f.format {
                Format::Video("h264") if let Some(avcc) = &avcc => {
                    crate::decode::check_system_has("h264")?;
                    format!("video/x-h264,stream-format=avc3,alignment=au,codec_data=(buffer){}", hex(avcc))
                }
                Format::Video(codec) => {
                    crate::decode::check_system_has(codec)?;
                    match *codec {
                        // GStreamer's parsers are in a package of their own ("bad") that a
                        // system may lack: without them the decoders are told here what they
                        // say.
                        "h264" if parts || !has_element(g, "h264parse") => h264_caps(&crate::demux::es::video_start(path).map(|s| as_stream(&s.extradata).map_or(s.first, |a| a.1)).unwrap_or_default(), rate),
                        "h264" => "video/x-h264,stream-format=byte-stream".to_string(),
                        "hevc" => "video/x-h265,stream-format=byte-stream".to_string(),
                        c => bail!("{c} is not for GStreamer"),
                    }
                }
                Format::Mpeg(layer) => {
                    crate::decode::check_system_has(&format!("mp{layer}"))?;
                    format!("audio/mpeg,mpegversion=1,layer={layer}")
                }
                f => bail!("{f:?} is not for GStreamer"),
            };
            let mut d = StreamDec {
                g,
                demux: Source::Stream(Box::new(f), cutter, None),
                what,
                track: 0,
                part: None,
                next_part: None,
                pairs: h264.then(|| Pairs::of_stream(path)),
                from_zero: (h264 && !parts && loses_key_frames(g)).then(|| FromZero::new(&crate::fields::sets_at_start(path, false).unwrap_or_default())),
                half: None,
                read: None,
                hidden: Vec::new(),
                tb: Rational::new(1, STREAM_CLOCK),
                pcm: None,
                own: None,
                pipe: None,
                src: std::ptr::null_mut(),
                caps,
                convert,
                pushed: 0,
                pulled: 0,
                waited: 0,
                eos: false,
                pending: Default::default(),
                decoder: parts.then_some("openh264dec"),
                trim,
                forward: None,
                each: None,
                samples: None,
                stored,
                stream: None,
                parts,
                later: false,
                only: None,
                room: 16,
                lead: None,
                h264,
                leading: h264.then_some(None),
                lead_count: None,
                damaged: Default::default(),
                first_packet: None,
                twice: false,
                lengths,
                path: path.to_path_buf(),
                origin: None,
                tries: 1,
            };
            d.restart()?;
            return Ok(d);
        };
        let demux = Demuxer::open_known(path)?;
        let t = demux.tracks().get(track).ok_or_else(|| anyhow!("no track {track}"))?.clone();
        if !matches!(t.codec, Codec::PcmS16le | Codec::PcmF32le) && !OwnSound::takes(&t) {
            crate::decode::check_system_has(t.codec.name())?;
        }
        let mut caps = packet_caps(&t).ok_or_else(|| anyhow!("{:?} is not decoded from packets", t.codec))?;
        // OpenH264 takes nothing else, and without the parser nobody turns it into one.
        let openh264 = t.codec == Codec::H264 && only_openh264(g);
        let stream = if t.codec == Codec::H264 && (openh264 || !has_element(g, "h264parse")) { as_stream(&t.extradata) } else { None };
        let parts = openh264 && stream.is_some();
        if let (Some((_, sets)), TrackKind::Video { width, height, .. }) = (&stream, &t.kind) {
            caps = format!("{},width={width},height={height}", h264_caps(sets, None));
        }
        let pcm = matches!(t.codec, Codec::PcmS16le | Codec::PcmF32le).then_some(t.codec);
        let own = OwnSound::new(&t)?;
        // Decoders whose timing was checked against FFmpeg's are named; others are left to
        // decodebin.
        // At an odd width or height (only VP8, VP9 and AV1 have them) the hardware decoders
        // decodebin prefers go wrong: NVIDIA's gives VP8 no pictures and the last row and
        // column of VP9 and AV1 black. The software decoders here match FFmpeg's pictures.
        let odd = matches!(t.kind, TrackKind::Video { width, height, .. } if width % 2 == 1 || height % 2 == 1);
        let software = |names: &[&'static str]| names.iter().copied().find(|n| has_element(g, n));
        let (decoder, delay) = match t.codec {
            Codec::H264 if parts => (Some("openh264dec"), 0),
            Codec::Vp8 if odd => (software(&["vp8dec"]), 0),
            Codec::Vp9 if odd => (software(&["vp9dec"]), 0),
            Codec::Av1 if odd => (software(&["av1dec", "dav1ddec"]), 0),
            _ => (None, 0),
        };
        let trim = match t.kind {
            TrackKind::Audio { .. } => {
                let (sample_rate, channels) = if own.is_some() { crate::decode::audio_output_probed(path, track).map(|a| (a.sample_rate, a.channels))? } else { crate::decode::audio_output(&t) };
                Some(AudioTrim::new(sample_rate, channels, demux.start_padding(track), delay + crate::decode::first_packets(&t), demux.is_matroska()))
            }
            _ => None,
        };
        let samples = trim.is_some().then(|| PacketSamples::new(&t));
        let forward = if trim.is_none() { demux.stored_pictures(track).and_then(|s| Forward::new(&s)) } else { None };
        // (Blocks of GStreamer's opusdec, one for every packet: libopus here takes it.)
        let each = (t.codec == Codec::Opus && own.is_none()).then(Default::default);
        let mut d = StreamDec {
            g,
            demux: Source::File(demux),
            what,
            track,
            part: None,
            next_part: None,
            pairs: (t.codec == Codec::H264).then(|| Pairs::new(&t.extradata)),
            from_zero: (t.codec == Codec::H264 && !parts && loses_key_frames(g)).then(|| FromZero::new(&t.extradata)),
            half: None,
            read: None,
            hidden: Vec::new(),
            tb: t.time_base,
            pcm,
            own,
            pipe: None,
            src: std::ptr::null_mut(),
            caps,
            convert,
            pushed: 0,
            pulled: 0,
            waited: 0,
            eos: false,
            pending: Default::default(),
            decoder,
            samples,
            trim,
            forward,
            each,
            stored: None,
            stream,
            parts,
            later: false,
            only: None,
            room: 16,
            lead: None,
            h264: t.codec == Codec::H264,
            leading: (t.codec == Codec::H264).then_some(None),
            lead_count: None,
            damaged: Default::default(),
            first_packet: None,
            twice: false,
            lengths: false,
            path: path.to_path_buf(),
            origin: None,
            tries: 1,
        };
        d.restart()?;
        Ok(d)
    }

    /// A picture's own time for the one GStreamer was given, see [`Forward`].
    fn own_time(&self, t: f64) -> f64 {
        let Some(f) = &self.forward else { return t };
        f.back((t / self.tb.as_f64()).round() as i64).map_or(t, |p| self.secs(p))
    }

    /// The time of the first frame read from where decoding began, in a stream.
    fn began(&self) -> Option<f64> {
        if let Source::Stream(_, _, from) = &self.demux { *from } else { None }
    }

    /// Whether this stream is decoded here, without a GStreamer pipeline.
    fn native(&self) -> bool {
        self.pcm.is_some() || self.own.is_some()
    }

    /// A fresh pipeline (at the start and after seeking).
    fn restart(&mut self) -> Result<()> {
        let g = self.g;
        self.close();
        self.pushed = 0;
        self.pulled = 0;
        self.waited = 0;
        self.eos = false;
        self.pending.clear();
        self.next_part = None;
        (self.only, self.twice, self.room) = (None, false, 16);
        self.hidden.clear();
        if let Some(n) = &mut self.from_zero {
            n.restart();
        }
        if let Some(e) = &mut self.each {
            e.clear();
        }
        if let Some(s) = &mut self.stored {
            s.clear();
        }
        if self.native() {
            return Ok(());
        }
        let desc = format!("appsrc name=src format=time ! {} ! {} ! appsink name=sink sync=false max-buffers=8", self.decoder.unwrap_or("decodebin"), self.convert);
        let p = Pipe::launch(g, &desc)?;
        // Where decoding begins with the file's first packet, the pictures before a key frame of
        // an open group are left out by FFmpeg's decoder itself: their times, which GStreamer gives
        // out in order, are then right where the file's are not (one copied from an MPEG stream).
        // (From a key frame further on it leaves out pictures FFmpeg shows; an AVI's stored times
        // are given one a picture.)
        self.damaged.store(false, std::sync::atomic::Ordering::SeqCst);
        if self.h264 && self.stored.is_none() {
            crate::linux::gst::leave_out_damaged(g, p.pipeline, self.damaged.clone());
        }
        // SAFETY: valid pipeline; the caps and element references are released.
        unsafe {
            self.src = (g.gst_bin_get_by_name)(p.pipeline, c"src".as_ptr());
            if self.src.is_null() {
                bail!("GStreamer made no appsrc");
            }
        }
        play(g, p.pipeline)?;
        self.pipe = Some(p);
        Ok(())
    }

    fn secs(&self, ts: i64) -> f64 {
        ts as f64 * self.tb.num as f64 / self.tb.den as f64
    }

    /// The next packet, with both fields of a picture whose fields are stored one by one: the
    /// decoders count every packet as a picture.
    fn next_packet(&mut self) -> Result<Option<Read>> {
        if let Some(p) = self.read.take() {
            return Ok(Some(p));
        }
        loop {
            let Some((pkt, discard)) = self.demux.next()? else { return Ok(self.half.take()) };
            let of = match &self.demux {
                Source::File(d) => d.last_packet(),
                Source::Stream(..) => (0, false),
            };
            let next = (pkt, discard, of);
            let Some(pairs) = self.pairs.as_mut().filter(|_| next.0.track == self.track) else { return Ok(Some(next)) };
            match (pairs.piece(&next.0.data), self.half.take()) {
                (Piece::Second, Some(mut first)) => {
                    first.0.data.extend(next.0.data);
                    first.0.duration += next.0.duration;
                    if self.stored.is_some() {
                        // (FFmpeg gives the picture the place of its last piece then.)
                        first.0.pts = next.0.pts;
                    }
                    return Ok(Some(first));
                }
                (Piece::First, first) => {
                    self.half = Some(next);
                    if first.is_some() {
                        return Ok(first);
                    }
                }
                (_, None) => return Ok(Some(next)),
                (_, first) => {
                    self.read = Some(next);
                    return Ok(first);
                }
            }
        }
    }

    /// Tells GStreamer what the packets are, right before the first one. The decoder may be made
    /// from this alone, on GStreamer's own thread, so `damaged` has to be known by now: told when
    /// the pipeline was made, the decoder sometimes was made before it was.
    fn give_caps(&self) -> Result<()> {
        let g = self.g;
        // SAFETY: valid appsrc, which takes its own reference to the caps.
        unsafe {
            let caps = (g.gst_caps_from_string)(cstr(&self.caps).as_ptr());
            if caps.is_null() {
                bail!("GStreamer did not take the caps {}", self.caps);
            }
            (g.gst_app_src_set_caps)(self.src, caps);
            (g.gst_mini_object_unref)(caps);
        }
        Ok(())
    }

    /// Tells the decoder that nothing more comes.
    fn end_stream(&mut self) {
        if self.src.is_null() {
            return;
        }
        if self.pushed == 0
            && let Err(e) = self.give_caps()
        {
            log::debug!("{e:#}");
        }
        let g = self.g;
        // SAFETY: valid appsrc; a new buffer handed over to it.
        unsafe {
            if let Some(data) = self.only.take().filter(|_| self.pushed == 1) {
                let buf = new_buffer(g, &data, None, None, None, true);
                self.twice = !buf.is_null() && (g.gst_app_src_push_buffer)(self.src, buf) == 0;
            }
            (g.gst_app_src_end_of_stream)(self.src);
        }
    }

    /// Hand the decoder the next packet of this track; false at the end.
    fn feed(&mut self) -> Result<bool> {
        let g = self.g;
        loop {
            let next = match self.next_part.take() {
                Some(p) => Some(p),
                None => self.next_packet()?,
            };
            let Some((mut pkt, discard, of)) = next else {
                if !self.eos {
                    self.eos = true;
                    self.end_stream();
                }
                return Ok(false);
            };
            if pkt.track != self.track {
                continue;
            }
            if self.trim.is_none() && matches!(self.demux, Source::File(_)) {
                let (part, hidden) = of;
                if *self.part.get_or_insert(part) != part {
                    // What the decoder still holds first.
                    self.part = Some(part);
                    self.next_part = Some((pkt, discard, of));
                    self.eos = true;
                    self.end_stream();
                    return Ok(false);
                }
                if let Some(f) = &self.forward {
                    pkt.pts = f.give(pkt.dts, pkt.pts);
                }
                if hidden {
                    self.hidden.push(pkt.pts);
                }
            }
            if self.parts && self.pushed > 0 && starts_anew(&pkt.data, self.stream.as_ref().map(|s| s.0)) {
                // What the decoder still holds first.
                self.next_part = Some((pkt, discard, of));
                self.eos = true;
                self.later = true;
                self.end_stream();
                return Ok(false);
            }
            if let (Some(trim), Source::File(_)) = (&mut self.trim, &self.demux) {
                let (time, samples) = (pkt.pts as f64 * self.tb.as_f64(), self.samples.as_mut().map_or(0, |s| s.of(&pkt)));
                trim.on_packet(time, samples, discard);
                if self.pcm.is_some() {
                    trim.follow(time, samples as usize, self.tb.as_f64());
                }
                if let Some(each) = &mut self.each {
                    each.push_back((time, samples as usize));
                }
            }
            if let (Some(trim), Source::Stream(f, ..)) = (&mut self.trim, &self.demux) {
                let time = pkt.pts as f64 * self.tb.num as f64 / self.tb.den as f64;
                let (samples, over) = f.samples(&pkt.data, time);
                trim.on_packet(time, samples, over);
            }
            if self.own.is_some() {
                let t = self.secs(pkt.pts);
                let s = self.own.as_mut().map_or(Ok(Vec::new()), |d| d.decode(&pkt.data))?;
                if !s.is_empty() {
                    if let (Some(trim), Some(own), Source::File(_)) = (&mut self.trim, &self.own, &self.demux) {
                        trim.follow(pkt.pts as f64 * self.tb.as_f64(), s.len() / own.channels().max(1), self.tb.as_f64());
                    }
                    self.pending.push_back((s.iter().flat_map(|x| x.to_le_bytes()).collect(), t));
                }
                return Ok(true);
            }
            if let Some(codec) = self.pcm {
                let f: Vec<u8> = if codec == Codec::PcmS16le {
                    pkt.data.as_chunks::<2>().0.iter().flat_map(|c| (i16::from_le_bytes(*c) as f32 / 32768.0).to_le_bytes()).collect()
                } else {
                    pkt.data.clone()
                };
                let t = self.secs(pkt.pts);
                self.pending.push_back((f, t));
                return Ok(true);
            }
            let size = self.stream.as_ref().map_or(4, |s| s.0);
            if let Some(None) = self.leading {
                // FFmpeg's decoder leaves out the pictures that come before such a key frame and
                // need the one before it; NVIDIA's decoder shows them made up.
                let nals = crate::colour::packet_nals(&pkt.data, size);
                let idr = nals.iter().any(|n| n.first().is_some_and(|b| b & 0x1F == 5));
                self.leading = (pkt.keyframe && !idr).then(|| Some(self.secs(pkt.pts)));
                let intra = nals.iter().find(|n| n.first().is_some_and(|b| b & 0x1F == 1)).is_some_and(|n| crate::avc::i_slice(n));
                self.lead_count = (self.stored.is_some() && pkt.keyframe && !idr && intra).then_some((0, true));
            } else if let Some((n, more @ true)) = &mut self.lead_count {
                let first = crate::colour::packet_nals(&pkt.data, size).into_iter().find(|n| n.first().is_some_and(|b| matches!(b & 0x1F, 1 | 5)));
                if first.is_some_and(crate::avc::b_slice) {
                    *n += 1;
                } else {
                    *more = false;
                }
            }
            if self.pushed == 0 {
                let at = (pkt.pts, pkt.data.len());
                let start = *self.first_packet.get_or_insert(at) == at;
                self.damaged.store(start, std::sync::atomic::Ordering::SeqCst);
                self.give_caps()?;
            }
            if let Some(n) = &mut self.from_zero {
                n.picture(&mut pkt.data);
            }
            let (mut pts, mut dts) = (pkt.pts, pkt.dts);
            if let Some(s) = &mut self.stored {
                s.push_back(pts);
                (pts, dts) = (i64::MIN, pts);
            }
            let lead = self.lead.take();
            let ns = |ts: i64| -> Option<u64> {
                let s = self.secs(ts);
                // GStreamer times cannot be negative: everything is moved later by a fixed
                // offset and moved back when it comes out.
                (s + OFFSET >= 0.0).then_some(((s + OFFSET) * 1e9).round() as u64)
            };
            let dur = (pkt.duration > 0).then(|| (self.secs(pkt.duration) * 1e9).round() as u64);
            let data = match &self.stream {
                Some((size, sets)) => &packet_as_stream(&pkt.data, *size, sets, pkt.keyframe),
                None => &pkt.data,
            };
            let with;
            let data = match lead.map(|sets| [&sets[..], data].concat()) {
                Some(d) => {
                    with = d;
                    &with
                }
                None => data,
            };
            let with_lengths;
            let data = if self.lengths {
                with_lengths = crate::types::annexb_to_lengths(data);
                &with_lengths
            } else {
                data
            };
            let first = (self.parts && self.pushed == 0).then(|| data.to_vec());
            // SAFETY: a new buffer handed over to the appsrc.
            unsafe {
                let buf = new_buffer(g, data, ns(pts), ns(dts), dur, pkt.keyframe);
                if buf.is_null() || (g.gst_app_src_push_buffer)(self.src, buf) != 0 {
                    bail!("{}", bus_error(g, self.pipe.as_ref().map_or(std::ptr::null_mut(), |p| p.pipeline), 0).unwrap_or_else(|| "the decoder refused a packet".into()));
                }
            }
            self.only = first.or(self.only.take());
            self.pushed += 1;
            return Ok(true);
        }
    }

    /// The next decoded block and its time in seconds (FFmpeg's), with the caps read by
    /// `caps` on it.
    #[allow(clippy::type_complexity)]
    fn next<T>(&mut self, mut caps: impl FnMut(Ptr) -> T) -> Result<Option<(Vec<u8>, f64, Option<T>)>> {
        loop {
            match self.next_once(&mut caps) {
                // Nothing came out of this decoder yet: a new one from the same place gives
                // the same output.
                Err(e) if !self.native() && self.pulled == 0 && !self.later && self.tries < DECODER_TRIES => {
                    log::debug!("{}: the decoder failed ({e:#}); making it again", self.path.display());
                    let (mut tries, origin) = (self.tries, self.origin);
                    *self = loop {
                        std::thread::sleep(std::time::Duration::from_millis(50 * tries as u64));
                        tries += 1;
                        let made = StreamDec::new(self.g, &self.path, self.what, self.convert.clone()).and_then(|mut d| {
                            if let Some(s) = origin {
                                d.seek(s)?;
                            }
                            Ok(d)
                        });
                        match made {
                            Ok(mut d) => {
                                d.tries = tries;
                                break d;
                            }
                            Err(e) if tries >= DECODER_TRIES => return Err(e),
                            Err(_) => {}
                        }
                    };
                }
                r => return r,
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn next_once<T>(&mut self, mut caps: impl FnMut(Ptr) -> T) -> Result<Option<(Vec<u8>, f64, Option<T>)>> {
        if self.native() {
            loop {
                if let Some((d, t)) = self.pending.pop_front() {
                    return Ok(Some((d, t, None)));
                }
                if !self.feed()? {
                    return Ok(None);
                }
            }
        }
        let g = self.g;
        loop {
            // Keep a few packets inside the decoder (B-frames, threads); wait once full.
            let full = self.eos || self.pushed.saturating_sub(self.pulled) >= self.room;
            let wait = match self.demux {
                _ if !full => 0,
                // A piece of a stream may be half a picture, or several.
                Source::Stream(..) if !self.eos => SECOND / 50,
                // It may need more (below), and one that can't do anything with a damaged file
                // only says so at the end.
                _ if !self.eos && self.waited < PULL_TIMEOUT => SECOND / 50,
                _ => PULL_TIMEOUT,
            };
            let pipe = self.pipe.as_mut().ok_or_else(|| anyhow!("no decoder"))?;
            match pipe.pull_within(g, wait, &mut caps)? {
                Some(Some((d, pts, c))) => {
                    self.pulled += 1;
                    self.waited = 0;
                    if self.twice && self.pulled > 1 {
                        continue;
                    }
                    let t = match self.stored.as_mut().and_then(|s| s.pop_front()) {
                        Some(t) => self.secs(t),
                        None => pts.map_or(0.0, |p| p as f64 / 1e9 - OFFSET),
                    };
                    // (They come out first, being shown first.)
                    if let Some((n, _)) = &mut self.lead_count {
                        if *n > 0 {
                            *n -= 1;
                            continue;
                        }
                        (self.lead_count, self.leading) = (None, None);
                    }
                    // An H.264 picture of a stream shown before the first one with a time has none
                    // (GStreamer counts from 0): the reader works it out from that one, as FFmpeg
                    // does. (Those before a key frame that needs the one before it are left out.)
                    if self.h264 && self.stored.is_none() && matches!(self.demux, Source::Stream(..)) && t < -OFFSET / 2.0 {
                        // (A first packet with no time leaves none out.)
                        if matches!(self.leading, Some(Some(k)) if k > -OFFSET) {
                            continue;
                        }
                        return Ok(Some((d, f64::NAN, Some(c))));
                    }
                    if self.hidden.iter().any(|h| (self.secs(*h) - t).abs() < 1e-6) {
                        continue;
                    }
                    if let Some(Some(k)) = self.leading {
                        if t < k - 1e-6 {
                            continue;
                        }
                        self.leading = None;
                    }
                    if let (Some(trim), Some((time, samples))) = (&mut self.trim, self.each.as_mut().and_then(|e| e.pop_front())) {
                        trim.follow(time, samples, self.tb.as_f64());
                    }
                    return Ok(Some((d, self.own_time(t), Some(c))));
                }
                Some(None) if self.next_part.is_some() => {
                    let next = self.next_part.take();
                    self.restart()?;
                    self.next_part = next;
                }
                Some(None) => return Ok(None),
                None => {
                    self.waited += wait;
                    if full && !self.eos && matches!(self.demux, Source::File(..)) {
                        // SAFETY: valid appsrc.
                        if unsafe { (g.gst_app_src_get_current_level_bytes)(self.src) } > 0 {
                            continue;
                        }
                        // It took everything and gave nothing: it needs more.
                        self.room += 16;
                    }
                    if !self.eos {
                        self.feed()?;
                    }
                }
            }
        }
    }

    fn seek(&mut self, secs: f64) -> Result<()> {
        match &mut self.demux {
            Source::File(d) if secs <= 0.0 && self.trim.is_some() => d.rewind()?,
            // (Pictures.)
            Source::File(d) if self.trim.is_none() => d.seek_shown(secs, self.track)?,
            d => d.seek(secs)?,
        }
        if let Some(s) = &mut self.samples {
            s.reset();
        }
        // Some files have their parameter sets only at the very beginning.
        self.lead = match &self.demux {
            Source::Stream(f, ..) if secs > 0.0 && matches!(f.format, Format::Video("h264" | "hevc")) => crate::fields::sets_at_start(&self.path, matches!(f.format, Format::Video("hevc"))),
            _ => None,
        };
        self.origin = Some(secs);
        self.leading = self.h264.then_some(None);
        self.lead_count = None;
        (self.half, self.read) = (None, None);
        if let Some(p) = &mut self.pairs {
            p.clear();
        }
        self.tries = 1;
        self.later = false;
        self.part = None;
        if let Some(t) = &mut self.trim {
            t.restart(secs <= 0.0);
        }
        if let Some(d) = &mut self.own {
            d.flush();
        }
        self.restart()
    }

    fn close(&mut self) {
        let g = self.g;
        // SAFETY: the appsrc reference was taken in restart.
        unsafe {
            if !self.src.is_null() {
                (g.gst_object_unref)(self.src);
                self.src = std::ptr::null_mut();
            }
        }
        if let Some(mut p) = self.pipe.take() {
            p.close(g);
        }
    }
}

impl Drop for StreamDec {
    fn drop(&mut self) {
        self.close();
    }
}

/// Added to every time handed to GStreamer (which has no negative times), taken off again.
const OFFSET: f64 = 1000.0;

/// MP4/MOV/MKV/WebM files: our demuxers, GStreamer's decoders.
struct PacketReader {
    vdec: Option<StreamDec>,
    /// Pictures by our own decoders, where GStreamer has none.
    #[cfg(feature = "worker")]
    soft: Option<crate::soft::SoftPictures>,
    adec: Option<StreamDec>,
    video: Option<VideoInfo>,
    audio: Option<AudioInfo>,
    duration: Option<f64>,
    first_picture: Option<Picture>,
    /// Pictures decoded and not given yet, and the time of the last one given.
    waiting: Waiting,
}

/// Pictures with no time (NaN) wait for the next one with a time, and take the times before it,
/// one picture apart.
#[derive(Default)]
struct Waiting {
    list: std::collections::VecDeque<(Vec<u8>, f64)>,
    last: Option<f64>,
}

/// The most pictures that wait for one with a time. H.264 moves no picture further than this.
const UNTIMED: usize = 16;

impl Waiting {
    /// `began`: the time of the stream where decoding began.
    fn push(&mut self, data: Vec<u8>, time: f64, frame: f64, began: Option<f64>) {
        if !time.is_nan() {
            self.list.iter_mut().rev().filter(|p| p.1.is_nan()).zip(1..).for_each(|(p, n)| p.1 = time - n as f64 * frame);
        }
        self.list.push_back((data, time));
        if self.list.iter().filter(|p| p.1.is_nan()).count() > UNTIMED {
            self.settle(frame, began);
        }
    }

    /// Nothing will tell the times any more: on from the last one given, or from where decoding
    /// began.
    fn settle(&mut self, frame: f64, began: Option<f64>) {
        let mut at = self.last.map(|l| l + frame).or(began).unwrap_or(0.0);
        for p in &mut self.list {
            if p.1.is_nan() {
                p.1 = at;
            }
            at = p.1 + frame;
        }
    }

    /// The next picture whose time is known.
    fn pop(&mut self) -> Option<(Vec<u8>, f64)> {
        if self.list.front().is_none_or(|p| p.1.is_nan()) {
            return None;
        }
        let p = self.list.pop_front()?;
        self.last = Some(p.1);
        Some(p)
    }

    fn clear(&mut self) {
        self.list.clear();
        self.last = None;
    }
}

impl PacketReader {
    fn open(g: &'static Gst, path: &Path, video: bool, audio: bool) -> Result<Option<PacketReader>> {
        let Some(d) = Demuxer::open(path)? else { return Ok(None) };
        let tracks = d.tracks().to_vec();
        let duration = d.duration();
        drop(d);
        let vt = tracks.iter().position(|t| t.is_video());
        let at = tracks.iter().position(|t| matches!(t.kind, TrackKind::Audio { .. }));
        // Deeper pictures than the 8-bit 4:2:0 asked of GStreamer are decoded here in any case, as
        // are MPEG-1 and MPEG-2.
        #[cfg(feature = "worker")]
        let ours = video && crate::soft::deeper_file(path);
        #[cfg(not(feature = "worker"))]
        let ours = false;
        // Every stream asked for must be decodable from packets, else GStreamer reads it all.
        if (video && !ours && vt.is_some_and(|t| packet_caps(&tracks[t]).is_none())) || (audio && at.is_some_and(|t| packet_caps(&tracks[t]).is_none())) {
            return Ok(None);
        }
        let mut r = PacketReader {
            vdec: None,
            #[cfg(feature = "worker")]
            soft: None,
            adec: None,
            video: None,
            audio: None,
            duration,
            first_picture: None,
            waiting: Waiting::default(),
        };
        if video && let Some(t) = vt {
            let rate = if let TrackKind::Video { frame_rate, .. } = tracks[t].kind { frame_rate } else { None };
            let by_system = if ours { Err(anyhow!("always decoded here")) } else { r.open_video(g, path, What::Track(t), rate, tracks[t].codec.name()) };
            if let Err(e) = by_system {
                r.open_soft(path, e)?;
            }
        }
        if audio && let Some(t) = at {
            // The rate and channel count FFmpeg's decoder gives (the track's own, but for SBR
            // and parametric stereo, found in the first packet when only the stream says so).
            let info = crate::decode::audio_output_probed(path, t)?;
            let channels = info.channels;
            r.adec = Some(StreamDec::new(g, path, What::Track(t), format!("audioconvert ! audio/x-raw,format=F32LE,layout=interleaved{}", if channels > 0 { format!(",channels={channels}") } else { String::new() }))?);
            r.audio = Some(info);
        }
        Ok(Some(r))
    }

    /// An MPEG transport or program stream. `None` for other files, and where GStreamer has to
    /// read the sound itself.
    fn open_stream(g: &'static Gst, path: &Path, video: bool, audio: bool) -> Result<Option<PacketReader>> {
        let mut r = PacketReader {
            vdec: None,
            #[cfg(feature = "worker")]
            soft: None,
            adec: None,
            video: None,
            audio: None,
            duration: None,
            first_picture: None,
            waiting: Waiting::default(),
        };
        if audio {
            match Frames::open(path)?.map(|f| (f.format, f.duration)) {
                Some((Format::Mpeg(layer), duration)) => {
                    let mut d = StreamDec::new(g, path, What::Sound, SOUND.1.into())?;
                    // SAFETY: the caps belong to the sample being read.
                    let Some((_, _, Some((sample_rate, channels)))) = d.next(|c| unsafe { sound_caps(g, c) })?.map(|(a, b, c)| (a, b, c.flatten())) else { bail!("no sound came out") };
                    d.seek(0.0)?;
                    r.audio = Some(AudioInfo { sample_rate, channels, channel_mask: 0, codec: format!("mp{layer}"), mix: None });
                    r.adec = Some(d);
                    r.duration = duration;
                }
                _ => return Ok(None),
            }
        }
        if video {
            let (f, rate) = match Frames::open_video(path)? {
                Some(f) => (f, None),
                None => match Frames::open_avi_video(path)? {
                    Some((f, r)) => (f, Some(Rational::new(r.0 as i64, r.1 as i64))),
                    None => match Frames::open_flv_video(path)? {
                        Some(f) => (f, None),
                        None => return Ok(None),
                    },
                },
            };
            let Format::Video(codec) = f.format else { return Ok(None) };
            let rate = rate.or_else(|| (codec == "h264").then(|| crate::demux::es::video_start(path).and_then(|s| crate::colour::h264_rate(&s.first).or_else(|| crate::colour::h264_rate(&s.extradata))).or_else(|| stamped_rate(path))).flatten().map(|(n, d)| Rational::new(n as i64, d as i64)));
            let ours = cfg!(feature = "worker") && matches!(codec, "mpeg1video" | "mpeg2video" | "mpeg4");
            let by_system = if ours { Err(anyhow!("always decoded here")) } else { r.open_video(g, path, What::Pictures, rate, codec) };
            if let Err(e) = by_system
                && let Err(e) = r.open_soft(path, e)
            {
                log::debug!("{}: {e:#}", path.display());
                return Err(anyhow::Error::new(UndecodableVideo { codec: codec.into() }).context(path.display().to_string()));
            }
            let frame = r.video.as_ref().map_or(0.0, |v| v.frame());
            r.duration = f.duration.map(|d| d + frame);
        }
        Ok(Some(r))
    }

    /// The pictures by our own decoders, GStreamer's having failed with `e`.
    fn open_soft(&mut self, path: &Path, e: anyhow::Error) -> Result<()> {
        #[cfg(feature = "worker")]
        if let Some(p) = crate::soft::SoftPictures::open(path)? {
            log::debug!("{}: {} is not decoded by GStreamer here ({e:#})", path.display(), p.info.codec);
            self.first_picture = None;
            self.video = Some(p.info.clone());
            self.soft = Some(p);
            return Ok(());
        }
        let _ = path;
        Err(e)
    }

    /// The pictures by GStreamer, read up to the first one shown.
    fn open_video(&mut self, g: &'static Gst, path: &Path, what: What, rate: Option<Rational>, codec: &str) -> Result<()> {
        let mut d = StreamDec::new(g, path, what, PICTURES.1.into())?;
        self.waiting.clear();
        // SAFETY: the caps belong to the sample being read.
        loop {
            let first = self.waiting.last.is_none();
            let (data, time) = match self.waiting.pop() {
                Some(p) => p,
                None => {
                    let Some((data, time, c)) = d.next(|c| unsafe { video_caps(g, c) })? else {
                        let frame = self.video.as_ref().map_or(0.0, |v| v.frame());
                        self.waiting.settle(frame, d.began());
                        if self.waiting.list.is_empty() {
                            break;
                        }
                        continue;
                    };
                    self.note_format(c, rate, codec)?;
                    let frame = self.video.as_ref().map_or(0.0, |v| v.frame());
                    self.waiting.push(data, time, frame, d.began());
                    continue;
                }
            };
            // Pictures with no time of their own before the first: the file begins with them,
            // unless sound says when it does (as FFmpeg has it).
            if time < -1e-6
                && first
                && let Source::Stream(f, ..) = &mut d.demux
                && f.begin_before(path, -time)
            {
                d.seek(0.0)?;
                self.waiting.clear();
                continue;
            }
            let need = self.video.as_ref().map_or(0, |v| v.stride as usize * v.coded_height as usize * 3 / 2);
            if data.len() < need {
                bail!("a picture of {} bytes, {need} expected", data.len());
            }
            // Pictures before the start (an edit list cutting into a GOP) are not shown.
            if time >= -1e-6 {
                self.first_picture = Some(Picture { pixels: Pixels::Nv12(data), time: time.max(0.0), interlaced: None });
                break;
            }
        }
        if self.video.is_none() {
            bail!("no picture came out");
        }
        self.vdec = Some(d);
        Ok(())
    }

    /// The format of the pictures, from the caps `c` of the first.
    fn note_format(&mut self, c: Option<Option<PictureFormat>>, rate: Option<Rational>, codec: &str) -> Result<()> {
        if self.video.is_some() {
            return Ok(());
        }
        let Some(Some((w, h, fps, bt709, full))) = c else { bail!("no picture format") };
        let rate = rate.map(|f| (f.num as u32, f.den as u32));
        // FFmpeg's decoder in GStreamer says half the rate of pictures stored field by field.
        let halved = codec == "h264" && fps.zip(rate).is_some_and(|(f, r)| f.0 as u64 * r.1 as u64 * 2 == r.0 as u64 * f.1 as u64);
        let fps = if halved { rate } else { fps.or(rate) };
        let (stride, rows) = ((w + 3) & !3, (h + 1) & !1);
        self.video = Some(VideoInfo { width: w, height: h, coded_width: w, coded_height: rows, stride, offset_x: 0, offset_y: 0, fps, bt709, full_range: full, codec: codec.to_string() });
        Ok(())
    }

    fn next_picture(&mut self) -> Result<Option<Picture>> {
        if let Some(p) = self.first_picture.take() {
            return Ok(Some(p));
        }
        #[cfg(feature = "worker")]
        if let Some(p) = &mut self.soft {
            let pic = p.next()?;
            if self.video.as_ref() != Some(&p.info) {
                self.video = Some(p.info.clone());
            }
            return Ok(pic);
        }
        let Some(d) = &mut self.vdec else { return Ok(None) };
        let need = self.video.as_ref().map_or(0, |v| v.stride as usize * v.coded_height as usize * 3 / 2);
        let frame = self.video.as_ref().map_or(0.0, |v| v.frame());
        loop {
            let (data, time) = match self.waiting.pop() {
                Some(p) => p,
                None => {
                    match d.next(|_| ())? {
                        Some((data, time, _)) => self.waiting.push(data, time, frame, d.began()),
                        None if self.waiting.list.is_empty() => return Ok(None),
                        None => self.waiting.settle(frame, d.began()),
                    }
                    continue;
                }
            };
            if time < -1e-6 {
                continue;
            }
            if data.len() < need {
                bail!("a picture of {} bytes, {need} expected (the size changed mid-file)", data.len());
            }
            return Ok(Some(Picture { pixels: Pixels::Nv12(data), time: time.max(0.0), interlaced: None }));
        }
    }

    fn next_sound(&mut self) -> Result<Option<(Vec<f32>, f64)>> {
        let Some(d) = &mut self.adec else { return Ok(None) };
        loop {
            let Some((data, time, _)) = d.next(|_| ())? else { return Ok(None) };
            if let (Some(own), Some(info)) = (&d.own, &mut self.audio)
                && own.update(info)
                && let Some(trim) = &mut d.trim
            {
                trim.reformat(info.sample_rate, info.channels);
            }
            let Some(trim) = d.trim.as_mut() else { return Ok(Some((floats(&data), time))) };
            match trim.apply(floats(&data)) {
                Some(block) => return Ok(Some(block)),
                None if trim.done() => return Ok(None),
                None => {}
            }
        }
    }

    fn seek(&mut self, secs: f64) -> Result<()> {
        self.first_picture = None;
        self.waiting.clear();
        #[cfg(feature = "worker")]
        if let Some(p) = &mut self.soft {
            p.seek(secs)?;
        }
        if let Some(d) = &mut self.vdec {
            d.seek(secs)?;
        }
        if let Some(d) = &mut self.adec {
            d.seek(secs)?;
        }
        Ok(())
    }
}

#[allow(clippy::large_enum_variant)] // one per open file
enum Inner {
    Packets(PacketReader),
    File(FileReader),
    /// Only [`Reader::sound`].
    Nothing,
}

/// Decodes a file with GStreamer: MP4/MOV/MKV/WebM through our own demuxers (FFmpeg's
/// timing), anything else through GStreamer's.
pub struct Reader {
    inner: Inner,
    /// Sound by our own decoders from the containers GStreamer reads.
    sound: Option<OurSound>,
    pub video: Option<VideoInfo>,
    pub audio: Option<AudioInfo>,
    pub duration: Option<f64>,
}

// SAFETY: as FileReader; used from one thread at a time.
unsafe impl Send for Reader {}

/// Sound by our own decoders beside pictures GStreamer reads, or the other way round (`File`).
#[allow(clippy::large_enum_variant)] // one per open file
enum OurSound {
    Stream(StreamSound),
    Packets(Box<PacketReader>),
    File(Box<FileReader>),
}

impl OurSound {
    /// `None` when GStreamer is to read the sound too.
    fn open(g: &'static Gst, path: &Path) -> Result<Option<OurSound>> {
        if let Some(s) = StreamSound::open(path)? {
            return Ok(Some(OurSound::Stream(s)));
        }
        // AC-3 beside video only GStreamer reads (MPEG-4 in an MP4 file): it may have no
        // decoder for it.
        let ac3 = Demuxer::open(path)?.is_some_and(|d| d.tracks().iter().find(|t| t.is_audio()).is_some_and(crate::decode::is_ac3));
        Ok(if ac3 { PacketReader::open(g, path, false, true)?.map(|r| OurSound::Packets(Box::new(r))) } else { None })
    }

    fn info(&self) -> Option<&AudioInfo> {
        match self {
            OurSound::Stream(s) => Some(&s.info),
            OurSound::Packets(r) => r.audio.as_ref(),
            OurSound::File(r) => r.audio.as_ref(),
        }
    }

    fn duration(&self) -> Option<f64> {
        match self {
            OurSound::Stream(s) => s.duration,
            OurSound::Packets(r) => r.duration,
            OurSound::File(r) => r.duration,
        }
    }

    /// The length of the file, which its reader says is `file`.
    fn duration_of(&self, file: Option<f64>) -> Option<f64> {
        match self {
            OurSound::Stream(s) => s.duration_of(file),
            _ => file.or(self.duration()),
        }
    }

    fn next(&mut self) -> Result<Option<(Vec<f32>, f64)>> {
        match self {
            OurSound::Stream(s) => s.next(),
            OurSound::Packets(r) => r.next_sound(),
            OurSound::File(r) => r.next_sound(),
        }
    }

    fn seek(&mut self, secs: f64) -> Result<()> {
        match self {
            OurSound::Stream(s) => s.seek(secs),
            OurSound::Packets(r) => r.seek(secs),
            OurSound::File(r) => r.seek(secs),
        }
    }
}

impl Reader {
    pub fn open(path: &Path, video: bool, audio: bool) -> Result<Reader> {
        let g = gst()?;
        if !path.is_file() {
            bail!("{} does not exist", path.display());
        }
        match PacketReader::open(g, path, video, audio) {
            Ok(Some(r)) if r.video.is_some() || r.audio.is_some() => {
                if video && r.video.is_none() && let Some(codec) = crate::decode::video_codec(path) {
                    log::warn!("{}: {}; only its sound can be used", path.display(), UndecodableVideo { codec });
                }
                return Ok(Reader { video: r.video.clone(), audio: r.audio.clone(), duration: r.duration, inner: Inner::Packets(r), sound: None });
            }
            Ok(_) => {}
            Err(e) => log::debug!("{}: decoding from packets failed ({e:#}); letting GStreamer read the file", path.display()),
        }
        let sound = if audio {
            OurSound::open(g, path).unwrap_or_else(|e| {
                log::debug!("{}: {e:#}; GStreamer reads the sound", path.display());
                None
            })
        } else {
            None
        };
        match PacketReader::open_stream(g, path, video, audio && sound.is_none()) {
            Ok(Some(mut r)) => {
                let audio = sound.as_ref().and_then(|s| s.info().cloned()).or(r.audio.take());
                let duration = r.duration.or(sound.as_ref().and_then(|s| s.duration()));
                return Ok(Reader { video: r.video.clone(), audio, duration, inner: Inner::Packets(r), sound });
            }
            Ok(None) => {}
            Err(e) if e.is::<UndecodableVideo>() && sound.is_none() => return Err(e),
            Err(e) => log::debug!("{}: {e:#}; letting GStreamer read the file", path.display()),
        }
        // Only the sound needs GStreamer to read the file (DTS): the pictures are
        // still decoded from our packets, by our decoders where GStreamer has none.
        if video && audio
            && let Some(r) = [PacketReader::open, PacketReader::open_stream].into_iter().find_map(|open| open(g, path, true, false).ok().flatten().filter(|r| r.video.is_some()))
        {
            let sound = sound.or_else(|| match FileReader::open(path, false, true) {
                Ok(f) => Some(OurSound::File(Box::new(f))),
                Err(e) => {
                    log::warn!("{}: {e:#}; only its pictures can be used", path.display());
                    None
                }
            });
            let duration = r.duration.or(sound.as_ref().and_then(|s| s.duration()));
            return Ok(Reader { video: r.video.clone(), audio: sound.as_ref().and_then(|s| s.info().cloned()), duration, inner: Inner::Packets(r), sound });
        }
        let r = match FileReader::open(path, video, audio && sound.is_none()) {
            Ok(r) => {
                if let Some(s) = sound {
                    return Ok(Reader { video: r.video.clone(), audio: s.info().cloned(), duration: s.duration_of(r.duration), inner: if video { Inner::File(r) } else { Inner::Nothing }, sound: Some(s) });
                }
                r
            }
            Err(e) if let Some(s) = sound => {
                if let Some(e) = e.downcast_ref::<UndecodableVideo>() {
                    log::warn!("{}: {e}; only its sound can be used", path.display());
                }
                return Ok(Reader { video: None, audio: s.info().cloned(), duration: s.duration(), inner: Inner::Nothing, sound: Some(s) });
            }
            // Our demuxers know the video GStreamer says nothing of.
            Err(e) if video && !e.is::<UndecodableVideo>() => {
                return Err(match crate::decode::video_codec(path) {
                    Some(codec) => e.context(UndecodableVideo { codec }).context(path.display().to_string()),
                    None => e,
                });
            }
            Err(e) if audio && !e.is::<UndecodableVideo>() && !e.is::<UndecodableSound>() => {
                return Err(match crate::decode::sound_codec(path) {
                    Some(codec) => e.context(UndecodableSound { codec }).context(path.display().to_string()),
                    None => e,
                });
            }
            Err(e) => return Err(e),
        };
        Ok(Reader { video: r.video.clone(), audio: r.audio.clone(), duration: r.duration, inner: Inner::File(r), sound: None })
    }

    /// No pictures of this file are used: its sound then starts after a seek where FFmpeg's
    /// does without them.
    pub fn no_pictures(&mut self) {
        let sound = match (&mut self.sound, &mut self.inner) {
            (Some(OurSound::Packets(r)), _) => &mut r.adec,
            (_, Inner::Packets(r)) => &mut r.adec,
            _ => return,
        };
        if let Some(StreamDec { demux: Source::File(d), .. }) = sound {
            d.no_pictures();
        }
    }

    pub fn seek(&mut self, secs: f64) -> Result<()> {
        if let Some(s) = &mut self.sound {
            s.seek(secs)?;
        }
        match &mut self.inner {
            Inner::Nothing => Ok(()),
            Inner::Packets(r) => r.seek(secs),
            Inner::File(r) => r.seek(secs),
        }
    }

    pub fn next_picture(&mut self) -> Result<Option<Picture>> {
        match &mut self.inner {
            Inner::Packets(r) => {
                let pic = r.next_picture()?;
                if r.video != self.video {
                    self.video = r.video.clone();
                }
                Ok(pic)
            }
            Inner::File(r) => r.next_picture(),
            Inner::Nothing => Ok(None),
        }
    }

    pub fn next_sound(&mut self) -> Result<Option<(Vec<f32>, f64)>> {
        let (block, info) = match (&mut self.sound, &mut self.inner) {
            (Some(s), _) => (s.next()?, s.info()),
            (_, Inner::Packets(r)) => (r.next_sound()?, r.audio.as_ref()),
            (_, Inner::File(r)) => return r.next_sound(),
            (_, Inner::Nothing) => return Ok(None),
        };
        if info.is_some() && info != self.audio.as_ref() {
            self.audio = info.cloned();
        }
        Ok(block)
    }
}

fn floats(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

impl Drop for FileReader {
    fn drop(&mut self) {
        let g = self.g;
        if let Some(p) = &mut self.vpipe {
            p.close(g);
        }
        if let Some(p) = &mut self.apipe {
            p.close(g);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GStreamer may make the decoder as soon as it knows the format, before or after the first
    /// packet comes: the first pictures are the same however long that takes.
    #[test]
    fn first_pictures_do_not_depend_on_when_the_decoder_is_made() {
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        let Ok(g) = gst() else { return };
        if only_openh264(g) {
            return;
        }
        // Cut within open groups: their first pictures need ones that are gone.
        for (rate, back, name, from) in [("24000/1001", "2", "cut.mp4", "2.811"), ("60", "4", "cut.mpg", "2.207")] {
            let (whole, cut) = (ff.path("whole.vob"), ff.path(name));
            let source = format!("testsrc2=size=160x96:rate={rate}:duration=4,noise=alls=3:allf=t");
            ff.run(&["-v", "error", "-f", "lavfi", "-i", &source, "-c:v", "libx264", "-threads", "3", "-preset", "veryfast", "-bf", back, "-g", "12", "-x264-params", "open-gop=1", "-pix_fmt", "yuv420p", &whole]);
            ff.run(&["-v", "error", "-ss", from, "-i", &whole, "-c", "copy", &cut]);
            let first = |wait: u64| {
                let what = if name.ends_with("mp4") { What::Track(0) } else { What::Pictures };
                let mut d = StreamDec::new(g, Path::new(&cut), what, PICTURES.1.into()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(wait));
                (0..8).map_while(|_| d.next(|_| ()).unwrap().map(|(p, t, _)| (p, t.to_bits()))).collect::<Vec<_>>()
            };
            let at_once = first(0);
            assert_eq!(at_once.len(), 8, "{name}");
            assert!((0..3).all(|_| first(400) == at_once), "{name}: other pictures when the decoder had time to be made");
        }
    }

    /// Needs gst-launch-1.0's encoders to make the clips (they only make input here).
    fn make(dir: &Path, name: &str, pipeline: &str) -> Option<std::path::PathBuf> {
        let out = dir.join(name);
        let st = std::process::Command::new("gst-launch-1.0").arg("-q").args(pipeline.replace("OUT", &out.to_string_lossy()).split(' ')).status().ok()?;
        st.success().then_some(out)
    }

    #[test]
    fn decodes_files() {
        if gst().is_err() {
            eprintln!("no GStreamer here; skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let v = "videotestsrc num-buffers=60 ! video/x-raw,width=172,height=96,framerate=30/1 ! videoconvert ! video/x-raw,format=I420";
        let a = "audiotestsrc num-buffers=94 samplesperbuffer=1024 ! audio/x-raw,rate=48000,channels=2";
        let cases = [
            ("a.mkv", format!("{v} ! x264enc key-int-max=15 ! h264parse ! matroskamux name=m ! filesink location=OUT {a} ! opusenc ! m."), true),
            ("b.webm", format!("{v} ! vp9enc deadline=1 keyframe-max-dist=15 ! webmmux name=m ! filesink location=OUT {a} ! opusenc ! m."), true),
            ("c.mp4", format!("{v} ! x264enc key-int-max=15 ! h264parse ! mp4mux name=m ! filesink location=OUT"), false),
        ];
        for (name, p, sound) in cases {
            let Some(f) = make(dir.path(), name, &p) else {
                eprintln!("{name}: could not make the clip; skipped");
                continue;
            };
            let mut r = Reader::open(&f, true, true).unwrap();
            let vi = r.video.clone().unwrap();
            assert_eq!((vi.width, vi.height), (172, 96), "{name}");
            let (mut n, mut last) = (0, 0.0);
            while let Some(p) = r.next_picture().unwrap() {
                n += 1;
                last = p.time;
            }
            assert_eq!(n, 60, "{name} pictures");
            assert!((last - 59.0 / 30.0).abs() < 0.002, "{name} last at {last}");
            assert_eq!(r.audio.is_some(), sound, "{name} sound");
            let mut samples = 0;
            while let Some((s, _)) = r.next_sound().unwrap() {
                samples += s.len();
            }
            eprintln!("{name}: {vi:?} {:?} {n} pictures, {samples} samples, {:?} s", r.audio, r.duration);
            r.seek(1.0).unwrap();
            let p = r.next_picture().unwrap().unwrap();
            assert!(p.time <= 1.0 + 1e-6 && p.time > 0.5, "{name} seek landed at {}", p.time);
        }
        assert!(Reader::open(Path::new("/no/such/file.mp4"), true, true).is_err());
        let bad = dir.path().join("bad.mp4");
        std::fs::write(&bad, b"not a video").unwrap();
        assert!(Reader::open(&bad, true, true).is_err());
    }

    /// With GStreamer's decoders really gone (their rank set to none, in a process of its own):
    /// VP8 and VP9 still decode, H.264 is an error that says so, and neither keeps anyone
    /// waiting for a decoder that will never answer.
    #[test]
    fn missing_decoders_are_noticed_at_once() {
        const CLIPS: &str = "CAPTARE_TEST_CLIPS";
        if let Some(dir) = std::env::var_os(CLIPS) {
            let dir = Path::new(&dir);
            for name in ["a.webm", "a.mp4", "b.webm", "a.ts"] {
                let t = std::time::Instant::now();
                let r = Reader::open(&dir.join(name), true, false).and_then(|mut r| {
                    let mut n = 0;
                    while r.next_picture()?.is_some() {
                        n += 1;
                    }
                    Ok(n)
                });
                eprintln!("{name}: {r:?} in {:?}", t.elapsed());
                match r {
                    Ok(n) => assert!(name.ends_with("webm") && n == 25, "{name}: {n} pictures"),
                    Err(e) => assert!(!name.ends_with("webm") && e.is::<UndecodableVideo>(), "{name}: {e:#}"),
                }
                assert!(t.elapsed().as_secs() < 10, "{name}: {:?}", t.elapsed());
            }
            return;
        }
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        if gst().is_err() {
            return;
        }
        for (name, codec) in [("a.webm", "libvpx-vp9"), ("a.mp4", "libx264"), ("b.webm", "libvpx"), ("a.ts", "libx264")] {
            ff.run(&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=1", "-pix_fmt", "yuv420p", "-c:v", codec, &ff.path(name)]);
        }
        let gone = ["vp8dec", "vp9dec", "openh264dec", "avdec_h264", "avdec_vp8", "avdec_vp9", "nvh264dec", "nvh264sldec", "nvvp8dec", "nvvp8sldec", "nvvp9dec", "nvvp9sldec", "vah264dec", "vavp8dec", "vavp9dec", "vaapidecodebin", "vaapih264dec", "vaapivp8dec", "vaapivp9dec", "v4l2slh264dec", "v4l2slvp8dec", "v4l2slvp9dec"];
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["linux::decode::tests::missing_decoders_are_noticed_at_once", "--exact", "--nocapture"])
            .env(CLIPS, ff.dir.path())
            .env("GST_PLUGIN_FEATURE_RANK", gone.map(|e| format!("{e}:NONE")).join(","))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stderr);
        eprintln!("{text}");
        assert!(out.status.success(), "{text}\n{}", String::from_utf8_lossy(&out.stdout));
    }
}
