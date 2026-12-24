//! Webcams through Media Foundation: their names, and their pictures as BGRA.

use anyhow::{Context, Result, bail};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaSource, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MFMediaType_Video, MFVideoFormat_RGB32,
};
use windows::core::{GUID, PWSTR};

use crate::camera::{Camera, Sink, better, packed};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn text(a: &IMFActivate, key: &GUID) -> String {
    let (mut p, mut n) = (PWSTR::null(), 0);
    // SAFETY: MF allocates the string, freed here once copied.
    unsafe {
        if a.GetAllocatedString(key, &mut p, &mut n).is_err() || p.is_null() {
            return String::new();
        }
        let s = p.to_string().unwrap_or_default();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn devices() -> Result<Vec<IMFActivate>> {
    super::mf::startup()?;
    let attrs = super::mf::MFCreateAttributes(1)?;
    // SAFETY: a live attribute store.
    unsafe { attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID) }?;
    super::mf::device_sources(&attrs).context("looking for cameras")
}

fn describe(a: &IMFActivate) -> Camera {
    Camera { id: text(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK), name: text(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME) }
}

pub fn list() -> Result<Vec<Camera>> {
    Ok(devices()?.iter().map(describe).collect())
}

/// Pictures of the camera `id` (empty: the first) about `width` wide, until `sink` ends it.
pub fn run(id: &str, width: u32, sink: &mut Sink) -> Result<()> {
    let all = devices()?;
    let device = if id.is_empty() { all.first() } else { all.iter().find(|a| describe(a).id == id) }.context("the camera was not found")?;
    // SAFETY: plain Media Foundation calls on live objects; a locked buffer is read within the
    // length it says it has and unlocked again.
    unsafe {
        let source: IMFMediaSource = device.ActivateObject().context("the camera can't be opened (another program may be using it, or Windows' privacy settings block it)")?;
        // Lets the camera go (and its light off) however this ends.
        struct Close(IMFMediaSource);
        impl Drop for Close {
            fn drop(&mut self) {
                // SAFETY: a live source.
                let _ = unsafe { self.0.Shutdown() };
            }
        }
        let source = Close(source);
        let attrs = super::mf::MFCreateAttributes(1)?;
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = super::mf::MFCreateSourceReaderFromMediaSource(&source.0, &attrs).context("the camera can't be read (Windows' privacy settings may block it)")?;
        let pair = |v: u64| ((v >> 32) as u32, v as u32);
        // The camera's own size nearest what is shown: no more pixels are fetched than needed.
        let mut best = None;
        for i in 0.. {
            let Ok(t) = reader.GetNativeMediaType(VIDEO, i) else { break };
            let (Ok(size), rate) = (t.GetUINT64(&MF_MT_FRAME_SIZE), t.GetUINT64(&MF_MT_FRAME_RATE).map(pair).unwrap_or((30, 1))) else { continue };
            let mode = (pair(size).0, pair(size).1, rate.0 as f64 / rate.1.max(1) as f64);
            if best.as_ref().is_none_or(|(b, _)| better(mode, *b, width)) {
                best = Some((mode, t));
            }
        }
        if let Some((_, t)) = &best {
            reader.SetCurrentMediaType(VIDEO, None, t).context("choosing the camera's picture size")?;
        }
        let t = super::mf::MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(VIDEO, None, &t).context("the camera's pictures can't be converted")?;
        let now = reader.GetCurrentMediaType(VIDEO)?;
        let (mut w, mut h) = pair(now.GetUINT64(&MF_MT_FRAME_SIZE)?);
        // Negative: the rows go from the bottom up.
        let mut stride = now.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or(w as i32 * 4);
        loop {
            let (mut flags, mut sample) = (0u32, None);
            reader.ReadSample(VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample)).context("reading the camera")?;
            if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32 != 0 {
                bail!("the camera went away");
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0
                && let Ok(now) = reader.GetCurrentMediaType(VIDEO)
            {
                if let Ok(size) = now.GetUINT64(&MF_MT_FRAME_SIZE) {
                    (w, h) = pair(size);
                }
                stride = now.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or(w as i32 * 4);
            }
            let Some(sample) = sample else { continue };
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut p, mut n) = (std::ptr::null_mut(), 0u32);
            buffer.Lock(&mut p, None, Some(&mut n))?;
            let bytes = if p.is_null() || n == 0 { &[] } else { std::slice::from_raw_parts(p, n as usize) };
            let picture = packed(bytes, w, h, stride);
            buffer.Unlock()?;
            if let Some(px) = picture
                && !sink(w, h, &px)?
            {
                return Ok(());
            }
        }
    }
}
