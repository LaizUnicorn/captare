#!/bin/bash
# Regenerates the libvpx configuration that build/vpx.rs uses, from libvpx's own configure
# and Makefiles (run on Linux with gcc, nasm, perl, make and clang; Debian in WSL works).
#
#   crates/captare-codecs/vpx-config/regenerate.sh [path/to/libvpx]
#
# For each of x86_64 (x86_64-linux-gcc), aarch64 (arm64-linux-gcc) and generic (generic-gnu,
# the C-only build) it runs configure with Captare's feature set, then
# `make libvpx_srcs.txt vp8_rtcd.h vp9_rtcd.h vpx_dsp_rtcd.h vpx_scale_rtcd.h vpx_version.h`, and copies
# vpx_config.h, the four *_rtcd.h and the .c/.asm entries of libvpx_srcs.txt (sources.txt)
# here. build/vpx.rs rewrites the OS/compiler lines of vpx_config.h (INLINE, HAVE_PTHREAD_H,
# HAVE_PTHREAD_SETNAME_NP, HAVE_UNISTD_H, CONFIG_GCC, CONFIG_MSVS) for the target, so one copy
# per architecture serves Linux and Windows.
#
# No aarch64 cross compiler is needed: configure only probes compiler flags and headers, so a
# stand-in that runs clang --target=aarch64-linux-gnu for compiles and pretends to link is
# enough. Its header probes can't see an aarch64 libc, so it reports HAVE_PTHREAD_H 0, which
# build/vpx.rs overrides anyway. SVE/SVE2 are turned off: they would need GCC 14 / clang 18 to
# build, and build/vpx.rs passes no flags for them.
set -e
SRC=$(realpath "${1:-$(dirname "$0")/../../../third_party/codecs/libvpx}")
OUT=$(realpath "$(dirname "$0")")
W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
FLAGS="--enable-vp8 --disable-vp8-encoder --enable-vp9 --disable-vp9-highbitdepth --disable-examples --disable-tools --disable-docs --disable-unit-tests --enable-static --disable-shared --enable-pic --enable-runtime-cpu-detect --enable-multithread --disable-sve --disable-sve2 --size-limit=16384x16384"

# A copy with LF line endings (a Windows checkout may have CRLF, which perl and sh refuse).
cp -r "$SRC" "$W/src"
find "$W/src" -type f \( -name '*.pl' -o -name '*.sh' -o -name '*.mk' -o -name '*.c' -o -name '*.h' -o -name '*.asm' -o -name '*.S' -o -name configure -o -name Makefile -o -name '*.cc' \) -print0 | xargs -0 sed -i 's/\r$//'

mkdir -p "$W/fake/gnu"
: > "$W/fake/gnu/stubs-32.h"
for c in gcc g++; do
  cl=clang; [ $c = g++ ] && cl=clang++
  cat > "$W/fake/aarch64-linux-gnu-$c" <<X
#!/bin/bash
compile=0; out=; prev=
for a in "\$@"; do case "\$a" in -c|-E|-S) compile=1;; esac; [ "\$prev" = "-o" ] && out="\$a"; prev="\$a"; done
if [ \$compile = 0 ]; then : > "\$out"; exit 0; fi
exec $cl --target=aarch64-linux-gnu -isystem $W/fake -isystem /usr/include -isystem /usr/include/x86_64-linux-gnu "\$@"
X
done
for x in ar nm strip ranlib; do printf '#!/bin/sh\nexec %s "$@"\n' $x > "$W/fake/aarch64-linux-gnu-$x"; done
printf '#!/bin/sh\nexec clang --target=aarch64-linux-gnu -c "$@"\n' > "$W/fake/aarch64-linux-gnu-as"
printf '#!/bin/sh\nexit 0\n' > "$W/fake/aarch64-linux-gnu-ld"
chmod +x "$W"/fake/aarch64-linux-gnu-*

for p in x86_64:x86_64-linux-gcc aarch64:arm64-linux-gcc generic:generic-gnu; do
  name=${p%%:*}; target=${p#*:}
  mkdir -p "$W/b-$target"
  (
    cd "$W/b-$target"
    if [ "$name" = aarch64 ]; then export PATH="$W/fake:$PATH" CROSS=aarch64-linux-gnu-; fi
    ../src/configure --target=$target $FLAGS > configure.log 2>&1 || { tail -30 config.log; exit 1; }
    make libvpx_srcs.txt vp8_rtcd.h vp9_rtcd.h vpx_dsp_rtcd.h vpx_scale_rtcd.h vpx_version.h > make.log 2>&1 || { cat make.log; exit 1; }
  )
  mkdir -p "$OUT/$name"
  cp "$W/b-$target"/{vpx_config.h,vp8_rtcd.h,vp9_rtcd.h,vpx_dsp_rtcd.h,vpx_scale_rtcd.h} "$OUT/$name/"
  grep -E '\.(c|asm|S)$' "$W/b-$target/libvpx_srcs.txt" | grep -v '^vpx_config\.c$' > "$OUT/$name/sources.txt"
  echo "$name: $(wc -l < "$OUT/$name/sources.txt") sources"
done
cp "$W/b-x86_64-linux-gcc/vpx_version.h" "$OUT/"
