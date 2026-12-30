//! HEVC with x265, set up as FFmpeg's `-c:v libx265` sets it up (libavcodec/libx265.c) for an
//! 8-bit yuv420p input with no colour information: the preset/tune, FFmpeg's fixed settings
//! (automatic frame threads, open GOP, the video signal type flag in the VUI, smaller CTUs for
//! pictures under 64 pixels), then crf (as "%2.2f") or qp, keyint (`-g`), then the extra
//! options as `-x265-params` applies them. With `global_headers` (MP4, Matroska) the headers
//! stay out of the stream and [`Encoder::headers`] gives what FFmpeg puts in extradata;
//! without it x265 repeats them before every keyframe, as with `-f hevc`.

use std::ffi::{CStr, CString, c_char, c_double, c_int};

use anyhow::{Result, bail};

#[repr(C)]
struct Raw {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn cx265_open(
        width: c_int,
        height: c_int,
        fps_num: c_int,
        fps_den: c_int,
        preset: *const c_char,
        tune: *const c_char,
        crf: c_double,
        qp: c_int,
        keyint: c_int,
        global_headers: c_int,
        forced_idr: c_int,
        keys: *const *const c_char,
        vals: *const *const c_char,
        n: c_int,
        err: *mut c_char,
        errlen: c_int,
    ) -> *mut Raw;
    fn cx265_headers(c: *mut Raw, out: *mut *mut u8, len: *mut c_int) -> c_int;
    fn cx265_free_buf(p: *mut u8);
    fn cx265_encode(
        c: *mut Raw,
        planes: *const *const u8,
        strides: *const c_int,
        pts: i64,
        force_key: c_int,
        out: *mut *mut u8,
        opts: *mut i64,
        odts: *mut i64,
        key: *mut c_int,
        slice_type: *mut c_int,
    ) -> c_int;
    fn cx265_describe(c: *mut Raw, buf: *mut c_char, len: c_int);
    fn cx265_bframes(c: *mut Raw) -> c_int;
    fn cx265_delay(c: *mut Raw) -> c_int;
    fn cx265_version() -> *const c_char;
    fn cx265_close(c: *mut Raw);
}

/// The version of the linked x265 (e.g. "4.2").
pub fn version() -> String {
    // SAFETY: x265_version_str is a static NUL-terminated string.
    unsafe { CStr::from_ptr(cx265_version()) }.to_string_lossy().into_owned()
}

/// How the encoder is set up. The input is always 8-bit I420 (yuv420p).
#[derive(Debug, Clone)]
pub struct Settings {
    pub width: u32,
    pub height: u32,
    /// Nominal frame rate (fpsNum/fpsDenom). (0, _) takes the inverse of `time_base`, as
    /// FFmpeg does without a frame rate.
    pub fps: (u32, u32),
    /// Time base of the pts given to [`Encoder::encode`] (the output keeps it).
    pub time_base: (u32, u32),
    pub preset: String,
    pub tune: Option<String>,
    /// `-crf`: wins over `qp`, as in FFmpeg.
    pub crf: Option<f32>,
    /// `-qp`.
    pub qp: Option<u32>,
    /// `-g`: the longest GOP; None keeps x265's default (250).
    pub keyint: Option<u32>,
    /// MP4 / Matroska: headers in the container, not the stream.
    pub global_headers: bool,
    /// `-forced-idr`: forced keyframes become IDR rather than I (CRA) pictures.
    pub forced_idr: bool,
    /// `-x265-params` (`x265_param_parse` names), applied last and in order: e.g.
    /// ("log-level", "error"). An unknown name or bad value is an error here (FFmpeg only warns).
    pub options: Vec<(String, String)>,
}

impl Settings {
    /// Captare's recording settings: `-c:v libx265 -crf Q -preset veryfast -x265-params
    /// log-level=error -g (fps*2)`, for MP4/Matroska.
    pub fn recording(width: u32, height: u32, fps: u32, crf: f32) -> Settings {
        Settings {
            width,
            height,
            fps: (fps, 1),
            time_base: (1, fps),
            preset: "veryfast".into(),
            tune: None,
            crf: Some(crf),
            qp: None,
            keyint: Some(fps * 2),
            global_headers: true,
            forced_idr: false,
            options: vec![("log-level".into(), "error".into())],
        }
    }
}

