//! VP9 with libvpx: the encoder set up as FFmpeg's `-c:v libvpx-vp9` sets it up
//! (libavcodec/libvpxenc.c) and the decoder as `-c:v libvpx-vp9` decodes
//! (libavcodec/libvpxdec.c).
//!
//! Encoder: libvpx's defaults, then what libvpxenc.c changes for yuv420p with `-b:v 0 -crf Q`:
//! constant-quality mode (VPX_Q) at cq-level Q, 25 frames of look-ahead, one thread per CPU
//! (at most 64), the `-deadline`, `-cpu-used` and `-row-mt` given, `-g` as kf_max_dist when
//! given (libvpx's own keyframe spacing otherwise), no error resilience, the time base of the
//! pts. Like FFmpeg it also sets the controls whose option defaults it carries (alt-ref noise
//! reduction 0 frames / strength 3, static threshold 0, unknown colour space, studio range, no
//! target level). Packets come out as libvpx emits them: one per shown frame, an alt-ref
//! frame joined to the next shown one in a superframe, pts and keyframe flag from libvpx.
//!
//! Decoder: threads like libvpxdec.c (one per CPU, at most 64); takes packets (superframes
//! included) and gives 8-bit 4:2:0 pictures with the pts of the packet that showed them.

use std::ffi::{CStr, c_char, c_int, c_ulong};

use anyhow::{Result, bail};

#[repr(C)]
struct RawEnc {
    _private: [u8; 0],
}

#[repr(C)]
struct RawDec {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn cvpx_enc_open(
        width: c_int,
        height: c_int,
        tb_num: c_int,
        tb_den: c_int,
        threads: c_int,
        crf: c_int,
        realtime: c_int,
        cpu_used: c_int,
        row_mt: c_int,
        keyint: c_int,
        err: *mut c_char,
        errlen: c_int,
        warn: *mut c_char,
        warnlen: c_int,
    ) -> *mut RawEnc;
    fn cvpx_enc_encode(
        c: *mut RawEnc,
        planes: *const *const u8,
        strides: *const c_int,
        pts: i64,
        duration: c_ulong,
        force_key: c_int,
        err: *mut c_char,
        errlen: c_int,
    ) -> c_int;
    fn cvpx_enc_next(c: *mut RawEnc, data: *mut *const u8, size: *mut usize, pts: *mut i64, key: *mut c_int, invisible: *mut c_int) -> c_int;
    fn cvpx_enc_close(c: *mut RawEnc);
    fn cvpx_enc_colour(c: *mut RawEnc, cs: c_int, range: c_int, warn: *mut c_char, warnlen: c_int);
    fn cvpx_dec_open(threads: c_int, err: *mut c_char, errlen: c_int) -> *mut RawDec;
    fn cvpx_dec_decode(c: *mut RawDec, data: *const u8, size: usize, err: *mut c_char, errlen: c_int) -> c_int;
    fn cvpx_dec_next(c: *mut RawDec, planes: *mut *const u8, strides: *mut c_int, width: *mut c_int, height: *mut c_int, fmt: *mut c_int) -> c_int;
    fn cvpx_dec_close(c: *mut RawDec);
    fn cvpx_version() -> *const c_char;
}

/// libvpx's version string, e.g. "v1.17.0".
pub fn version() -> String {
    // SAFETY: libvpx returns a static NUL-terminated string.
    unsafe { CStr::from_ptr(cvpx_version()) }.to_string_lossy().into_owned()
}

/// libvpxenc.c / libvpxdec.c: FFMIN(av_cpu_count(), MAX_VPX_THREADS).
fn threads() -> c_int {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(64) as c_int
}

fn message(buf: &[c_char]) -> String {
    // SAFETY: the shim NUL-terminates within the buffer (it starts zeroed).
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned()
}

/// `-deadline`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deadline {
    /// `-deadline realtime` (VPX_DL_REALTIME).
    Realtime,
    /// `-deadline good` (VPX_DL_GOOD_QUALITY), FFmpeg's default.
    Good,
}

