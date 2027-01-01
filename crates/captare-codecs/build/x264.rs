//! libx264, 8-bit only, as `./configure --disable-cli --enable-static --bit-depth=8
//! --disable-opencl --disable-lavf --disable-swscale --disable-ffms --disable-gpac
//! --disable-lsmash --disable-avs` writes config.h (taken from its output on Windows/MSVC and
//! Linux/GCC) and the Makefile's source lists.

use std::fmt::Write as _;

use crate::{c_build, nasm, Target};

/// Every HAVE_* the configure script defines (0 unless set below).
const HAVE: &[&str] = &[
    "MALLOC_H", "ALTIVEC", "ALTIVEC_H", "MMX", "ARMV6", "ARMV6T2", "NEON", "AARCH64", "BEOSTHREAD", "POSIXTHREAD", "WIN32THREAD", "THREAD", "LOG2F",
    "SWSCALE", "LAVF", "FFMS", "GPAC", "AVS", "GPL", "INTERLACED", "VECTOREXT", "CPU_COUNT", "OPENCL", "THP", "LSMASH", "X86_INLINE_ASM", "AS_FUNC",
    "INTEL_DISPATCHER", "MSA", "LSX", "MMAP", "WINRT", "VSX", "ARM_INLINE_ASM", "STRTOK_R", "CLOCK_GETTIME", "BITDEPTH8", "BITDEPTH10", "ELF_AUX_INFO",
    "GETAUXVAL", "SYSCONF", "SYNC_FETCH_AND_ADD", "DOTPROD", "I8MM", "SVE", "SVE2", "AS_ARCHEXT_DOTPROD_DIRECTIVE", "AS_ARCHEXT_I8MM_DIRECTIVE",
    "AS_ARCHEXT_SVE_DIRECTIVE", "AS_ARCHEXT_SVE2_DIRECTIVE",
];

const SRCS: &[&str] = &["common/osdep.c", "common/base.c", "common/cpu.c", "common/tables.c", "encoder/api.c"];

const SRCS_X: &[&str] = &[
    "common/mc.c", "common/predict.c", "common/pixel.c", "common/macroblock.c", "common/frame.c", "common/dct.c", "common/cabac.c", "common/common.c",
    "common/rectangle.c", "common/set.c", "common/quant.c", "common/deblock.c", "common/vlc.c", "common/mvpred.c", "common/bitstream.c",
    "encoder/analyse.c", "encoder/me.c", "encoder/ratecontrol.c", "encoder/set.c", "encoder/macroblock.c", "encoder/cabac.c", "encoder/cavlc.c",
    "encoder/encoder.c", "encoder/lookahead.c", "common/threadpool.c",
];

const ASM_X86_64: &[&str] = &[
    "common/x86/dct-64.asm", "common/x86/trellis-64.asm", "common/x86/bitstream-a.asm", "common/x86/const-a.asm", "common/x86/cabac-a.asm",
    "common/x86/dct-a.asm", "common/x86/deblock-a.asm", "common/x86/mc-a.asm", "common/x86/mc-a2.asm", "common/x86/pixel-a.asm",
    "common/x86/predict-a.asm", "common/x86/quant-a.asm", "common/x86/sad-a.asm",
];

const ASM_AARCH64: &[&str] = &[
    "common/aarch64/bitstream-a.S", "common/aarch64/cabac-a.S", "common/aarch64/dct-a.S", "common/aarch64/deblock-a.S", "common/aarch64/mc-a.S",
    "common/aarch64/pixel-a.S", "common/aarch64/predict-a.S", "common/aarch64/quant-a.S",
];

