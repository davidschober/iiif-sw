# Browser client: releases and the sites that use it

The browser client (`web/sw.js` with its helpers `web/sw-lib.js`, `web/register.js`, and the two WASM bundles
built from `crates/iiif-wasm` (tiles) and `crates/iiif-search` (content search)) is released from this repo,
[davidschober/iiif-sw](https://github.com/davidschober/iiif-sw). Other sites pin a release
and download it at build time, so they never need a Rust toolchain.

## Where it's used

| Site | Repo | How it uses the client | Pin |
| --- | --- | --- | --- |
| https://davidschober.github.io/absolutezero/ | [davidschober/absolutezero](https://github.com/davidschober/absolutezero) | `tiles: browser`: one pyramidal TIFF + previews per image; demos at `/demo/` (Mirador, Clover, UV, `<img>`) | `DEFAULT_PIN` in `src/iiif_pages/client.py` (or `iiif_wasm:` in `config.yml`) |
| https://davidschober.github.io/canopy-absolute-zero/ | [davidschober/canopy-absolute-zero](https://github.com/davidschober/canopy-absolute-zero) | Canopy site over the absolutezero collection; only change is the WASM shim | `iiifWasm` in `package.json` |
| https://davidschober.github.io/absolutezero-nara/ | [davidschober/absolutezero-nara](https://github.com/davidschober/absolutezero-nara) | Test collection: 15 NARA TIFFs from Wikimedia Commons | `iiif_wasm:` in `config.yml` |
| https://davidschober.github.io/canopy-nara/ | [davidschober/canopy-nara](https://github.com/davidschober/canopy-nara) | Test Canopy site over absolutezero-nara | `iiifWasm` in `package.json` |
| https://davidschober.github.io/iiif-sw/ | this repo | Server-free demo (`web/examples/`), built from `main` | none: always `main` |
| [rust-iiif](https://github.com/davidschober/rust-iiif) server | | Serves the client at `/iiif-wasm/` for its examples | `CLIENT_PIN` in `scripts/fetch-client.sh` |

Test new releases on the two `-nara` sites first.

How they connect: absolutezero publishes static level 0 `info.json` files that
advertise each image's TIFF as a source image service
([source-service.md](source-service.md)). Pages that load the client (absolutezero's
own pages, Canopy) get an upgraded `info.json` with a tile grid, and the worker
renders the tiles from the TIFF using HTTP Range requests. Everyone else sees
previews up to 1000 px.

Current release: **v0.4.0**, sha256
`38aed9c3b065dcc5055880d9fbcb58c01300426daa1034b755c492c879be70db`, url
`https://github.com/davidschober/iiif-sw/releases/download/v0.4.0/iiif-sw-0.4.0.tar.gz`.
All four sites above pin it. To roll back, pin **v0.3.0**: sha256
`f3c8df2c64e3585af0b69d5167fd45aa231c1830cc88c9d0f10437ff7fe10c4b`, url
`https://github.com/davidschober/iiif-sw/releases/download/v0.3.0/iiif-sw-0.3.0.tar.gz`.

**0.4.0** adds client-side content search ([search-service.md](search-service.md)). It's on by
default (`data-search="all"`): pages' `fetch()`/XHR requests pass through the worker, and
advertised search services are answered in the browser. Rolling back to 0.3.0 needs no data
change, unless a manifest advertises a client-only search service (the iiif-sw search profile):
0.3.0 leaves those alone, so their search stops working. Sites can keep 0.4.0 and set
`data-search="off"` to get 0.3.0's behaviour.

0.4.0's `register.js` also registers the worker with `updateViaCache: 'none'`, so update checks
fetch `sw.js` and the scripts it imports past the HTTP cache. Before, a new `sw.js` could start
with the previous release's `sw-lib.js` still cached (seen while testing: search failed until the
cache expired). The first 0.4.0 page load re-registers and fixes this for that visitor. The worker
also revalidates the `.wasm` files when it loads them, so new glue never runs an old cached WASM.

Rolling back past 0.2.3 means pinning 0.2.2
(`c3764c54454ec385a256e5749b7e3cb29dcbab1c0bb4600f23f6bf4c740693f5`, url
`https://github.com/davidschober/iiif-sw/releases/download/v0.2.2/iiif-sw-0.2.2.tar.gz`)
**together with** the data: 0.2.2 doesn't know the new profile URI that publishers emit
from 0.2.3 on ([source-service.md](source-service.md#compatibility)).

| Version | Released from | Tarball |
| --- | --- | --- |
| 0.2.1+ | this repo, tag `vX.Y.Z` | `iiif-sw-X.Y.Z.tar.gz` |
| 0.1.0 – 0.2.0 | [rust-iiif](https://github.com/davidschober/rust-iiif/releases), tag `client-vX.Y.Z` | `iiif-wasm-client-X.Y.Z.tar.gz` |

Older releases stay where they are, so any pin still resolves. 0.2.1 is 0.2.0
rebuilt from this repo (no behaviour change); 0.2.2 makes the upgraded
`info.json` sizes match the tile scale factors (portrait images showed as a strip in
Mirador and UV). 0.2.3 moves the profile URI to this repo and still accepts the old one. 0.2.0's sha256 is
`07073e1b2ef132abad502e09fed75b0320d2a60f34422f3643544fd63c455701`; 0.1.1's is
`de1722159f10d7dc93e3c5c48d4dacce82a313a16e435accf5fefc288d49993b` (0.1.x reads
`seeAlso`, so going back that far also means reverting absolutezero#3).

Both tarballs unpack to a single `iiif-wasm/` directory, the name sites install
the client under; it is kept for compatibility.

## Shipping a new version

1. Bump `version` in `crates/iiif-core/Cargo.toml`, `crates/iiif-search/Cargo.toml` and `crates/iiif-wasm/Cargo.toml`
   and merge to `main` (the release workflow refuses a tag that doesn't match).
2. Tag and push. `.github/workflows/release.yml` tests, builds and publishes
   `iiif-sw-X.Y.Z.tar.gz` plus its `.sha256` as a GitHub Release:
   ```bash
   git tag -a vX.Y.Z -m "iiif-sw X.Y.Z" && git push origin vX.Y.Z
   ```
3. Copy version, sha256 and url from the release notes into the pins (table above),
   the `-nara` test sites first.
4. absolutezero: open a PR; CI downloads and verifies the client. Merging
   deploys it. Canopy: PR or push to `main`, which deploys it.
5. rust-iiif: if the change touches `iiif-core`, bump its git `tag` in `Cargo.toml`.

A wrong sha256 fails the build on purpose; neither site runs an unverified client.

## Rolling back

Releases are never deleted or re-tagged: rolling back means pinning an older
one (with its `url`, if it was released from rust-iiif). A client only renders data in the format it reads (0.1.x: `seeAlso`;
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
scripts/package-client.sh 0.2.1-dev

# absolutezero: build and serve with it (serve honours Range requests, like Pages)
IIIF_WASM_CLIENT=~/Development/iiif-sw/dist/iiif-sw-0.2.1-dev.tar.gz uv run iiif-build serve

# Canopy
IIIF_WASM_CLIENT=~/Development/iiif-sw/dist/iiif-sw-0.2.1-dev.tar.gz npm run dev
```

## Checking it works

In the browser console on any page that loads the client:

```js
await IIIFWasm.stats()
// stats.wasm: tiles rendered in the browser; stats.server: passed through; stats.search: searches answered
// services: how each image service resolved (template / service / server)
// search: the mode, the search services the worker knows, and the indexes in memory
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

- Content search: answer the first search from a partial index while the rest of a book's text
  documents load ([search-service.md](search-service.md#future-work))
- Ranged JPEG 2000 streaming: [jp2-range-requests.md](jp2-range-requests.md)
- Publishing to npm (`@absolutezero/iiif-sw`): [client-package-split.md](client-package-split.md)
- Optional: detect source formats from file bytes instead of extensions; `rendering`
  (download) links in manifests
