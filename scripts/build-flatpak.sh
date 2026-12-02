#!/bin/sh
# Build target/Captare.flatpak (a single-file bundle) with flatpak-builder.
#
# Needs, for the current user:
#   flatpak install --user flathub org.flatpak.Builder \
#     org.freedesktop.Sdk//26.08 org.freedesktop.Sdk.Extension.rust-stable//26.08
# (or a system `flatpak-builder` on PATH). Install the result with
#   flatpak install --user target/Captare.flatpak
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
MANIFEST=packaging/flatpak/io.github.captare.Captare.yml
OUT="${OUT:-target/Captare.flatpak}"
mkdir -p target/flatpak
if command -v flatpak-builder >/dev/null; then
  BUILDER="flatpak-builder"
else
  # The Flathub build of flatpak-builder; without the documents portal so it also runs
  # where that isn't mounted (shells outside the desktop session).
  BUILDER="flatpak run --no-documents-portal org.flatpak.Builder"
fi
$BUILDER --user --force-clean --repo=target/flatpak/repo --state-dir=target/flatpak/state target/flatpak/build "$MANIFEST"
flatpak build-bundle target/flatpak/repo "$OUT" io.github.captare.Captare
echo "Built $OUT"
