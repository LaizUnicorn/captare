#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| captare_fuzz::json_path(data));
