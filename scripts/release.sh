#!/bin/sh
# Packages and releases, the same way every time, saying one line per step (the whole output of
# each step is kept in a log under /tmp; a failing step shows its end).
#
#   scripts/release.sh package          a test package of what's committed, in /tmp/crud-pkg-test
#   scripts/release.sh build X.Y.Z      the version bumped in Cargo.toml, Cargo.lock and the
#                                       PKGBUILD, the checks, a signed "Crud-Code X.Y.Z" commit, and
#                                       its package in /tmp/crud-pkg-X.Y.Z (nothing pushed)
#   scripts/release.sh publish X.Y.Z NOTES.md
#                                       after it's been tried: a signed tag, rust-rewrite, main and
#                                       the tag pushed, and the GitHub release (latest) with the
#                                       package and the notes
set -eu
cd "$(dirname "$0")/.."
REPO=$(pwd)
LOGS=/tmp/crud-release-logs
mkdir -p "$LOGS"

say() { printf '%s\n' "$*"; }
fail() { say "✗ $*" >&2; exit 1; }
# run NAME COMMAND...: the command, its output in a log; on failure, the log's end.
run() {
    name=$1; shift
    log="$LOGS/$name.log"
    if "$@" >"$log" 2>&1; then
        return 0
    fi
    tail -n 25 "$log" >&2
    fail "$name failed (all of it: $log)"
}

clean_tree() {
    [ -z "$(git status --porcelain)" ] || fail "uncommitted changes: commit or put them aside first"
}

# What may never be in a commit, tag or release note.
no_attribution() {
    if grep -qiE 'claude-session|claude\.ai/code|co-authored|generated with' "$@"; then
        fail "attribution or a session link in $*"
    fi
}

# make_package DEST [nocheck]: the package of HEAD in DEST (emptied of packages first); prints its
# path. nocheck: its tests aren't run again in the build (they just passed on this commit).
make_package() {
    dest=$1
    check=--check
    [ "${2:-}" = nocheck ] && check=--nocheck
    case "$dest" in /tmp/crud-pkg-*) ;; *) fail "packages go in /tmp/crud-pkg-…: $dest" ;; esac
    mkdir -p "$dest"
    find "$dest" -maxdepth 1 -name 'crud-code-*.pkg.tar.zst' -type f -delete
    build=$(mktemp -d /tmp/crud-build.XXXXXX)
    # (makepkg writes the version it works out into the PKGBUILD: put back after, stopped or not.)
    trap 'git checkout -- packaging/arch/PKGBUILD; rm -rf -- "$build"' EXIT
    trap 'exit 1' INT TERM HUP
    if ! (cd packaging/arch && PKGDEST="$dest" BUILDDIR="$build" makepkg -f "$check") >"$LOGS/package.log" 2>&1; then
        tail -n 25 "$LOGS/package.log" >&2
        fail "the package didn't build (all of it: $LOGS/package.log)"
    fi
    git checkout -- packaging/arch/PKGBUILD
    rm -rf -- "$build"
    trap - EXIT INT TERM HUP
    pkg=$(find "$dest" -maxdepth 1 -name 'crud-code-*.pkg.tar.zst' -type f | head -n 1)
    [ -n "$pkg" ] || fail "no package in $dest"
    # Its program says its version, and its tests passed in the build.
    x=$(mktemp -d /tmp/crud-pkgx.XXXXXX)
    bsdtar -xf "$pkg" -C "$x" usr/bin/crud-code
    said=$("$x/usr/bin/crud-code" --version)
    rm -rf -- "$x"
    if [ "$check" = --check ]; then
        tests=$(grep -E '^test result' "$LOGS/package.log" | awk '{p += $4; f += $6} END {print p " passed, " f " failed"}')
        say "✓ package: $pkg ($said; its tests: $tests)" >&2
    else
        say "✓ package: $pkg ($said)" >&2
    fi
    printf '%s\n' "$pkg"
}

version_ok() {
    printf '%s' "$1" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+$' || fail "a version is three numbers: $1"
}

cmd=${1:-}
case "$cmd" in
package)
    clean_tree
    make_package /tmp/crud-pkg-test >/dev/null
    ;;
