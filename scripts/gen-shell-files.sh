#!/bin/sh
# Generate shell completions and the man page from a built captare binary:
#   scripts/gen-shell-files.sh [BIN] [OUTDIR]
# (defaults: target/release/captare, target/release/shell). Writes
#   OUTDIR/captare.bash  OUTDIR/_captare  OUTDIR/captare.fish
#   OUTDIR/man/captare.1 and a page per command (captare-capture.1, …)
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${1:-$ROOT/target/release/captare}"
OUT="${2:-$ROOT/target/release/shell}"
[ -x "$BIN" ] || { echo "build first: cargo build --release -p captare" >&2; exit 1; }
mkdir -p "$OUT"
# The generators read nothing from the user's settings and start no app.
"$BIN" completions bash > "$OUT/captare.bash"
"$BIN" completions zsh > "$OUT/_captare"
"$BIN" completions fish > "$OUT/captare.fish"
rm -rf "$OUT/man"
"$BIN" --quiet man --dir "$OUT/man"
echo "Generated completions and man pages in $OUT"
