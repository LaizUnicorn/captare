//! LAME's libmp3lame (encoder only), with the settings its configure picks on x86_64/aarch64.

use crate::{c_build, Target};

const SRCS: &[&str] = &[
    "VbrTag.c", "bitstream.c", "encoder.c", "fft.c", "gain_analysis.c", "id3tag.c", "lame.c", "newmdct.c", "presets.c", "psymodel.c", "quantize.c",
    "quantize_pvt.c", "reservoir.c", "set_get.c", "tables.c", "takehiro.c", "util.c", "vbrquantize.c", "version.c", "mpglib_interface.c",
];

pub fn build(t: &Target) {
    let src = t.source("lame");
    let cfgdir = t.out.join("lame");
    std::fs::create_dir_all(&cfgdir).unwrap();
    let mut config = String::from(
        "#define STDC_HEADERS 1\n#define HAVE_STDINT_H 1\n#define HAVE_INTTYPES_H 1\n#define HAVE_LIMITS_H 1\n#define HAVE_STRING_H 1\n#define HAVE_STDLIB_H 1\n\
         #define HAVE_ERRNO_H 1\n#define HAVE_FCNTL_H 1\n#define HAVE_MEMCPY 1\n#define HAVE_STRCHR 1\n#define USE_FAST_LOG 1\n\
         typedef float ieee754_float32_t;\n#define PACKAGE \"lame\"\n#define VERSION \"3.100\"\n#define LAME_LIBRARY_BUILD 1\n",
    );
    if t.x86_64() {
        // What configure enables on x86: the IEEE-754 tricks and the SSE quantizer.
        config.push_str("#define TAKEHIRO_IEEE754_HACK 1\n#define HAVE_XMMINTRIN_H 1\n#define MIN_ARCH_SSE 1\n");
    }
    if !t.msvc() {
        config.push_str("#define HAVE_UNISTD_H 1\n#define HAVE_SYS_TYPES_H 1\n");
    }
    std::fs::write(cfgdir.join("config.h"), config).unwrap();
    let mut b = c_build(t);
    b.include(&cfgdir).include(src.join("include")).include(src.join("libmp3lame")).define("HAVE_CONFIG_H", None);
    if t.msvc() {
        b.define("_CRT_SECURE_NO_WARNINGS", None);
    } else {
        b.flag("-ffast-math").flag("-fno-common");
    }
    for f in SRCS {
        b.file(src.join("libmp3lame").join(f));
        println!("cargo:rerun-if-changed={}", src.join("libmp3lame").join(f).display());
    }
    if t.x86_64() {
        b.file(src.join("libmp3lame/vector/xmm_quantize_sub.c"));
        println!("cargo:rerun-if-changed={}", src.join("libmp3lame/vector/xmm_quantize_sub.c").display());
    }
    b.compile("mp3lame");
}