build)
    v=${2:-}
    version_ok "$v"
    clean_tree
    git rev-parse -q --verify "refs/tags/v$v" >/dev/null && fail "v$v is already tagged"
    sed -i '0,/^version = ".*"$/s//version = "'"$v"'"/' Cargo.toml
    sed -i '/^name = "crud-code"$/{n;s/^version = ".*"$/version = "'"$v"'"/}' Cargo.lock
    sed -i 's/^pkgver=.*/pkgver='"$v"'/' packaging/arch/PKGBUILD
    changed=$(git diff --name-only | sort | tr '\n' ' ')
    [ "$changed" = "Cargo.lock Cargo.toml packaging/arch/PKGBUILD " ] || fail "the bump changed: $changed"
    say "✓ $v in Cargo.toml, Cargo.lock and the PKGBUILD"
    if ! ./scripts/check.sh >"$LOGS/check.log" 2>&1; then
        git checkout -- Cargo.toml Cargo.lock packaging/arch/PKGBUILD
        tail -n 25 "$LOGS/check.log" >&2
        fail "the checks failed, so the version is back as it was (all of it: $LOGS/check.log)"
    fi
    say "✓ checks: $(grep -E '^test result' "$LOGS/check.log" | awk '{p += $4; f += $6} END {print p " passed, " f " failed"}') (fmt, clippy, tests)"
    msg=$(mktemp /tmp/crud-msg.XXXXXX)
    printf 'Crud-Code %s\n' "$v" >"$msg"
    git add Cargo.toml Cargo.lock packaging/arch/PKGBUILD
    git commit -S -q -F "$msg"
    rm -f -- "$msg"
    git log -1 --format=%B >"$LOGS/commit.txt"
    no_attribution "$LOGS/commit.txt"
    say "✓ commit $(git log -1 --format='%h %s') (signed)"
    pkg=$(make_package "/tmp/crud-pkg-$v" nocheck)
    case "$(basename "$pkg")" in crud-code-"$v".r*) ;; *) fail "the package isn't $v: $pkg" ;; esac
    say "Try it, then: scripts/release.sh publish $v NOTES.md"
    ;;
publish)
    v=${2:-}
    notes=${3:-}
    version_ok "$v"
    [ -f "$notes" ] || fail "release notes: a file (scripts/release.sh publish $v NOTES.md)"
    no_attribution "$notes"
    clean_tree
    [ "$(git log -1 --format=%s)" = "Crud-Code $v" ] || fail "the last commit isn't \"Crud-Code $v\": build it first"
    pkg=$(find "/tmp/crud-pkg-$v" -maxdepth 1 -name "crud-code-$v.r*.pkg.tar.zst" -type f 2>/dev/null | head -n 1)
    [ -n "$pkg" ] || fail "no package of $v in /tmp/crud-pkg-$v: build it first"
    case "$pkg" in *".g$(git rev-parse --short HEAD)-"*) ;; *) fail "the package isn't of this commit: $pkg" ;; esac
    [ -z "$(git ls-remote origin "refs/tags/v$v")" ] || fail "v$v is already on GitHub (a published tag never moves)"
    git rev-parse -q --verify "refs/tags/v$v" >/dev/null || git tag -s "v$v" -m "Crud-Code $v"
    run tag-check git tag -v "v$v"
    say "✓ tag v$v (signed)"
    run push git push origin rust-rewrite HEAD:main "v$v"
    say "✓ pushed rust-rewrite, main and v$v"
    run release gh release create "v$v" --latest --title "Crud-Code $v" --notes-file "$notes" "$pkg"
    latest=$(gh api repos/nine7nine/crud-code/releases/latest -q '.tag_name + " " + (.assets | map(.name) | join(","))')
    case "$latest" in "v$v crud-code-$v."*) ;; *) fail "GitHub's latest release isn't v$v with its package: $latest" ;; esac
    say "✓ released: $(tail -n 1 "$LOGS/release.log")"
    ;;
*)
    awk 'NR > 1 && !/^#/ { exit } NR > 1 { sub(/^# ?/, ""); print }' "$0"
    exit 2
    ;;
esac
