#!/bin/bash
# Sync the Homebrew cask after a release: download the zip from the GitHub Release, compute sha256, update the cask definition,
# and (optionally) push to the tap repo 10XTeams/homebrew-tap.
#
#   ./scripts/release-cask.sh v1.0.0           # only update the cask definition in this repo
#   ./scripts/release-cask.sh v1.0.0 --push    # also push to the tap repo
#
# Prerequisites: the release exists and the zip asset is uploaded (CI does this after tagging), and gh is logged in locally.
set -euo pipefail
cd "$(dirname "$0")/.."

TAG="${1:-}"
PUSH="${2:-}"
TAP_REPO="10XTeams/homebrew-tap"
CASK_SRC="packaging/homebrew/compassone.rb"

if [[ -z "$TAG" ]]; then
    echo "用法: $0 <tag> [--push]     例: $0 v1.0.0 --push" >&2
    exit 1
fi
VERSION="${TAG#v}"   # v1.0.0 -> 1.0.0

echo "▶ 拉取 release 资产 $TAG"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
# Only the app's zip: the release also carries CompassOne-Client-*.zip
gh release download "$TAG" --pattern "CompassOne-${TAG}.zip" --dir "$WORK"

ZIP=$(find "$WORK" -name '*.zip' -maxdepth 1 | head -1)
[[ -n "$ZIP" ]] || { echo "✗ release $TAG 里没有 .zip 资产" >&2; exit 1; }

EXPECTED="CompassOne-${TAG}.zip"
if [[ "$(basename "$ZIP")" != "$EXPECTED" ]]; then
    # The cask's url is built from this name; if it doesn't match, the install fails
    echo "✗ 资产名 $(basename "$ZIP") 与 cask 期望的 $EXPECTED 不符" >&2
    echo "  改 release.yml 的 ZIP 变量,或改 cask 里的 url" >&2
    exit 1
fi

SHA=$(shasum -a 256 "$ZIP" | awk '{print $1}')
echo "▶ version $VERSION / sha256 $SHA"

# Only touch these two lines; the rest (caveats/zap/postflight) stays hand-maintained
/usr/bin/sed -i '' \
    -e "s|^  version \".*\"|  version \"${VERSION}\"|" \
    -e "s|^  sha256 \".*\"|  sha256 \"${SHA}\"|" \
    "$CASK_SRC"
echo "✅ 已更新 $CASK_SRC"

if [[ "$PUSH" != "--push" ]]; then
    echo
    echo "下一步(要推到 tap 仓库就加 --push):"
    echo "  $0 $TAG --push"
    exit 0
fi

echo "▶ 同步到 tap 仓库 $TAP_REPO"
TAP_DIR="$WORK/tap"
gh repo clone "$TAP_REPO" "$TAP_DIR" -- --depth 1 2>/dev/null || {
    echo "✗ clone $TAP_REPO 失败 —— 仓库还没建?" >&2
    echo "  gh repo create $TAP_REPO --public -d 'Homebrew tap for 10XTeams'" >&2
    exit 1
}
mkdir -p "$TAP_DIR/Casks"
cp "$CASK_SRC" "$TAP_DIR/Casks/compassone.rb"
git -C "$TAP_DIR" add Casks/compassone.rb
if git -C "$TAP_DIR" diff --cached --quiet; then
    echo "✓ tap 里已经是这个版本,无需提交"
else
    git -C "$TAP_DIR" commit -m "compassone ${VERSION}"
    git -C "$TAP_DIR" push
    echo "✅ 已推送到 $TAP_REPO"
fi

echo
echo "验证:"
echo "  brew untap 10xteams/tap 2>/dev/null; brew install --cask 10xteams/tap/compassone"
