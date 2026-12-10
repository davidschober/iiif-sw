#!/usr/bin/env bash
# Build the pyramidal TIFF fixtures used by crates/iiif-wasm/tests/tiff.rs.
#
#   scripts/make-tiff-fixtures.sh
#
# Needs libvips (`vips`) built with OpenJPEG. Both are derived from docks-tlm.jp2
# (see make-jp2-fixtures.sh), so no download is needed:
#   docks-jpeg.tif          3000x2030 RGB, 256x256 JPEG tiles, pyramid (YCbCr path)
#   docks-gray-deflate.tif  750x508 grey, 128x128 deflate tiles, pyramid
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=web/examples/fixtures
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

vips copy "$OUT/docks-tlm.jp2" "$WORK/full.v"
vips tiffsave "$WORK/full.v" "$OUT/docks-jpeg.tif" --tile --tile-width 256 --tile-height 256 --pyramid --compression jpeg --Q 40
vips resize "$WORK/full.v" "$WORK/small.v" 0.25
vips colourspace "$WORK/small.v" "$WORK/gray.v" b-w
vips tiffsave "$WORK/gray.v" "$OUT/docks-gray-deflate.tif" --tile --tile-width 128 --tile-height 128 --pyramid --compression deflate --predictor horizontal
ls -l "$OUT"/*.tif
