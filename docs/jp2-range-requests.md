# Idea: HTTP Range requests for tiled JPEG 2000 sources (client-side renderer)

Status: **not implemented**. Written up 2026-12-07 after building the WASM / Service Worker renderer.

## Problem

`crates/iiif-wasm` streams pyramidal TIFFs with Range requests (only IFDs + needed tiles), but JP2
sources are downloaded **whole** (`web/sw.js` → `fetchWhole`) because `hayro-jpeg2000` only decodes a
complete in-memory codestream (it can skip resolution levels via `target_resolution`, not decode a region).

Consequences today:
- A 7 KB thumbnail of a 47 MB JP2 costs a 47 MB download (bad for bots / fresh profiles, see bot discussion).
- Deep zoom on big JP2s falls back to the server because a full-res decode exceeds the 40 MP budget.

## Evidence: the archive.org sample is ideal for it

`remote_proxy/dr_the-new-yorker-steinberg-.../8145000.jp2` (47 MB):

| Property | Value |
| :--- | :--- |
| Size | 14716 x 21184, 3 components |
| Tiles | 4096 x 4096 (24 tiles) |
| Progression | RPCL, 7 decomposition levels, 30 layers, 256x256 precincts |
| Tile-parts | 9 per tile, split by resolution level |
| TLM marker | yes, in main header (~37 KB; first SOT at codestream offset 37427) |
| PLT markers | none (no precinct-level addressing) |

Tile 0 tile-part sizes, low to high resolution: 2 KB, 4 KB, 14 KB, 50 KB, 144 KB, 299 KB, 626 KB, 1 MB.

So every (tile, resolution) is a contiguous byte range whose offset is computable from the TLM marker
in the first ~48 KB:
- overview / thumbnail: ~150 KB total instead of 47 MB
- 1/8 resolution: ~214 KB per tile
- full-res deep zoom: one whole 4096² tile (~2 MB, 16.7 MP decode, under the 40 MP budget)

## Plan

1. **Index** (Rust, `source/jp2.rs`): from block 0, walk JP2 boxes to `jp2c`, parse SIZ, COD, TLM.
   Cumulative TLM lengths from the first SOT give every tile-part's offset; map tile-part to
   (tile index, TPsot ≈ resolution).
2. **Plan a request**: tiles intersecting the region × tile-parts up to the needed resolution;
   `Store::ensure_range` for each, return `Error::NeedData` (same protocol as TIFF, store is format-agnostic).
3. **Synthesize a sub-codestream** in memory: main header with SIZ rewritten to the tile-aligned
   sub-grid (adjust XOsiz/YOsiz/XTOsiz/YTOsiz, Xsiz/Ysiz), drop TLM, copy the needed tile-parts with
   renumbered `Isot` and adjusted `TNsot`, append EOC. Decode with `target_resolution`, render via `Raster`.
4. **SW**: make `supportsRanges("jp2")` true when the index succeeds; otherwise keep `fetchWhole`.
5. **Fallbacks**: no TLM → walk the SOT chain with range reads (one round trip per hop) or whole file;
   tile-parts not split by resolution → fetch whole tiles; single-tile LRCP files (e.g. OpenJPEG output
   like `images/sample.jp2`) → whole file as today.
6. **Fixtures**: extend rust-iiif's `scripts/make-sample-images.py` (or add a fixture script here) to write a tiled, TLM-indexed, RPCL JP2 with
   resolution tile-parts (imagecodecs/OpenJPEG options, or Kakadu `kdu_compress` if available).

## Risks / open questions

- Untested: does `hayro-jpeg2000` accept a codestream with higher-resolution tile-parts truncated,
  even with `target_resolution` skipping those levels? If not, fetch whole tiles (still 2 MB vs 47 MB).
- Only one archive.org file inspected; check several (they are usually Kakadu-made) before relying on the layout.
- Finer than tile granularity would need PLT markers or packet-header parsing (precinct addressing).
