//! libde265 (HEVC decoder) without its CMake project: the decoder's sources as its
//! libde265/CMakeLists.txt lists them, with the SSE4.1 code on x86_64 and Captare's AVX2 code
//! (shim/de265-avx2.cc), both chosen at run time, and Captare's decoding of several pictures at
//! the same time (shim/de265-frames.cc). Its own AVX2 and AVX-512
//! transforms are left out: Visual Studio's build of libde265 never uses them.

use std::path::Path;

use crate::{Target, c_build, sanitized};

/// The libde265 release in third_party/codecs/libde265: bump it with the submodule.
const RELEASE: (u8, u8, u8) = (1, 1, 3);

const SRCS: &[&str] = &[
    "alloc_pool", "bitstream", "cabac", "contextmodel", "de265", "deblock", "decctx", "dpb", "fallback-dct", "fallback-deblk", "fallback-intrapred",
    "fallback-motion", "fallback", "image-io", "image", "intrapred", "md5", "motion", "nal-parser", "nal", "pps", "quality", "refpic", "sao", "scan", "sei",
    "slice", "sps", "threads", "transform", "util", "visualize", "vps", "vui",
];

/// Captare's changes to this release (third_party/README.md says which). The submodule stays as
/// released: copies of its files are changed and compiled.
const PATCH: &str = "libde265.patch";

/// `text` with the changes of one file's part of a unified diff. Every line it names must be
/// exactly where it says: a patch for another release stops the build.
fn changed(file: &str, text: &str, hunks: &str) -> String {
    let old: Vec<&str> = text.split_inclusive('\n').collect();
    let (mut out, mut at) = (String::with_capacity(text.len()), 0);
    for line in hunks.split_inclusive('\n') {
        let rest = line.get(1..).unwrap_or("");
        match line.as_bytes()[0] {
            b'@' => {
                // @@ -first,count +first,count @@
                let first = line.split(['-', ',', ' ']).filter(|x| !x.is_empty()).nth(1).and_then(|x| x.parse::<usize>().ok()).unwrap_or_else(|| panic!("{PATCH}: {line}"));
                assert!((at + 1..=old.len()).contains(&first), "{PATCH}: {file}: {line}");
                out.extend(old[at..first - 1].iter().copied());
                at = first - 1;
            }
            b'+' => out.push_str(rest),
            kind @ (b' ' | b'-') => {
                assert_eq!(old.get(at), Some(&rest), "{PATCH}: {file}, line {}: made for another release", at + 1);
                if kind == b' ' {
                    out.push_str(rest);
                }
                at += 1;
            }
            _ => panic!("{PATCH}: {file}: {line}"),
        }
    }
    out.extend(old[at..].iter().copied());
    out
}

/// Copies the sources (with the x86 ones) to `to`, changed.
fn copy_changed(from: &Path, to: &Path, patch: &str) {
    let mut parts: std::collections::HashMap<&str, &str> = patch
        .split("--- a/")
        .skip(1)
        .map(|p| {
            let (name, rest) = p.split_once('\n').unwrap();
            (name, rest.split_once('\n').unwrap().1)
        })
        .collect();
    for dir in ["", "x86"] {
        std::fs::create_dir_all(to.join(dir)).unwrap();
        for e in std::fs::read_dir(from.join(dir)).unwrap() {
            let path = e.unwrap().path();
            if !path.extension().is_some_and(|x| x == "cc" || x == "h") {
                continue;
            }
            println!("cargo:rerun-if-changed={}", path.display());
            let name = path.file_name().unwrap().to_str().unwrap();
            let mut text = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
            if dir.is_empty() && let Some(hunks) = parts.remove(name) {
                text = changed(name, &text, hunks);
            }
            std::fs::write(to.join(dir).join(name), text).unwrap();
        }
    }
    assert!(parts.is_empty(), "{PATCH}: no such files: {:?}", parts.keys());
}

pub fn build(t: &Target) {
    let root = t.source("libde265");
    let released = root.join("libde265");
    if !released.join("de265.cc").is_file() {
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

    let patch = t.third_party.join(PATCH);
    println!("cargo:rerun-if-changed={}", patch.display());
    let copy = cfg.join("source");
    let src = copy.join("libde265");
    copy_changed(&released, &src, &std::fs::read_to_string(&patch).unwrap().replace("\r\n", "\n"));
    let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("shim");

    let shared = |b: &mut cc::Build| {
        b.include(&cfg).include(&copy).include(&src).include(&shim).define("HAVE_CONFIG_H", None).define("LIBDE265_STATIC_BUILD", None).define("NDEBUG", None);
        if t.windows() {
            b.include(root.join("extra"));
        }
        sanitized(b);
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
        b.file(src.join(f).with_extension("cc"));
    }
    if t.x86_64() {
        b.file(src.join("x86/sse.cc"));
    }
    b.file(shim.join("de265-acceleration.cc")).file(shim.join("de265-frames.cc"));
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
    for f in ["de265.c", "de265-acceleration.cc", "de265-avx2.cc", "de265-frames.cc", "de265-frames.h"] {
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