/// One encoded picture (FFmpeg's packet).
#[derive(Debug, Clone)]
pub struct Frame {
    /// Annex B NAL units.
    pub data: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
    /// An IDR, CRA or BLA slice is in it (FFmpeg's AV_PKT_FLAG_KEY).
    pub keyframe: bool,
    /// A non-reference B picture (FFmpeg's AV_PKT_FLAG_DISPOSABLE).
    pub disposable: bool,
}

pub struct Encoder {
    raw: *mut Raw,
    width: u32,
    height: u32,
    headers: Vec<u8>,
    flushing: bool,
    /// The times of the pictures given, as long as there are only a few.
    first: Vec<i64>,
}

// SAFETY: the x265 handle is used from one thread at a time (&mut self); x265's own threads
// don't depend on the calling thread.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(s: &Settings) -> Result<Encoder> {
        if s.width < 16 || s.height < 16 || s.width > 16384 || s.height > 16384 || !s.width.is_multiple_of(2) || !s.height.is_multiple_of(2) {
            bail!("x265: bad picture size {}x{}", s.width, s.height);
        }
        let (fps_num, fps_den) = if s.fps.0 > 0 && s.fps.1 > 0 { s.fps } else { (s.time_base.1, s.time_base.0) };
        if fps_num == 0 || fps_den == 0 {
            bail!("x265: no frame rate");
        }
        let preset = CString::new(s.preset.as_str())?;
        let tune = s.tune.as_deref().map(CString::new).transpose()?;
        let keys: Vec<CString> = s.options.iter().map(|(k, _)| CString::new(k.as_str())).collect::<Result<_, _>>()?;
        let vals: Vec<CString> = s.options.iter().map(|(_, v)| CString::new(v.as_str())).collect::<Result<_, _>>()?;
        let kp: Vec<*const c_char> = keys.iter().map(|k| k.as_ptr()).collect();
        let vp: Vec<*const c_char> = vals.iter().map(|v| v.as_ptr()).collect();
        let mut err = [0 as c_char; 256];
        // SAFETY: every pointer is valid for the call; strings are NUL-terminated.
        let raw = unsafe {
            cx265_open(
                s.width as c_int,
                s.height as c_int,
                fps_num as c_int,
                fps_den as c_int,
                preset.as_ptr(),
                tune.as_ref().map(|t| t.as_ptr()).unwrap_or(std::ptr::null()),
                s.crf.map(|c| c as c_double).unwrap_or(-1.0),
                s.qp.map(|q| q as c_int).unwrap_or(-1),
                s.keyint.map(|k| k as c_int).unwrap_or(-1),
                s.global_headers as c_int,
                s.forced_idr as c_int,
                kp.as_ptr(),
                vp.as_ptr(),
                kp.len() as c_int,
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if raw.is_null() {
            // SAFETY: the shim wrote a NUL-terminated message.
            bail!("{}", unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy());
        }
        let mut enc = Encoder { raw, width: s.width, height: s.height, headers: Vec::new(), flushing: false, first: Vec::new() };
        let (mut p, mut len) = (std::ptr::null_mut(), 0);
        // SAFETY: valid handle and out pointers; the buffer is freed below.
        if unsafe { cx265_headers(raw, &mut p, &mut len) } < 0 {
            bail!("x265 gave no headers");
        }
        // SAFETY: the shim allocated `len` bytes.
        unsafe {
            enc.headers = std::slice::from_raw_parts(p, len as usize).to_vec();
            cx265_free_buf(p);
        }
        Ok(enc)
    }

    /// What FFmpeg puts in extradata for the hvcC record: VPS, SPS, PPS and x265's info SEI,
    /// Annex B.
    pub fn headers(&self) -> &[u8] {
        &self.headers
    }

    /// How many B-frames it may use (0: pts == dts).
    pub fn bframes(&self) -> u32 {
        // SAFETY: valid handle.
        unsafe { cx265_bframes(self.raw) }.max(0) as u32
    }

    /// The settings asked of x265, for the log.
    pub fn describe(&self) -> String {
        let mut buf = [0 as c_char; 512];
        // SAFETY: valid handle; the shim NUL-terminates within the length.
        unsafe {
            cx265_describe(self.raw, buf.as_mut_ptr(), buf.len() as c_int);
            CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
        }
    }

    /// Encode one I420 picture: Y, U, V planes and their strides.
    pub fn encode(&mut self, planes: &[&[u8]], strides: &[usize], pts: i64, force_key: bool) -> Result<Option<Frame>> {
        if self.flushing {
            bail!("x265: picture after flush");
        }
        if planes.len() < 3 || strides.len() < 3 {
            bail!("x265: 3 planes needed");
        }
        for i in 0..3 {
            let (w, rows) = if i == 0 { (self.width as usize, self.height as usize) } else { (self.width.div_ceil(2) as usize, self.height.div_ceil(2) as usize) };
            if strides[i] < w || strides[i] > i32::MAX as usize {
                bail!("x265: bad stride {} for plane {i}", strides[i]);
            }
            let needed = strides[i].checked_mul(rows - 1).and_then(|v| v.checked_add(w)).ok_or_else(|| anyhow::anyhow!("x265: plane {i} size overflow"))?;
            if planes[i].len() < needed {
                bail!("x265: plane {i} is too small");
            }
        }
        if self.first.len() < 4 {
            self.first.push(pts);
        }
        let ptrs = [planes[0].as_ptr(), planes[1].as_ptr(), planes[2].as_ptr()];
        let st = [strides[0] as c_int, strides[1] as c_int, strides[2] as c_int];
        self.run(ptrs.as_ptr(), st.as_ptr(), pts, force_key)
    }

    /// The pictures x265 still holds back; call until it gives `None`. No more pictures can be
    /// encoded after the first call.
    pub fn flush(&mut self) -> Result<Option<Frame>> {
        self.flushing = true;
        self.run(std::ptr::null(), std::ptr::null(), 0, false)
    }

    fn run(&mut self, planes: *const *const u8, strides: *const c_int, pts: i64, force_key: bool) -> Result<Option<Frame>> {
        let (mut out, mut opts, mut odts, mut key, mut slice) = (std::ptr::null_mut(), 0i64, 0i64, 0, 0);
        // SAFETY: the planes outlive the call (x265 copies the picture into its own frame).
        let size = unsafe { cx265_encode(self.raw, planes, strides, pts, force_key as c_int, &mut out, &mut opts, &mut odts, &mut key, &mut slice) };
        if size < 0 {
            bail!("x265 failed to encode a picture");
        }
        if size == 0 {
            return Ok(None);
        }
        // SAFETY: x265 returned `size` contiguous bytes valid until the next call.
        let data = unsafe { std::slice::from_raw_parts(out, size as usize) }.to_vec();
        // x265 learns how much earlier than shown pictures are decoded from the first ones
        // (m_bframeDelayTime): with fewer, it takes off what happens to be in its memory. FFmpeg
        // passes that on; where the memory is empty, it is nothing.
        // SAFETY: valid handle.
        if self.flushing && !self.first.is_empty() && self.first.len() <= unsafe { cx265_delay(self.raw) }.max(0) as usize {
            self.first.sort_unstable();
            odts = self.first.remove(0);
        }
        // X265_TYPE_B = 5
        Ok(Some(Frame { data, pts: opts, dts: odts, keyframe: key != 0, disposable: slice == 5 }))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and closed once.
        unsafe { cx265_close(self.raw) }
    }
}

