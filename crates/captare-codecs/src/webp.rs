//! Animated WebP with libwebp's WebPAnimEncoder, set up as FFmpeg's
//! `-c:v libwebp_anim [-lossless 0] -q:v <q> -loop <n>` sets it up
//! (libavcodec/libwebpenc_common.c + libwebpenc_animencoder.c, then the webp muxer):
//! no preset, WebPConfigInit with lossless, quality (from -q:v through FFmpeg's lambda
//! round trip) and method 4 (its compression_level default); WebPAnimEncoderOptionsInit
//! defaults (key frames off: kmin/kmax as libwebp sanitizes them, allow_mixed off, loop count 0);
//! BGRA frames handed over as ARGB (FFmpeg's AV_PIX_FMT_RGB32), so libwebp makes the YUV for
//! lossy frames itself, or yuv420p / yuva420p planes as they are (what FFmpeg's format
//! negotiation picks for YUV input); WebPAnimEncoderAssemble at the end. The webp muxer writes the
//! assembled file as is and then patches the loop count at offset 42 when it is not 0.

use std::ffi::{CStr, c_char, c_int};

use anyhow::{Result, bail};

#[repr(C)]
struct Raw {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn cwebp_anim_open(width: c_int, height: c_int, quality: f32, lossless: c_int, method: c_int, err: *mut c_char, errlen: c_int) -> *mut Raw;
    fn cwebp_anim_add(c: *mut Raw, bgra: *const u8, stride: c_int, timestamp_ms: c_int) -> c_int;
    fn cwebp_anim_add_yuv(
        c: *mut Raw,
        y: *const u8,
        u: *const u8,
        v: *const u8,
        a: *const u8,
        y_stride: c_int,
        uv_stride: c_int,
        a_stride: c_int,
        timestamp_ms: c_int,
    ) -> c_int;
    fn cwebp_anim_end(c: *mut Raw, timestamp_ms: c_int) -> c_int;
    fn cwebp_anim_assemble(c: *mut Raw, out: *mut *mut u8, len: *mut usize) -> c_int;
    fn cwebp_anim_error(c: *mut Raw) -> *const c_char;
    fn cwebp_free(p: *mut u8);
    fn cwebp_anim_close(c: *mut Raw);
}

/// FFmpeg's FF_QP2LAMBDA: -q:v goes into global_quality as q * 118 (truncated to an int) and
/// the encoder divides it back.
const FF_QP2LAMBDA: f64 = 118.0;

/// libwebpenc_common.c's compression_level default (WebPConfig.method).
const METHOD: c_int = 4;

/// The quality FFmpeg's libwebp encoders end up with for `-q:v q`.
pub fn ffmpeg_quality(q: f64) -> f32 {
    let global_quality = (FF_QP2LAMBDA * q) as i32;
    if global_quality < 0 {
        return 75.0;
    }
    (global_quality as f32 / FF_QP2LAMBDA as f32).clamp(0.0, 100.0)
}

pub struct AnimEncoder {
    raw: *mut Raw,
    width: u32,
    height: u32,
    loop_count: u16,
    frames: usize,
}

// SAFETY: the encoder is used from one thread at a time (&mut self).
unsafe impl Send for AnimEncoder {}

impl AnimEncoder {
    /// `quality` is the `-q:v` value (0-100; FFmpeg's lambda round trip is applied, so 75 stays
    /// 75); `lossless` is `-lossless`; `loop_count` is the muxer's `-loop` (0 = forever).
    pub fn new(width: u32, height: u32, quality: f32, lossless: bool, loop_count: u16) -> Result<AnimEncoder> {
        if width == 0 || height == 0 || width > 16_383 || height > 16_383 {
            bail!("libwebp: bad picture size {width}x{height}");
        }
        let q = ffmpeg_quality(quality as f64);
        let mut err = [0 as c_char; 256];
        // SAFETY: valid out buffer.
        let raw = unsafe { cwebp_anim_open(width as c_int, height as c_int, q, lossless as c_int, METHOD, err.as_mut_ptr(), err.len() as c_int) };
        if raw.is_null() {
            // SAFETY: the shim wrote a NUL-terminated message.
            bail!("libwebp: {}", unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy());
        }
        Ok(AnimEncoder { raw, width, height, loop_count, frames: 0 })
    }

