//! A file as Windows reads it, with an MP4's edit lists hidden or an MPEG file made longer.
//!
//! Some Windows versions apply MP4 edit lists and some don't (with the same DLL version, and
//! not even the same way for every track of a file), so the times they give can't be trusted.
//! Captare applies the lists itself, as FFmpeg does; Windows gets the file with each `edts`
//! box renamed to `free`, and then every version gives the times the track stores.
//!
//! Windows looks for sound through the first megabytes of an MPEG program stream (.mpg, .vob)
//! and refuses a file that ends before it found any. Such a file gets padding packets, which
//! the format has for this, behind its end, after a packet that ends the pictures (without it
//! Windows keeps the last one or two).
//!
//! Some versions keep the last H.264 picture of a transport stream (.ts) too. There another
//! packet behind the end brings it out.

use std::ffi::c_void;
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{E_NOTIMPL, E_POINTER, S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION, STG_E_READFAULT};
use windows::Win32::Media::MediaFoundation::{IMFAttributes, IMFByteStream, MF_BYTESTREAM_CONTENT_TYPE, MF_BYTESTREAM_ORIGIN_NAME, MFCreateMFByteStreamOnStream};
use windows::Win32::System::Com::{ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET};
use windows::core::{HRESULT, HSTRING, Interface, PCWSTR, Ref, Result, implement, w};

#[implement(IStream)]
struct Hidden {
    file: File,
    len: u64,
    at: AtomicU64,
    /// Where the 4 bytes `edts` stand.
    boxes: Vec<u64>,
    /// What follows the file: `end`, then padding, `padding` bytes together (`len` counts
    /// them).
    end: Vec<u8>,
    padding: u64,
}

/// One padding packet of a program stream, 2048 bytes.
const PADDING: [u8; 2048] = {
    let mut p = [0xFF; 2048];
    (p[0], p[1], p[2], p[3], p[4], p[5]) = (0, 0, 1, 0xBE, 0x07, 0xFA);
    p
};

/// `buf`, read from `at`, with the boxes at `boxes` renamed.
fn rename(buf: &mut [u8], at: u64, boxes: &[u64]) {
    for b in boxes {
        for (i, c) in b"free".iter().enumerate() {
            if let Some(i) = (b + i as u64).checked_sub(at)
                && let Some(d) = buf.get_mut(i as usize)
            {
                *d = *c;
            }
        }
    }
}

impl Hidden {
    fn read_at(&self, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            match self.file.seek_read(&mut buf[n..], at + n as u64) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        rename(&mut buf[..n], at, &self.boxes);
        let file = self.len - self.padding;
        // (Only past the file's true end, should it have been cut since.)
        while n < buf.len() && at + n as u64 >= file && at + (n as u64) < self.len {
            let i = (at + n as u64 - file) as usize;
            buf[n] = self.end.get(i).copied().unwrap_or_else(|| PADDING[(i - self.end.len()) % PADDING.len()]);
            n += 1;
        }
        Ok(n)
    }
}

impl ISequentialStream_Impl for Hidden_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, read: *mut u32) -> HRESULT {
        if pv.is_null() {
            return E_POINTER;
        }
        // SAFETY: the caller gives a buffer of `cb` bytes.
        let buf = unsafe { std::slice::from_raw_parts_mut(pv.cast::<u8>(), cb as usize) };
        let Ok(n) = self.read_at(buf, self.at.load(Ordering::Relaxed)) else { return STG_E_READFAULT };
        self.at.fetch_add(n as u64, Ordering::Relaxed);
        if !read.is_null() {
            // SAFETY: a valid pointer when not null.
            unsafe { *read = n as u32 };
        }
        if n < buf.len() { S_FALSE } else { S_OK }
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for Hidden_Impl {
    fn Seek(&self, by: i64, origin: STREAM_SEEK, new: *mut u64) -> Result<()> {
        let from = match origin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => self.at.load(Ordering::Relaxed),
            STREAM_SEEK_END => self.len,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let at = from.checked_add_signed(by).ok_or(STG_E_INVALIDFUNCTION)?;
        self.at.store(at, Ordering::Relaxed);
        if !new.is_null() {
            // SAFETY: a valid pointer when not null.
            unsafe { *new = at };
        }
        Ok(())
    }

    fn Stat(&self, stat: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        if stat.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: the caller gives room for one STATSTG.
        unsafe { stat.write(STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: self.len, ..Default::default() }) };
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(&self, _: Ref<'_, IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }

    fn Revert(&self) -> Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Clone(&self) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

/// The MP4/MOV file `path` for Media Foundation, the `edts` boxes whose names stand at
/// `boxes` hidden.
pub fn without_edit_lists(path: &Path, boxes: Vec<u64>) -> anyhow::Result<IMFByteStream> {
    give(path, boxes, Vec::new(), 0, w!("video/mp4"))
}

/// The MPEG program stream `path` with `end` and enough padding behind it for Windows to open
/// it.
pub fn padded_mpeg(path: &Path, end: Vec<u8>) -> anyhow::Result<IMFByteStream> {
    let padding = (end.len() + (8 << 20)) as u64;
    give(path, Vec::new(), end, padding, w!("video/mpeg"))
}

/// The MPEG transport stream `path` with the packets `end` behind it.
pub fn ended_ts(path: &Path, end: Vec<u8>) -> anyhow::Result<IMFByteStream> {
    let more = end.len() as u64;
    give(path, Vec::new(), end, more, w!("video/vnd.dlna.mpeg-tts"))
}

fn give(path: &Path, boxes: Vec<u64>, end: Vec<u8>, padding: u64, kind: PCWSTR) -> anyhow::Result<IMFByteStream> {
    let file = File::open(path)?;
    let len = file.metadata()?.len() + padding;
    let stream: IStream = Hidden { file, len, at: AtomicU64::new(0), boxes, end, padding }.into();
    // SAFETY: a valid stream, which Media Foundation keeps; valid strings.
    unsafe {
        let bytes = MFCreateMFByteStreamOnStream(&stream)?;
        // What tells Media Foundation the kind of file: it has no name to go by.
        let attrs: IMFAttributes = bytes.cast()?;
        attrs.SetString(&MF_BYTESTREAM_CONTENT_TYPE, kind)?;
        attrs.SetString(&MF_BYTESTREAM_ORIGIN_NAME, &HSTRING::from(path.as_os_str()))?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_are_renamed_wherever_a_read_starts() {
        let file = *b"..edts....edts.";
        for start in 0..file.len() {
            for end in start..=file.len() {
                let mut buf = file[start..end].to_vec();
                rename(&mut buf, start as u64, &[2, 10]);
                assert_eq!(buf, b"..free....free."[start..end], "{start}..{end}");
            }
        }
    }
}
