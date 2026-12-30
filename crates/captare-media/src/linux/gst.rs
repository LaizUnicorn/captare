//! The few GStreamer calls captare-media makes, loaded at run time so the program starts (and
//! reports a clear error) on systems without GStreamer. Only GStreamer 1.x's stable ABI is
//! used: the public fields of GstBuffer, GstMapInfo and GError have not moved since 1.0.

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::{Result, anyhow, bail};
use libloading::Library;

pub type Ptr = *mut c_void;

pub const STATE_NULL: c_int = 1;
pub const STATE_PAUSED: c_int = 3;
pub const STATE_PLAYING: c_int = 4;
pub const STATE_CHANGE_FAILURE: c_int = 0;
pub const STATE_CHANGE_ASYNC: c_int = 2;
pub const FORMAT_TIME: c_int = 3;
pub const SEEK_FLAG_FLUSH: c_int = 1;
pub const SEEK_FLAG_ACCURATE: c_int = 2;
pub const MESSAGE_EOS: c_uint = 1;
pub const MESSAGE_ERROR: c_uint = 2;
pub const MAP_READ: c_int = 1;
pub const CLOCK_TIME_NONE: u64 = u64::MAX;
pub const SECOND: u64 = 1_000_000_000;

/// GstBuffer: GstMiniObject (64 bytes on 64-bit), the pool pointer, then pts, dts, duration.
const BUFFER_PTS_OFFSET: usize = 64 + std::mem::size_of::<usize>();

macro_rules! api {
    ($($name:ident: fn($($arg:ty),*) -> $ret:ty;)*) => {
        #[allow(non_snake_case)]
        pub struct Gst {
            _libs: Vec<Library>,
            $(pub $name: unsafe extern "C" fn($($arg),*) -> $ret,)*
        }

        impl Gst {
            fn load() -> Result<Gst> {
                let names = ["libgstreamer-1.0.so.0", "libgstapp-1.0.so.0", "libgstpbutils-1.0.so.0", "libgobject-2.0.so.0", "libglib-2.0.so.0"];
                let mut libs = Vec::new();
                for n in names {
                    // SAFETY: loading a system library; its initialisers are GStreamer's own.
                    libs.push(unsafe { Library::new(n) }.map_err(|e| anyhow!("GStreamer is not installed ({n}: {e})"))?);
                }
                fn find<T: Copy>(libs: &[Library], name: &str) -> Result<T> {
                    for l in libs {
                        // SAFETY: the symbol's type is the one GStreamer documents for it.
                        if let Ok(s) = unsafe { l.get::<T>(name.as_bytes()) } {
                            return Ok(*s);
                        }
                    }
                    bail!("GStreamer lacks {name}")
                }
                Ok(Gst {
                    $($name: find(&libs, stringify!($name))?,)*
                    _libs: libs,
                })
            }
        }
    };
}

