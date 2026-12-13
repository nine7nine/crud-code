#!/usr/bin/env bash
# Our SDL (CodeName's notes/sdl-vendoring.md; Crud-Code builds the same tree and patch), vendored: third_party/SDL is
# upstream at a pinned release (only what the build reads: $PARTS) with our changes applied, and it's committed, so a
# clone builds as it is, statically, with no fetching. Our changes are also kept as two patches, applied in order:
# patches/sdl-codename.patch, CodeName's verbatim (copy it over, then `vendor`, to stay in step), and
# patches/sdl-crud.patch, Crud-Code's own on top. Cargo builds the tree through third_party/sdl3-src.
#
#   scripts/sdl.sh check    is the tree exactly the pinned release plus the patches?
#   scripts/sdl.sh vendor   make the tree again from the pinned release and the patches
#   scripts/sdl.sh regen    rewrite sdl-crud.patch from the tree (after editing it); commit both
#
# The pinned release is cloned once (network; SDL_URL=/path/to/a/clone to use a local one) and its parts kept in
# ~/.cache/crud-code/. Working on SDL: edit the tree, build (cargo rebuilds SDL), `regen` (it records what differs from
# the release plus CodeName's patch), commit. Add the tree with
# `git add -f third_party/SDL`: SDL's own .gitignore files hide a few of its files.
#
# Upgrading SDL: change SDL_TAG and SDL_COMMIT (and the version in third_party/sdl3-src: it must equal what sdl3-sys
# pins), `vendor`. Where the patch no longer applies it leaves .rej files in the tree: resolve those by hand, delete
# them, build, test, `regen`.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SDL_URL=${SDL_URL:-https://github.com/libsdl-org/SDL.git}
SDL_TAG=release-3.4.20
SDL_COMMIT=f00dc919ca35b9756316e86c4777392de442f9b2
PARTS=(CMakeLists.txt LICENSE.txt cmake include src wayland-protocols)
TREE="$REPO/third_party/SDL"
PATCH="$REPO/patches/sdl-codename.patch"
OURS="$REPO/patches/sdl-crud.patch"
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/crud-code/sdl-$SDL_COMMIT"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# The pinned release's parts, unchanged (cloned the first time).
pristine() {
  if [ ! -f "$CACHE/CMakeLists.txt" ]; then
    git -c advice.detachedHead=false clone -q --depth 1 --branch "$SDL_TAG" "$SDL_URL" "$tmp/clone"
    got=$(git -C "$tmp/clone" rev-parse HEAD)
    [ "$got" = "$SDL_COMMIT" ] || { echo "!! $SDL_TAG is $got, expected $SDL_COMMIT" >&2; exit 1; }
    rm -rf "$CACHE.new" && mkdir -p "$CACHE.new"
    git -C "$tmp/clone" archive "$SDL_COMMIT" -- "${PARTS[@]}" | tar -x -C "$CACHE.new"
    rm -rf "$CACHE" && mv "$CACHE.new" "$CACHE"
    rm -rf "$tmp/clone"
  fi
}

# $1: a git repository holding the pinned release's parts, committed (for diffs against it).
base_repo() {
  pristine
  cp -a "$CACHE" "$1"
  git -C "$1" init -q
  git -C "$1" add -A
  git -C "$1" -c user.name=sdl -c user.email=sdl@localhost -c commit.gpgsign=false commit -q -m "$SDL_TAG"
}

# The patches there are, in the order they apply.
patches() {
  echo "$PATCH"
  [ ! -f "$OURS" ] || echo "$OURS"
}
names=$(patches | xargs -n1 basename | paste -sd+ | sed 's/+/ and /')

case "${1:-check}" in
  check)
    base_repo "$tmp/want"
    while read -r p; do git -C "$tmp/want" apply --whitespace=nowarn "$p"; done < <(patches)
    extra=$(cd "$TREE" && ls -A | grep -vxF "$(printf '%s\n' "${PARTS[@]}")" || true)
    if diff -r -q "$tmp/want" "$TREE" -x .git > "$tmp/diff" && [ -z "$extra" ]; then
      echo ">> third_party/SDL is $SDL_TAG (${SDL_COMMIT:0:8}) plus $names"
    else
      echo "!! third_party/SDL isn't $SDL_TAG plus $names (regen records the tree, vendor remakes it):" >&2
      cat "$tmp/diff" >&2
      [ -z "$extra" ] || echo "   not SDL's: $extra" >&2
      exit 1
    fi
    ;;
  vendor)
    [ -e "$TREE/.git" ] && { echo "!! $TREE is a git clone (the old setup): move it away first" >&2; exit 1; }
    pristine
    cp -a "$CACHE" "$tmp/SDL"
    while read -r p; do
      if ! (cd "$tmp/SDL" && patch -p1 -s --no-backup-if-mismatch < "$p"); then
        echo "!! $(basename "$p") didn't apply everywhere: resolve the .rej files in the tree, then regen" >&2
      fi
    done < <(patches)
    rm -rf "$TREE" && mv "$tmp/SDL" "$TREE"
    echo ">> third_party/SDL: $SDL_TAG (${SDL_COMMIT:0:8}) plus $names"
    ;;
  regen)
    # Ours is what the tree has beyond the release plus CodeName's patch (which stays as it came).
    base_repo "$tmp/now"
    git -C "$tmp/now" apply --whitespace=nowarn "$PATCH"
    git -C "$tmp/now" add -A
    git -C "$tmp/now" -c user.name=sdl -c user.email=sdl@localhost -c commit.gpgsign=false commit -q -m "$(basename "$PATCH")"
    (cd "$tmp/now" && rm -rf "${PARTS[@]}")
    (cd "$TREE" && cp -a "${PARTS[@]}" "$tmp/now/")
    git -C "$tmp/now" add -A
    git -C "$tmp/now" diff --cached > "$tmp/ours"
    if [ -s "$tmp/ours" ]; then
      cp "$tmp/ours" "$OURS"
      echo ">> wrote $OURS: $(wc -l < "$OURS") lines, $(grep -c '^new file mode' "$OURS" || true) new files"
    else
      rm -f "$OURS"
      echo ">> the tree is the release plus $(basename "$PATCH"): no $(basename "$OURS")"
    fi
    ;;
  *)
    sed -n '2,/^set -euo/{/^#/p}' "$0"; exit 2
    ;;
esac
