#!/bin/sh
# Build target/Captare-x86_64.AppImage from a release binary:
#
#   scripts/build-release.sh
#   APPIMAGETOOL=path/to/appimagetool-x86_64.AppImage RUNTIME=path/to/runtime-x86_64 \
#     scripts/build-appimage.sh
#
# appimagetool and the type-2 runtime come from
#   https://github.com/AppImage/appimagetool/releases
#   https://github.com/AppImage/type2-runtime/releases
# (versions and checksums: .github/workflows/ci.yml)
# (defaults: target/tools/appimage/). Nothing is downloaded here.
#
# The binary links only to libraries every desktop has (fontconfig, freetype,
# xkbcommon, xcb; Vulkan and Wayland are loaded at run time), so none are bundled.
# Captare's media helper captare-media is (install.sh puts it into usr/lib/captare); it
# loads the system's GStreamer (Linux recording, decoding) at run time, which isn't bundled.
# The AppImage runs on distributions with a glibc at least as new as the build
# machine's: build releases on an old base (CI uses Ubuntu 22.04, glibc 2.35).
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TOOLS="$ROOT/target/tools/appimage"
APPIMAGETOOL="${APPIMAGETOOL:-$TOOLS/appimagetool-x86_64.AppImage}"
RUNTIME="${RUNTIME:-$TOOLS/runtime-x86_64}"
BIN="${CAPTARE_BIN:-$ROOT/target/release/captare}"
OUT="${OUT:-$ROOT/target/Captare-x86_64.AppImage}"
[ -x "$BIN" ] || { echo "build first: scripts/build-release.sh" >&2; exit 1; }
[ -f "$APPIMAGETOOL" ] || { echo "appimagetool not found at $APPIMAGETOOL (set APPIMAGETOOL)" >&2; exit 1; }
[ -f "$RUNTIME" ] || { echo "AppImage runtime not found at $RUNTIME (set RUNTIME)" >&2; exit 1; }
chmod +x "$APPIMAGETOOL"

APPDIR="$ROOT/target/appimage/Captare.AppDir"
rm -rf "$APPDIR"
mkdir -p "$APPDIR"
# A packaging install (DESTDIR set): keeps Exec=captare and skips cache updates.
DESTDIR="$APPDIR" CAPTARE_BIN="$BIN" "$ROOT/scripts/install.sh" /usr >/dev/null
# Dolphin's service menu would point at a `captare` that isn't installed.
rm -rf "$APPDIR/usr/share/kio"

ID=io.github.captare.Captare
cp "$APPDIR/usr/share/applications/$ID.desktop" "$APPDIR/$ID.desktop"
cp "$ROOT/assets/icons/captare.svg" "$APPDIR/$ID.svg"
# .DirIcon is what file managers show for the AppImage file itself: a 256 px PNG (the
# AppImage specification's format). An SVG there is drawn at its own 64 px and scaled up.
if command -v rsvg-convert >/dev/null; then
  mkdir -p "$APPDIR/usr/share/icons/hicolor/256x256/apps"
  rsvg-convert -w 256 -h 256 "$ROOT/assets/icons/captare.svg" -o "$APPDIR/usr/share/icons/hicolor/256x256/apps/$ID.png"
  ln -sf "usr/share/icons/hicolor/256x256/apps/$ID.png" "$APPDIR/.DirIcon"
else
  echo "warning: no rsvg-convert (librsvg): .DirIcon is the SVG" >&2
  ln -sf "$ID.svg" "$APPDIR/.DirIcon"
fi
cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
# Run the bundled captare; `captare` subcommands work as arguments
# (./Captare-x86_64.AppImage region, … history list).
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/captare" "$@"
EOF
chmod +x "$APPDIR/AppRun"

# Without FUSE (containers, CI) appimagetool can unpack itself instead of mounting.
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 "$APPIMAGETOOL" --no-appstream --runtime-file "$RUNTIME" "$APPDIR" "$OUT"
echo "Built $OUT"
