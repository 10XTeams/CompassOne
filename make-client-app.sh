#!/bin/bash
# Build CompassOne Client (the client-mode app for a second computer) as a macOS .app.
#
#   ./make-client-app.sh             # release build, package to "build/CompassOne Client.app" and launch it
#   ./make-client-app.sh --no-open   # build and package only (for CI)
#
# Windows: `cargo build --release -p vg-client` gives target/release/compassone-client.exe (CI builds it, see release.yml).
set -euo pipefail
cd "$(dirname "$0")"

OPEN=1
[[ "${1:-}" == "--no-open" ]] && OPEN=0
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

echo "▶ cargo build --release -p vg-client"
cargo build --release -p vg-client

APP="build/CompassOne Client.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/compassone-client "$APP/Contents/MacOS/compassone-client"
cp packaging/macos/Client-Info.plist "$APP/Contents/Info.plist"
cp packaging/macos/AppIcon.icns "$APP/Contents/Resources/"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" "$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $(date +%Y%m%d%H%M)" "$APP/Contents/Info.plist"
codesign --force --sign - "$APP"

echo "✅ 已生成 $APP (v$VERSION)"
[[ $OPEN == 1 ]] && open "$APP"
exit 0
