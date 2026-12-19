//! libwebp 1.6 with its own CMake build: only libwebp, libsharpyuv and libwebpmux (which holds
//! WebPAnimEncoder) are built (cmake --build --target libwebpmux), static, SIMD with runtime CPU
//! detection as its CMake sets it up; no tools, examples, demux or decoder-only library.

use std::path::{Path, PathBuf};

use crate::x265::release_flags;
use crate::{Target, c_build};

pub fn build(t: &Target) {
    let src = t.source("libwebp");
    if !src.join("CMakeLists.txt").is_file() {
        panic!("{} is missing: run `git submodule update --init --depth 1`", src.display());
    }
    println!("cargo:rerun-if-changed=shim/webp.c");
    // The shim first: with GNU ld it has to come before the libraries it calls.
    let mut b = c_build(t);
    b.include(src.join("src")).file(Path::new(env!("CARGO_MANIFEST_DIR")).join("shim/webp.c"));
    b.compile("captare_webp_shim");
    let mut cfg = cmake::Config::new(&src);
    cfg.out_dir(t.out.join("webp")).profile("Release").build_target("libwebpmux").define("BUILD_SHARED_LIBS", "OFF").define("CMAKE_POSITION_INDEPENDENT_CODE", "ON");
    for opt in [
        "WEBP_BUILD_ANIM_UTILS", "WEBP_BUILD_CWEBP", "WEBP_BUILD_DWEBP", "WEBP_BUILD_GIF2WEBP", "WEBP_BUILD_IMG2WEBP", "WEBP_BUILD_VWEBP",
        "WEBP_BUILD_WEBPINFO", "WEBP_BUILD_WEBPMUX", "WEBP_BUILD_EXTRAS", "WEBP_BUILD_WEBP_JS", "WEBP_BUILD_FUZZTEST",
    ] {
        cfg.define(opt, "OFF");
    }
    cfg.define("WEBP_BUILD_LIBWEBPMUX", "ON").define("WEBP_ENABLE_SIMD", "ON").define("WEBP_USE_THREAD", "ON").define("WEBP_NEAR_LOSSLESS", "ON");
    // The cmake crate replaces CMake's Release flags with cc's: put them back.
    for f in release_flags(t) {
        cfg.cflag(f);
    }
    let dst = cfg.build();
    // Without an install step the archives stay in the build tree (build/ or build/Release/
    // depending on the generator).
    let build = dst.join("build");
    let mut dirs: Vec<PathBuf> = Vec::new();
    for lib in ["webpmux", "webp", "sharpyuv"] {
        let names = [format!("{lib}.lib"), format!("lib{lib}.lib"), format!("lib{lib}.a")];
        let found = [build.join("Release"), build.clone()]
            .into_iter()
            .flat_map(|d| names.iter().map(move |n| d.join(n)))
            .find(|p| p.is_file())
            .unwrap_or_else(|| panic!("libwebp's {lib} library was not built under {}", build.display()));
        let dir = found.parent().unwrap().to_path_buf();
        if !dirs.contains(&dir) {
            println!("cargo:rustc-link-search=native={}", dir.display());
            dirs.push(dir);
        }
        let stem = found.file_stem().unwrap().to_string_lossy().into_owned();
        let name = if found.extension().is_some_and(|e| e == "a") { stem.strip_prefix("lib").unwrap_or(&stem).to_string() } else { stem };
        println!("cargo:rustc-link-lib=static={name}");
    }
}
