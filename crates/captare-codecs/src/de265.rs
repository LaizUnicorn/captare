//! HEVC decoding with libde265.

use std::ffi::{CStr, c_char, c_int, c_uint};

use anyhow::{Result, anyhow, bail};

use crate::picture::{Picture, Raw};

#[repr(C)]
struct RawDec {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn cde265_open(threads: c_int, max_pixels: c_uint) -> *mut RawDec;
    fn cde265_give(c: *mut RawDec, data: *const u8, size: c_int, id: i64) -> c_int;
    fn cde265_end(c: *mut RawDec);
    fn cde265_next(c: *mut RawDec, p: *mut Raw, err: *mut c_char, errlen: c_int) -> c_int;
    fn cde265_reset(c: *mut RawDec) -> c_int;
    fn cde265_close(c: *mut RawDec);
    fn cde265_version() -> *const c_char;
}

pub fn version() -> String {
    // SAFETY: a static NUL-terminated string.
    unsafe { CStr::from_ptr(cde265_version()) }.to_string_lossy().into_owned()
}

pub struct Decoder {
    raw: *mut RawDec,
}

// SAFETY: libde265's context may move between threads; calls take &mut self.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Decoder> {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(16);
        // SAFETY: plain values.
        let raw = unsafe { cde265_open(threads as c_int, crate::MAX_PIXELS) };
        if raw.is_null() {
            bail!("libde265: failed to start");
        }
        Ok(Decoder { raw })
    }

    /// Parameter sets from the file's header.
    pub fn headers<'a>(&mut self, nals: impl IntoIterator<Item = &'a [u8]>) -> Result<()> {
        self.give(nals, 0);
        let mut out = Vec::new();
        self.take(&mut out)
    }

    fn give<'a>(&mut self, nals: impl IntoIterator<Item = &'a [u8]>, id: i64) {
        for n in nals {
            if (3..=i32::MAX as usize).contains(&n.len()) {
                // SAFETY: valid for its length, which fits. A unit it refuses is left out.
                unsafe { cde265_give(self.raw, n.as_ptr(), n.len() as c_int, id) };
            }
        }
    }

    /// Takes in the NAL units (without start codes) of one picture and adds the pictures whose
    /// turn it is and that are ready to `out`; each has the `id` given with its units. Several
    /// are decoded at the same time, so they come some packets later. After an error the next
    /// packets can still be given.
    pub fn decode<'a>(&mut self, nals: impl IntoIterator<Item = &'a [u8]>, id: i64, out: &mut Vec<Picture>) -> Result<()> {
        self.give(nals, id);
        self.take(out)
    }

    /// The pictures still held back, at the end.
    pub fn finish(&mut self, out: &mut Vec<Picture>) -> Result<()> {
        // SAFETY: valid handle.
        unsafe { cde265_end(self.raw) };
        self.take(out)
    }

    fn take(&mut self, out: &mut Vec<Picture>) -> Result<()> {
        let mut failed = None;
        // An error ends one unit: the others are still taken in.
        for _ in 0..10_000 {
            let (mut p, mut err) = (Raw::new(), [0 as c_char; 256]);
            // SAFETY: valid handle, picture and buffer.
            match unsafe { cde265_next(self.raw, &mut p, err.as_mut_ptr(), err.len() as c_int) } {
                0 => break,
                r if r < 0 => {
                    // SAFETY: the shim ends the text.
                    let text = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
                    failed.get_or_insert(anyhow!("{text}"));
                }
                // SAFETY: libde265's planes, valid until the next call.
                _ => out.push(unsafe { Picture::copy(&p) }?),
            }
        }
        failed.map_or(Ok(()), Err)
    }

    /// Ready for another place in the stream; forgets the headers too.
    pub fn reset(&mut self) -> Result<()> {
        // SAFETY: valid handle.
        if unsafe { cde265_reset(self.raw) } < 0 {
            bail!("libde265: out of memory");
        }
        Ok(())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and closed once.
        unsafe { cde265_close(self.raw) }
    }
}

#[cfg(test)]
mod tests {
    unsafe extern "C" {
        fn cde265_acceleration_differs(seed: std::ffi::c_uint, rounds: std::ffi::c_int) -> std::ffi::c_int;
    }

    /// Captare's AVX2 functions give exactly what the plain ones do.
    #[test]
    fn de265_acceleration_changes_nothing() {
        // SAFETY: plain values; called once (it works in static buffers).
        match unsafe { cde265_acceleration_differs(1, 20_000) } {
            #[cfg(target_arch = "x86_64")]
            -1 if std::is_x86_feature_detected!("avx2") => panic!("AVX2 is not used"),
            -1 => {}
            n => assert_eq!(n, 0, "results that differ"),
        }
    }
}
