# Client-side content search

The iiif-sw Service Worker can answer [IIIF Content Search](https://iiif.io/api/search/2.0/) 1.0 and 2.0
(and autocomplete) for a Presentation 3 manifest. It does this **in the browser**, from the
manifest's own text, so no search server is needed. Viewers that support content search
(tested with Mirador 4, Universal Viewer 4, Clover 4) query it with ordinary HTTP requests.

This page is also the `profile` URI of a search service that only the worker answers.

## For publishers

### Client-only: no search server

Add one `service` entry to the manifest. Its `id` can be any URL; nothing needs to be served there.

```json
"service": [
  {
    "id": "https://example.org/iiif/book1/search",
    "type": "SearchService2",
    "profile": "https://github.com/davidschober/iiif-sw/blob/main/docs/search-service.md",
    "service": [{ "id": "https://example.org/iiif/book1/autocomplete", "type": "AutoCompleteService2" }]
  }
]
```

Then load the worker on the pages that show the manifest (see the README):

```html
<script src="/iiif-wasm/register.js"></script>
```

The worker matches services on this page's URL in `profile`. The nested autocomplete service is
optional.

**Without the worker** (another site's viewer, or a browser without Service Workers), the `id` is
just a URL, and a search against it fails like any unreachable service. If that matters, also
run a server and advertise it as an ordinary search service: in the default mode the worker
answers that one too (below).

### Offload: you already have a search server

You don't need to change anything. In its default mode the worker also answers ordinary
`SearchService1` / `SearchService2` services (glamscribe.com's, for example) from the
manifest's text. It falls back to your server if that fails, or if it finds no text of the book
itself (only the label and metadata): your server may index text the manifest doesn't link to,
or that the page can't fetch (no CORS). Sites that want your server to keep answering set
`data-search="client"` (below). Locally answered results can differ a little from your server's:
there's no stemming, for example.

## What gets searched

The text a manifest has or links to. For each canvas, the first source available wins:

1. **Annotations** with a `TextualBody`, in any motivation (`supplementing`, `commenting`,
   `tagging`...), inline in the canvas's `annotations` or in AnnotationPages it references.
   Bodies can be `text/plain` or `text/html`, inside a `Choice` or an array. Hits target the
   annotation's target (e.g. `canvas#xywh=…`).
2. **ALTO** (any version), then **hOCR**, from the canvas `seeAlso` (matched by `format` or
   `profile`). One entry per line; hits target the matched **words' box** when the file has word
   coordinates, scaled from the page size to the canvas size.
3. **Plain text**: a `text/plain` canvas `rendering`. Hits target the whole canvas.

These are always added, too:

- **WebVTT** captions (an annotation body with `format: text/vtt`): hits target `canvas#t=start,end`.
- **Labels, summaries and metadata values** of the manifest (as hits on the first canvas) and of
  each canvas.

ALTO, hOCR and plain text are only fetched for canvases that have no annotations, so a manifest
with inline annotations (like glamscribe.com's) needs nothing beyond itself. Presentation 2
manifests aren't indexed.

Linked documents must be readable from the page: same origin, or CORS (`Access-Control-Allow-Origin`).

## Queries

- Case- and accent-insensitive: `cafe` finds "Café".
- Words match at their start: `corresp` finds "correspondence".
- `"Quoted phrases"` match whole words in sequence, across line breaks.
- A word broken at a line end (`ele-` / `phants`, also `¬` or a soft hyphen, or ALTO's `<HYP>`)
  is one word when the next part starts in lowercase, both inside a text and between two
  consecutive lines (annotations) of a canvas; the hit covers both pieces. `Anglo-` / `Saxon`
  stays two words. There's no stemming: `elephant` finds "elephants" by its start, not the reverse.
- Every term must appear somewhere on the canvas; each occurrence is a hit.
- `motivation`, `date`, `user` (and 1.0's `uri`) aren't supported. They're listed in `ignored`.
- Results are paged 500 at a time (`page=N`). Hit ids are `{annotation or line id}/match/{offset}`.
- Autocomplete suggests up to 20 words starting with the last term, most frequent first; `min`
  sets the minimum count.

## What the worker does

1. It passes the page's `fetch()`/XHR GET requests through (unchanged) and reads JSON responses.
   For each Presentation 3 manifest it records the search and autocomplete URLs the manifest
   advertises. That record is kept in the Cache API, so it survives worker restarts.
2. On the **first search** of a manifest it downloads the search WASM (~210 KB gzipped), fetches
   the manifest and the documents above (16 at a time, at most 3000), and extracts the text. It
   keeps the result in memory (4 manifests) and in the Cache API, keyed by the manifest's
   SHA-256, so the work is redone only when the manifest changes. Offline, the last cached text is
   used.
3. **Every search** after that is answered from memory: a few milliseconds even for hundreds of
   pages.

How long the first search takes depends on where the text is. Text inline in the manifest
(glamscribe) indexes in well under a second, even for 600 pages. Text in one document per page
means one request per page: about 10 seconds for a 600-page book, after which the index is cached.

A request the worker doesn't recognise goes to the network unchanged.

## Turning it off

`register.js` attributes (or the same names in the worker URL):

| Setting | Behaviour |
| :--- | :--- |
| `data-search="all"` (default) | Answers services with this profile, and other advertised search services, which fall back to their server on any failure or when no page text is found |
| `data-search="client"` | Answers only services with this profile; search servers are left alone |
| `data-search="off"` | No search: the worker doesn't touch `fetch()`/XHR requests at all |
| `data-tiles="off"` | Search only: no tile rendering, and the image WASM isn't downloaded |

Also:

- `IIIFWasm.setEnabled(false)` (the badge's Disable button) sends services that have a server to
  that server. Services with this profile are still answered, since nothing else can answer them.
- `?iiif-wasm=off` on a search URL bypasses the worker for that request.
- `IIIFWasm.stats().search` lists the services the worker knows and the indexes in memory.
  `recentFallbacks` lists searches that went to a server, and why.

## Compatibility

The profile URI is this page's URL on `main`. Releases before 0.4.0 don't know it, and leave
search requests alone.

## Future work

- **Answer from a partial index.** On a book with one text document per page, the first search
  waits until every page is fetched (about 10 s for 600 pages). The worker could instead answer
  as soon as some pages are indexed, keep fetching in the background, and answer later searches
  from the growing index, reporting partial results in the meantime. Not done yet because it adds
  state (which pages are in, which searches saw a partial index) and the full wait happens only
  once per book.
