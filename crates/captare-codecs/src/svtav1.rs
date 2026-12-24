//! AV1 with SVT-AV1, set up as FFmpeg's `-c:v libsvtav1` sets it up (libavcodec/libsvtav1.c)
//! for an 8-bit yuv420p input with no colour information: SVT-AV1's defaults, then the preset
//! (enc_mode), crf (qp with rate_control_mode 0) or qp (also aq_mode 0), unspecified colour
//! (2/2/2, studio range), intra_period_length = g - 1, the frame rate, closed GOPs
//! (intra_refresh_type 2, libsvtav1's default +cgop flag), then the extra options as
//! `-svtav1-params` applies them. [`Encoder::sequence_header`] is what FFmpeg puts in extradata
//! (svt_av1_enc_stream_header); each [`Frame`] is the temporal unit SVT-AV1 hands out, as
//! FFmpeg's packet (temporal delimiter included: FFmpeg's Matroska/MP4 writers drop it).
//!
//! As FFmpeg's receive_packet does, each [`Encoder::encode`] sends one picture and asks for at
//! most one packet without waiting; [`Encoder::flush`] signals the end and then waits for each
//! of the rest. SVT-AV1's messages go to the `log` crate (FFmpeg leaves them on stderr): errors
//! and warnings as such, its information banner at debug.

use std::ffi::{CStr, CString, c_char, c_int};

use anyhow::{Result, bail};

#[repr(C)]
struct Raw {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn csvt_open(
        width: c_int,
        height: c_int,
        fps_num: c_int,
        fps_den: c_int,
        preset: c_int,
        crf: c_int,
        qp: c_int,
        gop_size: c_int,
        keys: *const *const c_char,
        vals: *const *const c_char,
        n: c_int,
        hdr: *mut *mut u8,
        hdr_len: *mut c_int,
        err: *mut c_char,
        errlen: c_int,
    ) -> *mut Raw;
    fn csvt_free_buf(p: *mut u8);
    fn csvt_step(
        c: *mut Raw,
        planes: *const *const u8,
        strides: *const c_int,
        pts: i64,
        force_key: c_int,
        out: *mut *mut u8,
        opts: *mut i64,
        odts: *mut i64,
        pic_type: *mut c_int,
        flags: *mut u32,
    ) -> c_int;
    fn csvt_version() -> *const c_char;
    fn csvt_describe(c: *mut Raw, buf: *mut c_char, len: c_int);
    fn csvt_close(c: *mut Raw);
}

/// SVT-AV1's log messages, from the shim.
#[unsafe(no_mangle)]
extern "C" fn captare_codecs_svtav1_log(level: c_int, msg: *const c_char) {
    if msg.is_null() {
        return;
    }
    // SAFETY: the shim passes a NUL-terminated string valid for the call.
    let m = unsafe { CStr::from_ptr(msg) }.to_string_lossy();
    #[cfg(test)]
    if level <= 2 {
        eprintln!("SVT-AV1 log {level}: {m}");
    }
    match level {
        ..=1 => log::error!("SVT-AV1: {m}"),
        2 => log::warn!("SVT-AV1: {m}"),
        3 => log::debug!("SVT-AV1: {m}"),
        _ => log::trace!("SVT-AV1: {m}"),
    }
}

/// The version of the linked SVT-AV1 (e.g. "v4.3.0").
pub fn version() -> String {
    // SAFETY: a static NUL-terminated string.
    unsafe { CStr::from_ptr(csvt_version()) }.to_string_lossy().into_owned()
}

/// How the encoder is set up. The input is always 8-bit I420 (yuv420p).
#[derive(Debug, Clone)]
pub struct Settings {
    pub width: u32,
    pub height: u32,
    /// Nominal frame rate. (0, _) takes the inverse of `time_base`, as FFmpeg does without one.
    pub fps: (u32, u32),
    /// Time base of the pts given to [`Encoder::encode`] (the output keeps it).
    pub time_base: (u32, u32),
    /// `-preset` (enc_mode, -1..=13); None keeps SVT-AV1's default.
    pub preset: Option<i32>,
    /// `-crf` (1..=63): wins over `qp`.
    pub crf: Option<u32>,
    /// `-qp` (1..=63): constant quantizer, adaptive quantization off.
    pub qp: Option<u32>,
    /// `-g`; None keeps SVT-AV1's own (-2: automatic, about 5 s).
    pub gop: Option<u32>,
    /// `-svtav1-params` (`svt_av1_enc_parse_parameter` names), applied in order. A refused one
    /// is an error here (FFmpeg only warns unless -err_detect explode).
    pub options: Vec<(String, String)>,
}

