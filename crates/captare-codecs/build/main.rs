//! Builds the codec libraries in third_party/codecs into static libraries linked into
//! `captare-media`. Only what Captare uses is built: 8-bit encoders, and decoders for VP8, VP9
//! (libvpx), AV1 (dav1d) and HEVC (libde265); no command-line tools, tests or other bit depths.
//!
//! Needs a C compiler (and C++ for x265 and libde265), CMake (x265, SVT-AV1, Opus, libwebp) and, on x86_64,
//! NASM for the assembly that makes the encoders fast. Without NASM the x86_64 build stops
//! with a message, unless CAPTARE_CODECS_NO_ASM=1 asks for the slower C-only build.

use std::path::{Path, PathBuf};
use std::process::Command;

mod dav1d;
mod de265;
mod lame;
mod opus;
mod svtav1;
mod vpx;
mod webp;
mod x264;
mod x265;

/// What is being built for.
pub struct Target {
    pub arch: String,
    pub os: String,
    pub env: String,
    pub out: PathBuf,
    pub third_party: PathBuf,
    /// The NASM to use, when the target uses x86 assembly.
    pub nasm: Option<PathBuf>,
}

impl Target {
    pub fn x86_64(&self) -> bool {
        self.arch == "x86_64"
    }

    pub fn aarch64(&self) -> bool {
        self.arch == "aarch64"
    }

    pub fn windows(&self) -> bool {
        self.os == "windows"
    }

    pub fn msvc(&self) -> bool {
        self.env == "msvc"
    }

    /// NASM's object format.
    pub fn nasm_format(&self) -> &'static str {
        match (self.os.as_str(), self.arch.as_str()) {
            ("windows", _) => "win64",
            ("macos", _) => "macho64",
            _ => "elf64",
        }
    }

    pub fn source(&self, lib: &str) -> PathBuf {
        self.third_party.join(lib)
    }
}

