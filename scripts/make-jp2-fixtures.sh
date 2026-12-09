#!/usr/bin/env bash
# Build the JPEG 2000 fixtures used by web/examples/jp2.html and the ranged-JP2 work.
#
#   scripts/make-jp2-fixtures.sh [source.tif]
#
# Needs libvips (`vips`) and OpenJPEG (`opj_compress`). The default source is the
# public-domain NARA "Docks of Seattle" photo (3000x2030) published by absolutezero-nara.
# Two layouts, both 512x512 tiles:
#   docks-tlm.jp2   OpenJPEG, RPCL, one tile-part per resolution (-TP R), TLM index.
#                   The ideal case: every (tile, resolution) is addressable from the header.
#   docks-vips.jp2  libvips jp2ksave: tiled, one tile-part per tile, no TLM.
#                   Tiles are found by walking SOT headers.
set -euo pipefail
cd "$(dirname "$0")/.."
SRC_URL=https://davidschober.github.io/absolutezero-nara/iiif/images/docks-of-seattle-on-elliott-bay-one-of-america-s-busiest-sea-16610903/source.tif
OUT=web/examples/fixtures
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

src=${1:-}
if [[ -z $src ]]; then
  src=$WORK/source.tif
  curl -fsSL -o "$src" "$SRC_URL"
fi
mkdir -p "$OUT"
vips copy "$src[page=0]" "$WORK/full.ppm"
opj_compress -i "$WORK/full.ppm" -o "$OUT/docks-tlm.jp2" -t 512,512 -p RPCL -TP R -TLM -n 5 -r 20 >/dev/null
vips jp2ksave "$WORK/full.ppm" "$OUT/docks-vips.jp2" --tile-width 512 --tile-height 512 --Q 40
ls -l "$OUT"/*.jp2