pub fn build(t: &Target) {
    let src = t.source("x264");
    let cfgdir = t.out.join("x264");
    std::fs::create_dir_all(&cfgdir).unwrap();
    let asm_x86 = t.x86_64() && t.nasm.is_some();
    let asm_arm = t.aarch64() && !t.msvc();

    let mut on: Vec<(&str, &str)> = vec![("BITDEPTH8", "1"), ("GPL", "1"), ("INTERLACED", "1"), ("THREAD", "1"), ("LOG2F", "1")];
    let stack_alignment = if t.windows() {
        on.push(("WIN32THREAD", "1"));
        16
    } else {
        on.extend([("POSIXTHREAD", "1"), ("SYNC_FETCH_AND_ADD", "1"), ("STRTOK_R", "1"), ("CLOCK_GETTIME", "1"), ("SYSCONF", "1"), ("MMAP", "1")]);
        // macOS has neither malloc.h nor CPU_COUNT.
        if t.os == "linux" {
            on.extend([("MALLOC_H", "1"), ("CPU_COUNT", "1"), ("GETAUXVAL", "1"), ("THP", "1")]);
        }
        on.push(("VECTOREXT", "1"));
        if t.x86_64() { 64 } else { 16 }
    };
    if asm_x86 {
        on.push(("MMX", "1"));
        if !t.msvc() {
            on.push(("X86_INLINE_ASM", "1"));
        }
    }
    if asm_arm {
        on.extend([("AARCH64", "1"), ("NEON", "1")]);
        // configure's check: GNU as takes `.func`, clang's assembler (Apple's too) doesn't.
        if !c_build(t).get_compiler().is_like_clang() {
            on.push(("AS_FUNC", "1"));
        }
    }

    let mut config = String::new();
    let arch = match t.arch.as_str() {
        "x86_64" => "X86_64",
        "aarch64" => "AARCH64",
        "x86" => "X86",
        "arm" => "ARM",
        _ => "UNKNOWN",
    };
    // Without assembly the HAVE_* above stay 0, as with configure's --disable-asm.
    writeln!(config, "#define ARCH_{arch} 1").unwrap();
    writeln!(config, "#define SYS_{} 1", if t.windows() { "WINDOWS" } else if t.os == "macos" { "MACOSX" } else { "LINUX" }).unwrap();
    writeln!(config, "#define STACK_ALIGNMENT {stack_alignment}").unwrap();
    if asm_arm {
        // The base level configure starts from; the extensions above it (dotprod, i8mm, SVE) are off.
        config.push_str("#define AS_ARCH_LEVEL armv8-a\n");
        if t.os == "macos" {
            // Mach-O symbols start with an underscore; the assembly adds it with PREFIX.
            config.push_str("#define PREFIX 1\n");
        }
    }
    for h in HAVE {
        let v = on.iter().find(|(k, _)| k == h).map(|(_, v)| *v).unwrap_or("0");
        writeln!(config, "#define HAVE_{h} {v}").unwrap();
    }
    if t.windows() {
        config.push_str("#define fseek _fseeki64\n#define ftell _ftelli64\n");
    } else {
        config.push_str("#define fseek fseeko\n#define ftell ftello\n");
    }
    if t.msvc() && t.x86_64() {
        config.push_str("#define __SSE__ 1\n");
    }
    std::fs::write(cfgdir.join("config.h"), config).unwrap();
    // What x264's version.sh writes for the pinned commit (0480cb0, revision 3223 of the
    // stable branch); the submodule is a shallow clone, so it is not counted here. The
    // version is part of the settings SEI in every recording, as in FFmpeg's libx264.
    // Change both with the submodule.
    std::fs::write(
        cfgdir.join("x264_config.h"),
        "#define X264_GPL           1\n#define X264_INTERLACED    1\n#define X264_BIT_DEPTH     8\n#define X264_CHROMA_FORMAT 0\n#define X264_VERSION \" r3223 0480cb0\"\n#define X264_POINTVER \"0.165.3223 0480cb0\"\n",
    )
    .unwrap();

    let mut b = c_build(t);
    b.include(&cfgdir).include(&src);
    if t.msvc() {
        b.include(src.join("extras")).define("HAVE_STRING_H", None).flag("-fp:fast").flag("-GS-");
    } else {
        b.std("gnu99").define("_GNU_SOURCE", None).flag("-ffast-math").flag("-fomit-frame-pointer").flag("-fno-tree-vectorize").flag("-fvisibility=hidden");
        if t.x86_64() {
            // The STACK_ALIGNMENT of 64 above: GCC's flag, then clang's. Each refuses the other's.
            b.flag_if_supported("-mpreferred-stack-boundary=6").flag_if_supported("-mstack-alignment=64");
        }
    }
    b.define("NDEBUG", None);
    let mut srcs: Vec<&str> = SRCS.to_vec();
    if t.windows() {
        srcs.push("common/win32thread.c");
    }
    for f in &srcs {
        b.file(src.join(f));
    }
    // The bit-depth templated files go into a build of their own (they need BIT_DEPTH).
    let mut bx = b.clone();
    bx.define("HIGH_BIT_DEPTH", "0").define("BIT_DEPTH", "8");
    let mut srcs_x: Vec<&str> = SRCS_X.to_vec();
    if asm_x86 {
        srcs_x.push("common/x86/predict-c.c");
        // Its mbtree_propagate_list for AVX-512 goes 8 macroblocks at a time without
        // stopping at the end of a row: at widths that aren't a multiple of 8 macroblocks it
        // takes in whatever memory follows, and the stream depends on that. x264 sets the
        // AVX2 one just before it; leaving out the AVX-512 line keeps that.
        const SET: &str = "pf->mbtree_propagate_list = mbtree_propagate_list_avx512;";
        let mc = src.join("common/x86/mc-c.c");
        let text = std::fs::read_to_string(&mc).unwrap();
        assert_eq!(text.matches(SET).count(), 1, "x264's mc-c.c changed: see whether mbtree_propagate_list_avx512 still needs leaving out");
        let patched = cfgdir.join("mc-c.c");
        std::fs::write(&patched, text.replace(SET, "")).unwrap();
        bx.include(src.join("common/x86")).file(patched);
        println!("cargo:rerun-if-changed={}", mc.display());
    }
    if asm_arm {
        srcs_x.extend(["common/aarch64/asm-offsets.c", "common/aarch64/mc-c.c", "common/aarch64/predict-c.c"]);
        for f in ASM_AARCH64 {
            bx.file(src.join(f));
        }
    }
    for f in &srcs_x {
        bx.file(src.join(f));
    }
    for f in srcs.iter().chain(&srcs_x) {
        println!("cargo:rerun-if-changed={}", src.join(f).display());
    }
    // x264's own C files are compiled once; the bit-depth ones once more for 8 bits. Both
    // end up in one archive.
    let objs_x = bx.compile_intermediates();
    let mut objs: Vec<std::path::PathBuf> = b.compile_intermediates();
    objs.extend(objs_x);
    if asm_x86 {
        let x86 = src.join("common/x86");
        let mut flags: Vec<String> = vec![
            format!("-I{}/", src.display()),
            format!("-I{}/", x86.display()),
            "-DARCH_X86_64=1".into(),
            "-f".into(),
            t.nasm_format().into(),
            format!("-DSTACK_ALIGNMENT={stack_alignment}"),
        ];
        if !t.windows() {
            flags.push("-DPIC".into());
        }
        if t.os == "macos" {
            flags.push("-DPREFIX".into());
        }
        let mut files: Vec<(std::path::PathBuf, Vec<String>)> = vec![(x86.join("cpu-a.asm"), vec![])];
        for f in ASM_X86_64 {
            files.push((src.join(f), vec!["-DBIT_DEPTH=8".into(), "-Dprivate_prefix=x264_8".into()]));
        }
        objs.extend(nasm(t, &t.out.join("x264-asm"), &files, &flags));
    }
    let mut sb = c_build(t);
    sb.include(&cfgdir).include(&src).file(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("shim/x264.c"));
    println!("cargo:rerun-if-changed=shim/x264.c");
    objs.extend(sb.compile_intermediates());
    let mut ar = cc::Build::new();
    for o in &objs {
        ar.object(o);
    }
    ar.compile("x264");
}
