# Plan: HTTP Range requests for tiled JPEG 2000 sources

Status: **planned, not implemented**. Written 2026-12-07; revised 2026-12-09 after measuring
current behaviour, surveying encoder output, and spiking the riskiest step (results below).

## Problem

TIFF sources are read in byte ranges (only the IFDs and the tiles a request needs). JP2 sources are
downloaded **whole** (`web/sw.js` → `fetchWhole`), then decoded by `hayro-jpeg2000` at the smallest
wavelet resolution that satisfies the request (`crates/iiif-wasm/src/source/jp2.rs`).

That already works. Measured 2026-12-09 in Chrome, 3000×2030 image, no IIIF server (`static.html`):

| Source | Download | First full-res tile | Thumbnail |
| :--- | ---: | ---: | ---: |
| lossy JP2 (libvips `jp2ksave --Q 40`) | 89 KB | 5–80 ms | 5 ms |
| lossless JP2 (`--lossless`) | 4.7 MB | 552 ms | 2 ms |

The cost is the download, and it grows with the file, not the request:

- A thumbnail of a 47 MB JP2 costs 47 MB. That's bad for fresh visitors and for bots.
- Deep zoom on large JP2s goes to the server, because a full-resolution decode exceeds the 40 MP budget.

## What files look like

Ranged reads need the file to be **tiled**, with each tile's data **split into tile-parts by
resolution**, ideally with a **TLM** marker (an index of every tile-part's length in the main header).
Surveyed with a small marker parser:

| File / encoder | Tiles | Tile-parts per tile | TLM | PLT | File order |
| :--- | :--- | :--- | :--- | :--- | :--- |
| archive.org Steinberg, 47 MB (Kakadu) | 4096², 24 | 7–9, by resolution | yes | yes (29) | resolution-major: all tiles' res 0 first (first **56 KB**) |
| `opj_compress -t 512,512 -p RPCL -TP R -TLM` | 512², 24 | 5, by resolution | yes | with `-PLT` | tile-major: a tile's parts together |
| libvips `jp2ksave --tile-width 512` | 512², 24 | 1 | no | no | tile-major |
| rust-iiif `images/sample.jp2` (OpenJPEG defaults) | 1 | 1 | no | no | n/a |

So there are three cases: the ideal **(TLM + resolution tile-parts)**, **tiled without an index**
(whole tiles are still addressable by walking the `SOT` chain), and **untiled** (whole file, as today).
archive.org-style Kakadu output is the ideal case, and OpenJPEG can produce it too, so fixtures need
no Kakadu licence.

Tile-part *order* matters for how many requests a view costs. Resolution-major files (Kakadu) give a
thumbnail in one contiguous range at the front. Tile-major files (OpenJPEG) need one small range per
tile, so ranges must be fetched in parallel and coalesced where adjacent.

## Spike: does hayro decode a codestream with tile-parts missing? Yes.

The plan's main risk was whether `hayro-jpeg2000` accepts a codestream whose higher-resolution
tile-parts are absent. Tested 2026-12-09 with the native harness (`examples/render.rs`). The input was
the `opj_compress … -TP R -TLM` file, rewritten to keep only the first K tile-parts of every tile
(TLM dropped, `TNsot` set to K, EOC appended):

| Kept | Bytes kept | Decodes? | Match vs full file at the matching size |
| :--- | ---: | :--- | :--- |
| K=1 (res 0) | 41 of 887 KB | yes, every size | mean \|diff\| 1.6/255 at 188 px |
| K=2 (res 0–1) | 141 KB | yes | 1.1/255 at 375 px |
| K=3 (res 0–2) | 419 KB | yes | 0.4/255 at 750 px |
| K=1, asked for 750 px | 41 KB | yes, but **upscaled** | 4.7/255, max 117: visibly soft |

Two takeaways. Truncation works, so no packet-level rewriting is needed. And the decoder never refuses
a request it lacks data for: it silently upscales. **The planner, not the decoder, must guarantee
enough resolutions are present.** Still unspiked: a codestream with a *subset of tiles* (step 3).

## Plan

1. **Index** (`source/jp2.rs`). From the first block, walk the JP2 boxes to `jp2c` and parse SIZ, COD
   and TLM. Cumulative TLM lengths from the first `SOT` give each tile-part's offset. Map each to
   (tile, resolution) using `TPsot`, checking that the number of parts per tile matches the levels
   (Kakadu can emit an extra tail part).
   - **No TLM**: if the file is tiled, walk the `SOT` chain with range reads, one per hop using
     `Psot`, batched 64 KB at a time where parts are small. Cache the index with the source.
   - **Untiled, or a small file** (under ~4 MB, where round trips cost more than bytes): whole file, as today.
2. **Plan a request**: the tiles that intersect the region × tile-parts up to the needed resolution.
   Coalesce adjacent ranges, then `Store::ensure_range` each and return `Error::NeedData`. That is the
   same protocol as TIFF, and the store is format-agnostic.
3. **Synthesize a sub-codestream**:
   - Take the main header with SIZ rewritten to the tile-aligned sub-grid (`XOsiz/YOsiz`,
     `XTOsiz/YTOsiz`, `Xsiz/Ysiz`), drop TLM, and copy the needed tile-parts with renumbered `Isot`
     and `TNsot`. Append EOC.
   - Decode with `target_resolution` and render through `Raster`.
   - Spike this first. If renumbering is fragile, keep all tile indices and include empty (zero-packet)
     tile-parts for the tiles that aren't needed, or decode one tile at a time and stitch.
4. **Decode budget**: one full-resolution 4096² tile is 16.7 MP, under the 40 MP default. Deep zoom on
   large JP2s stops needing the server.
5. **SW**: `supportsRanges("jp2")` returns true once the index exists; otherwise keep `fetchWhole`.
   Report the path taken (ranged / whole) in `IIIFWasm.stats()`.
6. **Fixtures and tests**:
   - Add `scripts/make-jp2-fixtures.sh`. It uses `opj_compress -t 512,512 -p RPCL -TP R -TLM` (plus
     a `-PLT` variant and a libvips untiled one) to cover the three cases.
   - Unit-test the index against all of them.
   - Use the harness's `--ranged` mode to assert bytes and round trips per request. For example, a
     thumbnail of the TLM fixture should fetch under 10% of the file.

## Risks / open questions

- **Tile-subset codestreams** (step 3) are not spiked yet.
- **More real files**: only one archive.org JP2 has been inspected. Check a handful from different
  institutions (Kakadu settings vary: `ORGtparts`, `ORGgen_tlm`, `ORGgen_plt`).
- **Finer than tiles**: PLT markers (present in the archive.org file) would allow precinct-level
  ranges inside a tile. Not needed for a first version, since tiles are already a 20–100× cut.
- **Hosts**: Range requests through GitHub Pages hide `Content-Range`; the worker already takes the
  size from `Content-Length` instead (since 0.1.1).
- **Publishing**: absolutezero could publish JP2 sources once this lands. At 20:1, OpenJPEG output for
  the Docks photo is about the same size as the pyramidal JPEG TIFF (0.91 vs 0.85 MB), so the gain is
  mostly for collections that already store JP2s.
