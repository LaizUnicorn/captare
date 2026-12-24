//! H.264 with libx264, set up as FFmpeg's `-c:v libx264` sets it up (libavcodec/libx264.c):
//! x264's defaults, then the preset/tune, then the options Captare passed (crf / qp, keyint),
//! headers kept out of the stream (MP4 and Matroska carry them in avcC), automatic threads,
//! closed GOPs. The SEI with x264's settings goes into the first packet, as FFmpeg does.

use std::ffi::{CStr, CString, c_char, c_int};

use anyhow::{Result, bail};

#[repr(C)]
struct Raw {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn cx264_open(
        width: c_int,
        height: c_int,
        csp: c_int,
        fps_num: c_int,
        fps_den: c_int,
        tb_num: c_int,
        tb_den: c_int,
        preset: *const c_char,
        tune: *const c_char,
        keys: *const *const c_char,
        vals: *const *const c_char,
        n: c_int,
        err: *mut c_char,
        errlen: c_int,
    ) -> *mut Raw;
    fn cx264_headers(c: *mut Raw, ps: *mut *mut u8, ps_len: *mut c_int, sei: *mut *mut u8, sei_len: *mut c_int) -> c_int;
    fn cx264_free_buf(p: *mut u8);
    fn cx264_encode(
        c: *mut Raw,
        planes: *const *const u8,
        strides: *const c_int,
        nplanes: c_int,
        pts: i64,
        force_key: c_int,
        out: *mut *mut u8,
        opts: *mut i64,
        odts: *mut i64,
        key: *mut c_int,
    ) -> c_int;
    fn cx264_delayed(c: *mut Raw) -> c_int;
    fn cx264_describe(c: *mut Raw, buf: *mut c_char, len: c_int);
    fn cx264_bframes(c: *mut Raw) -> c_int;
    fn cx264_close(c: *mut Raw);
}

/// The picture layout handed to x264.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Csp {
    I420,
    Nv12,
    I444,
}

impl Csp {
    fn raw(self) -> c_int {
        match self {
            Csp::I420 => 0x0002,
            Csp::Nv12 => 0x0004,
            Csp::I444 => 0x000c,
        }
    }

    fn planes(self) -> usize {
        match self {
            Csp::Nv12 => 2,
            _ => 3,
        }
    }
}

/// How the encoder is set up.
#[derive(Debug, Clone)]
pub struct Settings {
    pub width: u32,
    pub height: u32,
    pub csp: Csp,
    /// Nominal frame rate.
    pub fps: (u32, u32),
    /// Time base of the pts given to [`Encoder::encode`].
    pub time_base: (u32, u32),
    pub preset: String,
    pub tune: Option<String>,
    /// More x264 options (`x264_param_parse` names), applied in order: e.g. ("crf", "23"),
    /// ("keyint", "60"), ("qp", "0").
    pub options: Vec<(String, String)>,
}

/// One encoded picture.
#[derive(Debug, Clone)]
pub struct Frame {
    /// Annex B NAL units.
    pub data: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
    pub keyframe: bool,
}

pub struct Encoder {
    raw: *mut Raw,
    csp: Csp,
    width: u32,
    height: u32,
    /// SPS + PPS, Annex B.
    headers: Vec<u8>,
    /// The SEI still to put in front of the first frame.
    sei: Option<Vec<u8>>,
}