/// How the encoder is set up. Pictures are 8-bit yuv420p (profile 0).
#[derive(Debug, Clone)]
pub struct Settings {
    pub width: u32,
    pub height: u32,
    /// Time base of the pts and durations given to [`Encoder::encode`].
    pub time_base: (u32, u32),
    /// Nominal frame rate: the duration of a picture given with duration 0, as in FFmpeg.
    pub fps: (u32, u32),
    /// `-crf` (0..=63), with `-b:v 0`.
    pub crf: u32,
    pub deadline: Deadline,
    /// `-cpu-used` (-8..=8).
    pub cpu_used: i32,
    /// `-row-mt 1` / `-row-mt 0`.
    pub row_mt: bool,
    /// `-g`; `None` keeps FFmpeg's default (libvpx's keyframe placement).
    pub keyint: Option<u32>,
}

/// One encoded packet, as libvpxenc.c hands it to the muxer.
#[derive(Debug, Clone)]
pub struct Packet {
    pub data: Vec<u8>,
    /// pts == dts (VP9 has no reordering visible outside superframes).
    pub pts: i64,
    pub keyframe: bool,
}

/// What a WebM/MP4 muxer needs for the vpcC / CodecPrivate record (the level it works out
/// from the size and frame rate, as FFmpeg's vpcc.c does).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodecInfo {
    pub profile: u8,
    pub bit_depth: u8,
    /// vpcC chroma_subsampling: 1 = 4:2:0 collocated with luma (FFmpeg's choice when the chroma
    /// location is not "left").
    pub chroma_subsampling: u8,
    pub full_range: bool,
}

pub struct Encoder {
    raw: *mut RawEnc,
    width: u32,
    height: u32,
    /// The duration of a picture given with duration 0.
    default_duration: u64,
    full_range: bool,
}

