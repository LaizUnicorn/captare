//! OpenJPEG 2.5 (JPEG 2000 decoding, for still pictures on Windows, which has no decoder of its
//! own) with its own CMake build: only the static openjp2 library (cmake --build --target
//! openjp2), no codec tools, tests, documentation or third-party libraries.
//!
//! Until third_party/codecs/openjpeg is there the build goes on without it (with a warning) and
//! `captare_codecs::openjpeg::AVAILABLE` is false.

use std::path::PathBuf;

use crate::Target;
use crate::x265::release_flags;

pub fn build(t: &Target) {
    println!("cargo::rustc-check-cfg=cfg(captare_openjpeg)");
    let src = t.source("openjpeg");
    if !src.join("CMakeLists.txt").is_file() {
        println!("cargo:warning={} is missing: JPEG 2000 pictures can't be decoded on Windows (run `git submodule update --init --depth 1`)", src.display());
        return;
    }
    let mut cfg = cmake::Config::new(&src);
    cfg.out_dir(t.out.join("openjpeg")).profile("Release").build_target("openjp2").define("BUILD_SHARED_LIBS", "OFF").define("BUILD_STATIC_LIBS", "ON").define("CMAKE_POSITION_INDEPENDENT_CODE", "ON");
    for opt in ["BUILD_CODEC", "BUILD_TESTING", "BUILD_DOC", "BUILD_THIRDPARTY", "BUILD_JPIP", "BUILD_JPIP_SERVER", "BUILD_JAVA", "BUILD_PKGCONFIG_FILES", "BUILD_LUTS_GENERATOR", "BUILD_UNIT_TESTS"] {
        cfg.define(opt, "OFF");
    }
    // The cmake crate replaces CMake's Release flags with cc's: put them back.
    for f in release_flags(t) {
        cfg.cflag(f);
    }
    let dst = cfg.build();
    // OpenJPEG puts its libraries in bin/ (bin/Release/ with multi-config generators).
    let build = dst.join("build");
    let names = ["openjp2.lib", "libopenjp2.lib", "libopenjp2.a", "openjp2_static.lib"];
    let found = [build.join("bin").join("Release"), build.join("bin"), build.join("lib").join("Release"), build.join("lib")]
        .into_iter()
        .flat_map(|d| names.iter().map(move |n| d.join(n)))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("OpenJPEG's openjp2 library was not built under {}", build.display()));
    let dir: PathBuf = found.parent().unwrap().to_path_buf();
    println!("cargo:rustc-link-search=native={}", dir.display());
    let stem = found.file_stem().unwrap().to_string_lossy().into_owned();
    let name = if found.extension().is_some_and(|e| e == "a") { stem.strip_prefix("lib").unwrap_or(&stem).to_string() } else { stem };
    println!("cargo:rustc-link-lib=static={name}");
    println!("cargo:rustc-cfg=captare_openjpeg");
}