api! {
    gst_init_check: fn(*mut c_int, *mut *mut *mut c_char, *mut Ptr) -> c_int;
    gst_version: fn(*mut c_uint, *mut c_uint, *mut c_uint, *mut c_uint) -> ();
    gst_parse_launch: fn(*const c_char, *mut Ptr) -> Ptr;
    gst_bin_get_by_name: fn(Ptr, *const c_char) -> Ptr;
    gst_element_set_state: fn(Ptr, c_int) -> c_int;
    gst_element_get_state: fn(Ptr, *mut c_int, *mut c_int, u64) -> c_int;
    gst_element_seek_simple: fn(Ptr, c_int, c_int, i64) -> c_int;
    gst_element_query_duration: fn(Ptr, c_int, *mut i64) -> c_int;
    gst_element_get_bus: fn(Ptr) -> Ptr;
    gst_bus_pop_filtered: fn(Ptr, c_uint) -> Ptr;
    gst_bus_timed_pop_filtered: fn(Ptr, u64, c_uint) -> Ptr;
    gst_message_parse_error: fn(Ptr, *mut Ptr, *mut *mut c_char) -> ();
    gst_object_unref: fn(Ptr) -> ();
    gst_mini_object_unref: fn(Ptr) -> ();
    gst_app_sink_try_pull_sample: fn(Ptr, u64) -> Ptr;
    gst_app_sink_is_eos: fn(Ptr) -> c_int;
    gst_app_src_push_buffer: fn(Ptr, Ptr) -> c_int;
    gst_app_src_get_current_level_bytes: fn(Ptr) -> u64;
    gst_app_src_end_of_stream: fn(Ptr) -> c_int;
    gst_app_src_set_caps: fn(Ptr, Ptr) -> ();
    gst_caps_from_string: fn(*const c_char) -> Ptr;
    gst_element_factory_find: fn(*const c_char) -> Ptr;
    gst_plugin_feature_set_rank: fn(Ptr, c_uint) -> ();
    gst_plugin_feature_get_rank: fn(Ptr) -> c_uint;
    gst_buffer_new_allocate: fn(Ptr, usize, Ptr) -> Ptr;
    gst_buffer_fill: fn(Ptr, usize, *const c_void, usize) -> usize;
    gst_sample_get_buffer: fn(Ptr) -> Ptr;
    gst_sample_get_caps: fn(Ptr) -> Ptr;
    gst_buffer_map: fn(Ptr, *mut MapInfo, c_int) -> c_int;
    gst_buffer_unmap: fn(Ptr, *mut MapInfo) -> ();
    gst_caps_get_structure: fn(Ptr, c_uint) -> Ptr;
    gst_caps_to_string: fn(Ptr) -> *mut c_char;
    gst_structure_get_name: fn(Ptr) -> *const c_char;
    gst_structure_get_int: fn(Ptr, *const c_char, *mut c_int) -> c_int;
    gst_structure_get_fraction: fn(Ptr, *const c_char, *mut c_int, *mut c_int) -> c_int;
    gst_structure_get_string: fn(Ptr, *const c_char) -> *const c_char;
    gst_filename_to_uri: fn(*const c_char, *mut Ptr) -> *mut c_char;
    gst_discoverer_new: fn(u64, *mut Ptr) -> Ptr;
    gst_discoverer_discover_uri: fn(Ptr, *const c_char, *mut Ptr) -> Ptr;
    gst_discoverer_info_get_duration: fn(Ptr) -> u64;
    gst_discoverer_info_get_video_streams: fn(Ptr) -> Ptr;
    gst_discoverer_info_get_missing_elements_installer_details: fn(Ptr) -> *const *const c_char;
    gst_discoverer_info_get_audio_streams: fn(Ptr) -> Ptr;
    gst_discoverer_stream_info_get_caps: fn(Ptr) -> Ptr;
    gst_discoverer_stream_info_list_free: fn(Ptr) -> ();
    gst_element_get_factory: fn(Ptr) -> Ptr;
    gst_object_get_name: fn(Ptr) -> *mut c_char;
    g_signal_connect_data: fn(Ptr, *const c_char, Ptr, Ptr, Ptr, c_int) -> std::ffi::c_ulong;
    g_value_init: fn(*mut GValue, usize) -> *mut GValue;
    g_value_set_boolean: fn(*mut GValue, c_int) -> ();
    g_value_unset: fn(*mut GValue) -> ();
    g_object_set_property: fn(Ptr, *const c_char, *const GValue) -> ();
    g_object_unref: fn(Ptr) -> ();
    gst_device_provider_factory_get_by_name: fn(*const c_char) -> Ptr;
    gst_device_provider_get_devices: fn(Ptr) -> Ptr;
    gst_device_get_display_name: fn(Ptr) -> *mut c_char;
    gst_device_has_classes: fn(Ptr, *const c_char) -> c_int;
    g_value_get_string: fn(*const GValue) -> *const c_char;
    g_object_get_property: fn(Ptr, *const c_char, *mut GValue) -> ();
    g_list_free: fn(Ptr) -> ();
    g_error_free: fn(Ptr) -> ();
    g_free: fn(Ptr) -> ();
}

/// GstMapInfo, with room to spare (it is 104 bytes on 64-bit).
/// GLib's GValue.
#[repr(C)]
#[derive(Default)]
pub struct GValue {
    g_type: usize,
    data: [u64; 2],
}

/// GLib's type number of booleans.
const G_TYPE_BOOLEAN: usize = 5 << 2;
/// And of strings.
pub const G_TYPE_STRING: usize = 16 << 2;

/// What a pipeline's FFmpeg H.264 decoder is to do with damaged pictures.
struct Damaged {
    g: &'static Gst,
    leave_out: Arc<AtomicBool>,
}

