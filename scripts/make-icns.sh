#!/bin/sh
# Rebuild assets/icons/captare.icns (macOS) from assets/icons/captare.svg.
# Needs rsvg-convert (librsvg) and python3.
set -e
cd "$(dirname "$0")/.."
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
for s in 32 64 128 256 512 1024; do rsvg-convert -w $s -h $s assets/icons/captare.svg -o "$tmp/$s.png"; done
python3 - "$tmp" assets/icons/captare.icns <<'EOF'
import struct, sys
# Each size as macOS names it; the second of a pair is the smaller one's double (Retina).
kinds = [("ic11", 32), ("ic12", 64), ("ic07", 128), ("ic08", 256), ("ic13", 256), ("ic09", 512), ("ic14", 512), ("ic10", 1024)]
out = b""
for kind, size in kinds:
    png = open(f"{sys.argv[1]}/{size}.png", "rb").read()
    out += kind.encode() + struct.pack(">I", len(png) + 8) + png
open(sys.argv[2], "wb").write(b"icns" + struct.pack(">I", len(out) + 8) + out)
EOF
echo "wrote assets/icons/captare.icns"
