//! libvpx with the VP9 encoder and the VP8 and VP9 decoders (8-bit), as `./configure
//! --enable-vp8 --disable-vp8-encoder --enable-vp9 --disable-vp9-highbitdepth --disable-examples --disable-tools --disable-docs
//! --disable-unit-tests --enable-static --disable-shared --enable-pic
//! --enable-runtime-cpu-detect --enable-multithread` builds it, without running configure or
//! make: vpx-config/ holds what they produce (vpx_config.h, the *_rtcd.h dispatch headers and
//! the source list) for x86_64, aarch64 and the C-only build; vpx-config/regenerate.sh makes
//! them again from libvpx's own scripts.
//!
//! x86_64 assembles libvpx's .asm with NASM and compiles the SSE/AVX intrinsics files with the
//! flags libvpx's Makefile gives each suffix (`-msse2` .. `-mavx512*` with GCC/Clang,
//! `/arch:AVX` for *_avx.c / *_avx2.c with MSVC as libvpx's Visual Studio projects do).
//! aarch64 compiles the NEON files, with `-march=armv8.2-a+dotprod(+i8mm)` for the
//! *_neon_dotprod.c / *_neon_i8mm.c ones; runtime CPU detection picks what the machine has.
//! Without NASM (CAPTARE_CODECS_NO_ASM=1) or on other targets the generic C build is used.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::{c_build, nasm, sanitized, Target};

/// libs.mk's ASM_INCLUDES: listed among the sources but only ever %included.
const ASM_INCLUDES: &[&str] = &["third_party/x86inc/x86inc.asm", "vpx_ports/x86_abi_support.asm", "vpx_dsp/x86/bitdepth_conversion_sse2.asm"];

/// The vpx_config.h lines configure sets from the toolchain and OS rather than the CPU.
fn os_lines(t: &Target) -> Vec<(&'static str, &'static str)> {
    let posix = !t.windows();
    let b = |v: bool| if v { "1" } else { "0" };
    let mut lines = vec![
        ("INLINE", if t.msvc() { "__inline" } else { "inline" }),
        ("HAVE_PTHREAD_H", b(posix)),
        // vpx_thread.c only names threads on glibc / bionic / Apple.
        ("HAVE_PTHREAD_SETNAME_NP", b(t.os == "linux" || t.os == "android" || t.os == "macos")),
        ("HAVE_UNISTD_H", b(!t.msvc())),
        ("CONFIG_GCC", b(!t.msvc())),
        ("CONFIG_MSVS", b(t.msvc())),
    ];
    if std::env::var_os("CARGO_FEATURE_FUZZING").is_some() {
        // A quick run: a few bytes can ask for the largest picture.
        lines.extend([("DECODE_WIDTH_LIMIT", "1024"), ("DECODE_HEIGHT_LIMIT", "1024")]);
    }
    lines
}

/// Which group of compiler flags a libvpx C file needs, from its name.
fn isa_group(file: &str) -> &'static str {
    let stem = file.trim_end_matches(".c");
    for suffix in ["_sse2", "_sse3", "_ssse3", "_sse4", "_avx2", "_avx512", "_avx", "_neon_dotprod", "_neon_i8mm", "_sve2", "_sve"] {
        if stem.ends_with(suffix) {
            return suffix;
        }
    }
    ""
}

fn isa_flags(t: &Target, group: &str) -> &'static [&'static str] {
    if t.msvc() {
        // libvpx's gen_msvs_vcxproj.sh gives /arch:AVX to files matching avx.?\.c; MSVC takes
        // the other intrinsics without flags. AVX-512 (which libvpx's configure leaves off for
        // Visual Studio only because its compiler probe is GCC-style) gets /arch:AVX512 so the
        // file stays in EVEX code like GCC's -mavx512* build.
        return match group {
            "_avx" | "_avx2" => &["/arch:AVX"],
            "_avx512" => &["/arch:AVX512"],
            _ => &[],
        };
    }
    // build/make/Makefile
    match group {
        "_sse2" => &["-msse2"],
        "_sse3" => &["-msse3"],
        "_ssse3" => &["-mssse3"],
        "_sse4" => &["-msse4.1"],
        "_avx" => &["-mavx"],
        "_avx2" => &["-mavx2"],
        "_avx512" => &["-mavx512f", "-mavx512cd", "-mavx512bw", "-mavx512dq", "-mavx512vl"],
        "_neon_dotprod" => &["-march=armv8.2-a+dotprod"],
        "_neon_i8mm" => &["-march=armv8.2-a+dotprod+i8mm"],
        "_sve" => &["-march=armv8.2-a+dotprod+i8mm+sve"],
        "_sve2" => &["-march=armv9-a+i8mm+sve2"],
        _ => &[],
    }
}

