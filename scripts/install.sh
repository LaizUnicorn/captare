#!/bin/sh
# Install Captare for the current user (default) or system-wide.
#   scripts/install.sh                 → ~/.local
#   sudo scripts/install.sh /usr       → /usr
#   DESTDIR=pkg scripts/install.sh /usr  (for packagers)
set -eu
PREFIX="${1:-$HOME/.local}"
DEST="${DESTDIR:-}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${CAPTARE_BIN:-${CARGO_TARGET_DIR:-$ROOT/target}/release/captare}"
[ -x "$BIN" ] || { echo "build first: scripts/build-release.sh" >&2; exit 1; }

install -Dm755 "$BIN" "$DEST$PREFIX/bin/captare"
# Captare's media helper (recording, conversions, previews), out of the way of the system's
# programs: Captare looks for it only in lib/captare beside its bin folder (or beside itself).
MEDIA="${CAPTARE_MEDIA_BIN:-$(dirname "$BIN")/captare-media}"
[ -x "$MEDIA" ] || { echo "no captare-media beside $BIN: build it with scripts/build-release.sh" >&2; exit 1; }
install -Dm755 "$MEDIA" "$DEST$PREFIX/lib/captare/captare-media"
# The FFmpeg that versions before captare-media brought along.
rm -f "$DEST$PREFIX/lib/captare/ffmpeg" "$DEST$PREFIX/lib/captare/FFmpeg-LICENSE.txt" "$DEST$PREFIX/lib/captare/FFmpeg-README.txt"
install -Dm644 "$ROOT/LICENSE" "$DEST$PREFIX/share/licenses/captare/LICENSE"
# What Captare contains from other projects, and the licences of the codecs captare-media
# links (built from third_party/codecs).
install -Dm644 "$ROOT/NOTICE" "$DEST$PREFIX/share/licenses/captare/NOTICE"
for f in x264/COPYING x265/COPYING libvpx/LICENSE svt-av1/LICENSE.md opus/COPYING libwebp/COPYING dav1d/COPYING libde265/COPYING lame/COPYING; do
  install -Dm644 "$ROOT/third_party/codecs/$f" "$DEST$PREFIX/share/licenses/captare/codecs/$f"
done
install -Dm644 "$ROOT/crates/captare-media/src/jpeg2000/LICENSE" "$DEST$PREFIX/share/licenses/captare/openjpeg/LICENSE"
install -Dm644 "$ROOT/data/io.github.captare.Captare.desktop" "$DEST$PREFIX/share/applications/io.github.captare.Captare.desktop"
install -Dm644 "$ROOT/data/io.github.captare.Captare.metainfo.xml" "$DEST$PREFIX/share/metainfo/io.github.captare.Captare.metainfo.xml"
install -Dm644 "$ROOT/assets/icons/captare.svg" "$DEST$PREFIX/share/icons/hicolor/scalable/apps/io.github.captare.Captare.svg"
install -Dm644 "$ROOT/assets/icons/captare-symbolic.svg" "$DEST$PREFIX/share/icons/hicolor/symbolic/apps/io.github.captare.Captare-symbolic.svg"
# Small sizes with the bolder lines captare.ico has there: the scalable icon's thin ones blur
# at panel and menu sizes (the task manager, Kickoff).
for s in 16 22 24 32 48; do
  install -Dm644 "$ROOT/assets/icons/captare-$s.svg" "$DEST$PREFIX/share/icons/hicolor/${s}x$s/apps/io.github.captare.Captare.svg"
done
# Dolphin "Upload with Captare" (KDE requires service menus to be executable).
install -Dm755 "$ROOT/data/servicemenus/captare.desktop" "$DEST$PREFIX/share/kio/servicemenus/captare.desktop"

# Shell completions and `man captare`, generated from the binary being installed.
SHELLDIR="$(mktemp -d)"
trap 'rm -rf "$SHELLDIR"' EXIT
if "$ROOT/scripts/gen-shell-files.sh" "$BIN" "$SHELLDIR" >/dev/null; then
  install -Dm644 "$SHELLDIR/captare.bash" "$DEST$PREFIX/share/bash-completion/completions/captare"
  install -Dm644 "$SHELLDIR/_captare" "$DEST$PREFIX/share/zsh/site-functions/_captare"
  install -Dm644 "$SHELLDIR/captare.fish" "$DEST$PREFIX/share/fish/vendor_completions.d/captare.fish"
  for page in "$SHELLDIR"/man/*.1; do
    install -Dm644 "$page" "$DEST$PREFIX/share/man/man1/$(basename "$page")"
  done
else
  echo "warning: could not generate shell completions / man pages (cross-compiled binary?)" >&2
fi

if [ -z "$DEST" ]; then
  # A user-local install must point the desktop entry at the absolute binary path so
  # KWin can match the caller for its restricted screenshot interface.
  if [ "$PREFIX" != "/usr" ] && [ "$PREFIX" != "/usr/local" ]; then
    EXEC="$PREFIX/bin/captare"
    case "$EXEC" in *" "*) EXEC="\"$EXEC\"" ;; esac
    sed -i "s|^Exec=captare|Exec=$EXEC|" "$PREFIX/share/applications/io.github.captare.Captare.desktop" "$PREFIX/share/kio/servicemenus/captare.desktop"
  fi
  command -v update-desktop-database >/dev/null && update-desktop-database -q "$PREFIX/share/applications" || true
  command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$PREFIX/share/icons/hicolor" || true
  command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1 || true
  if [ "$PREFIX" != "/usr" ] && [ "$PREFIX" != "/usr/local" ]; then
    echo "Completions: bash and fish pick them up from $PREFIX/share; for zsh add"
    echo "  fpath=($PREFIX/share/zsh/site-functions \$fpath)   to ~/.zshrc (before compinit)."
  fi
fi
echo "Installed Captare to $DEST$PREFIX"