    fn error(&self) -> String {
        // SAFETY: valid handle; libwebp returns a NUL-terminated string or NULL.
        let p = unsafe { cwebp_anim_error(self.raw) };
        if p.is_null() {
            return String::new();
        }
        // SAFETY: non-null, NUL-terminated, owned by the encoder.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }

    /// Add one frame: BGRA bytes (FFmpeg's RGB32 on little-endian), `stride` bytes per row (a
    /// multiple of 4), shown from `timestamp_ms` (FFmpeg: time_base.num * pts * 1000 /
    /// time_base.den, integer). Timestamps must increase.
    pub fn add_frame(&mut self, bgra: &[u8], stride: usize, timestamp_ms: i32) -> Result<()> {
        let row = self.width as usize * 4;
        if stride < row || !stride.is_multiple_of(4) {
            bail!("libwebp: bad stride {stride} for width {}", self.width);
        }
        if stride > i32::MAX as usize {
            bail!("libwebp: stride too large");
        }
        let needed = stride.checked_mul(self.height as usize - 1).and_then(|v| v.checked_add(row)).ok_or_else(|| anyhow::anyhow!("libwebp: frame buffer size overflow"))?;
        if bgra.len() < needed {
            bail!("libwebp: frame buffer too small ({} bytes for {}x{})", bgra.len(), self.width, self.height);
        }
        // `shim/webp.c` casts `bgra` to `uint32_t *`; ensure 4-byte alignment.
        let aligned: Vec<u32>;
        let ptr = if (bgra.as_ptr() as usize).is_multiple_of(4) {
            bgra.as_ptr()
        } else {
            aligned = bgra[..needed].as_chunks::<4>().0.iter().map(|&c| u32::from_ne_bytes(c)).collect();
            aligned.as_ptr().cast()
        };
        // SAFETY: the buffer covers height rows of `stride` bytes and is 4-byte aligned;
        // libwebp only reads it and copies the picture before returning.
        let code = unsafe { cwebp_anim_add(self.raw, ptr, stride as c_int, timestamp_ms) };
        if code != 0 {
            bail!("Encoding WebP frame failed with error: {code} ({})", self.error());
        }
        self.frames += 1;
        Ok(())
    }

    /// Add one 4:2:0 frame as FFmpeg hands libwebp yuv420p / yuva420p pictures (libwebp then
    /// encodes those planes, no RGB to YUV step): `y` of `y_stride` bytes per row, `u` / `v`
    /// of `uv_stride` at half size rounded up, `alpha` (full size) optional. Timestamps as in
    /// [`AnimEncoder::add_frame`].
    #[allow(clippy::too_many_arguments)] // the planes, as libwebp takes them
    pub fn add_frame_yuv(&mut self, y: &[u8], u: &[u8], v: &[u8], y_stride: usize, uv_stride: usize, alpha: Option<(&[u8], usize)>, timestamp_ms: i32) -> Result<()> {
        let (w, h) = (self.width as usize, self.height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        if y_stride < w || uv_stride < cw || y_stride > i32::MAX as usize || uv_stride > i32::MAX as usize {
            bail!("libwebp: bad strides {y_stride}/{uv_stride} for width {w}");
        }
        if y.len() < y_stride * (h - 1) + w || u.len() < uv_stride * (ch - 1) + cw || v.len() < uv_stride * (ch - 1) + cw {
            bail!("libwebp: frame planes too small for {w}x{h}");
        }
        let (ap, astride) = match alpha {
            Some((a, s)) => {
                if s < w || s > i32::MAX as usize || a.len() < s * (h - 1) + w {
                    bail!("libwebp: alpha plane too small for {w}x{h}");
                }
                (a.as_ptr(), s)
            }
            None => (std::ptr::null(), 0),
        };
        // SAFETY: the planes cover the picture (checked above); libwebp only reads them and
        // copies the picture before returning.
        let code = unsafe { cwebp_anim_add_yuv(self.raw, y.as_ptr(), u.as_ptr(), v.as_ptr(), ap, y_stride as c_int, uv_stride as c_int, astride as c_int, timestamp_ms) };
        if code != 0 {
            bail!("Encoding WebP frame failed with error: {code} ({})", self.error());
        }
        self.frames += 1;
        Ok(())
    }

    /// Frames added so far.
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Assemble the whole .webp file. `end_timestamp_ms: None` is what FFmpeg does (it never
    /// tells libwebp when the last frame ends, so libwebp gives the last frame the average
    /// duration of the others); `Some(t)` ends the last frame at `t` instead.
    pub fn finish(self, end_timestamp_ms: Option<i32>) -> Result<Vec<u8>> {
        if let Some(t) = end_timestamp_ms {
            // SAFETY: valid handle.
            if unsafe { cwebp_anim_end(self.raw, t) } != 0 {
                bail!("libwebp: could not end the animation at {t} ms ({})", self.error());
            }
        }
        let (mut p, mut len) = (std::ptr::null_mut(), 0usize);
        // SAFETY: valid handle and out pointers; the buffer is freed below.
        if unsafe { cwebp_anim_assemble(self.raw, &mut p, &mut len) } != 0 {
            bail!("WebPAnimEncoderAssemble() failed ({})", self.error());
        }
        // SAFETY: libwebp allocated `len` bytes at `p`.
        let mut data = unsafe { std::slice::from_raw_parts(p, len) }.to_vec();
        // SAFETY: allocated by libwebp, freed once.
        unsafe { cwebp_free(p) };
        // webp_write_trailer(): for animations it patches the loop count at offset 42 (in the
        // ANIM chunk after RIFF + VP8X) when -loop is not 0. A one-frame result is a still image
        // the muxer rewrites to the same bytes.
        if self.loop_count != 0 && is_animated(&data) && data.len() >= 44 {
            data[42..44].copy_from_slice(&self.loop_count.to_le_bytes());
        }
        Ok(data)
    }
}

/// The webp muxer's is_animated_webp_packet().
fn is_animated(d: &[u8]) -> bool {
    let skip = if d.len() >= 4 && &d[..4] == b"RIFF" { 12 } else { 0 };
    d.len() >= skip + 9 && &d[skip..skip + 4] == b"VP8X" && d[skip + 8] & 2 != 0
}

impl Drop for AnimEncoder {
    fn drop(&mut self) {
        // SAFETY: created by cwebp_anim_open, closed once.
        unsafe { cwebp_anim_close(self.raw) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// The reference ffmpeg: $CAPTARE_REF_FFMPEG, else `ffmpeg` on the PATH.
    fn ffmpeg() -> Option<PathBuf> {
        let p = std::env::var_os("CAPTARE_REF_FFMPEG").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("ffmpeg"));
        let ok = Command::new(&p).arg("-version").output().map(|o| o.status.success()).unwrap_or(false);
        if !ok {
            eprintln!("skipped: no reference ffmpeg (set CAPTARE_REF_FFMPEG or put ffmpeg on the PATH)");
        }
        ok.then_some(p)
    }

    fn run(ff: &Path, args: &[&str]) {
        let o = Command::new(ff).arg("-hide_banner").arg("-loglevel").arg("error").arg("-y").args(args).output().unwrap();
        assert!(o.status.success(), "ffmpeg {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }

    const W: usize = 160;
    const H: usize = 120;

    /// (frame count, per-frame durations in ms, loop count) from the ANIM/ANMF chunks.
    fn anim_info(d: &[u8]) -> (usize, Vec<u32>, u16) {
        let mut pos = 12;
        let (mut durations, mut loops) = (Vec::new(), 1u16);
        while pos + 8 <= d.len() {
            let id = &d[pos..pos + 4];
            let size = u32::from_le_bytes([d[pos + 4], d[pos + 5], d[pos + 6], d[pos + 7]]) as usize;
            let body = &d[pos + 8..pos + 8 + size];
            if id == b"ANIM" {
                loops = u16::from_le_bytes([body[4], body[5]]);
            } else if id == b"ANMF" {
                durations.push(u32::from_le_bytes([body[12], body[13], body[14], 0]));
            }
            pos += 8 + size + (size & 1);
        }
        (durations.len(), durations, loops)
    }

    fn psnr(a: &[u8], b: &[u8]) -> f64 {
        let n = a.len().min(b.len());
        let mse: f64 = (0..n).map(|i| (a[i] as f64 - b[i] as f64).powi(2)).sum::<f64>() / n as f64;
        if mse == 0.0 { f64::INFINITY } else { 10.0 * (255.0f64 * 255.0 / mse).log10() }
    }

    fn case(ff: &Path, name: &str, frames: &[u8], q: f32, lossless: bool, loop_count: u16) {
        let dir = std::env::temp_dir().join(format!("captare-codecs-webp-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("in.raw");
        std::fs::write(&raw, frames).unwrap();
        let refp = dir.join("ref.webp");
        let (qs, ls, lps) = (q.to_string(), (lossless as u8).to_string(), loop_count.to_string());
        run(ff, &[
            "-f", "rawvideo", "-pix_fmt", "bgra", "-s", "160x120", "-r", "10", "-i", raw.to_str().unwrap(), "-c:v", "libwebp_anim", "-lossless", &ls,
            "-q:v", &qs, "-loop", &lps, refp.to_str().unwrap(),
        ]);
        let reference = std::fs::read(&refp).unwrap();
        let mut enc = AnimEncoder::new(W as u32, H as u32, q, lossless, loop_count).unwrap();
        for (i, f) in frames.as_chunks::<{ W * H * 4 }>().0.iter().enumerate() {
            // time_base 1/10: 1 * pts * 1000 / 10.
            enc.add_frame(f, W * 4, (i * 1000 / 10) as i32).unwrap();
        }
        let mine = enc.finish(None).unwrap();
        let minep = dir.join("mine.webp");
        std::fs::write(&minep, &mine).unwrap();
        let identical = mine == reference;
        let (ri, mi) = (anim_info(&reference), anim_info(&mine));
        // Decode both with ffmpeg and compare the pictures.
        let (rd, md) = (dir.join("ref.rgba"), dir.join("mine.rgba"));
        run(ff, &["-i", refp.to_str().unwrap(), "-pix_fmt", "bgra", "-f", "rawvideo", rd.to_str().unwrap()]);
        run(ff, &["-i", minep.to_str().unwrap(), "-pix_fmt", "bgra", "-f", "rawvideo", md.to_str().unwrap()]);
        let (rdec, mdec) = (std::fs::read(&rd).unwrap(), std::fs::read(&md).unwrap());
        let p_mine_ref = psnr(&rdec, &mdec);
        let p_src_ref = psnr(frames, &rdec);
        let p_src_mine = psnr(frames, &mdec);
        eprintln!(
            "webp {name}: {} vs {} bytes identical={identical}, frames {} vs {}, durations {:?} vs {:?}, loop {} vs {}, PSNR mine-vs-ref {p_mine_ref:.2} dB, source-vs-ref {p_src_ref:.2} dB, source-vs-mine {p_src_mine:.2} dB",
            mine.len(),
            reference.len(),
            mi.0,
            ri.0,
            mi.1,
            ri.1,
            mi.2,
            ri.2
        );
        assert_eq!(mi, ri, "{name}: frames/durations/loop");
        assert_eq!(rdec.len(), mdec.len(), "{name}: decoded size");
        if !identical {
            assert!(p_mine_ref > 45.0, "{name}: decoded PSNR {p_mine_ref}");
        }
        if std::env::var_os("CAPTARE_TEST_KEEP").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    fn testsrc(ff: &Path) -> Vec<u8> {
        let dir = std::env::temp_dir().join(format!("captare-codecs-webp-src-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("src.raw");
        run(ff, &["-f", "lavfi", "-i", "testsrc2=s=160x120:r=10:d=2", "-pix_fmt", "bgra", "-f", "rawvideo", raw.to_str().unwrap()]);
        let v = std::fs::read(&raw).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(v.len(), W * H * 4 * 20);
        v
    }

    /// testsrc2 with a moving transparent band and a half-transparent corner.
    fn with_alpha(mut v: Vec<u8>) -> Vec<u8> {
        for (i, f) in v.as_chunks_mut::<{ W * H * 4 }>().0.iter_mut().enumerate() {
            for y in 0..H {
                for x in 0..W {
                    let a = if (x + i * 6) % 80 < 25 {
                        0
                    } else if x < 40 && y < 30 {
                        128
                    } else {
                        255
                    };
                    f[(y * W + x) * 4 + 3] = a;
                }
            }
        }
        v
    }

    #[test]
    fn webp_matches_ffmpeg_recording_settings() {
        let Some(ff) = ffmpeg() else { return };
        case(&ff, "rec", &testsrc(&ff), 75.0, false, 0);
    }

    #[test]
    fn webp_matches_ffmpeg_with_alpha() {
        let Some(ff) = ffmpeg() else { return };
        case(&ff, "alpha", &with_alpha(testsrc(&ff)), 75.0, false, 0);
    }

    #[test]
    fn webp_matches_ffmpeg_converter_settings() {
        let Some(ff) = ffmpeg() else { return };
        // Converter quality 30 -> clamp(100 - 30 * 1.4, 10, 100) = 58; loop count patched.
        case(&ff, "conv", &testsrc(&ff), 58.0, false, 3);
    }

    #[test]
    fn webp_matches_ffmpeg_lossless() {
        let Some(ff) = ffmpeg() else { return };
        case(&ff, "lossless", &with_alpha(testsrc(&ff)), 75.0, true, 0);
    }

    #[test]
    fn webp_quality_round_trip() {
        assert_eq!(ffmpeg_quality(75.0), 75.0);
        assert_eq!(ffmpeg_quality(-1.0), 75.0);
        assert!((ffmpeg_quality(57.8) - 6820.0 / 118.0).abs() < 1e-6);
    }
}