/// FFmpeg's H.264 decoder in the decoders `bin` makes (`avdec_h264`) leaves out damaged pictures
/// when `leave_out` says so as it is made, as FFmpeg does: those shown before a key frame of an
/// open group, which need the one before it. (GStreamer's has them shown by default.) `bin` is a
/// live bin.
pub(crate) fn leave_out_damaged(g: &'static Gst, bin: Ptr, leave_out: Arc<AtomicBool>) {
    unsafe extern "C" fn added(_bin: Ptr, _sub: Ptr, element: Ptr, data: Ptr) {
        // SAFETY: `data` is the Damaged given below, alive until `gone`; `element` a live element.
        unsafe {
            let d = &*(data as *const Damaged);
            if !d.leave_out.load(Ordering::SeqCst) {
                return;
            }
            let g = d.g;
            let factory = (g.gst_element_get_factory)(element);
            if factory.is_null() {
                return;
            }
            let name = (g.gst_object_get_name)(factory);
            if name.is_null() {
                return;
            }
            let h264 = CStr::from_ptr(name).to_bytes() == b"avdec_h264";
            (g.g_free)(name.cast());
            if h264 {
                let mut v = GValue::default();
                (g.g_value_init)(&mut v, G_TYPE_BOOLEAN);
                (g.g_value_set_boolean)(&mut v, 0);
                (g.g_object_set_property)(element, c"output-corrupt".as_ptr(), &v);
                (g.g_value_unset)(&mut v);
            }
        }
    }
    unsafe extern "C" fn gone(data: Ptr, _closure: Ptr) {
        // SAFETY: the Box given below, dropped once, when the signal goes with the bin.
        drop(unsafe { Box::from_raw(data as *mut Damaged) });
    }
    let callback: unsafe extern "C" fn(Ptr, Ptr, Ptr, Ptr) = added;
    let notify: unsafe extern "C" fn(Ptr, Ptr) = gone;
    let data = Box::into_raw(Box::new(Damaged { g, leave_out })) as Ptr;
    // SAFETY: a bin, which has this signal; the data lives until GLib calls `gone`.
    unsafe {
        (g.g_signal_connect_data)(bin, c"deep-element-added".as_ptr(), callback as Ptr, data, notify as Ptr, 0);
    }
}

#[repr(C, align(8))]
pub struct MapInfo {
    pub memory: Ptr,
    pub flags: c_int,
    pub data: *mut u8,
    pub size: usize,
    pub maxsize: usize,
    _rest: [usize; 12],
}

impl Default for MapInfo {
    fn default() -> Self {
        MapInfo { memory: std::ptr::null_mut(), flags: 0, data: std::ptr::null_mut(), size: 0, maxsize: 0, _rest: [0; 12] }
    }
}

/// GStreamer, loaded and started once.
pub fn gst() -> Result<&'static Gst> {
    static G: OnceLock<std::result::Result<Gst, String>> = OnceLock::new();
    G.get_or_init(|| {
        let g = Gst::load().map_err(|e| format!("{e:#}"))?;
        let mut err = std::ptr::null_mut();
        // SAFETY: gst_init_check with no arguments.
        if unsafe { (g.gst_init_check)(std::ptr::null_mut(), std::ptr::null_mut(), &mut err) } == 0 {
            // SAFETY: err is a GError when set.
            return Err(format!("GStreamer did not start: {}", unsafe { error_text(&g, err) }));
        }
        // GStreamer's libde265 element writes past its picture when the stream's size isn't the
        // container's (seen with HEVC 161 pixels wide in a Matroska file, GStreamer 1.22): it is
        // never chosen. Our own libde265 decodes what it would have.
        #[cfg(feature = "worker")]
        // SAFETY: a lookup; the factory is a GstPluginFeature, and its reference is released.
        unsafe {
            let f = (g.gst_element_factory_find)(c"libde265dec".as_ptr());
            if !f.is_null() {
                (g.gst_plugin_feature_set_rank)(f, 0);
                (g.gst_object_unref)(f);
            }
        }
        Ok(g)
    })
    .as_ref()
    .map_err(|e| anyhow!("{e}"))
}

/// The message of a GError (freed here).
///
/// # Safety
/// `err` is null or a GError.
pub unsafe fn error_text(g: &Gst, err: Ptr) -> String {
    if err.is_null() {
        return "unknown error".into();
    }
    // SAFETY: GError is { GQuark domain; gint code; gchar *message; }.
    unsafe {
        let msg = *(err as *const u8).add(8).cast::<*const c_char>();
        let s = if msg.is_null() { String::new() } else { CStr::from_ptr(msg).to_string_lossy().into_owned() };
        (g.g_error_free)(err);
        s
    }
}

