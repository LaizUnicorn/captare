//! libopus (encoder and decoder), with its own CMake build: static, float API, the default
//! x86 runtime CPU detection (OPUS_X86_MAY_HAVE_SSE/SSE2/SSE4_1/AVX2 with RTCD; SSE/SSE2
//! presumed on x86_64) or NEON on aarch64; no programs, tests, DRED/OSCE or custom modes.

use std::path::Path;

use crate::x265::release_flags;
use crate::{Target, c_build};

pub fn build(t: &Target) {
    let src = t.source("opus");
    if !src.join("CMakeLists.txt").is_file() {
        panic!("{} is missing: run `git submodule update --init --depth 1`", src.display());
    }
    println!("cargo:rerun-if-changed=shim/opus.c");
    // The shim first: with GNU ld it has to come before the library it calls.
    let mut b = c_build(t);
    b.include(src.join("include")).file(Path::new(env!("CARGO_MANIFEST_DIR")).join("shim/opus.c"));
    b.compile("captare_opus_shim");
    let mut cfg = cmake::Config::new(&src);
    // The cmake crate replaces CMake's Release flags with cc's: put them back (optimised,
    // no asserts), as opus's own Release build has them.
    for f in release_flags(t) {
        cfg.cflag(f);
    }
    let dst = cfg
        .out_dir(t.out.join("opus"))
        .profile("Release")
        .define("BUILD_SHARED_LIBS", "OFF")
        .define("OPUS_BUILD_SHARED_LIBRARY", "OFF")
        .define("OPUS_BUILD_TESTING", "OFF")
        .define("OPUS_BUILD_PROGRAMS", "OFF")
        .define("OPUS_CUSTOM_MODES", "OFF")
        .define("OPUS_FIXED_POINT", "OFF")
        .define("OPUS_ENABLE_FLOAT_API", "ON")
        .define("OPUS_DRED", "OFF")
        .define("OPUS_OSCE", "OFF")
        .define("OPUS_INSTALL_PKG_CONFIG_MODULE", "OFF")
        .define("OPUS_INSTALL_CMAKE_CONFIG_MODULE", "OFF")
        .define("CMAKE_INSTALL_LIBDIR", "lib")
        .define("CMAKE_POSITION_INDEPENDENT_CODE", "ON")
        .build();
    println!("cargo:rustc-link-search=native={}", dst.join("lib").display());
    println!("cargo:rustc-link-lib=static=opus");
}
