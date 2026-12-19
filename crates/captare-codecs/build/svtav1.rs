//! SVT-AV1, the encoder library alone (SvtAv1Enc), static, from its CMake project as
//! `cmake -DBUILD_SHARED_LIBS=OFF -DBUILD_APPS=OFF -DBUILD_TESTING=OFF ...` would, with the
//! assembly (NASM on x86_64, NEON on aarch64), then the C shim in shim/svtav1.c on top.

use std::path::Path;

use crate::x265::release_flags;
use crate::{c_build, Target};

pub fn build(t: &Target) {
    let src = t.source("svt-av1");
    if !src.join("Source/API/EbSvtAv1Enc.h").is_file() {
        panic!("{} is missing: run `git submodule update --init --depth 1`", src.display());
    }
    let libdir = t.out.join("svtav1").join("lib");
    let mut c = cmake::Config::new(&src);
    // Always optimised: an unoptimised encoder is unusably slow, even in debug builds.
    c.profile("Release")
        .out_dir(t.out.join("svtav1"))
        .define("BUILD_SHARED_LIBS", "OFF")
        .define("BUILD_APPS", "OFF")
        .define("BUILD_TESTING", "OFF")
        .define("COVERAGE", "OFF")
        // Plain objects, not LTO bytecode the Rust linker can't use.
        .define("SVT_AV1_LTO", "OFF")
        .define("SVT_AV1_PGO", "OFF")
        .define("NATIVE", "OFF")
        .define("REPRODUCIBLE_BUILDS", "ON")
        .define("MINIMAL_BUILD", "OFF")
        .define("RTC_BUILD", "OFF")
        // The project writes its library into its own source tree (Bin/) unless told otherwise.
        .define("CMAKE_OUTPUT_DIRECTORY", &libdir)
        .build_target("SvtAv1Enc");
    if t.x86_64() {
        match &t.nasm {
            Some(n) => {
                c.define("COMPILE_C_ONLY", "OFF").define("CMAKE_ASM_NASM_COMPILER", n);
            }
            None => {
                c.define("COMPILE_C_ONLY", "ON");
            }
        }
    }
    // The cmake crate replaces CMake's Release flags with the cc crate's, which carry no
    // optimisation or NDEBUG: put CMake's usual Release flags back.
    for f in release_flags(t) {
        c.cflag(f).cxxflag(f);
    }
    c.build();
    // Visual Studio adds the configuration's folder below the output directory, the others don't.
    for d in [libdir.join("Release"), libdir.clone()] {
        println!("cargo:rustc-link-search=native={}", d.display());
    }

    // The shim first, so the linker sees its references to SVT-AV1 before the library.
    let mut sb = c_build(t);
    sb.include(src.join("Source/API")).file(Path::new(env!("CARGO_MANIFEST_DIR")).join("shim/svtav1.c"));
    println!("cargo:rerun-if-changed=shim/svtav1.c");
    sb.compile("svtav1shim");

    println!("cargo:rustc-link-lib=static=SvtAv1Enc");
    if !t.windows() {
        println!("cargo:rustc-link-lib=pthread");
        println!("cargo:rustc-link-lib=m");
    }
}
