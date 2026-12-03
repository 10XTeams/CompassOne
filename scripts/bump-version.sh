#!/bin/bash
# Bump the version: update Cargo.toml, refresh Cargo.lock, rename CHANGELOG's "未发布" (Unreleased) to the new version. Rules in docs/VERSIONING.md.
#
#   scripts/bump-version.sh patch            # 1.0.0 -> 1.0.1
#   scripts/bump-version.sh minor            # 1.0.1 -> 1.1.0
#   scripts/bump-version.sh major            # 1.1.0 -> 2.0.0
#   scripts/bump-version.sh 1.2.0-beta.1     # explicit version (pre-releases work too)
#
# Only changes local files: no commit, no tag, no push; prints the commands to run next at the end.
set -euo pipefail
cd "$(dirname "$0")/.."

ARG="${1:-}"
if [[ -z "$ARG" ]]; then
    sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 1
fi

SEMVER='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z.-]+)?$'

# The version in [workspace.package], i.e. the first unindented `version =` in Cargo.toml
CURRENT=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[[ "$CURRENT" =~ $SEMVER ]] || { echo "✗ Cargo.toml 当前版本 '$CURRENT' 不是合法的语义化版本" >&2; exit 1; }
MAJOR=${BASH_REMATCH[1]} MINOR=${BASH_REMATCH[2]} PATCH=${BASH_REMATCH[3]} PRE=${BASH_REMATCH[4]}

case "$ARG" in
    major) NEW="$((MAJOR + 1)).0.0" ;;
    minor) NEW="$MAJOR.$((MINOR + 1)).0" ;;
    # A patch after pre-release 1.1.0-beta.2 is the final 1.1.0
    patch) if [[ -n "$PRE" ]]; then NEW="$MAJOR.$MINOR.$PATCH"; else NEW="$MAJOR.$MINOR.$((PATCH + 1))"; fi ;;
    *) NEW="$ARG" ;;
esac
[[ "$NEW" =~ $SEMVER ]] || { echo "✗ '$NEW' 不是合法的语义化版本(例:1.2.0、1.2.0-beta.1)" >&2; exit 1; }

# The new version must be higher than the current one. In semver 1.2.0-beta.1 < 1.2.0, but sort -V thinks the opposite, so compare in parts:
# compare major.minor.patch first; when equal, only allow pre-release -> (higher) pre-release or pre-release -> release
core() { echo "${1%%-*}"; }
# a is strictly greater than b (per sort -V)
gt() { [[ "$1" != "$2" && "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -1)" == "$1" ]]; }
NEW_PRE="${NEW#"$(core "$NEW")"}"
if [[ "$(core "$NEW")" == "$(core "$CURRENT")" ]]; then
    # major.minor.patch equal: current must be a pre-release, and the new one a release or a higher pre-release
    ok=false
    if [[ -n "$PRE" ]] && { [[ -z "$NEW_PRE" ]] || gt "$NEW_PRE" "$PRE"; }; then ok=true; fi
else
    ok=false
    gt "$(core "$NEW")" "$(core "$CURRENT")" && ok=true
fi
$ok || { echo "✗ 新版本 $NEW 不比当前的 $CURRENT 高" >&2; exit 1; }

# There must be content under "未发布" (Unreleased): no changes means no release
UNRELEASED=$(awk '/^## \[未发布\]/{on=1; next} /^## \[/{on=0} on && NF' CHANGELOG.md)
if [[ -z "$UNRELEASED" ]]; then
    echo "✗ CHANGELOG.md 的「## [未发布]」下面是空的,先把这一版的改动记上" >&2
    exit 1
fi

if git rev-parse -q --verify "refs/tags/v$NEW" >/dev/null; then
    echo "✗ tag v$NEW 已经存在" >&2
    exit 1
fi

TODAY=$(date +%Y-%m-%d)
echo "▶ $CURRENT -> $NEW"

# Cargo.toml: only change the first unindented version (the workspace version); versions in dependencies are never unindented
awk -v new="$NEW" '!done && /^version = "/ { print "version = \"" new "\""; done=1; next } { print }' Cargo.toml > Cargo.toml.tmp
mv Cargo.toml.tmp Cargo.toml

# Cargo.lock: the three crates' versions follow. --offline so it doesn't hang on a flaky network; this step doesn't need to download anything
if command -v cargo >/dev/null || { [[ -f "$HOME/.cargo/env" ]] && source "$HOME/.cargo/env"; }; then
    cargo update --workspace --offline --quiet
else
    echo "⚠ 找不到 cargo,Cargo.lock 没刷新;下次构建时会自动更新" >&2
fi

# CHANGELOG: rename "未发布" (Unreleased) to the new version and start a new empty "未发布" above it; update the links at the bottom
awk -v new="$NEW" -v today="$TODAY" -v cur="$CURRENT" '
    /^## \[未发布\]/ { print; print ""; print "## [" new "] — " today; next }
    /^\[未发布\]: / {
        sub(/compare\/v.*\.\.\.HEAD/, "compare/v" new "...HEAD")
        print
        print "[" new "]: https://github.com/10XTeams/CompassOne/releases/tag/v" new
        next
    }
    { print }
' CHANGELOG.md > CHANGELOG.md.tmp
mv CHANGELOG.md.tmp CHANGELOG.md

echo "✓ 已更新 Cargo.toml、Cargo.lock、CHANGELOG.md。检查无误后:"
echo
echo "    git commit -am \"chore: 发布 v$NEW\""
echo "    git tag v$NEW"
echo "    git push && git push origin v$NEW"
