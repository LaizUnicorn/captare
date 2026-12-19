//! AV1 decoding with dav1d, set up as FFmpeg's libavcodec/libdav1d.c sets it up (film grain
//! applied, the highest spatial layer).

use std::ffi::{CStr, c_char, c_int, c_uint};

use anyhow::{Result, anyhow, bail};

use crate::picture::{Picture, Raw};

#[repr(C)]
struct RawDec {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn cdav1d_open(threads: c_int, max_pixels: c_uint) -> *mut RawDec;
    fn cdav1d_give(c: *mut RawDec, data: *const u8, size: usize, id: i64) -> c_int;
    fn cdav1d_next(c: *mut RawDec, end: c_int, p: *mut Raw) -> c_int;
    fn cdav1d_reset(c: *mut RawDec);
    fn cdav1d_close(c: *mut RawDec);
    fn cdav1d_version() -> *const c_char;
}

pub fn version() -> String {
    // SAFETY: a static NUL-terminated string.
    unsafe { CStr::from_ptr(cdav1d_version()) }.to_string_lossy().into_owned()
}

pub struct Decoder {
    raw: *mut RawDec,
}

// SAFETY: dav1d's context may move between threads; calls take &mut self.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Decoder> {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(16);
        // SAFETY: plain values.
        let raw = unsafe { cdav1d_open(threads as c_int, crate::MAX_PIXELS) };
        if raw.is_null() {
            bail!("dav1d: failed to start");
        }
        Ok(Decoder { raw })
    }

    /// Takes in one packet (a temporal unit) and adds the pictures that are ready to `out`, which
    /// may be those of earlier packets; each has the `id` given with its packet. After an error
    /// the next packets can still be given.
    pub fn decode(&mut self, data: &[u8], id: i64, out: &mut Vec<Picture>) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        // SAFETY: data is valid for its length.
        if unsafe { cdav1d_give(self.raw, data.as_ptr(), data.len(), id) } < 0 {
            bail!("dav1d: out of memory");
        }
        self.take(false, out)
    }

    /// The pictures still held back, at the end.
    pub fn finish(&mut self, out: &mut Vec<Picture>) -> Result<()> {
        self.take(true, out)
    }

    fn take(&mut self, end: bool, out: &mut Vec<Picture>) -> Result<()> {
        loop {
            let mut p = Raw::new();
            // SAFETY: valid handle and picture.
            match unsafe { cdav1d_next(self.raw, end as c_int, &mut p) } {
                0 => return Ok(()),
                r if r < 0 => return Err(anyhow!("dav1d: broken data")),
                // SAFETY: dav1d's planes, valid until the next call.
                _ => out.push(unsafe { Picture::copy(&p) }?),
            }
        }
    }

    /// Ready for another place in the stream.
    pub fn reset(&mut self) {
        // SAFETY: valid handle.
        unsafe { cdav1d_reset(self.raw) }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and closed once.
        unsafe { cdav1d_close(self.raw) }
    }
}
