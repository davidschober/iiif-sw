# Browser client: releases and the sites that use it

The browser client (`web/sw.js`, `web/register.js`, and the WASM bundle built
from `crates/iiif-wasm`) is released from this repo. Other sites pin a release
and download it at build time, so they never need a Rust toolchain.

## Where it's used

| Site | Repo | How it uses the client | Pin |
| --- | --- | --- | --- |
| https://davidschober.github.io/absolutezero/ | [davidschober/absolutezero](https://github.com/davidschober/absolutezero) | `tiles: browser`: one pyramidal TIFF + previews per image; demos at `/demo/` (Mirador, Clover, UV, `<img>`) | `DEFAULT_PIN` in `src/iiif_pages/client.py` (or `iiif_wasm:` in `config.yml`) |
| https://davidschober.github.io/canopy-absolute-zero/ | [davidschober/canopy-absolute-zero](https://github.com/davidschober/canopy-absolute-zero) | Canopy site over the absolutezero collection; only change is the WASM shim | `iiifWasm` in `package.json` |

How they connect: absolutezero publishes static level 0 `info.json` files that
advertise each image's TIFF as a source image service
([source-service.md](source-service.md)). Pages that load the client (absolutezero's
own pages, Canopy) get an upgraded `info.json` with a tile grid, and the worker
renders the tiles from the TIFF using HTTP Range requests. Everyone else sees
previews up to 1000 px.

Current release: **client-v0.2.0**, sha256
`07073e1b2ef132abad502e09fed75b0320d2a60f34422f3643544fd63c455701`.
Rolling back from it means re-pinning 0.1.1
(`de1722159f10d7dc93e3c5c48d4dacce82a313a16e435accf5fefc288d49993b`) together
with reverting absolutezero#3; see below.

## Shipping a new version

1. Merge the client changes to `main` here.
2. Tag and push. `.github/workflows/client-release.yml` builds the client and
   publishes `iiif-wasm-client-X.Y.Z.tar.gz` plus its `.sha256` as a GitHub Release:
   ```bash
   git tag -a client-vX.Y.Z -m "Browser client X.Y.Z" && git push origin client-vX.Y.Z
   ```
3. Copy the sha256 from the release notes into both pins (table above) and update
   the version.
4. absolutezero: push and open a PR; CI downloads and verifies the client. Merging
   deploys it. Canopy: push to `main`, which deploys it.

A wrong sha256 fails the build on purpose; neither site runs an unverified client.

## Rolling back

Releases are never deleted or re-tagged: rolling back means pinning an older
one. A client only renders data in the format it reads (0.1.x: `seeAlso`;
0.2+: the source image service, [source-service.md](source-service.md)). A
mismatch never breaks a page, it just means previews only (no deep zoom) for
the images involved, so roll a site's client and data back **together**.

| Rollback | How | Takes effect |
| --- | --- | --- |
| absolutezero (client + data) | PR reverting the merge of the PR that changed both (pin in `src/iiif_pages/client.py` and `info.json` output); the next build republishes both | after merge + deploy |
| Canopy client | PR reverting the pin commit in canopy-absolute-zero. Canopy renders whatever format absolutezero currently publishes, so its pin has to follow absolutezero's | after merge + deploy (~1 min) |
| rust-iiif server | revert the change and redeploy; clients on the other side of the change use the server's own tiles | on deploy |

For the 0.2.0 change: ship absolutezero (data + pin in one PR) first, then
Canopy's pin. Between the two deploys Canopy shows previews only.

Visitors pick up the rolled-back worker on their next normal page load:
browsers re-check Service Worker scripts (including the imported `sw.js`) on
navigation, and the worker activates immediately. Check with
`(await IIIFWasm.stats()).version` (0.1.x reports nothing). Emergency stop for one browser: `IIIFWasm.setEnabled(false)` in the console
(or `?iiif-wasm=off` on a single request).

Last resort for everyone (not yet exercised): removing the `register.js` tag is
**not** enough, because an installed worker keeps running. Replace the site's
`iiif-sw.js` shim with a worker that unregisters itself, and remove the tag:

```js
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (e) => e.waitUntil(self.registration.unregister()));
```

Pages then use the published previews only, like any viewer without the worker.

## Trying an unreleased client locally

```bash
# here: build + package into dist/
scripts/package-client.sh 0.1.0-dev

# absolutezero: build and serve with it (serve honours Range requests, like Pages)
IIIF_WASM_CLIENT=~/rust-iiif/dist/iiif-wasm-client-0.1.0-dev.tar.gz uv run iiif-build serve

# Canopy
IIIF_WASM_CLIENT=~/rust-iiif/dist/iiif-wasm-client-0.1.0-dev.tar.gz npm run dev
```

## Checking it works

In the browser console on any page that loads the client:

```js
await IIIFWasm.stats()
// stats.wasm: tiles rendered in the browser; stats.server: passed through
// services: how each image service resolved (template / service / server)
// recentFallbacks: the last few requests that went to the server, with reasons
```

Gotchas:

- A **hard reload** (Shift+Cmd+R) bypasses Service Workers, so you only see previews.
  Reload normally.
- On a **first visit** the worker isn't controlling the page yet. Pages that can wait
  use `IIIFWasm.ready`; Canopy uses `data-reload` (reloads once).
- After changing `sw.js`, reload twice or use DevTools → Application → Service Workers → Update.
- **Source files on another origin** (e.g. a Canopy site pointing at someone else's
  collection) need CORS (`Access-Control-Allow-Origin`) and Range support. GitHub
  Pages has both but doesn't expose `Content-Range`; since 0.1.1 the worker takes
  the file size from the HEAD `Content-Length` instead. 0.1.0 only worked
  same-origin (it fell back to previews with "missing Content-Range total").
- The worker must be **same-origin** with the page: other sites host the two-line
  `iiif-sw.js` shim and set `data-sw`. On GitHub Pages project sites the scope is the
  repo path, which `register.js` handles automatically.

## Open follow-ups

- Ranged JPEG 2000 streaming: [jp2-range-requests.md](jp2-range-requests.md)
- Moving the client into its own repo/npm package: [client-package-split.md](client-package-split.md)
- Server hardening: request size limits (`maxWidth`/`maxArea`), rate limiting, and
  optionally restricting `/source`
- Optional: detect source formats from file bytes instead of extensions; `rendering`
  (download) links in manifests
