#!/usr/bin/env bash
# The Vulkan shaders (src/render/quad.vert, quad.frag) compiled to the SPIR-V the app embeds
# (quad.vert.spv, quad.frag.spv; committed, so building needs no shader compiler).
#
#   scripts/shaders.sh          compile them again (after editing either); commit the .spv too
#   scripts/shaders.sh check    are the committed .spv what the sources compile to? (check.sh)
#
# Needs glslc (shaderc) and spirv-val (spirv-tools).
set -euo pipefail
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../src/render" && pwd)"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for s in quad.vert quad.frag; do
  glslc --target-env=vulkan1.0 -O -o "$tmp/$s.spv" "$DIR/$s"
  spirv-val --target-env vulkan1.0 "$tmp/$s.spv"
  if [ "${1:-}" = check ]; then
    cmp -s "$tmp/$s.spv" "$DIR/$s.spv" || { echo "!! src/render/$s.spv is out of date: run scripts/shaders.sh" >&2; exit 1; }
  else
    cp "$tmp/$s.spv" "$DIR/$s.spv"
  fi
done
