#!/bin/bash
# Build and package as a macOS .app (the microphone permission prompt needs an app bundle + Info.plist; a bare binary can't get the permission).
#
#   ./make-app.sh              # release build (with whisper Metal), package, close the old instance and launch
#   ./make-app.sh --no-open    # build and package only (for CI)
#   VG_FEATURES=              # override cargo features; leave empty to build without whisper (no cmake needed)
set -euo pipefail
cd "$(dirname "$0")"

OPEN=1
[[ "${1:-}" == "--no-open" ]] && OPEN=0
FEATURES="${VG_FEATURES-whisper-metal}"

# The version number lives only in Cargo.toml; the commit hash is injected into the binary (build.rs reads VG_GIT_COMMIT) and written into the plist.
# A + after the commit means the build had uncommitted changes.
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
GIT_COMMIT=$(git rev-parse --short HEAD 2>/dev/null || echo unknown)
git diff --quiet 2>/dev/null || GIT_COMMIT="${GIT_COMMIT}+"
BUILD_STAMP=$(date +%Y%m%d%H%M)
export VG_GIT_COMMIT="$GIT_COMMIT"

if [[ -n "$FEATURES" ]]; then
    echo "▶ cargo build --release -p vg-app --features $FEATURES"
    cargo build --release -p vg-app --features "$FEATURES"
else
    echo "▶ cargo build --release -p vg-app"
    cargo build --release -p vg-app
fi

if [[ $OPEN == 1 ]]; then
    # Kill the running old instance first, otherwise open just brings the old process to the front (the new binary isn't loaded)
    echo "▶ 关闭正在运行的旧实例(如有)"
    pkill -f 'CompassOne.app/Contents/MacOS/CompassOne' 2>/dev/null || true
    sleep 0.5
fi

APP=build/CompassOne.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/compassone "$APP/Contents/MacOS/CompassOne"
cp packaging/macos/Info.plist "$APP/Contents/"
cp packaging/macos/AppIcon.icns "$APP/Contents/Resources/"

/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" "$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $BUILD_STAMP" "$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Add :VGGitCommit string $GIT_COMMIT" "$APP/Contents/Info.plist" \
    || /usr/libexec/PlistBuddy -c "Set :VGGitCommit $GIT_COMMIT" "$APP/Contents/Info.plist"
echo "▶ v$VERSION / build $BUILD_STAMP / commit $GIT_COMMIT"

# Ad-hoc signing is enough for local development (must happen after editing Info.plist, otherwise the signature is invalidated)
codesign --force --sign - "$APP"

echo "✅ 已生成 $APP"
[[ $OPEN == 1 ]] && open "$APP"
exit 0
