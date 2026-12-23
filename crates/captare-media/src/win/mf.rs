//! Media Foundation's functions, looked up when they are first needed. The N editions of
//! Windows come without it (Microsoft's free Media Feature Pack adds it), and a program that
//! names its DLLs in the usual way doesn't start there at all. Recording with Captare's own
//! encoders and everything Captare decodes itself work without it.
//!
//! Anything here but [`startup`] is called only after that has succeeded, as it also starts COM.

use std::sync::OnceLock;

use windows::Win32::Foundation::{E_NOTIMPL, HMODULE};
use windows::Win32::Media::MediaFoundation::{IMFActivate, IMFAttributes, IMFByteStream, IMFMediaBuffer, IMFMediaSource, IMFMediaType, IMFSample, IMFSourceReader, MF_VERSION, MFSTARTUP_FULL, MFT_ENUM_FLAG, MFT_REGISTER_TYPE_INFO};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, IStream};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{Error, GUID, HRESULT, Interface, PCSTR, PCWSTR, Result, s, w};

/// What the user can do about it.
const ADVICE: &str = "this edition of Windows comes without Microsoft's media features: add the free Media Feature Pack under Optional Features in Windows' Settings, then restart";

/// What `captare-media` exits with then (Captare's recorder goes by it).
pub const NO_MEDIA_FOUNDATION: u8 = 3;

/// Why Media Foundation can't be used.
#[derive(Debug, Clone, PartialEq)]
pub enum Unusable {
    /// Windows doesn't have it.
    Missing,
    /// It didn't start.
    Failed(String),
}

impl std::fmt::Display for Unusable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unusable::Missing => f.write_str(ADVICE),
            Unusable::Failed(e) => write!(f, "Media Foundation did not start: {e}"),
        }
    }
}

impl std::error::Error for Unusable {}

type Out = *mut *mut std::ffi::c_void;
type In = *mut std::ffi::c_void;

struct Functions {
    startup: unsafe extern "system" fn(u32, u32) -> HRESULT,
    create_media_type: unsafe extern "system" fn(Out) -> HRESULT,
    create_sample: unsafe extern "system" fn(Out) -> HRESULT,
    create_memory_buffer: unsafe extern "system" fn(u32, Out) -> HRESULT,
    create_attributes: unsafe extern "system" fn(Out, u32) -> HRESULT,
    byte_stream_on_stream: unsafe extern "system" fn(In, Out) -> HRESULT,
    enumerate: unsafe extern "system" fn(GUID, u32, *const MFT_REGISTER_TYPE_INFO, *const MFT_REGISTER_TYPE_INFO, *mut *mut Option<IMFActivate>, *mut u32) -> HRESULT,
    reader_from_url: unsafe extern "system" fn(PCWSTR, In, Out) -> HRESULT,
    reader_from_source: unsafe extern "system" fn(In, In, Out) -> HRESULT,
    device_sources: Option<unsafe extern "system" fn(In, *mut *mut Option<IMFActivate>, *mut u32) -> HRESULT>,
    reader_from_stream: unsafe extern "system" fn(In, In, Out) -> HRESULT,
}

#[allow(clippy::missing_transmute_annotations)]
fn functions() -> Option<&'static Functions> {
    static FUNCTIONS: OnceLock<Option<Functions>> = OnceLock::new();
    FUNCTIONS
        .get_or_init(|| {
            // SAFETY: Windows' own DLLs, from its folder only, kept to the end. Each function is
            // given the type its documentation says.
            unsafe {
                let dll = |name: PCWSTR| LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok();
                let (platform, reader) = (dll(w!("mfplat.dll"))?, dll(w!("mfreadwrite.dll"))?);
                macro_rules! find {
                    ($dll:expr, $name:literal) => {
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(named($dll, s!($name))?)
                    };
                }
                Some(Functions {
                    startup: find!(platform, "MFStartup"),
                    create_media_type: find!(platform, "MFCreateMediaType"),
                    create_sample: find!(platform, "MFCreateSample"),
                    create_memory_buffer: find!(platform, "MFCreateMemoryBuffer"),
                    create_attributes: find!(platform, "MFCreateAttributes"),
                    byte_stream_on_stream: find!(platform, "MFCreateMFByteStreamOnStream"),
                    enumerate: find!(platform, "MFTEnumEx"),
                    reader_from_url: find!(reader, "MFCreateSourceReaderFromURL"),
                    reader_from_source: find!(reader, "MFCreateSourceReaderFromMediaSource"),
                    // Only the camera needs it.
                    device_sources: dll(w!("mf.dll")).and_then(|d| named(d, s!("MFEnumDeviceSources"))).map(|f| std::mem::transmute(f)),
                    reader_from_stream: find!(reader, "MFCreateSourceReaderFromByteStream"),
                })
            }
        })
        .as_ref()
}

/// # Safety
/// `dll` is a loaded module.
unsafe fn named(dll: HMODULE, name: PCSTR) -> Option<unsafe extern "system" fn() -> isize> {
    // SAFETY: as the caller promises; a name ending in a zero.
    unsafe { GetProcAddress(dll, name) }
}

