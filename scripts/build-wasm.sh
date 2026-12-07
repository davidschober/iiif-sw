#!/usr/bin/env bash
# Build the client-side IIIF renderer (crates/iiif-wasm) into web/pkg/.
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

cargo build -p iiif-wasm --target wasm32-unknown-unknown --profile "$PROFILE" ${FEATURES:+--features "$FEATURES"}

TARGET_DIR=${CARGO_TARGET_DIR:-target}
WASM="$TARGET_DIR/wasm32-unknown-unknown/$PROFILE/iiif_wasm.wasm"

# `no-modules` output can be loaded with importScripts() from a classic
# Service Worker, which works in every browser (module workers don't yet).
wasm-bindgen "$WASM" --out-dir "$OUT" --target no-modules --no-typescript

if command -v wasm-opt >/dev/null 2>&1; then
  wasm-opt -O3 --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext \
    "$OUT/iiif_wasm_bg.wasm" -o "$OUT/iiif_wasm_bg.wasm"
else
  echo "note: wasm-opt not found; skipping size optimisation" >&2
fi

ls -lh "$OUT"
