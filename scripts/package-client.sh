#!/usr/bin/env bash
# Package the browser client (Service Worker + register.js + WASM bundle) as a
# versioned tarball for sites that embed it, e.g. absolutezero and Canopy.
#
#   scripts/package-client.sh 0.2.1          # builds web/pkg first
#   SKIP_BUILD=1 scripts/package-client.sh 0.2.1
#
# Output: dist/iiif-sw-<version>.tar.gz and a matching .sha256.
# The tarball contains a single top-level directory, iiif-wasm/ (the directory
# name sites install it under, so it is kept for compatibility):
#   sw.js  sw-lib.js  register.js  VERSION
#   pkg/iiif_wasm.js  pkg/iiif_wasm_bg.wasm       image renderer
#   pkg/iiif_search.js  pkg/iiif_search_bg.wasm   content search
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=${1:?usage: package-client.sh <version>}
VERSION=${VERSION#v}

[ -n "${SKIP_BUILD:-}" ] || ./scripts/build-wasm.sh

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/iiif-wasm/pkg" dist
cp web/sw.js web/sw-lib.js web/register.js "$STAGE/iiif-wasm/"
cp web/pkg/iiif_wasm.js web/pkg/iiif_wasm_bg.wasm web/pkg/iiif_search.js web/pkg/iiif_search_bg.wasm "$STAGE/iiif-wasm/pkg/"
echo "$VERSION" > "$STAGE/iiif-wasm/VERSION"
# Stamp the version into the worker so IIIFWasm.stats() reports it.
grep -q "^const CLIENT_VERSION = 'dev';$" "$STAGE/iiif-wasm/sw.js" || { echo "sw.js: CLIENT_VERSION placeholder not found" >&2; exit 1; }
sed "s/^const CLIENT_VERSION = 'dev';$/const CLIENT_VERSION = '$VERSION';/" "$STAGE/iiif-wasm/sw.js" > "$STAGE/sw.js" && mv "$STAGE/sw.js" "$STAGE/iiif-wasm/sw.js"

OUT="dist/iiif-sw-$VERSION.tar.gz"
# Deterministic archive metadata (order, owner, mtime) so identical inputs give identical tarballs.
if tar --version 2>/dev/null | grep -q GNU; then
  TAR_FLAGS=(--format=ustar --owner=0 --group=0 --numeric-owner --sort=name)
else
  TAR_FLAGS=(--format=ustar --uid 0 --gid 0 --uname root --gname root)
fi
tar -C "$STAGE" "${TAR_FLAGS[@]}" ${TAR_MTIME_FLAG:-} -cf - iiif-wasm | gzip -n -9 > "$OUT"
if command -v sha256sum >/dev/null; then
  (cd dist && sha256sum "$(basename "$OUT")" > "$(basename "$OUT").sha256")
else
  (cd dist && shasum -a 256 "$(basename "$OUT")" > "$(basename "$OUT").sha256")
fi
cat "$OUT.sha256"
