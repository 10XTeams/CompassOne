#!/bin/bash
# 由 packaging/macos/AppIcon.svg(图标唯一源文件)生成 AppIcon.icns 和 README 用的 AppIcon.png。
# 需要 rsvg-convert(brew install librsvg)和系统自带的 iconutil。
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
