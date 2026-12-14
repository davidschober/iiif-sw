#!/usr/bin/env bash
# Build the browser client's two WebAssembly bundles into web/pkg/:
#   iiif_wasm.js    + iiif_wasm_bg.wasm     image renderer (crates/iiif-wasm), global `wasm_bindgen`
#   iiif_search.js  + iiif_search_bg.wasm   content search (crates/iiif-search), global `iiif_search`
# They are separate so a page only downloads the one it uses.
#
# Requirements:
#   rustup target add wasm32-unknown-unknown
#   cargo install wasm-bindgen-cli --version 0.2.130   # must match Cargo.toml
#   (optional) binaryen's wasm-opt for a smaller/faster binary
set -euo pipefail
cd "$(dirname "$0")/.."

OUT=web/pkg
PROFILE=${PROFILE:-release}
FEATURES=${FEATURES:-}

TARGET_DIR=${CARGO_TARGET_DIR:-target}

# build <crate> <features> <global>
build() {
  local crate=$1 features=$2 global=$3 name=${1//-/_}
  cargo build -p "$crate" --target wasm32-unknown-unknown --profile "$PROFILE" ${features:+--features "$features"}
  # `no-modules` output can be loaded with importScripts() from a classic
  # Service Worker, which works in every browser (module workers don't yet).
  wasm-bindgen "$TARGET_DIR/wasm32-unknown-unknown/$PROFILE/$name.wasm" --out-dir "$OUT" \
    --target no-modules --no-modules-global "$global" --no-typescript
  if command -v wasm-opt >/dev/null 2>&1; then
    wasm-opt -O3 --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext \
      "$OUT/${name}_bg.wasm" -o "$OUT/${name}_bg.wasm"
  else
    echo "note: wasm-opt not found; skipping size optimisation of $name" >&2
  fi
}

build iiif-wasm "$FEATURES" wasm_bindgen
build iiif-search wasm iiif_search

ls -lh "$OUT"
