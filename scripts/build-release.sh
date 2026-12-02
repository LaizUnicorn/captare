#!/bin/sh
# Release build for packages: `scripts/build-release.sh [cargo args…]`.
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
REMAP="--remap-path-prefix=$HOME=~ --remap-path-prefix=$CARGO_DIR=cargo --remap-path-prefix=$RUSTUP_DIR=rustup --remap-path-prefix=$ROOT=captare"
export RUSTFLAGS="${RUSTFLAGS:-} $REMAP"
# The same for C code built by crates (bundled SQLite and friends): __FILE__ and
# debug paths.
CMAP="-ffile-prefix-map=$HOME=~ -ffile-prefix-map=$CARGO_DIR=cargo -ffile-prefix-map=$ROOT=captare"
export CFLAGS="${CFLAGS:-} $CMAP" CXXFLAGS="${CXXFLAGS:-} $CMAP"
cd "$ROOT"
cargo build --release -p captare "$@"
# Refuse a binary that still names the home folder.
BIN="$ROOT/target/release/captare"
if [ -f "$BIN" ] && grep -a -q -F "$HOME/" "$BIN"; then
  echo "error: $BIN still contains the home folder path, for example:" >&2
  LC_ALL=C grep -a -o "$HOME/[[:graph:]]\{0,80\}" "$BIN" | sort -u | head -5 >&2
  exit 1
fi