// SAFETY: the x264 handle is used from one thread at a time (&mut self); x264 itself is
// thread-safe for that.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(s: &Settings) -> Result<Encoder> {
        if s.width == 0 || s.height == 0 || s.width > 16384 || s.height > 16384 {
            bail!("x264: bad picture size {}x{}", s.width, s.height);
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
            cx264_open(
                s.width as c_int,
                s.height as c_int,
                s.csp.raw(),
                s.fps.0 as c_int,
                s.fps.1 as c_int,
                s.time_base.0 as c_int,
                s.time_base.1 as c_int,
                preset.as_ptr(),
                tune.as_ref().map(|t| t.as_ptr()).unwrap_or(std::ptr::null()),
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
        let mut enc = Encoder { raw, csp: s.csp, width: s.width, height: s.height, headers: Vec::new(), sei: None };
        let (mut ps, mut ps_len, mut sei, mut sei_len) = (std::ptr::null_mut(), 0, std::ptr::null_mut(), 0);
        // SAFETY: valid handle and out pointers; the buffers are freed below.
        if unsafe { cx264_headers(raw, &mut ps, &mut ps_len, &mut sei, &mut sei_len) } < 0 {
            bail!("x264 gave no headers");
        }
        // SAFETY: the shim allocated these with the lengths given.
        unsafe {
            enc.headers = std::slice::from_raw_parts(ps, ps_len as usize).to_vec();
            let s = std::slice::from_raw_parts(sei, sei_len as usize).to_vec();
            enc.sei = (!s.is_empty()).then_some(s);
            cx264_free_buf(ps);
            cx264_free_buf(sei);
        }
        Ok(enc)
    }

    /// SPS and PPS (Annex B), for the avcC record.
    pub fn headers(&self) -> &[u8] {
        &self.headers
    }

    /// How many B-frames it may use (0: pts == dts).
    pub fn bframes(&self) -> u32 {
        // SAFETY: valid handle.
        unsafe { cx264_bframes(self.raw) }.max(0) as u32
    }

    /// The settings x264 ended up with, for the log.
    pub fn describe(&self) -> String {
        let mut buf = [0 as c_char; 256];
        // SAFETY: valid handle; the shim NUL-terminates within the length.
        unsafe {
            cx264_describe(self.raw, buf.as_mut_ptr(), buf.len() as c_int);
            CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
        }
    }

    /// Encode one picture: `planes`/`strides` in the layout of [`Settings::csp`].
    pub fn encode(&mut self, planes: &[&[u8]], strides: &[usize], pts: i64, force_key: bool) -> Result<Option<Frame>> {
        let n = self.csp.planes();
        if planes.len() < n || strides.len() < n {
            bail!("x264: {n} planes needed");
        }
        let cw = self.width.div_ceil(2) as usize;
        for (i, (p, s)) in planes.iter().zip(strides).take(n).enumerate() {
            let (row_bytes, rows) = match (self.csp, i) {
                (_, 0) => (self.width as usize, self.height as usize),
                (Csp::I444, _) => (self.width as usize, self.height as usize),
                (Csp::Nv12, _) => (cw * 2, self.height.div_ceil(2) as usize),
                (Csp::I420, _) => (cw, self.height.div_ceil(2) as usize),
            };
            if *s < row_bytes || *s > i32::MAX as usize {
                bail!("x264: bad stride {s} for plane {i}");
            }
            let needed = s.checked_mul(rows.saturating_sub(1)).and_then(|v| v.checked_add(row_bytes)).ok_or_else(|| anyhow::anyhow!("x264: plane {i} size overflow"))?;
            if p.len() < needed {
                bail!("x264: plane {i} is too small");
            }
        }
        let ptrs: Vec<*const u8> = planes.iter().take(n).map(|p| p.as_ptr()).collect();
        let st: Vec<c_int> = strides.iter().take(n).map(|s| *s as c_int).collect();
        self.run(Some((&ptrs, &st)), pts, force_key)
    }

    /// The frames x264 still holds back; call until it gives `None`.
    pub fn flush(&mut self) -> Result<Option<Frame>> {
        // It gives nothing for a while when fewer pictures came than its threads take at once
        // (FFmpeg asks on, too).
        // SAFETY: valid handle.
        while unsafe { cx264_delayed(self.raw) } > 0 {
            if let Some(f) = self.run(None, 0, false)? {
                return Ok(Some(f));
            }
        }
        Ok(None)
    }

    fn run(&mut self, pic: Option<(&[*const u8], &[c_int])>, pts: i64, force_key: bool) -> Result<Option<Frame>> {
        let (mut out, mut opts, mut odts, mut key) = (std::ptr::null_mut(), 0i64, 0i64, 0);
        let (planes, strides, n) = match pic {
            Some((p, s)) => (p.as_ptr(), s.as_ptr(), p.len() as c_int),
            None => (std::ptr::null(), std::ptr::null(), 0),
        };
        // SAFETY: the planes outlive the call (x264 copies the picture into its own frame).
        let size = unsafe { cx264_encode(self.raw, planes, strides, n, pts, force_key as c_int, &mut out, &mut opts, &mut odts, &mut key) };
        if size < 0 {
            bail!("x264 failed to encode a picture");
        }
        if size == 0 {
            return Ok(None);
        }
        // SAFETY: x264 returned `size` contiguous bytes valid until the next call.
        let nals = unsafe { std::slice::from_raw_parts(out, size as usize) };
        let mut data = Vec::with_capacity(size as usize + self.sei.as_ref().map_or(0, |s| s.len()));
        if let Some(sei) = self.sei.take() {
            data.extend_from_slice(&sei);
        }
        data.extend_from_slice(nals);
        Ok(Some(Frame { data, pts: opts, dts: odts, keyframe: key != 0 }))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and closed once.
        unsafe { cx264_close(self.raw) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// However few pictures there are, all come out (a recording of a second lost them all
    /// when x264 had more threads than pictures).
    #[test]
    fn short_clips_come_out_whole() {
        let (w, h) = (64u32, 64u32);
        for threads in ["auto", "1", "16", "48"] {
            for n in (1..=24).chain([40, 60]) {
                let s = Settings {
                    width: w,
                    height: h,
                    csp: Csp::I420,
                    fps: (10, 1),
                    time_base: (1, 10),
                    preset: "veryfast".into(),
                    tune: None,
                    options: vec![("crf".into(), "23".into()), ("threads".into(), threads.into())],
                };
                let mut e = Encoder::new(&s).unwrap();
                let (y, c) = (vec![90u8; (w * h) as usize], vec![128u8; (w * h / 4) as usize]);
                let mut pts: Vec<i64> = (0..n).filter_map(|i| e.encode(&[&y, &c, &c], &[w as usize, w as usize / 2, w as usize / 2], i, false).unwrap()).map(|f| f.pts).collect();
                while let Some(f) = e.flush().unwrap() {
                    pts.push(f.pts);
                }
                pts.sort();
                assert_eq!(pts, (0..n).collect::<Vec<_>>(), "{threads} threads");
            }
        }
    }

    #[test]
    fn encodes_and_flushes() {
        let (w, h) = (64u32, 48u32);
        let mut e = Encoder::new(&Settings {
            width: w,
            height: h,
            csp: Csp::I420,
            fps: (30, 1),
            time_base: (1, 30),
            preset: "veryfast".into(),
            tune: None,
            options: vec![("crf".into(), "23".into()), ("keyint".into(), "60".into())],
        })
        .unwrap();
        assert!(e.headers().windows(4).any(|w| w == [0, 0, 1, 0x67]), "no SPS");
        let y = vec![128u8; (w * h) as usize];
        let c = vec![128u8; (w * h / 4) as usize];
        let mut frames = Vec::new();
        for i in 0..10 {
            let mut yy = y.clone();
            yy[(i * 7) as usize] = 255;
            if let Some(f) = e.encode(&[&yy, &c, &c], &[w as usize, w as usize / 2, w as usize / 2], i, false).unwrap() {
                frames.push(f);
            }
        }
        while let Some(f) = e.flush().unwrap() {
            frames.push(f);
        }
        assert_eq!(frames.len(), 10);
        assert!(frames[0].keyframe);
        // The first carries x264's SEI.
        assert!(String::from_utf8_lossy(&frames[0].data).contains("x264 - core"));
        let mut pts: Vec<i64> = frames.iter().map(|f| f.pts).collect();
        pts.sort();
        assert_eq!(pts, (0..10).collect::<Vec<_>>());
    }

    /// FNV-1a of a clip 11 macroblocks wide, encoded with all the processor has.
    fn clip_hash() -> u64 {
        let (w, h) = (174usize, 98usize);
        let mut e = Encoder::new(&Settings {
            width: w as u32,
            height: h as u32,
            csp: Csp::I420,
            fps: (30, 1),
            time_base: (1, 30),
            preset: "veryfast".into(),
            tune: None,
            options: vec![("crf".into(), "23".into())],
        })
        .unwrap();
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut add = |f: Frame| f.data.iter().for_each(|b| hash = (hash ^ *b as u64).wrapping_mul(0x100_0000_01b3));
        let (cw, ch) = (w / 2, h / 2);
        for t in 0..90usize {
            // A texture moving left over a still one, and a block moving across.
            let y: Vec<u8> = (0..w * h)
                .map(|i| {
                    let (x, y) = (i % w, i / w);
                    let x = if y < h / 2 { x + 2 * t } else { x };
                    if y.abs_diff(h / 2) < 16 && (i % w).abs_diff(t * 2) < 16 { 220 } else { (40 + ((x * 7) ^ (y * 13)) % 97 + (x / 9 + y / 5) % 3 * 30) as u8 }
                })
                .collect();
            let u: Vec<u8> = (0..cw * ch).map(|i| (100 + (i % cw + t) % 50) as u8).collect();
            if let Some(f) = e.encode(&[&y, &u, &u], &[w, cw, cw], t as i64, false).unwrap() {
                add(f);
            }
        }
        while let Some(f) = e.flush().unwrap() {
            add(f);
        }
        hash
    }

    /// The stream depends on the pictures and settings alone, not on what was in memory
    /// before: x264's AVX-512 mbtree_propagate_list (left out, see build/x264.rs) read past the
    /// end of a macroblock row. glibc fills fresh memory with MALLOC_PERTURB_; elsewhere, and
    /// without AVX-512, this only checks that encoding is repeatable.
    #[test]
    fn output_does_not_depend_on_old_memory() {
        const CHILD: &str = "CAPTARE_X264_HASH";
        if std::env::var_os(CHILD).is_some() {
            println!("hash={:016x}", clip_hash());
            return;
        }
        let hashes: Vec<String> = ["0", "1", "85", "165", "255"]
            .iter()
            .map(|junk| {
                let out = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "x264::tests::output_does_not_depend_on_old_memory", "--nocapture"])
                    .env(CHILD, "1")
                    .env("MALLOC_PERTURB_", junk)
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&out.stdout).into_owned();
                let at = text.find("hash=").unwrap_or_else(|| panic!("no hash: {text}"));
                text[at + 5..at + 21].to_string()
            })
            .collect();
        assert!(hashes.iter().all(|h| *h == hashes[0]), "{hashes:?}");
    }

    #[test]
    fn bad_options_are_errors() {
        let s = Settings { width: 64, height: 48, csp: Csp::I420, fps: (30, 1), time_base: (1, 30), preset: "nope".into(), tune: None, options: vec![] };
        assert!(Encoder::new(&s).is_err());
        let s = Settings { preset: "veryfast".into(), options: vec![("nonsense".into(), "1".into())], ..s };
        assert!(Encoder::new(&s).is_err());
    }
}
