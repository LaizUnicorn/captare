#!/bin/sh
# Lint the sources as a release build sees them, without the debug-only code
# (cfg(debug_assertions)): something only that code uses is a warning nowhere else.
# Only Captare's own crates are checked again. Extra arguments go to cargo.
set -e
cd "$(dirname "$0")/.."
for crate in crates/*/; do
    set -- "$@" --config "profile.dev.package.$(basename "$crate").debug-assertions=false"
done
# The media helper has no macOS reader yet.
[ "$(uname)" = Darwin ] || set -- --features captare-media/worker "$@"
"${CARGO:-cargo}" clippy --workspace --bins --lib --locked "$@" -- -D warnings
