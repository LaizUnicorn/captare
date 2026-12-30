//! dav1d (AV1 decoder), 8 and 10/12 bits, without its Meson project: the source lists and the
//! settings of its meson.build and src/meson.build for a release build of the static library,
//! with its NASM assembly on x86_64 and its NEON assembly on aarch64 (not with MSVC, whose
//! assembler needs a converter).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::{Target, c_build, nasm, sanitized};

/// The dav1d release in third_party/codecs/dav1d: bump it with the submodule.
const RELEASE: &str = "1.5.5";

const SRCS: &[&str] = &[
    "cdf", "cpu", "ctx", "data", "decode", "dequant_tables", "getbits", "intra_edge", "itx_1d", "lf_mask", "lib", "log", "mem", "msac", "obu", "pal", "picture",
    "qm", "ref", "refmvs", "scan", "tables", "thread_task", "warpmv", "wedge",
];

/// Compiled once for each of 8 and 16 bits (`BITDEPTH`).
const TMPL: &[&str] = &[
    "cdef_apply", "cdef", "fg_apply", "filmgrain", "ipred_prepare", "ipred", "itx", "lf_apply", "loopfilter", "looprestoration", "lr_apply", "mc", "recon",
];

const X86: &[&str] = &["cpuid", "lf_mask", "msac", "pal", "refmvs", "itx_avx512", "cdef_avx2", "cdef_avx512", "itx_avx2", "cdef_sse", "itx_sse"];
const X86_8: &[&str] = &["filmgrain", "ipred", "loopfilter", "looprestoration", "mc"];
const X86_16: &[&str] = &["cdef16", "filmgrain16", "ipred16", "itx16", "loopfilter16", "looprestoration16", "mc16"];

const ARM64: &[&str] = &[
    "itx", "lf_mask", "looprestoration_common", "msac", "refmvs", "cdef", "filmgrain", "ipred", "loopfilter", "looprestoration", "mc", "mc_dotprod", "cdef16",
    "filmgrain16", "ipred16", "itx16", "loopfilter16", "looprestoration16", "mc16", "mc16_sve",
];

