# iiif-sw

Client-side IIIF Image API rendering in a Service Worker. Add one script tag to a page, and
`<img>` tags or any viewer (Mirador, Clover, Universal Viewer, OpenSeadragon) get their tiles
rendered **in the browser** by a Rust → WebAssembly build of the IIIF image pipeline, reading
byte ranges straight from the source file.

The same worker can also answer **IIIF Content Search** (1.0 and 2.0) for each manifest a page
shows, from the manifest's own text (annotations, ALTO, hOCR, WebVTT), indexed in the browser the
first time someone searches it. No search server needed ([details](#content-search)).

**Demos:** https://davidschober.github.io/iiif-sw/ (plain [`<img>` tags](https://davidschober.github.io/iiif-sw/examples/img.html), Mirador, Clover, Universal Viewer, a
[Canopy site](https://davidschober.github.io/canopy-nara/), a page with no IIIF server at all, and a
[JPEG 2000 bytes-per-request check](https://davidschober.github.io/iiif-sw/examples/jp2.html), and
[content search](https://davidschober.github.io/iiif-sw/examples/search.html) in Mirador, UV and Clover).

## In short

1. **Advertise the source** in each image's `info.json` with one `service` entry
   ([spec](docs/source-service.md)):
   ```json
   "service": [{
     "id": "https://example.org/masters/ledger.tif",
     "type": "ImageSource1",
     "profile": "https://github.com/davidschober/iiif-sw/blob/main/docs/source-service.md",
     "format": "image/tiff", "width": 6000, "height": 4000
   }]
   ```
2. **Load the worker** on your pages: `<script src="/iiif-wasm/register.js"></script>`, with a
   [release](#releases) installed at `/iiif-wasm/`.

Where it fits:

- **Static hosting, no IIIF server:** level 0 previews plus a source TIFF (e.g. GitHub Pages, via
  [absolutezero](https://github.com/davidschober/absolutezero)); the worker gives viewers full deep zoom.
- **In front of an existing IIIF server:** add the same entry to its `info.json`. Pages that load the worker
  render their own tiles, so the server only hands out byte ranges of the source, while everything else
  (other formats, PDFs, viewers without the worker) still goes to the server.
- **No `info.json` at all:** map an image-service prefix to source files with `data-static`.

This idea was originally Justin Coyne's. He used client-side processing in a viewer; this
experiment offloads it to the client for any viewer, through a script in the page's head.

## How it works

```
[ <img> / Mirador / Clover / UV ]
      │ GET {image service}/{region}/{size}/{rotation}/{quality}.{format}
      ▼
[ Service Worker  web/sw.js ] ── Cache API: rendered tiles + source byte ranges
      │ GET {source URL}   (HTTP Range requests for TIFF and indexed JPEG 2000, whole file otherwise)
      ▼
[ iiif_wasm  crates/iiif-wasm ] parse → plan → decode → region/size → rotate → quality → encode
      │
      ▼ synthesized 200 response (CORS headers), or pass the request through unchanged
```

What runs in the browser:

| Source | Client-side | Passed through to the server |
| :--- | :--- | :--- |
| Pyramidal/tiled TIFF | Reads only the IFDs and the tiles a request needs (Range requests), from the nearest pyramid level | planar config, unusual colour models |
| JPEG / PNG / WebP / GIF / BMP | Whole file once, mip levels built on demand | images over the pixel budget (40 MP default) |
| JPEG 2000 | Pure-Rust decode (`hayro-jpeg2000`), one JP2 tile at a time, at the smallest wavelet resolution that satisfies the request. With a TLM index, only the needed tiles' tile-parts are fetched, in byte ranges; without one, the file is downloaded once ([details](docs/jp2-range-requests.md)). Codestreams that can't be indexed (PPM headers, subsampled components) are decoded as one image | decodes that would exceed the pixel budget |
| PDF pages, `.pdf` output | none | always |

Fallback is per request, so registering the worker never makes a page worse. Add
`?iiif-wasm=off` to any image URL to skip the worker.

## Used by

- [absolutezero](https://github.com/davidschober/absolutezero): GitHub Pages template that publishes
  a folder of images as a static IIIF level 0 service; `tiles: browser` uses this client.
- Canopy sites over those collections, e.g. [canopy-absolute-zero](https://github.com/davidschober/canopy-absolute-zero).
- [rust-iiif](https://github.com/davidschober/rust-iiif): a IIIF Image API server that advertises its
  masters for this client and shares `crates/iiif-core` with it.

[docs/client-releases.md](docs/client-releases.md) lists every site, where it pins the client, and how to ship.

## Adding it to a page

A Service Worker must be same-origin with the page, so the site hosts the client files (or a
two-line shim) itself. Sites normally install a pinned release tarball (below) at `/iiif-wasm/`:

```html
<script src="/iiif-wasm/register.js" data-badge></script>
<script>IIIFWasm.ready.then(() => startYourViewer());</script>
```

If the client is served from somewhere else (another origin, a CDN), host a shim at the site root
and point `register.js` at it:

```js
// https://www.example.org/iiif-sw.js
self.IIIF_WASM_BASE = 'https://cdn.example.org/iiif-wasm/';
importScripts(self.IIIF_WASM_BASE + 'sw.js');
```
```html
<script src="https://cdn.example.org/iiif-wasm/register.js" data-sw="/iiif-sw.js" data-badge></script>
```

`register.js` options:

| Attribute | Meaning |
| :--- | :--- |
| `data-template="<prefix>\|<source template with {id}>"` | map image services to source files (space-separate several) |
| `data-static="<prefix>\|<source template>"` | same, with no IIIF server behind the prefix |
| `data-service="<prefix>\|<source prefix>"` | shorthand for `data-template="<prefix>\|<source prefix>{id}"` |
| `data-sw="/iiif-sw.js"` | same-origin worker (shim) URL when the script comes from another origin |
| `data-no-discover` | don't look for a source image service in `info.json` |
| `data-reload` | reload once on a first visit, so the worker controls the page |
| `data-search="all\|client\|off"` | content search: answer every advertised search service (default), only client-side ones, or none ([below](#content-search)) |
| `data-tiles="off"` | no tile rendering (search only; the image WASM isn't downloaded) |
| `data-max-pixels`, `data-scope`, `data-debug`, `data-badge` | pixel budget, worker scope, logging, live status panel |

Templates are sent to the worker at runtime (and persisted), so pages with different templates
share one worker. `window.IIIFWasm` exposes `ready`, `configure(templates)`, `stats()` (version,
how each service resolved, recent fallbacks with reasons), `setEnabled(bool)`, `clearCache()`,
`onTile(fn)` and `serverUrl(url)`.

## Where the source comes from

For each image service the worker looks for the raw file, in this order:

1. **Template**: a configured mapping from an image-service prefix to a source URL, e.g.
   `https://iiif.example.org/iiif/3/` → `https://bucket.s3.amazonaws.com/{id}`.
2. **Discovery**: a source image service in the service's `info.json`
   ([docs/source-service.md](docs/source-service.md)):
   ```json
   "service": [{
     "id": "https://iiif.example.org/source/x.tif",
     "type": "ImageSource1",
     "profile": "https://github.com/davidschober/iiif-sw/blob/main/docs/source-service.md",
     "format": "image/tiff", "width": 6000, "height": 4000
   }]
   ```
   Any IIIF publisher can opt in this way. Without it the publisher hasn't offered the master,
   and the worker leaves that service alone. A file whose pixel size doesn't match `info.json`
   is not used.
3. **Nothing found**: requests go through unchanged.

**Static level 0 hosts.** If a service is level 0 or untiled (e.g. a GitHub Pages site that
publishes only previews plus a source TIFF), the worker upgrades the `info.json` it hands to pages
it controls, adding a tile grid and level 2 features, so viewers deep-zoom through the worker. It
only does this after the source opens, so a viewer is never promised tiles that would 404. The
published file is untouched. Disable with `upgradeInfo=0` on the worker URL.

A **static** template (`data-static`) declares that nothing serves IIIF behind the prefix: the
worker also synthesises `info.json`, with nothing to fall back to. The source host needs `Range`
support and CORS.

## Content search

The worker answers [IIIF Content Search](https://iiif.io/api/search/2.0/) 1.0 and 2.0, and
autocomplete, per manifest ([docs/search-service.md](docs/search-service.md)). It sees the manifests
a page fetches, and the first time one is searched it fetches the manifest's text, indexes it in a
small separate WASM bundle (~210 KB gzipped), and caches it. Later searches take a few
milliseconds.

- **No search server:** advertise a service with the iiif-sw search profile. Only the worker
  answers it:
  ```json
  "service": [{
    "id": "https://example.org/iiif/book1/search",
    "type": "SearchService2",
    "profile": "https://github.com/davidschober/iiif-sw/blob/main/docs/search-service.md"
  }]
  ```
- **Existing search server** (e.g. glamscribe.com): nothing to change. By default the worker
  answers its `SearchService1`/`SearchService2` from the manifest's text too, falling back to the
  server on any failure. `data-search="client"` keeps your server answering; `data-search="off"`
  turns search off entirely.

For each canvas, the text comes from the first of: annotations with a `TextualBody` (inline or
referenced, any motivation), ALTO, hOCR, a plain-text `rendering`. WebVTT captions and
labels/metadata are always added. Queries ignore case and accents, match word starts
(`corresp` finds "correspondence") and `"quoted phrases"`, and need every term on the canvas.
Hits use ALTO/hOCR word boxes when there are any.

## Releases

Sites pin a released tarball instead of building Rust. Tag `vX.Y.Z` and
`.github/workflows/release.yml` publishes `iiif-sw-X.Y.Z.tar.gz` (unpacking to `iiif-wasm/` with
`sw.js`, `sw-lib.js`, `register.js`, `pkg/` with both WASM bundles, `VERSION`) and its SHA-256 as a GitHub Release. Releases up to
0.2.0 were made from rust-iiif and stay there. See [docs/client-releases.md](docs/client-releases.md).

## Building

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130   # must match crates/iiif-wasm/Cargo.toml
cargo test --workspace
./scripts/build-wasm.sh                            # -> web/pkg/ (renderer + search bundles)
./scripts/package-client.sh 0.2.1-dev              # -> dist/iiif-sw-0.2.1-dev.tar.gz

cd web && python3 -m http.server 8765              # demo site at http://localhost:8765/
```

Native harnesses run the same code without a browser: the renderer (including a simulated
Range mode), and search over a local manifest:

```bash
cargo run -p iiif-wasm --example render --release -- sample.tif 0,0,1024,1024/512,/0/default.jpg out.jpg --ranged
cargo run -p iiif-search --example search -- manifest.json '"by the post"'
```

## Layout

- `crates/iiif-core`: IIIF Image API 3 URL parsing, region/size planning, `info.json` types. Shared
  with servers (rust-iiif depends on it by git tag) so client and server output agree.
- `crates/iiif-wasm`: the renderer (`image`, `tiff`, `hayro-jpeg2000`, `wasm-bindgen`).
- `crates/iiif-search`: content search: text extraction (manifests, annotations, ALTO, hOCR, WebVTT),
  matching and Search 1.0/2.0 responses. Pure Rust; its `wasm` feature builds the search bundle.
- `web/sw.js`, `web/register.js`: the Service Worker and the page-side loader. `web/sw-lib.js` holds
  the worker's pure helpers (URL parsing, templates, discovery, search routing), tested by `node --test 'web/test/*.test.js'`.
- `web/index.html`, `web/examples/`: the demo site (overview, plain `<img>` tags, Mirador, Clover, UV, no-server, content search), published to
  GitHub Pages by `.github/workflows/pages.yml`. The viewers load the absolutezero-nara collection.
- `docs/`: the source image service and search service specs, the release runbook, the npm plan, ranged JPEG 2000.

## License

MIT, see [LICENSE](LICENSE).