pub fn build(t: &Target) {
    let src = t.source("libvpx");
    if !src.join("vp9/vp9_cx_iface.c").is_file() {
        panic!("{} is missing: run `git submodule update --init --depth 1`", src.display());
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let asm_x86 = t.x86_64() && t.nasm.is_some();
    let neon = t.aarch64() && !t.msvc();
    let arch = if asm_x86 {
        "x86_64"
    } else if neon {
        "aarch64"
    } else {
        "generic"
    };
    let pre = manifest.join("vpx-config").join(arch);
    println!("cargo:rerun-if-changed=vpx-config");

    // The generated headers go into one directory, which the sources reach as "./vpx_config.h"
    // through the include path (as in libvpx's out-of-tree builds).
    let cfgdir = t.out.join("vpx");
    std::fs::create_dir_all(&cfgdir).unwrap();
    for h in ["vp8_rtcd.h", "vp9_rtcd.h", "vpx_dsp_rtcd.h", "vpx_scale_rtcd.h"] {
        std::fs::copy(pre.join(h), cfgdir.join(h)).unwrap();
    }
    std::fs::copy(manifest.join("vpx-config/vpx_version.h"), cfgdir.join("vpx_version.h")).unwrap();
    let config = std::fs::read_to_string(pre.join("vpx_config.h")).unwrap().replace("\r\n", "\n");
    let over = os_lines(t);
    let mut config_h = String::new();
    for line in config.lines() {
        let mut words = line.split_whitespace();
        let name = match (words.next(), words.next()) {
            (Some("#define"), Some(n)) => n,
            _ => "",
        };
        match over.iter().find(|(k, _)| *k == name) {
            Some((k, v)) => writeln!(config_h, "#define {k} {v}").unwrap(),
            None => writeln!(config_h, "{line}").unwrap(),
        }
    }
    std::fs::write(cfgdir.join("vpx_config.h"), &config_h).unwrap();
    // vpx_config.c: what vpx_codec_build_config() reports.
    std::fs::write(
        cfgdir.join("vpx_config.c"),
        format!(
            "#include \"vpx/vpx_codec.h\"\nstatic const char *const cfg = \"captare-codecs {arch}: --enable-vp8 --disable-vp8-encoder --enable-vp9 --disable-vp9-highbitdepth --enable-pic --enable-runtime-cpu-detect --enable-multithread\";\nconst char *vpx_codec_build_config(void) {{ return cfg; }}\n"
        ),
    )
    .unwrap();

    let list = std::fs::read_to_string(pre.join("sources.txt")).unwrap();
    let mut files: Vec<String> = list.lines().map(str::trim).filter(|l| !l.is_empty() && !ASM_INCLUDES.contains(l)).map(str::to_string).collect();
    if asm_x86 && t.msvc() {
        // vpx_ports.mk: PORTS_SRCS-$(CONFIG_MSVS) += float_control_word.asm (x86_64)
        files.push("vpx_ports/float_control_word.asm".into());
    }
    for f in &files {
        println!("cargo:rerun-if-changed={}", src.join(f).display());
    }

    let mut base = c_build(t);
    base.include(&cfgdir).include(&src).define("NDEBUG", None);
    if t.msvc() {
        // gen_msvs_vcxproj.sh's PreprocessorDefinitions
        base.define("WIN32", None).define("_CRT_SECURE_NO_WARNINGS", None).define("_CRT_SECURE_NO_DEPRECATE", None);
    } else {
        base.std("gnu11").define("_LARGEFILE_SOURCE", None).define("_FILE_OFFSET_BITS", "64");
        if t.aarch64() {
            base.flag("-march=armv8-a");
        }
    }

    sanitized(&mut base);

    // One build per flag group; all objects go into one archive.
    let mut objs: Vec<PathBuf> = Vec::new();
    let mut groups: Vec<&'static str> = Vec::new();
    for f in files.iter().filter(|f| f.ends_with(".c")) {
        let g = isa_group(f);
        if !groups.contains(&g) {
            groups.push(g);
        }
    }
    for g in groups {
        let mut b = base.clone();
        for fl in isa_flags(t, g) {
            b.flag(fl);
        }
        for f in files.iter().filter(|f| f.ends_with(".c") && isa_group(f) == g) {
            b.file(src.join(f));
        }
        if g.is_empty() {
            b.file(cfgdir.join("vpx_config.c"));
        }
        objs.extend(b.compile_intermediates());
    }

    let asm: Vec<&String> = files.iter().filter(|f| f.ends_with(".asm")).collect();
    if asm_x86 && !asm.is_empty() {
        // libs.mk: vpx_config.asm is vpx_config.h's 0/1 defines as "NAME equ VALUE".
        let mut a = String::new();
        for line in config_h.lines() {
            let w: Vec<&str> = line.split_whitespace().collect();
            if w.len() == 3 && w[0] == "#define" && (w[2] == "0" || w[2] == "1") {
                writeln!(a, "{} equ {}", w[1], w[2]).unwrap();
            }
        }
        std::fs::write(cfgdir.join("vpx_config.asm"), a).unwrap();
        let flags: Vec<String> = vec!["-f".into(), t.nasm_format().into(), format!("-I{}/", cfgdir.display()), format!("-I{}/", src.display())];
        let list: Vec<(PathBuf, Vec<String>)> = asm.iter().map(|f| (src.join(f.as_str()), vec![])).collect();
        objs.extend(nasm(t, &t.out.join("vpx-asm"), &list, &flags));
    }

    let mut sb = c_build(t);
    sb.include(&cfgdir).include(&src).file(Path::new(env!("CARGO_MANIFEST_DIR")).join("shim/vpx.c"));
    sanitized(&mut sb);
    println!("cargo:rerun-if-changed=shim/vpx.c");
    println!("cargo:rerun-if-changed=shim/picture.h");
    objs.extend(sb.compile_intermediates());
    let mut ar = cc::Build::new();
    for o in &objs {
        ar.object(o);
    }
    ar.compile("vpx");
}
