//! x265 (HEVC), 8-bit only: its CMake project (source/) built as the static library alone, as
//! `cmake -DENABLE_SHARED=OFF -DENABLE_CLI=OFF -DHIGH_BIT_DEPTH=OFF ...` would, with the
//! assembly (NASM on x86_64, NEON on aarch64), then the C shim in shim/x265.c on top.

use std::path::Path;

use crate::{c_build, Target};

pub fn build(t: &Target) {
    let src = t.source("x265").join("source");
    if !src.join("CMakeLists.txt").is_file() {
        panic!("{} is missing: run `git submodule update --init --depth 1`", src.display());
    }
    let mut c = cmake::Config::new(&src);
    // Always optimised: an unoptimised encoder is unusably slow, even in debug builds.
    c.profile("Release")
        .out_dir(t.out.join("x265"))
        .define("ENABLE_SHARED", "OFF")
        .define("ENABLE_CLI", "OFF")
        .define("ENABLE_TESTS", "OFF")
        .define("HIGH_BIT_DEPTH", "OFF")
        .define("MAIN12", "OFF")
        .define("ENABLE_HDR10_PLUS", "OFF")
        .define("ENABLE_LIBNUMA", "OFF")
        .define("ENABLE_LIBVMAF", "OFF")
        .define("ENABLE_SVT_HEVC", "OFF")
        .define("ENABLE_ALPHA", "OFF")
        .define("ENABLE_MULTIVIEW", "OFF")
        .define("ENABLE_SCC_EXT", "OFF")
        .define("STATIC_LINK_CRT", "OFF")
        .define("NATIVE_BUILD", "OFF")
        .define("WARNINGS_AS_ERRORS", "OFF")
        .define("CHECKED_BUILD", "OFF")
        .define("EXPORT_C_API", "ON")
        .build_target("x265-static");
    if t.x86_64() {
        match &t.nasm {
            Some(n) => {
                c.define("ENABLE_ASSEMBLY", "ON").define("NASM_EXECUTABLE", n);
            }
            None => {
                c.define("ENABLE_ASSEMBLY", "OFF");
            }
        }
    }
    if !t.windows() {
        c.define("ENABLE_PIC", "ON");
    }
    // The cmake crate replaces CMake's Release flags with the cc crate's, which carry no
    // optimisation or NDEBUG: put CMake's usual Release flags back.
    for f in release_flags(t) {
        c.cflag(f).cxxflag(f);
    }
    let dst = c.build();
    let bdir = dst.join("build");
    // Visual Studio puts the library under the configuration's folder, the others don't.
    for d in [bdir.join("Release"), bdir.clone()] {
        println!("cargo:rustc-link-search=native={}", d.display());
    }

    // The shim first, so the linker sees its references to x265 before the library.
    let mut sb = c_build(t);
    sb.include(&src).include(&bdir).file(Path::new(env!("CARGO_MANIFEST_DIR")).join("shim/x265.c"));
    println!("cargo:rerun-if-changed=shim/x265.c");
    sb.compile("x265shim");

    let lib = if t.msvc() { "x265-static" } else { "x265" };
    println!("cargo:rustc-link-lib=static={lib}");
    // x265 reads the CPU's frequency from the registry on Windows.
    if t.windows() {
        println!("cargo:rustc-link-lib=advapi32");
    }
    // x265 is C++: MSVC brings its runtime along by itself, the others need it named.
    match t.os.as_str() {
        "windows" if t.msvc() => {}
        "macos" | "ios" => println!("cargo:rustc-link-lib=c++"),
        "windows" => println!("cargo:rustc-link-lib=stdc++"),
        _ => {
            println!("cargo:rustc-link-lib=stdc++");
            println!("cargo:rustc-link-lib=pthread");
            println!("cargo:rustc-link-lib=m");
            if t.os == "linux" {
                println!("cargo:rustc-link-lib=dl");
                println!("cargo:rustc-link-lib=rt");
            }
        }
    }
}

/// CMake's own Release flags, for the CMake builds.
pub fn release_flags(t: &Target) -> &'static [&'static str] {
    if t.msvc() { &["/O2", "/Ob2", "/DNDEBUG"] } else { &["-O3", "-DNDEBUG"] }
}