pub fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// A GstBuffer's presentation time in nanoseconds, if it has one.
///
/// # Safety
/// `buf` is a GstBuffer.
pub unsafe fn buffer_pts(buf: Ptr) -> Option<u64> {
    // SAFETY: stable public field of GstBuffer.
    let pts = unsafe { *(buf as *const u8).add(BUFFER_PTS_OFFSET).cast::<u64>() };
    (pts != CLOCK_TIME_NONE).then_some(pts)
}

/// A new GstBuffer holding a copy of `data` with its times (nanoseconds) and keyframe flag.
///
/// # Safety
/// GStreamer is loaded.
pub unsafe fn new_buffer(g: &Gst, data: &[u8], pts: Option<u64>, dts: Option<u64>, duration: Option<u64>, keyframe: bool) -> Ptr {
    // SAFETY: a new buffer of the right size; its public fields are written in place.
    unsafe {
        let buf = (g.gst_buffer_new_allocate)(std::ptr::null_mut(), data.len(), std::ptr::null_mut());
        if buf.is_null() {
            return buf;
        }
        (g.gst_buffer_fill)(buf, 0, data.as_ptr().cast(), data.len());
        let f = (buf as *mut u8).add(BUFFER_PTS_OFFSET).cast::<u64>();
        *f = pts.unwrap_or(CLOCK_TIME_NONE);
        *f.add(1) = dts.unwrap_or(CLOCK_TIME_NONE);
        *f.add(2) = duration.unwrap_or(CLOCK_TIME_NONE);
        if !keyframe {
            // GstMiniObject.flags; GST_BUFFER_FLAG_DELTA_UNIT = GST_MINI_OBJECT_FLAG_LAST << 9.
            *(buf as *mut u8).add(16).cast::<u32>() |= 1 << 13;
        }
        buf
    }
}

/// Whether GStreamer has the element `name`.
pub fn has_element(g: &Gst, name: &str) -> bool {
    // SAFETY: a lookup; the factory reference is released.
    unsafe {
        let f = (g.gst_element_factory_find)(cstr(name).as_ptr());
        if f.is_null() {
            return false;
        }
        (g.gst_object_unref)(f);
        true
    }
}

/// Whether GStreamer takes the element `name` by itself.
pub fn is_ranked(g: &Gst, name: &str) -> bool {
    // SAFETY: a lookup; the factory reference is released.
    unsafe {
        let f = (g.gst_element_factory_find)(cstr(name).as_ptr());
        if f.is_null() {
            return false;
        }
        let rank = (g.gst_plugin_feature_get_rank)(f);
        (g.gst_object_unref)(f);
        rank > 0
    }
}

/// The text of a string pointer GStreamer owns.
///
/// # Safety
/// `p` is null or a NUL-terminated string.
pub unsafe fn text(p: *const c_char) -> Option<String> {
    // SAFETY: as documented.
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

/// The first error on a pipeline's bus, if any.
///
/// # Safety
/// `pipeline` is a GstElement.
pub unsafe fn bus_error(g: &Gst, pipeline: Ptr, wait: u64) -> Option<String> {
    // SAFETY: valid pipeline; the bus and message are unreffed.
    unsafe {
        let bus = (g.gst_element_get_bus)(pipeline);
        if bus.is_null() {
            return None;
        }
        let msg = if wait == 0 { (g.gst_bus_pop_filtered)(bus, MESSAGE_ERROR) } else { (g.gst_bus_timed_pop_filtered)(bus, wait, MESSAGE_ERROR) };
        (g.gst_object_unref)(bus);
        if msg.is_null() {
            return None;
        }
        let (mut err, mut dbg) = (std::ptr::null_mut(), std::ptr::null_mut());
        (g.gst_message_parse_error)(msg, &mut err, &mut dbg);
        if !dbg.is_null() {
            (g.g_free)(dbg.cast());
        }
        (g.gst_mini_object_unref)(msg);
        Some(error_text(g, err))
    }
}

/// Whether GStreamer's H.264 decoder loses a key frame that FFmpeg's, inside it, makes up pictures
/// before (seen in 1.24.1; 1.22 doesn't): see [`crate::fields::FromZero`].
pub(crate) fn loses_key_frames(g: &Gst) -> bool {
    let (mut major, mut minor, mut micro, mut nano) = (0, 0, 0, 0);
    // SAFETY: four numbers to write to.
    unsafe { (g.gst_version)(&mut major, &mut minor, &mut micro, &mut nano) };
    (major, minor) >= (1, 23)
}
