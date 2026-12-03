#!/bin/bash
# Generate AppIcon.icns and the AppIcon.png used by the README from packaging/macos/AppIcon.svg (the single source file for the icon).
# Requires rsvg-convert (brew install librsvg) and the system's built-in iconutil.
set -euo pipefail
cd "$(dirname "$0")/.."
SRC=packaging/macos/AppIcon.svg
TMP=$(mktemp -d)/AppIcon.iconset
mkdir -p "$TMP"
for s in 16 32 128 256 512; do
    rsvg-convert -w $s "$SRC" -o "$TMP/icon_${s}x${s}.png"
    rsvg-convert -w $((s * 2)) "$SRC" -o "$TMP/icon_${s}x${s}@2x.png"
done
iconutil -c icns "$TMP" -o packaging/macos/AppIcon.icns
rsvg-convert -w 1024 "$SRC" -o packaging/macos/AppIcon.png
rm -rf "$(dirname "$TMP")"
echo "✅ 已更新 packaging/macos/AppIcon.icns、AppIcon.png"
