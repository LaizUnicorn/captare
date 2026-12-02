#!/bin/sh
# Build Captare.app and a .dmg on macOS:  packaging/macos/bundle.sh [target-triple]
set -eu
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
TARGET="${1:-}"
cd "$ROOT"
if [ -n "$TARGET" ]; then cargo build --release -p captare --target "$TARGET"; BIN="target/$TARGET/release/captare"; else scripts/build-release.sh; BIN="target/release/captare"; fi
APP="target/Captare.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/captare"
cp packaging/macos/Info.plist "$APP/Contents/Info.plist"
# Icon: render the SVG to an .icns (needs rsvg-convert or qlmanage + iconutil).
ICONSET="target/captare.iconset"; rm -rf "$ICONSET"; mkdir -p "$ICONSET"
for s in 16 32 64 128 256 512 1024; do
  if command -v rsvg-convert >/dev/null; then rsvg-convert -w $s -h $s assets/icons/captare.svg -o "$ICONSET/icon_${s}x${s}.png"; fi
done
[ -f "$ICONSET/icon_512x512.png" ] && iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/captare.icns" || true
# Ad-hoc signature so Screen Recording permission sticks between launches.
codesign --force --deep --sign - "$APP"
hdiutil create -volname Captare -srcfolder "$APP" -ov -format UDZO target/Captare.dmg
echo "Built $APP and target/Captare.dmg"
