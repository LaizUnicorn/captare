//! An MP4 as Windows reads it, with its edit lists hidden.
//!
//! Some Windows versions apply MP4 edit lists and some don't (with the same DLL version, and
//! not even the same way for every track of a file), so the times they give can't be trusted.
//! Captare applies the lists itself, as FFmpeg does; Windows gets the file with each `edts`
//! box renamed to `free`, and then every version gives the times the track stores. The lengths
//! in the headers, which are those of the edited tracks, become the stored tracks' ones:
//! Windows refuses to seek past them.

use std::ffi::c_void;
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{E_NOTIMPL, E_POINTER, S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION, STG_E_READFAULT};
use windows::Win32::Media::MediaFoundation::{IMFAttributes, IMFByteStream, MF_BYTESTREAM_CONTENT_TYPE, MF_BYTESTREAM_ORIGIN_NAME};
use windows::Win32::System::Com::{ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET};
use windows::core::{HRESULT, HSTRING, Interface, Ref, Result, implement, w};

#[implement(IStream)]
struct Hidden {
    file: File,
    len: u64,
    at: AtomicU64,
    changes: Vec<Change>,
}

/// Bytes Windows sees in place of the file's, and where they stand.
pub type Change = (u64, Vec<u8>);

/// `buf`, read from `at`, with `changes` made.
fn change(buf: &mut [u8], at: u64, changes: &[Change]) {
    for (b, new) in changes {
        for (i, c) in new.iter().enumerate() {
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
        change(&mut buf[..n], at, &self.changes);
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

/// The MP4/MOV file `path` for Media Foundation with `changes` (its edit lists hidden).
pub fn without_edit_lists(path: &Path, changes: Vec<Change>) -> anyhow::Result<IMFByteStream> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    let stream: IStream = Hidden { file, len, at: AtomicU64::new(0), changes }.into();
    // SAFETY: a valid stream, which Media Foundation keeps; valid strings.
    unsafe {
        let bytes = super::mf::MFCreateMFByteStreamOnStream(&stream)?;
        // What tells Media Foundation the kind of file: it has no name to go by.
        let attrs: IMFAttributes = bytes.cast()?;
        attrs.SetString(&MF_BYTESTREAM_CONTENT_TYPE, w!("video/mp4"))?;
        attrs.SetString(&MF_BYTESTREAM_ORIGIN_NAME, &HSTRING::from(path.as_os_str()))?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_changed_wherever_a_read_starts() {
        let file = *b"..edts....edts.";
        for start in 0..file.len() {
            for end in start..=file.len() {
                let mut buf = file[start..end].to_vec();
                change(&mut buf, start as u64, &[(2, b"free".to_vec()), (10, b"free".to_vec())]);
                assert_eq!(buf, b"..free....free."[start..end], "{start}..{end}");
            }
        }
    }
}
