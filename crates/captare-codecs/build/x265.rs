//! x265 (HEVC), 8-bit only: its CMake project (source/) built as the static library alone, as
//! `cmake -DENABLE_SHARED=OFF -DENABLE_CLI=OFF -DHIGH_BIT_DEPTH=OFF ...` would, with the
//! assembly (NASM on x86_64, NEON on aarch64), then the C shim in shim/x265.c on top.

use std::path::Path;

use crate::{c_build, Target};

/// The x265 release in third_party/codecs/x265 (its git tag): bump it with the submodule.
const RELEASE: &str = "4.2";

pub fn build(t: &Target) {
    let src = t.source("x265").join("source");
    if !src.join("CMakeLists.txt").is_file() {
        panic!("{} is missing: run `git submodule update --init --depth 1`", src.display());
    }
    // x265's cmake/Version.cmake asks git for the release (`git describe --tags`) whenever a
    // .git sits beside source/, as in a submodule. A shallow clone has no tags, the version
    // comes out empty, and the Windows resource file then stops CMake. So CMake builds a copy
    // of source/ with an x265Version.txt beside it, the way a release archive has it, and the
    // version never depends on git.
    let tree = t.out.join("x265-src");
    copy_tree(&src, &tree.join("source"), &|path, bytes| if path.ends_with("cmake/CMakeASM_NASMInformation.cmake") { nasm_flags_cached(bytes) } else { bytes });
    std::fs::write(tree.join("x265Version.txt"), format!("#Attribute: \t     Values\nrepositorychangeset: {RELEASE}\nreleasetagdistance: 0\nreleasetag: {RELEASE}\n")).expect("writing x265Version.txt");
    println!("cargo:rerun-if-changed={}", src.display());
    let mut c = cmake::Config::new(tree.join("source"));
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
        // Read the version from x265Version.txt even where git isn't installed.
        .define("GIT_ARCHETYPE", "1")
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

/// x265's NASM module hands its flags (output format, defines, `-I` for x86inc.asm) to the
/// top-level CMakeLists with `set(NASM_FLAGS ... PARENT_SCOPE)`, and the Visual Studio build
/// runs NASM with them from there. Under CMake 4.5 that value no longer reaches the top level,
/// and NASM gets no flags at all. Keeping the same list in the cache as well works with every
/// CMake: where the normal variable arrives (CMake 3.31) it hides the cache entry and holds the
/// same list.
fn nasm_flags_cached(bytes: Vec<u8>) -> Vec<u8> {
    const LINE: &str = "set(NASM_FLAGS ${ARGS} ${ASM_FLAGS} PARENT_SCOPE)";
    let text = String::from_utf8(bytes).expect("x265's CMakeASM_NASMInformation.cmake is not UTF-8");
    assert_eq!(text.matches(LINE).count(), 1, "x265's CMakeASM_NASMInformation.cmake changed: look at the NASM_FLAGS line again");
    text.replace(LINE, &format!("{LINE}\nset(NASM_FLAGS ${{ARGS}} ${{ASM_FLAGS}} CACHE INTERNAL \"x265 NASM flags\")")).into_bytes()
}

/// Copy `from` into `to` (files and folders), each file's bytes through `edit` (given its
/// path), leaving files that are already the same alone so CMake's build doesn't start over.
fn copy_tree(from: &Path, to: &Path, edit: &dyn Fn(&Path, Vec<u8>) -> Vec<u8>) {
    std::fs::create_dir_all(to).unwrap_or_else(|e| panic!("creating {}: {e}", to.display()));
    for entry in std::fs::read_dir(from).unwrap_or_else(|e| panic!("reading {}: {e}", from.display())) {
        let entry = entry.expect("reading a folder entry");
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&src, &dst, edit);
        } else {
            let bytes = edit(&src, std::fs::read(&src).unwrap_or_else(|e| panic!("reading {}: {e}", src.display())));
            if std::fs::read(&dst).ok().as_deref() != Some(&bytes[..]) {
                std::fs::write(&dst, &bytes).unwrap_or_else(|e| panic!("writing {}: {e}", dst.display()));
            }
        }
    }
}
