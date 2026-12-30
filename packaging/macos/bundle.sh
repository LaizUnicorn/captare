#!/bin/sh
# Build Captare.app and a .dmg on macOS: `packaging/macos/bundle.sh [cargo args…]`. Its icon
# is made by scripts/make-icns.sh.
set -eu
cd "$(dirname "$0")/../.."
scripts/build-release.sh "$@"
VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)"
[ -n "$VERSION" ] || { echo "error: no version in Cargo.toml" >&2; exit 1; }
# What the .dmg shows: the app, and the folder to drag it to.
DMG=target/dmg
APP="$DMG/Captare.app"
rm -rf "$DMG"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
ln -s /Applications "$DMG/Applications"
cp "${CARGO_TARGET_DIR:-target}/release/captare" "$APP/Contents/MacOS/captare"
cp assets/icons/captare.icns "$APP/Contents/Resources/captare.icns"
cp packaging/macos/Info.plist "$APP/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$VERSION" "$APP/Contents/Info.plist"
plutil -replace CFBundleVersion -string "$VERSION" "$APP/Contents/Info.plist"
# An ad-hoc signature: Apple Silicon runs nothing unsigned, and the Screen Recording permission
# is kept between launches (each build has to be allowed again).
codesign --force --sign - "$APP"
codesign --verify --strict "$APP"
hdiutil create -volname Captare -srcfolder "$DMG" -ov -format UDZO "target/Captare-$VERSION.dmg"
echo "Built $APP and target/Captare-$VERSION.dmg"