// SAFETY: the libvpx context is used from one thread at a time (&mut self).
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(s: &Settings) -> Result<Encoder> {
        if s.width == 0 || s.height == 0 || s.width > 16384 || s.height > 16384 {
            bail!("libvpx: bad picture size {}x{}", s.width, s.height);
        }
        if s.crf > 63 {
            bail!("libvpx: crf {} is out of range (0-63)", s.crf);
        }
        if !(-8..=8).contains(&s.cpu_used) {
            bail!("libvpx: cpu-used {} is out of range (-8..8)", s.cpu_used);
        }
        if s.time_base.0 == 0 || s.time_base.1 == 0 || s.time_base.0 > i32::MAX as u32 || s.time_base.1 > i32::MAX as u32 {
            bail!("libvpx: bad time base {}/{}", s.time_base.0, s.time_base.1);
        }
        let keyint = match s.keyint {
            Some(k) => k.min(i32::MAX as u32) as c_int,
            None => -1,
        };
        let mut err = [0 as c_char; 512];
        let mut warn = [0 as c_char; 256];
        // SAFETY: plain values and valid buffers of the given lengths.
        let raw = unsafe {
            cvpx_enc_open(
                s.width as c_int,
                s.height as c_int,
                s.time_base.0 as c_int,
                s.time_base.1 as c_int,
                threads(),
                s.crf as c_int,
                (s.deadline == Deadline::Realtime) as c_int,
                s.cpu_used,
                s.row_mt as c_int,
                keyint,
                err.as_mut_ptr(),
                err.len() as c_int,
                warn.as_mut_ptr(),
                warn.len() as c_int,
            )
        };
        if raw.is_null() {
            bail!("{}", message(&err));
        }
        let w = message(&warn);
        if !w.is_empty() {
            log::warn!("{w}");
        }
        // libvpxenc.c: av_rescale_q(1, av_inv_q(framerate), time_base), else 1.
        let default_duration = if s.fps.0 > 0 && s.fps.1 > 0 {
            let num = s.fps.1 as u128 * s.time_base.1 as u128;
            let den = s.fps.0 as u128 * s.time_base.0 as u128;
            ((num + den / 2) / den) as u64
        } else {
            1
        };
        Ok(Encoder { raw, width: s.width, height: s.height, default_duration, full_range: false })
    }

    /// For the muxer's vpcC / CodecPrivate.
    pub fn codec_info(&self) -> CodecInfo {
        CodecInfo { profile: 0, bit_depth: 8, chroma_subsampling: 1, full_range: self.full_range }
    }

    /// The colour the pictures carry, as libvpxenc.c passes the encoder's `colorspace` and
    /// `color_range` on (`set_colorspace`, `set_color_range`, `rawimg->range`): `matrix` an
    /// `AVColorSpace` / ISO 23091-2 matrix code (2 unspecified), `full_range` None when
    /// unspecified. Call before the first picture. An RGB matrix (0) is refused, as FFmpeg
    /// refuses it for yuv420p; a matrix libvpx has no name for is left unknown with a warning.
    pub fn set_colour(&mut self, matrix: u8, full_range: Option<bool>) -> Result<()> {
        let cs = match matrix {
            0 => bail!("libvpx: RGB colorspace is not compatible with pixel format yuv420p"),
            1 => 2,  // VPX_CS_BT_709
            2 => 0,  // VPX_CS_UNKNOWN
            3 => 6,  // VPX_CS_RESERVED
            5 => 1,  // VPX_CS_BT_601
            6 => 3,  // VPX_CS_SMPTE_170
            7 => 4,  // VPX_CS_SMPTE_240
            9 => 5,  // VPX_CS_BT_2020
            m => {
                log::warn!("libvpx: unsupported colorspace ({m})");
                -1
            }
        };
        let range = full_range == Some(true);
        let mut warn = [0 as c_char; 256];
        // SAFETY: an open encoder and a valid buffer of the given length.
        unsafe { cvpx_enc_colour(self.raw, cs, range as c_int, warn.as_mut_ptr(), warn.len() as c_int) };
        let w = message(&warn);
        if !w.is_empty() {
            log::warn!("{w}");
        }
        self.full_range = range;
        Ok(())
    }

    /// Encode one I420 picture. `duration` is in the time base (0: one frame at
    /// [`Settings::fps`]); `force_key` asks for a keyframe. Gives the packets libvpx finished.
    pub fn encode(&mut self, planes: &[&[u8]], strides: &[usize], pts: i64, duration: u64, force_key: bool) -> Result<Vec<Packet>> {
        if planes.len() < 3 || strides.len() < 3 {
            bail!("libvpx: 3 planes needed");
        }
        for i in 0..3 {
            let (w, h) = if i == 0 { (self.width as usize, self.height as usize) } else { (self.width.div_ceil(2) as usize, self.height.div_ceil(2) as usize) };
            if strides[i] < w || strides[i] > i32::MAX as usize || planes[i].len() < strides[i] * (h - 1) + w {
                bail!("libvpx: plane {i} is too small");
            }
        }
        let ptrs: [*const u8; 3] = [planes[0].as_ptr(), planes[1].as_ptr(), planes[2].as_ptr()];
        let st: [c_int; 3] = [strides[0] as c_int, strides[1] as c_int, strides[2] as c_int];
        let duration = if duration == 0 { self.default_duration } else { duration };
        self.run(Some((&ptrs, &st)), pts, c_ulong::try_from(duration).unwrap_or(c_ulong::MAX), force_key)
    }

    /// Everything libvpx still holds back (look-ahead, alt-ref); the encoder is done after.
    pub fn flush(&mut self) -> Result<Vec<Packet>> {
        let mut all = Vec::new();
        loop {
            let got = self.run(None, 0, 0, false)?;
            if got.is_empty() {
                return Ok(all);
            }
            all.extend(got);
        }
    }

    fn run(&mut self, pic: Option<(&[*const u8; 3], &[c_int; 3])>, pts: i64, duration: c_ulong, force_key: bool) -> Result<Vec<Packet>> {
        let mut err = [0 as c_char; 512];
        let (planes, strides) = match pic {
            Some((p, s)) => (p.as_ptr(), s.as_ptr()),
            None => (std::ptr::null(), std::ptr::null()),
        };
        // SAFETY: the planes outlive the call; libvpx copies the picture into its look-ahead.
        if unsafe { cvpx_enc_encode(self.raw, planes, strides, pts, duration, force_key as c_int, err.as_mut_ptr(), err.len() as c_int) } < 0 {
            bail!("{}", message(&err));
        }
        let mut out = Vec::new();
        loop {
            let (mut data, mut size, mut opts, mut key, mut invisible) = (std::ptr::null(), 0usize, 0i64, 0, 0);
            // SAFETY: valid handle and out pointers.
            if unsafe { cvpx_enc_next(self.raw, &mut data, &mut size, &mut opts, &mut key, &mut invisible) } == 0 {
                break;
            }
            // SAFETY: libvpx gave `size` bytes valid until the next encoder call.
            let bytes = unsafe { std::slice::from_raw_parts(data, size) }.to_vec();
            out.push(Packet { data: bytes, pts: opts, keyframe: key != 0 });
        }
        Ok(out)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and closed once.
        unsafe { cvpx_enc_close(self.raw) }
    }
}