impl Settings {
    /// Captare's converter settings: `-c:v libsvtav1 -preset 8 -crf (q+10, at most 63)`.
    pub fn converter(width: u32, height: u32, fps: (u32, u32), q: u32) -> Settings {
        Settings { width, height, fps, time_base: (fps.1, fps.0), preset: Some(8), crf: Some((q + 10).min(63)), qp: None, gop: None, options: vec![] }
    }
}

/// One temporal unit (FFmpeg's packet).
#[derive(Debug, Clone)]
pub struct Frame {
    /// The OBUs as SVT-AV1 gave them (temporal delimiter first).
    pub data: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
    /// A key frame (FFmpeg's AV_PKT_FLAG_KEY).
    pub keyframe: bool,
    /// A non-reference picture (FFmpeg's AV_PKT_FLAG_DISPOSABLE).
    pub disposable: bool,
}

pub struct Encoder {
    raw: *mut Raw,
    width: u32,
    height: u32,
    header: Vec<u8>,
    flushing: bool,
}

// SAFETY: the handle is used from one thread at a time (&mut self).
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(s: &Settings) -> Result<Encoder> {
        if s.width < 4 || s.height < 4 || s.width > 16384 || s.height > 16384 || !s.width.is_multiple_of(2) || !s.height.is_multiple_of(2) {
            bail!("SVT-AV1: bad picture size {}x{}", s.width, s.height);
        }
        let (fps_num, fps_den) = if s.fps.0 > 0 && s.fps.1 > 0 { s.fps } else { (s.time_base.1, s.time_base.0) };
        if fps_num == 0 || fps_den == 0 {
            bail!("SVT-AV1: no frame rate");
        }
        if s.crf.is_some_and(|c| c > 63) || s.qp.is_some_and(|q| q > 63) {
            bail!("SVT-AV1: crf / qp go up to 63");
        }
        let keys: Vec<CString> = s.options.iter().map(|(k, _)| CString::new(k.as_str())).collect::<Result<_, _>>()?;
        let vals: Vec<CString> = s.options.iter().map(|(_, v)| CString::new(v.as_str())).collect::<Result<_, _>>()?;
        let kp: Vec<*const c_char> = keys.iter().map(|k| k.as_ptr()).collect();
        let vp: Vec<*const c_char> = vals.iter().map(|v| v.as_ptr()).collect();
        let mut err = [0 as c_char; 256];
        let (mut hdr, mut hdr_len) = (std::ptr::null_mut(), 0);
        // SAFETY: every pointer is valid for the call; strings are NUL-terminated.
        let raw = unsafe {
            csvt_open(
                s.width as c_int,
                s.height as c_int,
                fps_num as c_int,
                fps_den as c_int,
                s.preset.unwrap_or(-2) as c_int,
                s.crf.unwrap_or(0) as c_int,
                s.qp.unwrap_or(0) as c_int,
                s.gop.map(|g| g as c_int).unwrap_or(-1),
                kp.as_ptr(),
                vp.as_ptr(),
                kp.len() as c_int,
                &mut hdr,
                &mut hdr_len,
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if raw.is_null() {
            // SAFETY: the shim wrote a NUL-terminated message.
            bail!("{}", unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy());
        }
        // SAFETY: the shim allocated `hdr_len` bytes.
        let header = unsafe {
            let h = std::slice::from_raw_parts(hdr, hdr_len as usize).to_vec();
            csvt_free_buf(hdr);
            h
        };
        Ok(Encoder { raw, width: s.width, height: s.height, header, flushing: false })
    }

    /// The sequence header OBU, as FFmpeg's extradata (for av1C).
    pub fn sequence_header(&self) -> &[u8] {
        &self.header
    }

    /// The settings SVT-AV1 was given, for the log.
    pub fn describe(&self) -> String {
        let mut buf = [0 as c_char; 512];
        // SAFETY: valid handle; the shim NUL-terminates within the length.
        unsafe {
            csvt_describe(self.raw, buf.as_mut_ptr(), buf.len() as c_int);
            CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
        }
    }

    /// Send one I420 picture (Y, U, V planes and strides) and take a packet if one is ready.
    /// `force_key` asks for a key frame as FFmpeg's I picture type does (SVT-AV1 may only
    /// honour it with `gop` 1 or its force-key-frames option).
    pub fn encode(&mut self, planes: &[&[u8]], strides: &[usize], pts: i64, force_key: bool) -> Result<Option<Frame>> {
        if self.flushing {
            bail!("SVT-AV1: picture after flush");
        }
        if planes.len() < 3 || strides.len() < 3 {
            bail!("SVT-AV1: 3 planes needed");
        }
        for i in 0..3 {
            let (w, rows) = if i == 0 { (self.width as usize, self.height as usize) } else { (self.width.div_ceil(2) as usize, self.height.div_ceil(2) as usize) };
            if strides[i] < w || strides[i] > i32::MAX as usize {
                bail!("SVT-AV1: bad stride {} for plane {i}", strides[i]);
            }
            let needed = strides[i].checked_mul(rows - 1).and_then(|v| v.checked_add(w)).ok_or_else(|| anyhow::anyhow!("SVT-AV1: plane {i} size overflow"))?;
            if planes[i].len() < needed {
                bail!("SVT-AV1: plane {i} is too small");
            }
        }
        let ptrs = [planes[0].as_ptr(), planes[1].as_ptr(), planes[2].as_ptr()];
        let st = [strides[0] as c_int, strides[1] as c_int, strides[2] as c_int];
        self.step(ptrs.as_ptr(), st.as_ptr(), pts, force_key)
    }

    /// The packets SVT-AV1 still holds; call until it gives `None`. No more pictures can be
    /// sent after the first call.
    pub fn flush(&mut self) -> Result<Option<Frame>> {
        self.flushing = true;
        self.step(std::ptr::null(), std::ptr::null(), 0, false)
    }

    fn step(&mut self, planes: *const *const u8, strides: *const c_int, pts: i64, force_key: bool) -> Result<Option<Frame>> {
        let (mut out, mut opts, mut odts, mut pic_type, mut flags) = (std::ptr::null_mut(), 0i64, 0i64, 0, 0u32);
        // SAFETY: the planes outlive the call (SVT-AV1 copies the picture).
        let r = unsafe { csvt_step(self.raw, planes, strides, pts, force_key as c_int, &mut out, &mut opts, &mut odts, &mut pic_type, &mut flags) };
        match r {
            -1 | 0 => Ok(None),
            r if r < 0 => bail!("SVT-AV1 failed to encode (step {r})"),
            size => {
                // SAFETY: SVT-AV1's buffer holds `size` bytes until the next step.
                let data = unsafe { std::slice::from_raw_parts(out, size as usize) }.to_vec();
                // EB_AV1_KEY_PICTURE = 3, EB_AV1_NON_REF_PICTURE = 4
                Ok(Some(Frame { data, pts: opts, dts: odts, keyframe: pic_type == 3, disposable: pic_type == 4 }))
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and closed once.
        unsafe { csvt_close(self.raw) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::x265::testutil::*;
    use std::process::Command;

    fn settings(w: u32, h: u32) -> Settings {
        Settings::converter(w, h, (30, 1), 25)
    }

    fn encode_all(s: &Settings, n: usize) -> (Vec<u8>, Vec<Frame>) {
        let mut e = Encoder::new(s).unwrap();
        let (w, h) = (s.width as usize, s.height as usize);
        let mut frames = Vec::new();
        for i in 0..n {
            let pic = picture(w, h, i);
            let (p, st) = planes(&pic, w, h);
            frames.extend(e.encode(&p, &st, i as i64, false).unwrap());
        }
        while let Some(f) = e.flush().unwrap() {
            frames.push(f);
        }
        (e.sequence_header().to_vec(), frames)
    }

    /// The OBU types in a low-overhead bitstream.
    fn obus(mut s: &[u8]) -> Vec<u8> {
        let mut t = Vec::new();
        while !s.is_empty() {
            let h = s[0];
            let ext = (h >> 2) & 1;
            assert!(h & 2 != 0, "OBU without a size field");
            let mut i = 1 + ext as usize;
            let (mut size, mut shift) = (0usize, 0);
            loop {
                let b = s[i];
                i += 1;
                size |= ((b & 0x7f) as usize) << shift;
                shift += 7;
                if b & 0x80 == 0 {
                    break;
                }
            }
            t.push((h >> 3) & 0xf);
            s = &s[i + size..];
        }
        t
    }

    fn check(s: &Settings, n: usize) -> Vec<Frame> {
        let (hdr, frames) = encode_all(s, n);
        assert_eq!(obus(&hdr), vec![1], "sequence header expected");
        assert_eq!(frames.len(), n, "one temporal unit per picture");
        assert!(frames[0].keyframe);
        let t = obus(&frames[0].data);
        assert_eq!(t[0], 2, "temporal delimiter first: {t:?}");
        assert!(t.contains(&1), "sequence header in the first unit: {t:?}");
        let pts: Vec<i64> = frames.iter().map(|f| f.pts).collect();
        let mut sorted = pts.clone();
        sorted.sort();
        assert_eq!(sorted, (0..n as i64).collect::<Vec<_>>());
        for f in &frames {
            obus(&f.data);
        }
        frames
    }

    #[test]
    fn svtav1_encodes_small_and_odd_sizes() {
        check(&settings(64, 48), 60);
        check(&settings(1366, 768), 30);
    }

    #[test]
    fn svtav1_bad_options_are_errors() {
        let s = Settings { options: vec![("nonsense".into(), "1".into())], ..settings(64, 48) };
        assert!(Encoder::new(&s).is_err());
        let s = Settings { crf: Some(70), ..settings(64, 48) };
        assert!(Encoder::new(&s).is_err());
    }

    /// One IVF file of the temporal units.
    fn ivf(w: u32, h: u32, frames: &[Frame]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"DKIF");
        v.extend_from_slice(&0u16.to_le_bytes());
        v.extend_from_slice(&32u16.to_le_bytes());
        v.extend_from_slice(b"AV01");
        v.extend_from_slice(&(w as u16).to_le_bytes());
        v.extend_from_slice(&(h as u16).to_le_bytes());
        v.extend_from_slice(&30u32.to_le_bytes());
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&(frames.len() as u32).to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        for f in frames {
            v.extend_from_slice(&(f.data.len() as u32).to_le_bytes());
            v.extend_from_slice(&(f.pts as u64).to_le_bytes());
            v.extend_from_slice(&f.data);
        }
        v
    }

    /// The reference ffmpeg has no libsvtav1: check its AV1 decoder takes ours cleanly.
    #[test]
    fn svtav1_decodes_with_ffmpeg() {
        let Some(ff) = ref_ffmpeg() else { return };
        let dir = scratch("svtav1");
        for (w, h, n) in [(64usize, 48usize, 60usize), (1366, 768, 60)] {
            let mut raw = Vec::new();
            for i in 0..n {
                raw.extend(picture(w, h, i));
            }
            let frames = check(&settings(w as u32, h as u32), n);
            let size: usize = frames.iter().map(|f| f.data.len()).sum();
            let path = dir.join(format!("ours-{w}x{h}.ivf"));
            std::fs::write(&path, ivf(w as u32, h as u32, &frames)).unwrap();
            let out = dir.join(format!("ours-{w}x{h}.yuv"));
            let o = run(Command::new(&ff).args(["-hide_banner", "-v", "error", "-y", "-c:v", "libaom-av1", "-i"]).arg(&path).args(["-f", "rawvideo", "-pix_fmt", "yuv420p"]).arg(&out));
            let stderr = String::from_utf8_lossy(&o.stderr);
            assert!(stderr.trim().is_empty(), "decoder complained: {stderr}");
            let dec = std::fs::read(&out).unwrap();
            assert_eq!(dec.len(), raw.len(), "frame count");
            let p = psnr(&raw, &dec);
            eprintln!("SVT-AV1 {w}x{h} preset 8 crf 35: {n} frames, {size} bytes, PSNR {p:.2} dB");
            assert!(p > 30.0, "PSNR {p}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Release-mode speed: `cargo test --release -p captare-codecs svtav1_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn svtav1_speed() {
        let (w, h, n) = (1920usize, 1080usize, 300usize);
        let mut e = Encoder::new(&Settings::converter(w as u32, h as u32, (30, 1), 25)).unwrap();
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
        eprintln!("SVT-AV1 1920x1080 preset 8 crf 35: {:.1} frames/s ({})", n as f64 / s, e.describe());
    }
}
