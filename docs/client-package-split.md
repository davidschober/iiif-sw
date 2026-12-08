# Plan: split the client-side renderer into its own package

Status: **in progress** (2026-12-07). Steps 1–3 are done in this repo; step 4, the actual split, is not.

## Why

The browser half (`crates/iiif-core`, `crates/iiif-wasm`, `web/sw.js`, `web/register.js`) is more general
than this server: it can sit in front of **any** IIIF Image API service, or none, as long as it can find
the raw source bytes. Distributing it as its own npm/CDN package also fits the browser rule that a Service
Worker must be same-origin with the page: each website hosts a two-line shim and loads the rest from a CDN.

## Done in this repo

1. **Pluggable source resolution** in `web/sw.js`, per image service:
   template → discovery in `info.json` (source image service, then `seeAlso`) → pass through to the server. A static template
   (`data-static`) means there is no IIIF server: the worker synthesises `info.json` and has no fallback.
   Templates can arrive at runtime (`postMessage` `configure`, persisted) so the worker URL stays stable.
2. **This server advertises its master** in `info.json` when `[wasm] serve_source = true`: as a source
   image service (`ImageSource1`, [source-service.md](source-service.md), client 0.2+) and as `seeAlso`
   (`type: Dataset`, client 0.1.x). This is the opt-in convention other IIIF servers can adopt.
3. **Proven without a IIIF server**: `web/examples/static.html` against a plain static Range+CORS host on
   another origin (OpenSeadragon + `<img>`; 50 tiles, 0 errors). Also tested: the cross-origin shim
   (`data-sw` + `self.IIIF_WASM_BASE`) from a page on another origin.

## Step 4: the split (to do)

| New repo / npm package (e.g. `iiif-wasm`) | This repo (reference server) |
| :--- | :--- |
| `crates/iiif-core` (also published to crates.io) | depends on `iiif-core` (crates.io or git) for output parity |
| `crates/iiif-wasm`, `sw.js`, `register.js`, built `pkg/` | `/source` + Range, `seeAlso` in `info.json` |
| viewer examples against static/public manifests and a static bucket | manifests, caching, PDF, server-side fallback rendering |

Checklist:
- Move the crates and `web/` (minus server-specific examples) with history (`git filter-repo`).
- npm package layout: `sw.js`, `register.js`, `pkg/`; publish to npm so jsDelivr/unpkg serve it with CORS.
  Version the cache names with the package version.
- The examples currently depend on this server's `/manifest` route. Generate manifests client-side or ship static ones.
- CI there: wasm build, a headless browser test of the static example, size budget for the `.wasm`.
- Here: depend on the published `iiif-core`; keep serving `/iiif-wasm/` from a pinned package copy (or drop it).

## Open questions / risks

- Many institutions store JPEG 2000, so ranged JP2 (`docs/jp2-range-requests.md`) becomes central.
- IIIF Auth: the client must never route around access control. Advertising the source is opt-in, which keeps the publisher in
  control; credentialed sources would need `credentials: 'include'` and non-wildcard CORS.
- Egress moves to whoever hosts the masters; whole-file formats are costly for bots and fresh profiles.
- Should the source image service (`ImageSource1`) be registered as a IIIF community extension? Its
  profile URI points into this repo and will need a stable home when the client moves out.
- When can publishers stop emitting `seeAlso`? Once no site pins client 0.1.x.