/// Helpers shared by the codec tests: synthetic pictures, the reference ffmpeg, PSNR.
#[cfg(test)]
pub(crate) mod testutil {
    use std::path::PathBuf;
    use std::process::Command;

    /// One I420 picture of a moving pattern: a diagonal gradient, a bright box sliding across
    /// and drifting colour.
    pub fn picture(w: usize, h: usize, i: usize) -> Vec<u8> {
        let (cw, ch) = (w / 2, h / 2);
        let mut v = vec![0u8; w * h + 2 * cw * ch];
        let (bx, by) = ((i * 3) % w.max(1), (i * 2) % h.max(1));
        let bs = (w.min(h) / 4).max(4);
        for y in 0..h {
            for x in 0..w {
                let mut p = ((x + y + i * 2) * 255 / (w + h)) as u8;
                if x >= bx && x < bx + bs && y >= by && y < by + bs {
                    p = 235 - ((x - bx) * 4 % 40) as u8;
                }
                v[y * w + x] = p;
            }
        }
        for y in 0..ch {
            for x in 0..cw {
                v[w * h + y * cw + x] = (128 + ((x * 64 / cw.max(1)) as i32 - 32) + (i as i32 % 16)) as u8;
                v[w * h + cw * ch + y * cw + x] = (128 - ((y * 64 / ch.max(1)) as i32 - 32) - (i as i32 % 8)) as u8;
            }
        }
        v
    }

