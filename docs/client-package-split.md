# The client as its own package

Status: **split done** (2026-12-09). The client moved out of
[rust-iiif](https://github.com/davidschober/rust-iiif) into this repo, with its history
(`git filter-repo`). npm publishing is the remaining step.

## Why

The browser half (`crates/iiif-core`, `crates/iiif-wasm`, `web/sw.js`, `web/register.js`) is more general
than any one server: it can sit in front of **any** IIIF Image API service, or none, as long as it can find
the raw source bytes. Distributing it as its own package also fits the browser rule that a Service
Worker must be same-origin with the page: each website hosts a two-line shim and loads the rest.

## What lives where

| This repo (`iiif-sw`) | rust-iiif (reference server) |
| :--- | :--- |
| `crates/iiif-core`: Image API parsing, `info.json` types, the region/size plan | depends on `iiif-core` by git tag, for output parity |
| `crates/iiif-wasm`, `web/sw.js`, `web/register.js`, built `web/pkg/` | `/source` + Range, the source image service in `info.json` |
| `web/examples/`: server-free demo against static TIFFs | viewer examples using its `/manifest` route; serves a pinned client release |
| `docs/source-service.md` (the spec), release runbook, JP2 plan | a stub at the spec's original path, which is also its profile URI |

Decisions made in the split:

- The source-service **profile URI moved** to `https://github.com/davidschober/iiif-sw/blob/main/docs/source-service.md` in 0.2.3.
  Clients accept the old rust-iiif URI too, so data published before the move keeps working.
  The old path in rust-iiif holds a stub pointing here.
- Releases: tag `vX.Y.Z`, tarball `iiif-sw-X.Y.Z.tar.gz`. It still unpacks to `iiif-wasm/`,
  the directory sites serve it from. 0.1.0 – 0.2.0 stay on rust-iiif's releases.
- One version number for both crates and the release; the release workflow checks it.

## Next: npm (`@absolutezero/iiif-sw`)

- Create the npm org `absolutezero` (free for public packages) and publish with
  `npm publish --access public` (scoped packages default to private).
- `package.json` with `"files": ["sw.js", "register.js", "pkg/", "VERSION"]` laid out like the
  tarball, so `https://cdn.jsdelivr.net/npm/@absolutezero/iiif-sw@X.Y.Z/sw.js` works. CDNs send
  CORS headers, and `importScripts` from the shim (with `self.IIIF_WASM_BASE` set to the CDN
  directory) loads the rest.
- Publish from `release.yml` with npm **trusted publishing** (GitHub OIDC, no token stored)
  and provenance, after the GitHub Release step.
- Sites can then drop the tarball: the shim and the `register.js` tag point at a pinned CDN URL,
  optionally with Subresource Integrity on `register.js`.
- Versions are immutable on npm (unpublish only within 72 hours), which matches how the
  tarball pins already work.

## Open questions / risks

- Many institutions store JPEG 2000, so ranged JP2 ([jp2-range-requests.md](jp2-range-requests.md))
  becomes central.
- IIIF Auth: the client must never route around access control. Advertising the source is opt-in, which
  keeps the publisher in control; credentialed sources would need `credentials: 'include'` and non-wildcard CORS.
- Egress moves to whoever hosts the masters; whole-file formats are costly for bots and fresh profiles.
- Should the source image service (`ImageSource1`) be registered as a IIIF community extension?
- A headless-browser test in CI would replace the manual Chrome checks.
