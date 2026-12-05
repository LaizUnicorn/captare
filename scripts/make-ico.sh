#!/bin/sh
# Rebuild assets/icons/captare.ico from packaging/windows/icon.svg.
# Needs rsvg-convert (librsvg) and python3. Small sizes get bolder lines so the mark stays
# readable at 16-24 px; every frame is a PNG (Windows Vista and later read them).
set -e
cd "$(dirname "$0")/.."
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
for s in 16 20 24 32 40 48 64 256; do
  if [ $s -le 24 ]; then stroke=7.5; radius=8.5; elif [ $s -le 40 ]; then stroke=6.5; radius=8; else stroke=6; radius=7.5; fi
  sed "s/STROKE/$stroke/; s/RADIUS/$radius/" packaging/windows/icon.svg > "$tmp/icon.svg"
  rsvg-convert -w $s -h $s "$tmp/icon.svg" -o "$tmp/$s.png"
done
python3 - "$tmp" assets/icons/captare.ico <<'EOF'
import struct, sys
sizes = [16, 20, 24, 32, 40, 48, 64, 256]
blobs = [open(f"{sys.argv[1]}/{s}.png", "rb").read() for s in sizes]
out = struct.pack("<HHH", 0, 1, len(sizes)); off = 6 + 16 * len(sizes)
for s, b in zip(sizes, blobs):
    out += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(b), off); off += len(b)
open(sys.argv[2], "wb").write(out + b"".join(blobs))
EOF
echo "wrote assets/icons/captare.ico"
