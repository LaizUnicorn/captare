//! libde265 (HEVC decoder) without its CMake project: the decoder's sources as its
//! libde265/CMakeLists.txt lists them, with the SSE4.1 code on x86_64 and Captare's AVX2 code
//! for 10-bit pictures (shim/de265-avx2.cc), both chosen at run time. Its own AVX2 and AVX-512
//! transforms are left out: Visual Studio's build of libde265 never uses them.

use std::path::Path;

use crate::{Target, c_build};

/// The libde265 release in third_party/codecs/libde265: bump it with the submodule.
const RELEASE: (u8, u8, u8) = (1, 1, 3);

const SRCS: &[&str] = &[
    "alloc_pool", "bitstream", "cabac", "contextmodel", "de265", "deblock", "decctx", "dpb", "fallback-dct", "fallback-deblk", "fallback-intrapred",
    "fallback-motion", "fallback", "image-io", "image", "intrapred", "md5", "motion", "nal-parser", "nal", "pps", "quality", "refpic", "sao", "scan", "sei",
    "slice", "sps", "threads", "transform", "util", "visualize", "vps", "vui",
];

/// Corrections to this release (file, its line, the line meant): the sources themselves stay as
/// released, and corrected copies are compiled.
const FIXES: &[(&str, &str, &str)] = &[
    // The slice a block is in is looked up by luma position; `xC` and `yC` are the plane's. With
    // several slices a picture, the chroma at their borders came out wrong.
    (
        "sao",
        "const int ctbSliceAddrRS = img->get_SliceHeader(xC,yC)->SliceAddrRS;",
        "const int ctbSliceAddrRS = img->get_SliceHeader(xCtb << sps->Log2CtbSizeY, yCtb << sps->Log2CtbSizeY)->SliceAddrRS;",
    ),
    // Faster functions for 10-bit pictures, where the processor has AVX2.
    (
        "decctx",
        "  init_acceleration_functions_fallback(&acceleration);\n",
        "  init_acceleration_functions_fallback(&acceleration);\n  void captare_de265_acceleration(acceleration_functions*);\n  captare_de265_acceleration(&acceleration);\n",
    ),
];

pub fn build(t: &Target) {
    let root = t.source("libde265");
    let src = root.join("libde265");
    if !src.join("de265.cc").is_file() {
        panic!("{} is missing: run `git submodule update --init --depth 1`", root.display());
    }
    let (a, b, c) = RELEASE;
    let version = format!("{a}.{b}.{c}");
    let cmake = std::fs::read_to_string(root.join("CMakeLists.txt")).unwrap();
    assert!(cmake.contains(&version), "libde265 is not {version}: compare build/de265.rs with its CMakeLists.txt files");
    let cfg = t.out.join("de265");
    std::fs::create_dir_all(cfg.join("libde265")).unwrap();
    let mut h = String::new();
    if !t.windows() {
        h.push_str("#define HAVE_POSIX_MEMALIGN 1\n");
    }
    if t.windows() || t.os == "linux" {
        h.push_str("#define HAVE_MALLOC_H 1\n");
    }
    if t.x86_64() {
        h.push_str("#define HAVE_SSE4_1 1\n");
    }
    std::fs::write(cfg.join("config.h"), h).unwrap();
    std::fs::write(
        cfg.join("libde265/de265-version.h"),
        format!("#ifndef LIBDE265_VERSION_H\n#define LIBDE265_VERSION_H\n#define LIBDE265_NUMERIC_VERSION 0x{a:02x}{b:02x}{c:02x}00\n#define LIBDE265_VERSION \"{version}\"\n#endif\n"),
    )
    .unwrap();

    let shared = |b: &mut cc::Build| {
        b.include(&cfg).include(&root).include(&src).define("HAVE_CONFIG_H", None).define("LIBDE265_STATIC_BUILD", None).define("NDEBUG", None);
        if t.windows() {
            b.include(root.join("extra"));
        }
    };
    let mut objs = Vec::new();
    let mut cpp = c_build(t);
    cpp.cpp(true).std("c++17");
    shared(&mut cpp);
    if t.msvc() {
        cpp.flag("/EHsc").define("_CRT_SECURE_NO_WARNINGS", None).define("NOMINMAX", None);
    }
    let mut b = cpp.clone();
    for f in SRCS {
        let file = src.join(f).with_extension("cc");
        println!("cargo:rerun-if-changed={}", file.display());
        let fixes: Vec<_> = FIXES.iter().filter(|x| x.0 == *f).collect();
        if fixes.is_empty() {
            b.file(file);
            continue;
        }
        let mut text = std::fs::read_to_string(&file).unwrap().replace("\r\n", "\n");
        for (_, from, to) in fixes {
            assert_eq!(text.matches(from).count(), 1, "{}: the line to correct is not there", file.display());
            text = text.replace(from, to);
        }
        let file = cfg.join(format!("{f}.cc"));
        std::fs::write(&file, text).unwrap();
        b.file(file);
    }
    if t.x86_64() {
        b.file(src.join("x86/sse.cc"));
    }
    let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("shim");
    b.file(shim.join("de265-acceleration.cc"));
    objs.extend(b.compile_intermediates());
    if t.x86_64() {
        let mut b = cpp.clone();
        if !t.msvc() {
            b.flag("-msse4.1");
        }
        for f in ["sse-motion", "sse-dct", "sse-intrapred", "sse-deblk"] {
            b.file(src.join("x86").join(f).with_extension("cc"));
        }
        objs.extend(b.compile_intermediates());
        let mut b = cpp.clone();
        b.flag(if t.msvc() { "/arch:AVX2" } else { "-mavx2" }).file(shim.join("de265-avx2.cc"));
        objs.extend(b.compile_intermediates());
    }
    let mut c = c_build(t);
    shared(&mut c);
    if t.windows() {
        c.file(root.join("extra/win32cond.c"));
    }
    for f in ["de265.c", "de265-acceleration.cc", "de265-avx2.cc"] {
        println!("cargo:rerun-if-changed=shim/{f}");
    }
    c.file(shim.join("de265.c"));
    objs.extend(c.compile_intermediates());
    let mut ar = cc::Build::new();
    // Names the C++ runtime for the linker after this library.
    ar.cpp(true);
    for o in &objs {
        ar.object(o);
    }
    ar.compile("de265");
}