/// Media Foundation, started once per process (COM in the multithreaded apartment).
pub fn startup() -> std::result::Result<(), Unusable> {
    static DONE: OnceLock<std::result::Result<(), Unusable>> = OnceLock::new();
    DONE.get_or_init(|| {
        // SAFETY: plain COM / MF start-up; never shut down (the process ends instead).
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let f = functions().ok_or(Unusable::Missing)?;
            match (f.startup)(MF_VERSION, MFSTARTUP_FULL).ok() {
                // (Some N editions have DLLs that do nothing.)
                Err(e) if e.code() == E_NOTIMPL => Err(Unusable::Missing),
                other => other.map_err(|e| Unusable::Failed(e.to_string())),
            }
        }
    })
    .clone()
}

/// What to say after "can't decode `codec`", when Windows could with the Media Feature Pack.
pub fn advice(codec: &str) -> Option<&'static str> {
    let windows_has = matches!(codec, "h264" | "mpeg4" | "msmpeg4v2" | "msmpeg4v3" | "h263" | "mjpeg" | "vc1" | "dvvideo" | "mp1" | "mp2" | "mp3") || codec.starts_with("wm");
    (windows_has && startup() == Err(Unusable::Missing)).then_some(ADVICE)
}

fn missing() -> Error {
    Error::from_hresult(E_NOTIMPL)
}

/// The object a function makes.
///
/// # Safety
/// `make` writes an owned interface of type `T` on success.
unsafe fn made<T: Interface>(make: impl FnOnce(&Functions, Out) -> HRESULT) -> Result<T> {
    let mut p = std::ptr::null_mut();
    make(functions().ok_or_else(missing)?, &mut p).ok()?;
    if p.is_null() {
        return Err(missing());
    }
    // SAFETY: as the caller promises.
    Ok(unsafe { T::from_raw(p) })
}

#[allow(non_snake_case)]
pub fn MFCreateMediaType() -> Result<IMFMediaType> {
    // SAFETY: makes a media type.
    unsafe { made(|f, out| (f.create_media_type)(out)) }
}

#[allow(non_snake_case)]
pub fn MFCreateSample() -> Result<IMFSample> {
    // SAFETY: makes a sample.
    unsafe { made(|f, out| (f.create_sample)(out)) }
}

#[allow(non_snake_case)]
pub fn MFCreateMemoryBuffer(size: u32) -> Result<IMFMediaBuffer> {
    // SAFETY: makes a buffer.
    unsafe { made(|f, out| (f.create_memory_buffer)(size, out)) }
}

#[allow(non_snake_case)]
pub fn MFCreateAttributes(size: u32) -> Result<IMFAttributes> {
    // SAFETY: makes an attribute store.
    unsafe { made(|f, out| (f.create_attributes)(out, size)) }
}

#[allow(non_snake_case)]
pub fn MFCreateMFByteStreamOnStream(stream: &IStream) -> Result<IMFByteStream> {
    // SAFETY: a live stream; makes a byte stream, which keeps it.
    unsafe { made(|f, out| (f.byte_stream_on_stream)(stream.as_raw(), out)) }
}

#[allow(non_snake_case)]
pub fn MFCreateSourceReaderFromURL(url: &windows::core::HSTRING, attrs: &IMFAttributes) -> Result<IMFSourceReader> {
    // SAFETY: live arguments; makes a reader.
    unsafe { made(|f, out| (f.reader_from_url)(PCWSTR(url.as_ptr()), attrs.as_raw(), out)) }
}

#[allow(non_snake_case)]
pub fn MFCreateSourceReaderFromByteStream(stream: &IMFByteStream, attrs: &IMFAttributes) -> Result<IMFSourceReader> {
    // SAFETY: live arguments; makes a reader.
    unsafe { made(|f, out| (f.reader_from_stream)(stream.as_raw(), attrs.as_raw(), out)) }
}

#[allow(non_snake_case)]
pub fn MFCreateSourceReaderFromMediaSource(source: &IMFMediaSource, attrs: &IMFAttributes) -> Result<IMFSourceReader> {
    // SAFETY: live arguments; makes a reader.
    unsafe { made(|f, out| (f.reader_from_source)(source.as_raw(), attrs.as_raw(), out)) }
}

/// The capture devices `attrs` asks for.
pub fn device_sources(attrs: &IMFAttributes) -> Result<Vec<IMFActivate>> {
    let f = functions().and_then(|f| f.device_sources).ok_or_else(missing)?;
    let (mut list, mut n) = (std::ptr::null_mut(), 0);
    // SAFETY: MF fills an array it allocates; each entry is taken over and the array freed.
    unsafe {
        f(attrs.as_raw(), &mut list, &mut n).ok()?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let all = (0..n as usize).filter_map(|i| (*list.add(i)).take()).collect();
        windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
        Ok(all)
    }
}

/// The decoders or encoders of a kind.
pub fn transforms(category: GUID, flags: MFT_ENUM_FLAG, input: Option<&MFT_REGISTER_TYPE_INFO>, output: Option<&MFT_REGISTER_TYPE_INFO>) -> Result<Vec<IMFActivate>> {
    let f = functions().ok_or_else(missing)?;
    let pointer = |t: Option<&MFT_REGISTER_TYPE_INFO>| t.map_or(std::ptr::null(), |t| t as *const _);
    let (mut list, mut n) = (std::ptr::null_mut(), 0);
    // SAFETY: MF fills an array it allocates; each entry is taken over and the array freed.
    unsafe {
        (f.enumerate)(category, flags.0 as u32, pointer(input), pointer(output), &mut list, &mut n).ok()?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let all = (0..n as usize).filter_map(|i| (*list.add(i)).take()).collect();
        windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
        Ok(all)
    }
}
