//! OpenJPEG's decoding functions (openjp2, linked statically when third_party/codecs/openjpeg is
//! there), for `captare_media::still`'s JPEG 2000 decoder, which on Linux finds the same
//! functions in the system's libopenjp2 instead. Pointers to OpenJPEG's own structures are
//! passed as `*mut c_void`; the caller knows their layout.

use std::ffi::{c_char, c_int, c_void};

/// Whether OpenJPEG was built in.
pub const AVAILABLE: bool = cfg!(captare_openjpeg);

pub type MsgHandler = unsafe extern "C" fn(*const c_char, *mut c_void);
pub type Read = unsafe extern "C" fn(*mut c_void, usize, *mut c_void) -> usize;
pub type Skip = unsafe extern "C" fn(i64, *mut c_void) -> i64;
pub type Seek = unsafe extern "C" fn(i64, *mut c_void) -> c_int;
pub type FreeUser = unsafe extern "C" fn(*mut c_void);

/// The functions, when OpenJPEG was built in.
pub struct Api {
    pub stream_default_create: unsafe extern "C" fn(c_int) -> *mut c_void,
    pub stream_set_read_function: unsafe extern "C" fn(*mut c_void, Read),
    pub stream_set_skip_function: unsafe extern "C" fn(*mut c_void, Skip),
    pub stream_set_seek_function: unsafe extern "C" fn(*mut c_void, Seek),
    pub stream_set_user_data: unsafe extern "C" fn(*mut c_void, *mut c_void, Option<FreeUser>),
    pub stream_set_user_data_length: unsafe extern "C" fn(*mut c_void, u64),
    pub stream_destroy: unsafe extern "C" fn(*mut c_void),
    pub create_decompress: unsafe extern "C" fn(c_int) -> *mut c_void,
    pub destroy_codec: unsafe extern "C" fn(*mut c_void),
    pub set_default_decoder_parameters: unsafe extern "C" fn(*mut c_void),
    pub setup_decoder: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    pub set_error_handler: unsafe extern "C" fn(*mut c_void, MsgHandler, *mut c_void) -> c_int,
    pub set_warning_handler: unsafe extern "C" fn(*mut c_void, MsgHandler, *mut c_void) -> c_int,
    pub set_info_handler: unsafe extern "C" fn(*mut c_void, MsgHandler, *mut c_void) -> c_int,
    pub read_header: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> c_int,
    pub decode: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> c_int,
    pub end_decompress: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    pub image_destroy: unsafe extern "C" fn(*mut c_void),
}

/// OpenJPEG's functions; `None` when it wasn't built in.
pub fn api() -> Option<Api> {
    #[cfg(captare_openjpeg)]
    {
        use ffi::*;
        Some(Api {
            stream_default_create: opj_stream_default_create,
            stream_set_read_function: opj_stream_set_read_function,
            stream_set_skip_function: opj_stream_set_skip_function,
            stream_set_seek_function: opj_stream_set_seek_function,
            stream_set_user_data: opj_stream_set_user_data,
            stream_set_user_data_length: opj_stream_set_user_data_length,
            stream_destroy: opj_stream_destroy,
            create_decompress: opj_create_decompress,
            destroy_codec: opj_destroy_codec,
            set_default_decoder_parameters: opj_set_default_decoder_parameters,
            setup_decoder: opj_setup_decoder,
            set_error_handler: opj_set_error_handler,
            set_warning_handler: opj_set_warning_handler,
            set_info_handler: opj_set_info_handler,
            read_header: opj_read_header,
            decode: opj_decode,
            end_decompress: opj_end_decompress,
            image_destroy: opj_image_destroy,
        })
    }
    #[cfg(not(captare_openjpeg))]
    None
}

#[cfg(captare_openjpeg)]
mod ffi {
    //! The functions, as OpenJPEG 2.x's openjpeg.h declares them.

    use std::ffi::{c_int, c_void};

    use super::{FreeUser, MsgHandler, Read, Seek, Skip};

    unsafe extern "C" {
        pub fn opj_stream_default_create(is_input: c_int) -> *mut c_void;
        pub fn opj_stream_set_read_function(stream: *mut c_void, f: Read);
        pub fn opj_stream_set_skip_function(stream: *mut c_void, f: Skip);
        pub fn opj_stream_set_seek_function(stream: *mut c_void, f: Seek);
        pub fn opj_stream_set_user_data(stream: *mut c_void, data: *mut c_void, free: Option<FreeUser>);
        pub fn opj_stream_set_user_data_length(stream: *mut c_void, len: u64);
        pub fn opj_stream_destroy(stream: *mut c_void);
        pub fn opj_create_decompress(format: c_int) -> *mut c_void;
        pub fn opj_destroy_codec(codec: *mut c_void);
        pub fn opj_set_default_decoder_parameters(params: *mut c_void);
        pub fn opj_setup_decoder(codec: *mut c_void, params: *mut c_void) -> c_int;
        pub fn opj_set_error_handler(codec: *mut c_void, f: MsgHandler, data: *mut c_void) -> c_int;
        pub fn opj_set_warning_handler(codec: *mut c_void, f: MsgHandler, data: *mut c_void) -> c_int;
        pub fn opj_set_info_handler(codec: *mut c_void, f: MsgHandler, data: *mut c_void) -> c_int;
        pub fn opj_read_header(stream: *mut c_void, codec: *mut c_void, image: *mut *mut c_void) -> c_int;
        pub fn opj_decode(codec: *mut c_void, stream: *mut c_void, image: *mut c_void) -> c_int;
        pub fn opj_end_decompress(codec: *mut c_void, stream: *mut c_void) -> c_int;
        pub fn opj_image_destroy(image: *mut c_void);
    }
}