    /// The Y, U, V planes of a picture from [`picture`].
    pub fn planes(v: &[u8], w: usize, h: usize) -> ([&[u8]; 3], [usize; 3]) {
        let (cw, ch) = (w / 2, h / 2);
        let (y, rest) = v.split_at(w * h);
        let (u, vv) = rest.split_at(cw * ch);
        ([y, u, vv], [w, cw, cw])
    }

    /// The reference ffmpeg: $CAPTARE_REF_FFMPEG, else `ffmpeg` on the PATH.
    pub fn ref_ffmpeg() -> Option<PathBuf> {
        let works = |p: &PathBuf| Command::new(p).args(["-hide_banner", "-version"]).output().map(|o| o.status.success()).unwrap_or(false);
        if let Some(p) = std::env::var_os("CAPTARE_REF_FFMPEG").map(PathBuf::from) {
            if works(&p) {
                return Some(p);
            }
            eprintln!("CAPTARE_REF_FFMPEG={} does not run", p.display());
            return None;
        }
        let p = PathBuf::from("ffmpeg");
        if works(&p) {
            return Some(p);
        }
        eprintln!("no reference ffmpeg (set CAPTARE_REF_FFMPEG or put ffmpeg on the PATH): comparison skipped");
        None
    }

    pub fn run(cmd: &mut Command) -> std::process::Output {
        let o = cmd.output().expect("running ffmpeg");
        assert!(o.status.success(), "ffmpeg failed: {}", String::from_utf8_lossy(&o.stderr));
        o
    }

