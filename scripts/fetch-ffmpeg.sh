#!/bin/sh
# Get Captare's own ffmpeg for a Linux package: `scripts/fetch-ffmpeg.sh [DIR]`
# (default: target/release/ffmpeg, where the packages take it from). Writes
#   DIR/ffmpeg  DIR/FFmpeg-LICENSE.txt  DIR/FFmpeg-README.txt
#
# FFmpeg is a separate program under the GPL; the README names its source.
#
# To update: take the last build of a month (those are kept for two years) from
# https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases with the SHA-256 shown there, and
# change crates/captare/src/ffmpeg.rs too (a test compares them).
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIR="${1:-$ROOT/target/release/ffmpeg}"
URL="https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45"
ARCH="$(uname -m)"
case "$ARCH" in
  x86_64)
    FILE="ffmpeg-n9.1-7-gb19b76de55-linux64-gpl-9.1.tar.xz"
    SHA256="1baa4ab43583a6c9882e7c7e61ed3bf16f8f09254c9a4265d616c30fe1fdf173" ;;
  aarch64)
    FILE="ffmpeg-n9.1-7-gb19b76de55-linuxarm64-gpl-9.1.tar.xz"
    SHA256="4d1269102e02fc809d6564c8c914b955e8210c7cda4a0ae6abaa8601a6388c0f" ;;
  *) echo "no ffmpeg build for $ARCH" >&2; exit 1 ;;
esac

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --retry 3 --retry-delay 5 -o "$WORK/$FILE" "$URL/$FILE"
echo "$SHA256  $WORK/$FILE" | sha256sum -c - >/dev/null || { echo "wrong checksum for $URL/$FILE" >&2; exit 1; }
NAME="${FILE%.tar.xz}"
tar -xJf "$WORK/$FILE" -C "$WORK" --no-same-owner "$NAME/bin/ffmpeg" "$NAME/LICENSE.txt"

# Everything Captare asks of it: a build without one of these would only fail for a user.
FF="$WORK/$NAME/bin/ffmpeg"
for list in filters encoders muxers devices; do "$FF" -hide_banner "-$list"; done > "$WORK/has"
for need in palettegen paletteuse libx264 libx265 libvpx-vp9 libaom-av1 libwebp_anim h264_vaapi aac libopus libmp3lame apng mpegts x11grab lavfi; do
  grep -q -E "[[:space:]]$need([[:space:]]|\$)" "$WORK/has" || { echo "this ffmpeg build lacks $need" >&2; exit 1; }
done
# Recording sound, and playing it in the previews.
grep -q -E "^ *DE +pulse" "$WORK/has" || { echo "this ffmpeg build can't record and play with PulseAudio" >&2; exit 1; }

mkdir -p "$DIR"
install -m755 "$FF" "$DIR/ffmpeg"
install -m644 "$WORK/$NAME/LICENSE.txt" "$DIR/FFmpeg-LICENSE.txt"
cat > "$DIR/FFmpeg-README.txt" <<README
FFmpeg (https://ffmpeg.org), a separate program that Captare runs for recording, previews
and the video tools. It is licensed under the GPL; see FFmpeg-LICENSE.txt.

This build: $URL/$FILE
SHA-256:    $SHA256
Its source: https://github.com/FFmpeg/FFmpeg at the commit in the file name; the scripts and
the sources of the libraries in it: https://github.com/FFmpeg-Builds/FFmpeg-Builds
README
echo "Captare's ffmpeg is in $DIR"
