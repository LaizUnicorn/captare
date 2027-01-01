#!/bin/sh
# Release build for packages: `scripts/build-release.sh [cargo args…]`. Builds captare and
# its media helper captare-media (which needs the codec submodules, CMake, NASM and a C/C++
# compiler: see docs/development.md).
#
# Rust keeps source file paths in the binary (panic locations, gpui element ids). This
# rewrites them, so a package never records where it was built: the checkout becomes
# `captare/…`, the Cargo and rustup folders `cargo/…` and `rustup/…`, and anything else
# in the home folder `~/…`. (Later --remap-path-prefix flags win, so the most specific
# ones come last.)
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CARGO_DIR="${CARGO_HOME:-$HOME/.cargo}"
RUSTUP_DIR="${RUSTUP_HOME:-$HOME/.rustup}"
# The flags below are split at spaces, by cargo and by the C compilers' build scripts.
case "$HOME$CARGO_DIR$RUSTUP_DIR$ROOT" in
  *" "*) echo "error: the checkout, home, Cargo and rustup folders can't have a space in their path" >&2; exit 1 ;;
esac
REMAP="--remap-path-prefix=$HOME=~ --remap-path-prefix=$CARGO_DIR=cargo --remap-path-prefix=$RUSTUP_DIR=rustup --remap-path-prefix=$ROOT=captare"
export RUSTFLAGS="${RUSTFLAGS:-} $REMAP"
# The same for C code built by crates (bundled SQLite, the codecs of captare-media and
# friends): __FILE__ and debug paths.
CMAP="-ffile-prefix-map=$HOME=~ -ffile-prefix-map=$CARGO_DIR=cargo -ffile-prefix-map=$ROOT=captare"
export CFLAGS="${CFLAGS:-} $CMAP" CXXFLAGS="${CXXFLAGS:-} $CMAP"
cd "$ROOT"
cargo build --release -p captare "$@"
# Captare's media helper, which every package puts beside it (see install.sh). Built on its
# own: built together with captare, the codecs it links would end up in captare too.
# It has no macOS reader yet.
BINS="captare"
if [ "$(uname)" != Darwin ]; then
  cargo build --release -p captare-media --features worker --bin captare-media "$@"
  BINS="captare captare-media"
fi
# Refuse binaries that still name the home folder.
for name in $BINS; do
  BIN="${CARGO_TARGET_DIR:-$ROOT/target}/release/$name"
  [ -f "$BIN" ] || { echo "error: no $BIN after the build" >&2; exit 1; }
  if grep -a -q -F "$HOME/" "$BIN"; then
    echo "error: $BIN still contains the home folder path, for example:" >&2
    LC_ALL=C grep -a -o "$HOME/[[:graph:]]\{0,80\}" "$BIN" | sort -u | head -5 >&2
    exit 1
  fi
done