/// One decoded picture: 8-bit 4:2:0, planes tightly packed (stride = plane width).
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Y, U, V.
    pub planes: [Vec<u8>; 3],
    pub strides: [usize; 3],
    pub pts: i64,
}

pub struct Decoder {
    raw: *mut RawDec,
}

// SAFETY: as for Encoder.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Decoder> {
        let mut err = [0 as c_char; 512];
        // SAFETY: valid buffer.
        let raw = unsafe { cvpx_dec_open(threads(), err.as_mut_ptr(), err.len() as c_int) };
        if raw.is_null() {
            bail!("{}", message(&err));
        }
        Ok(Decoder { raw })
    }

    /// Decode one packet (a superframe counts as one); gives the picture it shows, if any,
    /// with `pts`.
    pub fn decode(&mut self, data: &[u8], pts: i64) -> Result<Vec<Frame>> {
        if data.is_empty() {
            return Ok(Vec::new());
        }
        if data.len() > u32::MAX as usize {
            bail!("libvpx: packet too large");
        }
        self.run(data.as_ptr(), data.len(), pts)
    }

    /// Pictures still held back (none for VP9, which libvpx decodes without delay).
    pub fn flush(&mut self) -> Result<Vec<Frame>> {
        self.run(std::ptr::null(), 0, 0)
    }

    fn run(&mut self, data: *const u8, size: usize, pts: i64) -> Result<Vec<Frame>> {
        let mut err = [0 as c_char; 512];
        // SAFETY: data is valid for size bytes (or null for a flush).
        if unsafe { cvpx_dec_decode(self.raw, data, size, err.as_mut_ptr(), err.len() as c_int) } < 0 {
            bail!("{}", message(&err));
        }
        let mut out = Vec::new();
        loop {
            let mut planes = [std::ptr::null(); 3];
            let mut strides = [0 as c_int; 3];
            let (mut w, mut h, mut fmt) = (0, 0, 0);
            // SAFETY: valid handle and out pointers.
            let r = unsafe { cvpx_dec_next(self.raw, planes.as_mut_ptr(), strides.as_mut_ptr(), &mut w, &mut h, &mut fmt) };
            if r == 0 {
                break;
            }
            if r < 0 {
                bail!("libvpx: unsupported picture format {fmt:#x} (only 8-bit 4:2:0)");
            }
            let (w, h) = (w as usize, h as usize);
            let dims = [(w, h), (w.div_ceil(2), h.div_ceil(2)), (w.div_ceil(2), h.div_ceil(2))];
            let mut copies: [Vec<u8>; 3] = Default::default();
            for i in 0..3 {
                let (pw, ph) = dims[i];
                let mut v = Vec::with_capacity(pw * ph);
                for y in 0..ph {
                    // SAFETY: libvpx's plane has ph rows of stride bytes, each at least pw wide.
                    let row = unsafe { std::slice::from_raw_parts(planes[i].offset(y as isize * strides[i] as isize), pw) };
                    v.extend_from_slice(row);
                }
                copies[i] = v;
            }
            out.push(Frame { width: w as u32, height: h as u32, planes: copies, strides: [dims[0].0, dims[1].0, dims[2].0], pts });
        }
        Ok(out)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and closed once.
        unsafe { cvpx_dec_close(self.raw) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// A moving picture: diagonal gradient, a sliding box and fine texture.
    fn picture(w: u32, h: u32, i: u32) -> [Vec<u8>; 3] {
        let (w, h) = (w as usize, h as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let t = i as usize;
        let mut y = vec![0u8; w * h];
        for r in 0..h {
            for c in 0..w {
                let mut v = ((r + c + 3 * t) % 256) as u8 / 2 + 40;
                let bx = (t * 5) % w.max(1);
                if c >= bx && c < bx + w / 6 + 4 && r >= h / 3 && r < h / 3 + h / 5 + 4 {
                    v = 220;
                }
                if (r / 4 + c / 4 + t / 3).is_multiple_of(7) {
                    v = v.wrapping_add(25);
                }
                y[r * w + c] = v;
            }
        }
        let mut u = vec![0u8; cw * ch];
        let mut vv = vec![0u8; cw * ch];
        for r in 0..ch {
            for c in 0..cw {
                u[r * cw + c] = (96 + (c + t) % 64) as u8;
                vv[r * cw + c] = (160 - (r + 2 * t) % 64) as u8;
            }
        }
        [y, u, vv]
    }

    fn psnr(a: &[u8], b: &[u8]) -> f64 {
        assert_eq!(a.len(), b.len());
        let se: f64 = a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).powi(2)).sum();
        if se == 0.0 {
            return 99.0;
        }
        10.0 * (255.0f64 * 255.0 * a.len() as f64 / se).log10()
    }

    fn settings(w: u32, h: u32, deadline: Deadline, crf: u32) -> Settings {
        let cpu_used = if deadline == Deadline::Realtime { 8 } else { 2 };
        Settings { width: w, height: h, time_base: (1, 30), fps: (30, 1), crf, deadline, cpu_used, row_mt: true, keyint: None }
    }

    fn encode_all(s: &Settings, n: u32) -> (Vec<Packet>, Vec<[Vec<u8>; 3]>) {
        let mut e = Encoder::new(s).unwrap();
        let (w, cw) = (s.width as usize, s.width.div_ceil(2) as usize);
        let mut packets = Vec::new();
        let mut pics = Vec::new();
        for i in 0..n {
            let p = picture(s.width, s.height, i);
            packets.extend(e.encode(&[&p[0], &p[1], &p[2]], &[w, cw, cw], i as i64, 1, false).unwrap());
            pics.push(p);
        }
        packets.extend(e.flush().unwrap());
        (packets, pics)
    }

    fn roundtrip(w: u32, h: u32, deadline: Deadline, n: u32) {
        let s = settings(w, h, deadline, 30);
        let (packets, pics) = encode_all(&s, n);
        assert_eq!(packets.len(), n as usize, "{w}x{h} {deadline:?}: one packet per picture");
        assert!(packets[0].keyframe);
        let pts: Vec<i64> = packets.iter().map(|p| p.pts).collect();
        assert_eq!(pts, (0..n as i64).collect::<Vec<_>>());
        let mut d = Decoder::new().unwrap();
        let mut frames = Vec::new();
        for p in &packets {
            frames.extend(d.decode(&p.data, p.pts).unwrap());
        }
        frames.extend(d.flush().unwrap());
        assert_eq!(frames.len(), n as usize);
        let mut sum = 0.0;
        for (f, p) in frames.iter().zip(&pics) {
            assert_eq!((f.width, f.height), (w, h));
            sum += psnr(&f.planes[0], &p[0]);
        }
        let avg = sum / n as f64;
        let bytes: usize = packets.iter().map(|p| p.data.len()).sum();
        eprintln!("{w}x{h} {deadline:?}: {n} frames, {bytes} bytes, luma PSNR {avg:.2} dB");
        assert!(avg > 30.0, "PSNR {avg}");
        assert_eq!(frames.iter().map(|f| f.pts).collect::<Vec<_>>(), pts);
    }

    #[test]
    fn roundtrip_small_realtime() {
        roundtrip(64, 48, Deadline::Realtime, 30);
    }

    #[test]
    fn roundtrip_small_good() {
        roundtrip(64, 48, Deadline::Good, 30);
    }

    #[test]
    fn roundtrip_1366x768_realtime() {
        roundtrip(1366, 768, Deadline::Realtime, 20);
    }

    #[test]
    fn roundtrip_1366x768_good() {
        roundtrip(1366, 768, Deadline::Good, 12);
    }

    #[test]
    fn odd_size_and_keyint() {
        let mut s = settings(33, 17, Deadline::Realtime, 20);
        s.keyint = Some(5);
        let (packets, _) = encode_all(&s, 12);
        assert_eq!(packets.len(), 12);
        let keys: Vec<usize> = packets.iter().enumerate().filter(|(_, p)| p.keyframe).map(|(i, _)| i).collect();
        assert_eq!(keys, vec![0, 5, 10]);
        let mut d = Decoder::new().unwrap();
        let f = d.decode(&packets[0].data, 0).unwrap();
        assert_eq!((f[0].width, f[0].height, f[0].strides), (33, 17, [33, 17, 17]));
    }

    #[test]
    fn bad_settings_and_data() {
        assert!(Encoder::new(&settings(0, 48, Deadline::Good, 30)).is_err());
        assert!(Encoder::new(&settings(64, 48, Deadline::Good, 64)).is_err());
        let mut e = Encoder::new(&settings(64, 48, Deadline::Realtime, 30)).unwrap();
        let small = vec![0u8; 10];
        assert!(e.encode(&[&small, &small, &small], &[64, 32, 32], 0, 1, false).is_err());
        let mut d = Decoder::new().unwrap();
        assert!(d.decode(&[1, 2, 3, 4, 5, 6, 7, 8], 0).is_err());
    }

    // --- against the reference ffmpeg ---------------------------------------------------

    fn ffmpeg() -> Option<PathBuf> {
        let p = std::env::var_os("CAPTARE_REF_FFMPEG").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("ffmpeg"));
        match Command::new(&p).arg("-version").output() {
            Ok(o) if o.status.success() => Some(p),
            _ => {
                eprintln!("skipped: no reference ffmpeg (set CAPTARE_REF_FFMPEG or put ffmpeg on PATH)");
                None
            }
        }
    }

    fn write_ivf(path: &Path, w: u32, h: u32, packets: &[Packet]) {
        let mut b = Vec::new();
        b.extend_from_slice(b"DKIF");
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&32u16.to_le_bytes());
        b.extend_from_slice(b"VP90");
        b.extend_from_slice(&(w as u16).to_le_bytes());
        b.extend_from_slice(&(h as u16).to_le_bytes());
        b.extend_from_slice(&30u32.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&(packets.len() as u32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        for p in packets {
            b.extend_from_slice(&(p.data.len() as u32).to_le_bytes());
            b.extend_from_slice(&p.pts.to_le_bytes());
            b.extend_from_slice(&p.data);
        }
        std::fs::write(path, b).unwrap();
    }

    fn read_ivf(path: &Path) -> Vec<Packet> {
        let b = std::fs::read(path).unwrap();
        assert_eq!(&b[0..4], b"DKIF");
        let mut at = u16::from_le_bytes([b[6], b[7]]) as usize;
        let mut out = Vec::new();
        while at + 12 <= b.len() {
            let n = u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
            let pts = i64::from_le_bytes(b[at + 4..at + 12].try_into().unwrap());
            let data = b[at + 12..at + 12 + n].to_vec();
            // VP9 uncompressed header: frame_marker(2) profile(2) show_existing(1) frame_type(1): key = 0
            let keyframe = data.first().is_some_and(|h| h & 0x08 == 0 && h & 0x04 == 0);
            out.push(Packet { data, pts, keyframe });
            at += 12 + n;
        }
        out
    }

    fn run(cmd: &mut Command) {
        let o = cmd.output().unwrap();
        assert!(o.status.success(), "{:?} failed:\n{}", cmd, String::from_utf8_lossy(&o.stderr));
    }

    /// ffmpeg's decoding of an IVF file to raw yuv420p (`dec`: decoder name or None for its default).
    fn ffmpeg_decode(ff: &Path, ivf: &Path, out: &Path, dec: Option<&str>) -> Vec<u8> {
        let mut c = Command::new(ff);
        c.args(["-hide_banner", "-v", "error", "-y"]);
        if let Some(d) = dec {
            c.args(["-c:v", d]);
        }
        c.arg("-i").arg(ivf).args(["-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p"]).arg(out);
        run(&mut c);
        std::fs::read(out).unwrap()
    }

    fn compare_with_ffmpeg(w: u32, h: u32, deadline: Deadline, n: u32) {
        let Some(ff) = ffmpeg() else { return };
        let dir = std::env::temp_dir().join(format!("captare-vpx-test-{}-{w}x{h}-{deadline:?}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let s = settings(w, h, deadline, 30);
        let (ours, pics) = encode_all(&s, n);
        let raw: Vec<u8> = pics.iter().flat_map(|p| p.iter().flatten().copied()).collect();
        std::fs::write(dir.join("in.yuv"), &raw).unwrap();
        let (dl, cpu) = if deadline == Deadline::Realtime { ("realtime", "8") } else { ("good", "2") };
        run(Command::new(&ff)
            .args(["-hide_banner", "-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", &format!("{w}x{h}"), "-r", "30", "-i"])
            .arg(dir.join("in.yuv"))
            .args(["-c:v", "libvpx-vp9", "-b:v", "0", "-crf", "30", "-deadline", dl, "-cpu-used", cpu, "-row-mt", "1", "-f", "ivf"])
            .arg(dir.join("ref.ivf")));
        let theirs = read_ivf(&dir.join("ref.ivf"));
        write_ivf(&dir.join("ours.ivf"), w, h, &ours);

        let identical = ours.len() == theirs.len() && ours.iter().zip(&theirs).all(|(a, b)| a.data == b.data);
        let ob: usize = ours.iter().map(|p| p.data.len()).sum();
        let tb: usize = theirs.iter().map(|p| p.data.len()).sum();
        let ok: Vec<usize> = ours.iter().enumerate().filter(|(_, p)| p.keyframe).map(|(i, _)| i).collect();
        let tk: Vec<usize> = theirs.iter().enumerate().filter(|(_, p)| p.keyframe).map(|(i, _)| i).collect();

        let dec_ours = ffmpeg_decode(&ff, &dir.join("ours.ivf"), &dir.join("ours.yuv"), None);
        let dec_theirs = ffmpeg_decode(&ff, &dir.join("ref.ivf"), &dir.join("ref.yuv"), None);
        let p_ours = psnr(&dec_ours, &raw);
        let p_theirs = psnr(&dec_theirs, &raw);
        eprintln!(
            "{w}x{h} {deadline:?}: packets ours {} / ffmpeg {}, bytes {ob} / {tb} ({:+.2}%), PSNR {p_ours:.3} / {p_theirs:.3} dB, keyframes {ok:?} / {tk:?}, bit-identical: {identical}",
            ours.len(),
            theirs.len(),
            (ob as f64 / tb as f64 - 1.0) * 100.0
        );
        assert_eq!(ours.len(), theirs.len());
        assert_eq!(ours.iter().map(|p| p.pts).collect::<Vec<_>>(), theirs.iter().map(|p| p.pts).collect::<Vec<_>>());
        assert_eq!(ok, tk);
        if !identical {
            assert!((p_ours - p_theirs).abs() <= 0.1, "PSNR {p_ours} vs {p_theirs}");
            assert!((ob as f64 / tb as f64 - 1.0).abs() <= 0.03, "size {ob} vs {tb}");
        }

        // Our decoder gives exactly what ffmpeg's (native and libvpx) decoding gives, for both files.
        for (name, file, packets) in [("ours", "ours.ivf", &ours), ("ffmpeg", "ref.ivf", &theirs)] {
            let mut d = Decoder::new().unwrap();
            let mut mine: Vec<u8> = Vec::new();
            for p in packets.iter() {
                for f in d.decode(&p.data, p.pts).unwrap() {
                    mine.extend(f.planes.iter().flatten());
                }
            }
            for dec in [None, Some("libvpx-vp9")] {
                let want = ffmpeg_decode(&ff, &dir.join(file), &dir.join("check.yuv"), dec);
                assert!(mine == want, "{name}'s file: our decoder differs from ffmpeg's {dec:?} ({} vs {} bytes)", mine.len(), want.len());
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn against_ffmpeg_small_realtime() {
        compare_with_ffmpeg(64, 48, Deadline::Realtime, 60);
    }

    #[test]
    fn against_ffmpeg_small_good() {
        compare_with_ffmpeg(64, 48, Deadline::Good, 60);
    }

    #[test]
    fn against_ffmpeg_1366x768_realtime() {
        compare_with_ffmpeg(1366, 768, Deadline::Realtime, 45);
    }

    #[test]
    fn against_ffmpeg_1366x768_good() {
        compare_with_ffmpeg(1366, 768, Deadline::Good, 30);
    }

    /// `cargo test --release -p captare-codecs vpx::tests::speed -- --ignored --nocapture`;
    /// CAPTARE_VPX_SPEED_YUV=file.yuv (raw 1920x1080 yuv420p) encodes that instead of the
    /// synthetic pictures, to compare with `ffmpeg -stream_loop -1 ... -benchmark` on it.
    #[test]
    #[ignore]
    fn speed() {
        let (w, h) = (1920u32, 1080u32);
        let pics: Vec<[Vec<u8>; 3]> = match std::env::var_os("CAPTARE_VPX_SPEED_YUV") {
            Some(f) => {
                let raw = std::fs::read(f).unwrap();
                let (ys, cs) = ((w * h) as usize, (w * h / 4) as usize);
                raw.chunks_exact(ys + 2 * cs).map(|c| [c[..ys].to_vec(), c[ys..ys + cs].to_vec(), c[ys + cs..].to_vec()]).collect()
            }
            None => (0..30).map(|i| picture(w, h, i)).collect(),
        };
        for deadline in [Deadline::Realtime, Deadline::Good] {
            let n = if deadline == Deadline::Realtime { 300 } else { 90 };
            let mut e = Encoder::new(&settings(w, h, deadline, 30)).unwrap();
            let (wl, cw) = (w as usize, w.div_ceil(2) as usize);
            let t = std::time::Instant::now();
            let mut count = 0;
            for i in 0..n {
                let p = &pics[i % pics.len()];
                count += e.encode(&[&p[0], &p[1], &p[2]], &[wl, cw, cw], i as i64, 1, false).unwrap().len();
            }
            count += e.flush().unwrap().len();
            let secs = t.elapsed().as_secs_f64();
            eprintln!("1920x1080 {deadline:?}: {count} frames in {secs:.2} s = {:.1} fps ({} threads)", count as f64 / secs, threads());
        }
    }
}