pub fn build(t: &Target) {
    let root = t.source("dav1d");
    let src = root.join("src");
    if !src.join("lib.c").is_file() {
        panic!("{} is missing: run `git submodule update --init --depth 1`", root.display());
    }
    let meson = std::fs::read_to_string(root.join("meson.build")).unwrap();
    assert!(meson.contains(&format!("version: '{RELEASE}'")), "dav1d is not {RELEASE}: compare build/dav1d.rs with its meson.build files");
    let asm_x86 = t.x86_64() && t.nasm.is_some();
    let asm_arm = t.aarch64() && !t.msvc();
    let cfg = t.out.join("dav1d");
    std::fs::create_dir_all(&cfg).unwrap();

    let mut h = String::new();
    let mut set = |k: &str, v: bool| writeln!(h, "#define {k} {}", v as u8).unwrap();
    let (linux, posix) = (t.os == "linux", !t.windows());
    set("CONFIG_8BPC", true);
    set("CONFIG_16BPC", true);
    set("HAVE_ASM", asm_x86 || asm_arm);
    set("CONFIG_ASM_DEBUG", false);
    set("TRIM_DSP_FUNCTIONS", true);
    set("CONFIG_LOG", false);
    set("HAVE_CLOCK_GETTIME", posix);
    set("HAVE_SIGACTION", posix);
    set("HAVE_POSIX_MEMALIGN", posix);
    set("HAVE_MEMALIGN", linux);
    set("HAVE_ALIGNED_ALLOC", posix);
    set("HAVE_DLSYM", linux);
    set("HAVE_SYS_TYPES_H", true);
    set("HAVE_UNISTD_H", !t.msvc());
    set("HAVE_IO_H", t.windows());
    set("HAVE_PTHREAD_NP_H", false);
    set("HAVE_GETAUXVAL", linux && !t.x86_64());
    set("HAVE_ELF_AUX_INFO", false);
    set("HAVE_PTHREAD_GETAFFINITY_NP", linux && t.env != "musl");
    set("HAVE_PTHREAD_SETAFFINITY_NP", linux && t.env != "musl");
    set("HAVE_PTHREAD_SETNAME_NP", posix);
    set("HAVE_PTHREAD_SET_NAME_NP", false);
    set("HAVE_C11_GENERIC", true);
    set("ENDIANNESS_BIG", false);
    set("ARCH_AARCH64", t.aarch64());
    set("ARCH_ARM", false);
    // Every assembler of the last years takes these; SVE is left out, few of them being new
    // enough for it.
    set("HAVE_AS_FUNC", false);
    set("HAVE_AS_ARCH_DIRECTIVE", asm_arm);
    for (name, on) in [("DOTPROD", asm_arm), ("I8MM", asm_arm), ("SVE", false), ("SVE2", false)] {
        set(&format!("HAVE_AS_ARCHEXT_{name}_DIRECTIVE"), on);
        set(&format!("HAVE_{name}"), on);
    }
    set("ARCH_X86", t.x86_64());
    set("ARCH_X86_64", t.x86_64());
    set("ARCH_X86_32", false);
    for k in ["ARCH_PPC64LE", "ARCH_RISCV", "ARCH_RV32", "ARCH_RV64", "ARCH_LOONGARCH", "ARCH_LOONGARCH32", "ARCH_LOONGARCH64"] {
        set(k, false);
    }
    if asm_arm {
        h.push_str("#define AS_ARCH_LEVEL armv8.2-a\n#ifndef PIC\n#define PIC 3\n#endif\n");
    }
    // Mach-O symbols start with an underscore; the assembly adds it with PREFIX (meson sets it
    // only there).
    let prefix = t.os == "macos";
    if prefix {
        h.push_str("#define PREFIX 1\n");
    }
    if t.windows() {
        h.push_str("#define _WIN32_WINNT 0x0601\n#define UNICODE 1\n#define _UNICODE 1\n#define __USE_MINGW_ANSI_STDIO 1\n#define _CRT_DECLARE_NONSTDC_NAMES 1\n");
        if t.msvc() {
            h.push_str("#define fseeko _fseeki64\n#define ftello _ftelli64\n");
        }
    }
    std::fs::write(cfg.join("config.h"), h).unwrap();
    std::fs::write(cfg.join("vcs_version.h"), format!("#define DAV1D_VERSION \"{RELEASE}\"\n")).unwrap();

    let mut base = c_build(t);
    base.std("c11").include(&cfg).include(&root).include(root.join("include/dav1d")).include(root.join("include"));
    if t.msvc() {
        // Its own stdatomic.h: Microsoft's needs an experimental switch.
        base.include(root.join("include/compat/msvc"));
        for f in ["-wd4028", "-wd4090", "-wd4996", "-wd5287"] {
            base.flag(f);
        }
    } else {
        base.flag("-fvisibility=hidden").flag("-fomit-frame-pointer").flag("-ffast-math");
        if linux {
            base.define("_GNU_SOURCE", None);
        }
        if t.aarch64() {
            base.flag("-fno-align-functions");
        }
    }
    sanitized(&mut base);
    let mut objs: Vec<PathBuf> = Vec::new();
    let mut b = base.clone();
    let add = |b: &mut cc::Build, f: PathBuf| {
        println!("cargo:rerun-if-changed={}", f.display());
        b.file(f);
    };
    for f in SRCS {
        add(&mut b, src.join(f).with_extension("c"));
    }
    if t.windows() {
        add(&mut b, src.join("win32/thread.c"));
    }
    if asm_x86 {
        add(&mut b, src.join("x86/cpu.c"));
    } else if asm_arm {
        add(&mut b, src.join("arm/cpu.c"));
    }
    println!("cargo:rerun-if-changed=shim/dav1d.c");
    println!("cargo:rerun-if-changed=shim/picture.h");
    b.file(Path::new(env!("CARGO_MANIFEST_DIR")).join("shim/dav1d.c"));
    objs.extend(b.compile_intermediates());
    for depth in ["8", "16"] {
        let mut b = base.clone();
        b.define("BITDEPTH", depth);
        for f in TMPL {
            add(&mut b, src.join(format!("{f}_tmpl.c")));
        }
        // The objects' names come from the files': each depth has its own folder.
        let dir = cfg.join(depth);
        std::fs::create_dir_all(&dir).unwrap();
        objs.extend(b.out_dir(dir).compile_intermediates());
    }
    if asm_x86 {
        std::fs::write(
            cfg.join("config.asm"),
            "%define STACK_ALIGNMENT 16\n%define private_prefix dav1d\n%define ARCH_X86_64 1\n%define ARCH_X86_32 0\n%define PIC 1\n%define FORCE_VEX_ENCODING 0\n",
        )
        .unwrap();
        let mut files: Vec<String> = X86.iter().map(|f| f.to_string()).collect();
        for isa in ["avx512", "avx2", "sse"] {
            files.extend(X86_8.iter().chain(X86_16).map(|f| format!("{f}_{isa}")));
        }
        let files: Vec<(PathBuf, Vec<String>)> = files.iter().map(|f| (src.join("x86").join(f).with_extension("asm"), vec![])).collect();
        let mut flags = vec!["-f".into(), t.nasm_format().into(), format!("-I{}/", src.display()), format!("-I{}/", cfg.display())];
        if prefix {
            flags.push("-DPREFIX".into());
        }
        objs.extend(nasm(t, &cfg.join("asm"), &files, &flags));
    } else if asm_arm {
        let mut b = cc::Build::new();
        b.warnings(false).debug(false).include(&cfg).include(&root).include(&src);
        for f in ARM64 {
            add(&mut b, src.join("arm/64").join(f).with_extension("S"));
        }
        objs.extend(b.compile_intermediates());
    }
    let mut ar = cc::Build::new();
    for o in &objs {
        ar.object(o);
    }
    ar.compile("dav1d");
}