fn main() {
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let manifest = PathBuf::from(env("CARGO_MANIFEST_DIR"));
    let third_party = manifest.join("../../third_party/codecs").canonicalize().expect("third_party/codecs is missing (git submodule update --init)");
    // Without Windows' \\?\ prefix, which the compilers don't take.
    let third_party = PathBuf::from(third_party.to_string_lossy().strip_prefix(r"\\?\").map(str::to_string).unwrap_or_else(|| third_party.to_string_lossy().into_owned()));
    let mut t = Target { arch: env("CARGO_CFG_TARGET_ARCH"), os: env("CARGO_CFG_TARGET_OS"), env: env("CARGO_CFG_TARGET_ENV"), out: PathBuf::from(env("OUT_DIR")), third_party, nasm: None };
    println!("cargo:rerun-if-env-changed=NASM");
    println!("cargo:rerun-if-env-changed=CAPTARE_CODECS_NO_ASM");
    println!("cargo:rerun-if-changed=build");
    if t.x86_64() && env("CAPTARE_CODECS_NO_ASM") != "1" {
        match find_nasm() {
            Some(n) => t.nasm = Some(n),
            None => panic!("NASM is needed to build the video encoders for x86_64 (https://nasm.us; or set NASM to its path). CAPTARE_CODECS_NO_ASM=1 builds them without assembly, several times slower."),
        }
    }
    for lib in ["x264", "lame"] {
        let dir = t.source(lib);
        if !dir.join(if lib == "lame" { "libmp3lame" } else { "common" }).is_dir() {
            panic!("{} is missing: run `git submodule update --init --depth 1`", dir.display());
        }
    }
    x264::build(&t);
    lame::build(&t);
    x265::build(&t);
    svtav1::build(&t);
    vpx::build(&t);
    opus::build(&t);
    webp::build(&t);
    dav1d::build(&t);
    de265::build(&t);
}

/// NASM from $NASM, the PATH, or its usual place on Windows.
fn find_nasm() -> Option<PathBuf> {
    let works = |p: &Path| Command::new(p).arg("-v").output().map(|o| o.status.success()).unwrap_or(false);
    if let Some(p) = std::env::var_os("NASM").map(PathBuf::from) {
        return works(&p).then(|| absolute(p));
    }
    let name = PathBuf::from(if cfg!(windows) { "nasm.exe" } else { "nasm" });
    if works(&name) {
        return Some(absolute(name));
    }
    if cfg!(windows) {
        for base in [std::env::var_os("ProgramFiles"), std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("bin").into_os_string())].into_iter().flatten() {
            let p = PathBuf::from(base).join("NASM").join("nasm.exe");
            if works(&p) {
                return Some(p);
            }
        }
    }
    None
}

/// A full path for a NASM named as a bare program name: CMake (x265, SVT-AV1) takes a bare
/// name for a file in its own build folder.
fn absolute(p: PathBuf) -> PathBuf {
    if p.components().count() > 1 || p.is_absolute() {
        return std::path::absolute(&p).unwrap_or(p);
    }
    std::env::var_os("PATH")
        .and_then(|paths| std::env::split_paths(&paths).map(|d| d.join(&p)).find(|c| c.is_file()))
        .and_then(|c| std::path::absolute(c).ok())
        .unwrap_or(p)
}

/// Assemble `files` with NASM into objects under `objdir`, in parallel; `flags` go before
/// each file. Returns the objects.
pub fn nasm(t: &Target, objdir: &Path, files: &[(PathBuf, Vec<String>)], flags: &[String]) -> Vec<PathBuf> {
    let nasm = t.nasm.as_ref().expect("nasm");
    std::fs::create_dir_all(objdir).unwrap();
    let jobs = std::env::var("NUM_JOBS").ok().and_then(|n| n.parse::<usize>().ok()).unwrap_or(4).max(1);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let objs: Vec<PathBuf> = files
        .iter()
        .map(|(f, extra)| {
            let stem = f.file_stem().unwrap().to_string_lossy();
            let tag = extra.iter().find_map(|e| e.strip_prefix("-DBIT_DEPTH=")).map(|b| format!("-{b}")).unwrap_or_default();
            let parent = f.parent().unwrap().file_name().unwrap().to_string_lossy();
            objdir.join(format!("{parent}-{stem}{tag}.o"))
        })
        .collect();
    std::thread::scope(|s| {
        for _ in 0..jobs.min(files.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let Some((f, extra)) = files.get(i) else { break };
                    let out = Command::new(nasm).args(flags).args(extra).arg("-o").arg(&objs[i]).arg(f).output().expect("running nasm");
                    if !out.status.success() {
                        panic!("nasm failed on {}:\n{}{}", f.display(), String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                    }
                }
            });
        }
    });
    for (f, _) in files {
        println!("cargo:rerun-if-changed={}", f.display());
    }
    objs
}

/// Compiles a decoder for a fuzz test with the sanitizer `cargo fuzz` builds the Rust code with
/// (only the nightly compiler says which), and so that the fuzzer sees which code an input
/// reaches. Nothing in other builds.
pub fn sanitized(b: &mut cc::Build) {
    println!("cargo:rerun-if-env-changed=CARGO_CFG_SANITIZE");
    let Ok(kinds) = std::env::var("CARGO_CFG_SANITIZE") else { return };
    for kind in kinds.split(',').filter(|k| matches!(*k, "address" | "thread" | "memory")) {
        b.flag(format!("-fsanitize={kind}"));
        b.flag("-fno-omit-frame-pointer").flag("-gline-tables-only").opt_level(2);
        // (Clang's; GCC has no such coverage. Threads share its counters, each of which would be
        // reported as a data race.)
        if kind != "thread" {
            b.flag_if_supported("-fsanitize=fuzzer-no-link");
        }
    }
}

/// A C build with the settings every library shares.
pub fn c_build(t: &Target) -> cc::Build {
    let mut b = cc::Build::new();
    b.warnings(false).extra_warnings(false).opt_level(3).debug(false);
    if t.msvc() {
        // The libraries are C99/C11 with the usual Microsoft caveats handled in their headers.
        b.flag_if_supported("/utf-8");
    }
    b
}
