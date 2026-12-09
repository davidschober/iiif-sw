# Source image service (`ImageSource1`)

An IIIF Image API `info.json` can advertise the file its pixels come from, so a
client (the iiif-wasm Service Worker) can render tiles itself. It is a non-IIIF
entry in the image service's `service` list:


```json
{
  "@context": "http://iiif.io/api/image/3/context.json",
  "id": "https://example.org/iiif/images/ledger",
  "type": "ImageService3",
  "profile": "level0",
  "width": 6000,
  "height": 4000,
  "service": [
    {
      "id": "https://example.org/iiif/images/ledger/source.tif",
      "type": "ImageSource1",
      "profile": "https://github.com/davidschober/iiif-sw/blob/main/docs/source-service.md",
      "format": "image/tiff",
      "width": 6000,
      "height": 4000,
      "label": { "en": ["Source image for client-side rendering"] }
    }
  ]
}
```

This page is the `profile` URI: it identifies the pattern, and a client matches
on it.

## Properties

| Property | | Meaning |
| --- | --- | --- |
| `id` | required | Absolute URL of the file. |
| `type` | required | `ImageSource1`. |
| `profile` | required | This page's URL (above). |
| `format` | required | Media type of the file: `image/tiff` (pyramidal TIFF, read with HTTP Range requests) is the main case; `image/jp2`, `image/jpeg`, `image/png`, `image/webp` are downloaded whole. |
| `width`, `height` | recommended | Full-resolution pixel size of the file. Must equal the image service's `width`/`height`. |
| `label` | optional | Language map, for humans. |

In Image API 2 `info.json` the same object goes in `service`, using `@id` and
`@type` if the rest of the document does.

## What the publisher promises

- The file **is** the image the service describes: same pixels, same
  orientation, at full resolution (`width` × `height`). A client may answer any
  request on this service by rendering from it.
- The file is readable by the pages that should use it: CORS
  (`Access-Control-Allow-Origin`) when it's on another origin, and HTTP Range
  support for TIFF.
- Advertising it is opt-in. Don't advertise files that are behind IIIF Auth or
  otherwise access-controlled; the client must never route around access
  control.

## What the client does (iiif-wasm)

1. Finds the first `service` entry whose `profile` is this URL.
2. Opens the file and checks its pixel size against `width`/`height` (or the
   image service's own size). If they don't match, it doesn't use the file and
   requests go to the server.
3. Otherwise renders tiles from it, and for static level 0 services upgrades the
   `info.json` it hands to pages it controls (tile grid, level 2 features).

Unknown services are ignored by other IIIF clients, so this entry changes
nothing for viewers that don't load the worker.

## Why `service` and not `seeAlso`

Image API 3 allows three linking properties in `info.json`: `partOf`,
`seeAlso` and `service`. `seeAlso` is for machine-readable descriptions *about*
the resource (XML, RDF), usually typed `Dataset` ("not intended to be rendered
to humans"). A copy of the image itself isn't that. `service` is the hook for
things a client can use to gain functionality, and an entry with its own
`type` and `profile` can be recognised exactly instead of guessed from a
`format`.

## Compatibility

Client 0.1.x found sources through a `seeAlso` entry with an image `format`.
Since 0.2.0 only this service is read, and publishers (absolutezero, the
rust-iiif server) emit only this service. A client and data from different
sides of that change don't break anything: the worker finds no source and
leaves the service alone, so viewers show the published previews (or the
server's tiles) without client-side rendering. Upgrade, or roll back, a site's
client and data together.

The profile URI moved with the spec: until 0.2.2 it was
`https://github.com/davidschober/rust-iiif/blob/main/docs/source-service.md`.
Clients from 0.2.3 accept both URIs, and publishers emit the new one. Clients up
to 0.2.2 know only the old URI, so give a site a 0.2.3+ client before (or together
with) data that uses the new one; otherwise it shows previews only.