    /// A fresh scratch folder for one test.
    pub fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("captare-codecs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// PSNR over all three planes of two I420 streams of the same layout.
    pub fn psnr(a: &[u8], b: &[u8]) -> f64 {
        assert_eq!(a.len(), b.len(), "decoded sizes differ");
        let se: f64 = a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).powi(2)).sum();
        let mse = se / a.len() as f64;
        if mse == 0.0 { 99.0 } else { 10.0 * (255.0f64 * 255.0 / mse).log10() }
    }

    /// The NAL units of an Annex B stream: (type for HEVC, bytes including the start code).
    pub fn hevc_nals(s: &[u8]) -> Vec<(u8, &[u8])> {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= s.len() {
            if s[i] == 0 && s[i + 1] == 0 && s[i + 2] == 1 {
                let st = if i > 0 && s[i - 1] == 0 { i - 1 } else { i };
                starts.push((st, i + 3));
                i += 3;
            } else {
                i += 1;
            }
        }
        let mut out = Vec::new();
        for (k, &(st, body)) in starts.iter().enumerate() {
            let end = starts.get(k + 1).map(|n| n.0).unwrap_or(s.len());
            if body < s.len() {
                out.push(((s[body] >> 1) & 0x3f, &s[st..end]));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;
    use std::process::Command;

    fn settings(w: u32, h: u32) -> Settings {
        Settings {
            width: w,
            height: h,
            fps: (30, 1),
            time_base: (1, 30),
            preset: "veryfast".into(),
            tune: None,
            crf: Some(28.0),
            qp: None,
            keyint: Some(60),
            global_headers: true,
            forced_idr: false,
            options: vec![("log-level".into(), "error".into())],
        }
    }

    fn encode_all(s: &Settings, n: usize) -> (Vec<u8>, Vec<Frame>) {
        let mut e = Encoder::new(s).unwrap();
        let (w, h) = (s.width as usize, s.height as usize);
        let mut frames = Vec::new();
        for i in 0..n {
            let pic = picture(w, h, i);
            let (p, st) = planes(&pic, w, h);
            if let Some(f) = e.encode(&p, &st, i as i64, false).unwrap() {
                frames.push(f);
            }
        }
        while let Some(f) = e.flush().unwrap() {
            frames.push(f);
        }
        (e.headers().to_vec(), frames)
    }

    fn check(s: &Settings, n: usize) {
        let (headers, frames) = encode_all(s, n);
        let types: Vec<u8> = hevc_nals(&headers).iter().map(|n| n.0).collect();
        assert!(types.starts_with(&[32, 33, 34]), "VPS/SPS/PPS expected, got {types:?}");
        assert_eq!(frames.len(), n);
        assert!(frames[0].keyframe);
        let mut pts: Vec<i64> = frames.iter().map(|f| f.pts).collect();
        pts.sort();
        assert_eq!(pts, (0..n as i64).collect::<Vec<_>>());
        // dts rises and never passes pts.
        for w in frames.windows(2) {
            assert!(w[1].dts > w[0].dts);
        }
        for f in &frames {
            assert!(f.dts <= f.pts);
            // No parameter sets in the stream with global headers.
            assert!(!hevc_nals(&f.data).iter().any(|n| (32..=34).contains(&n.0)));
        }
        // keyint 60: a keyframe at least every 60 pictures.
        let mut keys: Vec<i64> = frames.iter().filter(|f| f.keyframe).map(|f| f.pts).collect();
        keys.sort();
        let mut last = 0;
        for k in keys.iter().skip(1) {
            assert!(k - last <= 60, "GOP too long: {keys:?}");
            last = *k;
        }
        if n > 60 {
            assert!(keys.len() >= 2, "{keys:?}");
        }
    }

    #[test]
    fn x265_encodes_small_and_odd_sizes() {
        check(&settings(64, 48), 90);
        check(&settings(1366, 768), 30);
    }

    /// Clips of fewer pictures than x265 looks ahead for have proper times too, every time.
    #[test]
    fn x265_short_clips_have_times() {
        let (w, h) = (64usize, 64usize);
        for n in (0..60).map(|i| i % 4 + 1) {
            let mut e = Encoder::new(&Settings::recording(w as u32, h as u32, 10, 28.0)).unwrap();
            let mut out = Vec::new();
            for i in 0..n {
                let v = picture(w, h, i);
                let (p, s) = planes(&v, w, h);
                out.extend(e.encode(&p, &s, i as i64, false).unwrap());
            }
            while let Some(f) = e.flush().unwrap() {
                out.push(f);
            }
            assert_eq!(out.len(), n);
            let first = if n > 2 { -2 } else { 0 };
            assert_eq!(out[0].dts, first, "{n} pictures");
            assert!(out.iter().all(|f| f.dts <= f.pts) && out.windows(2).all(|w| w[0].dts < w[1].dts), "{n} pictures");
        }
    }

    #[test]
    fn x265_bad_options_are_errors() {
        let s = Settings { preset: "nope".into(), ..settings(64, 48) };
        assert!(Encoder::new(&s).is_err());
        let s = Settings { options: vec![("nonsense".into(), "1".into())], ..settings(64, 48) };
        assert!(Encoder::new(&s).is_err());
        let s = Settings { width: 63, ..settings(64, 48) };
        assert!(Encoder::new(&s).is_err());
    }

    #[test]
    fn x265_forced_keyframes() {
        for idr in [false, true] {
            let s = Settings { forced_idr: idr, keyint: None, ..settings(64, 48) };
            let mut e = Encoder::new(&s).unwrap();
            let mut frames = Vec::new();
            for i in 0..40usize {
                let pic = picture(64, 48, i);
                let (p, st) = planes(&pic, 64, 48);
                frames.extend(e.encode(&p, &st, i as i64, i == 20).unwrap());
            }
            while let Some(f) = e.flush().unwrap() {
                frames.push(f);
            }
            let f = frames.iter().find(|f| f.pts == 20).unwrap();
            let t = hevc_nals(&f.data).iter().map(|n| n.0).find(|t| *t < 32).unwrap();
            eprintln!("forced picture with forced_idr {idr}: NAL type {t}, keyframe {}", f.keyframe);
            // With forced-idr a random access point (x265 makes it a CRA in an open GOP);
            // without, an I picture that need not be one, and FFmpeg flags it a keyframe only
            // when it is.
            if idr {
                assert!(f.keyframe && (16..=21).contains(&t), "NAL type {t}");
            } else {
                assert_eq!(f.keyframe, (16..=21).contains(&t));
            }
        }
    }

    /// Same input through the reference `ffmpeg -c:v libx265` and through this wrapper.
    #[test]
    fn x265_matches_ffmpeg() {
        let Some(ff) = ref_ffmpeg() else { return };
        let (w, h, n) = (1366usize, 768usize, 90usize);
        let dir = scratch("x265");
        let mut raw = Vec::new();
        for i in 0..n {
            raw.extend(picture(w, h, i));
        }
        let input = dir.join("in.yuv");
        std::fs::write(&input, &raw).unwrap();
        let reference = dir.join("ref.hevc");
        let size = format!("{w}x{h}");
        let o = run(Command::new(&ff).args(["-hide_banner", "-y", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", &size, "-r", "30", "-i"]).arg(&input).args([
            "-c:v",
            "libx265",
            "-crf",
            "28",
            "-preset",
            "veryfast",
            "-x265-params",
            "log-level=error",
            "-g",
            "60",
            "-f",
            "hevc",
        ]).arg(&reference));
        let _ = o;
        // `-f hevc` has no global header: x265 repeats the headers in the stream.
        let s = Settings { global_headers: false, ..settings(w as u32, h as u32) };
        let (headers, frames) = encode_all(&s, n);
        let mut ours = Vec::new();
        for f in &frames {
            ours.extend_from_slice(&f.data);
        }
        let ours_path = dir.join("ours.hevc");
        std::fs::write(&ours_path, &ours).unwrap();
        // And with global headers: headers once, then the frames.
        let mut ours_g = headers.clone();
        let (_, frames_g) = encode_all(&settings(w as u32, h as u32), n);
        for f in &frames_g {
            ours_g.extend_from_slice(&f.data);
        }
        let ours_g_path = dir.join("ours-global.hevc");
        std::fs::write(&ours_g_path, &ours_g).unwrap();

        let refdata = std::fs::read(&reference).unwrap();
        let info = |s: &[u8]| -> String {
            hevc_nals(s).iter().find(|n| n.0 == 39).map(|n| String::from_utf8_lossy(n.1).chars().filter(|c| !c.is_control()).collect()).unwrap_or_default()
        };
        let (ri, oi) = (info(&refdata), info(&ours));
        eprintln!("reference SEI: {}", &ri[ri.find("x265").unwrap_or(0)..]);
        eprintln!("our SEI:       {}", &oi[oi.find("x265").unwrap_or(0)..]);
        // Everything but the info SEI (which names the compiler).
        let strip = |s: &[u8]| -> Vec<u8> { hevc_nals(s).iter().filter(|n| n.0 != 39).flat_map(|n| n.1.iter().copied()).collect() };
        let identical = strip(&refdata) == strip(&ours);
        eprintln!("sizes: reference {} ours {} ours-global {}; identical apart from the info SEI: {identical}", refdata.len(), ours.len(), ours_g.len());

        let decode = |p: &std::path::Path| -> Vec<u8> {
            let out = dir.join(format!("{}.yuv", p.file_stem().unwrap().to_string_lossy()));
            run(Command::new(&ff).args(["-hide_banner", "-v", "error", "-y", "-i"]).arg(p).args(["-f", "rawvideo", "-pix_fmt", "yuv420p"]).arg(&out));
            std::fs::read(&out).unwrap()
        };
        let (dr, d_o, dg) = (decode(&reference), decode(&ours_path), decode(&ours_g_path));
        let (pr, po, pg) = (psnr(&raw, &dr), psnr(&raw, &d_o), psnr(&raw, &dg));
        eprintln!("PSNR vs source: reference {pr:.3} dB, ours {po:.3} dB, ours-global {pg:.3} dB");
        assert_eq!(dr.len(), raw.len());
        assert_eq!(d_o.len(), raw.len());
        assert_eq!(dg.len(), raw.len());
        assert!((pr - po).abs() <= 0.1, "PSNR differs: {pr} vs {po}");
        assert!((pr - pg).abs() <= 0.1, "PSNR differs: {pr} vs {pg}");
        let ratio = ours.len() as f64 / refdata.len() as f64;
        assert!((0.97..=1.03).contains(&ratio), "size ratio {ratio}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Release-mode speed: `cargo test --release -p captare-codecs x265_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn x265_speed() {
        let (w, h, n) = (1920usize, 1080usize, 300usize);
        let mut e = Encoder::new(&Settings::recording(w as u32, h as u32, 30, 28.0)).unwrap();
        let pics: Vec<Vec<u8>> = (0..30).map(|i| picture(w, h, i)).collect();
        let t = std::time::Instant::now();
        let mut got = 0;
        for i in 0..n {
            let (p, st) = planes(&pics[i % 30], w, h);
            got += e.encode(&p, &st, i as i64, false).unwrap().is_some() as usize;
        }
        while e.flush().unwrap().is_some() {
            got += 1;
        }
        let s = t.elapsed().as_secs_f64();
        assert_eq!(got, n);
        eprintln!("x265 1920x1080 veryfast crf 28: {:.1} frames/s ({})", n as f64 / s, e.describe());
    }
}
