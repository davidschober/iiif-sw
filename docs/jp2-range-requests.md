# HTTP Range requests for tiled JPEG 2000 sources

Status: **implemented** (2026-12-09). Planned 2026-12-07, revised 2026-12-09 with measurements, an
encoder survey and two decoder spikes (kept below). The live check is
[`examples/jp2.html`](https://davidschober.github.io/iiif-sw/examples/jp2.html). See
[Implementation](#implementation) for what shipped and how it differs from the plan.

## Problem

TIFF sources are read in byte ranges (only the IFDs and the tiles a request needs). JP2 sources are
downloaded **whole** (`web/sw.js` → `fetchWhole`), then decoded by `hayro-jpeg2000` at the smallest
wavelet resolution that satisfies the request (`crates/iiif-wasm/src/source/jp2.rs`).

That already works. Measured 2026-12-09 in Chrome, 3000×2030 image, no IIIF server:

| Source | Download | First full-res tile | Thumbnail |
| :--- | ---: | ---: | ---: |
| lossy JP2 (libvips `jp2ksave --Q 40`) | 89 KB | 5–80 ms | 5 ms |
| lossless JP2 (`--lossless`) | 4.7 MB | 552 ms | 2 ms |

The cost is the download, and it grows with the file, not the request:

- A thumbnail of a 47 MB JP2 costs 47 MB. That's bad for fresh visitors and for bots.
- Deep zoom on large JP2s goes to the server, because a full-resolution decode exceeds the 40 MP budget.
- [`examples/jp2.html`](../web/examples/jp2.html) shows a further cost. The worker reads a 256 KB first block
  to identify the file, then downloads the whole file again, so it fetches about 129% of the docks fixture.
  Until ranges land, the whole fetch could start after the first block. That is a small, separate fix.

## What files look like

Ranged reads need the file to be **tiled**, with each tile's data **split into tile-parts by
resolution**, ideally with a **TLM** marker (an index of every tile-part's length in the main header).
Surveyed with `scripts/jp2/scan.py`:

| File / encoder | Tiles | Real tile-parts per tile | TLM | PLT | File order |
| :--- | :--- | :--- | :--- | :--- | :--- |
| archive.org Steinberg, 47 MB (Kakadu) | 4096², 24 | 8, one per resolution (+247 empty) | yes | yes (192) | resolution-major **within each tile row** |
| `opj_compress -t 512,512 -p RPCL -TP R -TLM` | 512², 24 | 5, one per resolution | yes | with `-PLT` | tile-major: a tile's parts together |
| libvips `jp2ksave --tile-width 512` | 512², 24 | 1 | no | no | tile-major |
| rust-iiif `images/sample.jp2` (OpenJPEG defaults) | 1 | 1 | no | no | n/a |

So there are three cases: the ideal **(TLM + resolution tile-parts)**, **tiled without an index**
(whole tiles are still addressable by walking the `SOT` chain), and **untiled** (whole file, as today).
archive.org-style Kakadu output is the ideal case, and OpenJPEG can produce it too, so fixtures need
no Kakadu licence (`scripts/make-jp2-fixtures.sh`).

Tile-part *order* sets how many requests a view costs:

- **Kakadu (archive.org).** The order is by tile row. All of row 0's resolution 0, then row 0's
  resolution 1, and so on, then row 1. A thumbnail of the 47 MB file is **6 ranges (one per tile row),
  41 KB**. Resolutions 0–3 are still 6 ranges, at 1.36 MB.
- **OpenJPEG.** The order is by tile, so a view needs one small range per tile, fetched in parallel and
  merged where adjacent.

Two quirks the parser must tolerate:

- **TNsot = 255.** Kakadu writes 255 ("count unknown") and pads every tile to 255 tile-parts with empty
  ones, 5,928 in this file. TLM lists all 6,120 parts.
- **A short Psot.** Kakadu's empty tile-parts have `Psot = 12`, which leaves out their 2-byte SOD, so
  walking by `Psot` lands on SOD instead of the next SOT. TLM records 14 and is correct: its entries
  sum to the codestream length. Build the index from TLM, and make the SOT walk skip a stray SOD.

## Spike 1: does hayro decode a codestream with tile-parts missing? Yes.

Tested with the native harness (`examples/render.rs`) on the `opj_compress … -TP R -TLM` file.
Each test copy keeps only the first K tile-parts of every tile:

| Kept | Bytes kept | Match vs full file at the matching size |
| :--- | ---: | :--- |
| K=1 (res 0) | 41 of 887 KB | mean \|diff\| 1.6/255 at 188 px |
| K=2 (res 0–1) | 141 KB | 1.1/255 at 375 px |
| K=3 (res 0–2) | 419 KB | 0.4/255 at 750 px; at the exact quarter size, **identical** |
| K=1, asked for 750 px | 41 KB | **upscaled**: 4.7/255, max 117, visibly soft |

Truncation works, so no packet-level rewriting is needed. The small differences in the first rows come
from the current whole-file path (see "Rounding bug" below), not from truncation. The decoder never
refuses a request it lacks data for: it silently upscales. **The planner, not the decoder, must
guarantee enough resolutions are present.**

## Spike 2: does hayro decode a subset of tiles? Yes, with SIZ rewritten.

`scripts/jp2/subset.py` writes a codestream with only a rectangle of tiles. It rewrites SIZ so the image
origin (`XOsiz/YOsiz`) and tile origin (`XTOsiz/YTOsiz`) move to the first kept tile, and `Xsiz/Ysiz`
end at the last. It also renumbers `Isot` on the smaller grid, updates the JP2 `ihdr` size, and drops
TLM. Every tile keeps its **absolute** position on the reference grid. That matters because the wavelet
and precinct grids are anchored there, so the packets decode unchanged.

| Test | Bytes | Result |
| :--- | ---: | :--- |
| OpenJPEG file, 2×2 interior tiles, full res | 153 of 888 KB | **byte-identical** to the full decode's crop |
| OpenJPEG file, 2×2 tiles on the right/bottom edge (partial tiles) | 139 KB | byte-identical |
| OpenJPEG file, 2×2 tiles, quarter size, K=3 | 73 KB | identical to OpenJPEG's quarter-res decode of the full file, cropped |
| Kakadu file, 2×1 tiles, 1/16 size, all parts | 5.0 of 47 MB | identical to OpenJPEG's full-file decode, cropped |
| Kakadu file, 2×1 tiles, 1/16 size, first 5 resolutions | 322 KB | identical |
| Kakadu file, 2048² region at full resolution | 5.0 MB | identical; 658 ms and 840 MB RSS natively |

Dropping the unneeded tiles but keeping the original SIZ also decodes, with missing tiles filled in
flat gray (128). It isn't usable, though: hayro then allocates the whole image at the target size, which
is 312 MP for the Kakadu file at full resolution. **The SIZ rewrite is required.** Memory scales with
the decoded area, so the planner should decode the fewest tiles that cover the region.

### Rounding bug in the current path

`jp2.rs` asks hayro for `width >> r` × `height >> r`. JPEG 2000 level sizes round **up**
(⌈2030/4⌉ = 508, not 507). So reduced-resolution renders of sizes that aren't a multiple of 2^r
are mapped back with a slightly wrong scale. They are off by about a pixel: mean 3.7/255, max 100 at
edges, in a 256 px crop of the docks file. The fix is ceiling division. Fix it before (or with) ranges,
because the subset path's sizes will often be non-multiples too.

## Plan

1. **Index** (`source/jp2.rs`). From the first block, walk the JP2 boxes to `jp2c` (handling 64-bit
   `XLBox` sizes) and parse SIZ, COD and TLM.
   - Cumulative TLM lengths from the first `SOT` give each tile-part's offset. Map each to
     (tile, resolution) by `TPsot`, and ignore empty parts.
   - **No TLM**: if the file is tiled, walk the `SOT` chain with range reads, one per hop, using `Psot`
     and skipping a stray SOD. Batch the reads 64 KB at a time where parts are small. Cache the index
     with the source.
   - **Untiled, or a small file** (under ~4 MB, where round trips cost more than bytes): whole file, as today.
2. **Plan a request**: the smallest tile rectangle that covers the region, × tile-parts up to the
   needed resolution.
   - Coalesce adjacent ranges, then `Store::ensure_range` each and return `Error::NeedData`. That is
     the same protocol as TIFF, and the store is format-agnostic.
   - In Kakadu-style files, a tile row's parts for one resolution are adjacent, so they become one range.
3. **Synthesize a sub-codestream**, as in spike 2, and port `scripts/jp2/subset.py` to Rust:
   - Rewrite SIZ to the tile-aligned sub-grid and renumber `Isot`.
   - Set `TNsot` to the kept count, drop TLM, and append EOC.
   - Decode with `target_resolution` (rounded up) and render through `Raster`, offset by the sub-grid origin.
4. **Decode budget**: one full-resolution 4096² tile is 16.7 MP, under the 40 MP default. Deep zoom on
   large JP2s stops needing the server.
5. **SW**: `supportsRanges("jp2")` returns true once the index exists; otherwise keep `fetchWhole`.
   Report the path taken (ranged / whole) in `IIIFWasm.stats()`.
6. **Fixtures and tests**:
   - `scripts/make-jp2-fixtures.sh` builds the two fixtures in `web/examples/fixtures/`: OpenJPEG
     with TLM, and libvips with no index.
   - Unit-test the index against both, plus a synthetic file with Kakadu's empty `Psot = 12` parts.
   - Use the harness's `--ranged` mode to assert bytes and round trips per request.
   - [`examples/jp2.html`](https://davidschober.github.io/iiif-sw/examples/jp2.html) runs the same
     budgets live: thumbnail ≤ 10%, one full-res tile ≤ 10%, 2×2 tiles ≤ 25%, quarter-size ≤ 50%.

## Risks / open questions

- **More real files**: only one archive.org JP2 has been inspected. Check a handful from different
  institutions (Kakadu settings vary: `ORGtparts`, `ORGgen_tlm`, `ORGgen_plt`).
- **Memory in WASM**: the 2048² full-res Kakadu region used 840 MB natively, with hayro decoding the
  2-tile sub-image. Measure in the browser, and prefer one-tile decodes stitched together if needed.
- **Finer than tiles**: the Kakadu file's PLT markers (one per tile-part) would allow precinct-level
  ranges inside a tile. Not needed for a first version, since tiles are already a 20–100× cut.
- **Hosts**: Range requests through GitHub Pages hide `Content-Range`; the worker already takes the
  size from `Content-Length` instead (since 0.1.1).
- **Publishing**: absolutezero could publish JP2 sources once this lands. At 20:1, OpenJPEG output for
  the docks photo is about the same size as the pyramidal JPEG TIFF (0.91 vs 0.85 MB), so the gain is
  mostly for collections that already store JP2s.

## Implementation

Code: `crates/iiif-wasm/src/source/j2k.rs` (index, one-tile codestream), `source/jp2.rs` (`Jp2Tiled`, and
`Jp2Source`, the whole-image fallback), `store.rs` (byte ranges), `web/sw.js`. Tests:
`crates/iiif-wasm/tests/jp2.rs` and the `j2k` unit tests.

How it differs from the plan above:

- **Byte ranges, not blocks.** The docks fixture's tile-parts are 1–15 KB, so 256 KB blocks would fetch most
  of the file for any request. The store now holds arbitrary non-overlapping extents. A JP2 asks for exact
  `[start, end)` ranges (`Outcome.ranges`, answered with `addRange()`), merged when under 2 KB apart. TIFF
  now asks the same way: exact ranges for tiles, and the rest of an aligned 256 KB window when a header read
  misses (blocks were removed in the simplification refactor).
- **A 32 KB first read** for every source (was one 256 KB block). It identifies the file and usually holds the
  whole JP2 main header. A header that runs past it (Kakadu's TLM for 6,120 parts is 37 KB) costs one more
  round trip, read 64 KB ahead. TIFF asks for whatever header bytes it still needs.
- **One tile per decode.** Instead of one sub-codestream for a rectangle of tiles, every JP2 tile is decoded on
  its own (SIZ rewritten to that tile), cached (128 MB of decoded tiles per source), and stitched into the
  region. Memory is bounded by one tile, and neighbouring requests reuse decodes. Stitching is exact, because
  tile edges at reduction `r` land on `ceil(x / 2^r)` on both sides.
- **Whole files are tiled too.** `fromBytes()` indexes a JP2 from TLM or by walking the SOT chain, so
  downloaded JP2s also decode tile by tile, and deep zoom on them no longer needs the server. Codestreams the
  index rejects (PPM, subsampled components, broken TLM) use the old whole-image decode.
- **No TLM over the network → `whole`.** Walking SOT headers with range reads (one round trip per hop) is not
  implemented. `open()` returns the new `whole` status, and the worker downloads the rest of the file after
  its first read. The first bytes are no longer fetched twice (the old 129%).
- **Resolution tile-parts are detected, not assumed**: RLCP or RPCL, no POC, no palette, and every tile has
  exactly `levels + 1` non-empty parts. Otherwise all of a tile's parts are fetched (still a tile-level cut).
- **Level choice uses rounded-up sizes.** A 188 px thumbnail of a 3000 px image is level 4 (⌈3000/16⌉ = 188),
  not level 3. That halves the thumbnail's bytes.
- **Rounding bug**: fixed in `Raster` (a level pixel `i` covers source pixels `[i·2^r, (i+1)·2^r)`), which also
  corrects odd-sized mip levels of ordinary rasters. hayro must still be asked for `width >> r`, because it
  picks the level with an integer `log2(W / target)`, and asking for ⌈W/2^r⌉ makes it skip one level fewer.
- Alpha is known after the first tile decode (hayro can't parse a codestream with no tile-parts), so
  `render()` reads `has_alpha()` after rendering.

Measured (docks-tlm.jp2, 889 KB, 24 tiles; same numbers natively and in Chrome):

| Request | Fetched | Share | Budget | Round trips after the first read |
| :--- | ---: | ---: | ---: | ---: |
| Thumbnail, `full/188,` | 71 KB | 8.0% | 10% | 1 (24 ranges, in parallel) |
| One tile, full resolution | 70 KB | 7.9% | 10% | 1 |
| 2×2 tiles, full resolution | 185 KB | 20.8% | 25% | 1 |
| Quarter size, `full/750,` | 375 KB | 42.2% | 50% | 1 |

Full-resolution tiles are byte-identical to a full-image hayro decode, on both fixtures, including partial
edge tiles. Ranged output is byte-identical to in-memory output.

Follow-ups:

- SOT walk over the network for large tiled files without TLM, batched where tile-parts are small.
- Precinct-level ranges from PLT (Kakadu files have them) for very large tiles.
- Check more real files (only one archive.org Kakadu file has been inspected), and measure WASM memory on
  4096² tiles in the browser.
