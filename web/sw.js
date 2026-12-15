/*
 * IIIF client-side rendering Service Worker.
 *
 *   [ <img> / OpenSeadragon / Mirador / Clover / UV ]
 *        │ GET {image-service}/{region}/{size}/{rotation}/{quality}.{format}
 *        ▼
 *   [ this Service Worker ] ── Cache API: rendered tiles + source byte ranges
 *        │ GET {source URL}  (HTTP Range for TIFF and tiled JPEG 2000, whole file otherwise)
 *        ▼
 *   [ iiif_wasm (Rust → WebAssembly) ] decode → region → size → rotate → quality → encode
 *        │
 *        ▼ synthesized 200 response (CORS enabled)
 *
 * Works in front of ANY IIIF Image API server. For each image service the
 * worker needs the URL of the raw source file, found (in order) from:
 *   1. a template:  prefix "https://iiif.x.org/iiif/3/" -> "https://bucket.s3.amazonaws.com/{id}"
 *   2. discovery:   a source image service in the service's info.json
 *                   ({ "id": ".../source.tif", "type": "ImageSource1", "profile": SOURCE_PROFILES[0],
 *                      "format": "image/tiff", "width": W, "height": H }, see docs/source-service.md)
 *   3. nothing found: the request goes to the IIIF server untouched.
 * A discovered source whose pixel size doesn't match info.json is not used.
 * A template marked `static` needs no IIIF server at all: the worker also
 * answers info.json itself, and there is no server to fall back to.
 *
 * Anything the WASM module can't handle (PDF, unsupported formats, images over
 * the pixel budget, `?iiif-wasm=off`) goes to the server, so registering this
 * worker never makes a page worse.
 *
 * Configuration (all optional), merged in this order:
 *   self.IIIF_WASM_CONFIG = { templates: [{ prefix, source, static }], discover, maxPixels, ... }
 *                           (set by a one-line shim before importScripts, see README)
 *   query string of the worker URL:
 *     template=<prefix>|<source template with {id}>   (repeatable)
 *     static=<prefix>|<source template with {id}>     (repeatable; no IIIF server behind prefix)
 *     service=<prefix>|<source prefix>                (legacy: same as template=<prefix>|<source prefix>{id})
 *     discover=0          disable source image service discovery in info.json
 *     upgradeInfo=0       don't add tiles/level 2 features to level 0 info.json
 *     maxPixels=<n>       largest decode/output in pixels (default 40M)
 *     maxSourceMB=<n>     largest non-ranged source to download (default 200)
 *     tileCache=<n>       rendered tiles kept in the Cache API (default 3000)
 *     debug=1
 *   runtime: postMessage({ type: 'configure', templates: [...] }) from register.js
 *            (persisted, so it survives worker restarts)
 *
 * Content search: the worker also answers IIIF Content Search 1.0/2.0 (and
 * autocomplete) for a manifest, from text it indexes in the browser the first
 * time that manifest is searched (crates/iiif-search, docs/search-service.md).
 * It learns a manifest's search services by passing the page's fetch/XHR
 * requests through and reading the JSON responses that are Manifests.
 *     search=all     (default) services with this worker's search profile, and any
 *                    other search service (answered here, the server on failure)
 *     search=client  only services with this worker's search profile
 *     search=off     no search: requests other than tiles are never touched
 *     tiles=0        no tile rendering (the image WASM bundle is not loaded)
 *
 * When loaded through a shim on another origin, set `self.IIIF_WASM_BASE` to the
 * directory containing this file so the WASM bundles can be found.
 */

/* global wasm_bindgen, iiif_search, IIIFWasmLib */
'use strict';

const BASE = self.IIIF_WASM_BASE || new URL('.', self.location.href).href;
importScripts(new URL('sw-lib.js', BASE).href);
const {
  STATUS, parseIiifUrl, withTemplate, templateFor, sourceFromTemplate, discoverSource, sizeMismatch, upgradedInfo,
  readOutcome, flag, choice, number, routeKey, searchRoutes, searchRequest, canvasOrder, hasPageText,
} = IIIFWasmLib;

// Release version, stamped by scripts/package-client.sh (reported by IIIFWasm.stats()).
const CLIENT_VERSION = 'dev';
// Profile URIs that identify a source image service (docs/source-service.md):
// the current one, and the one used before 0.2.3 (when the spec lived in rust-iiif).
const SOURCE_PROFILES = [
  'https://github.com/davidschober/iiif-sw/blob/main/docs/source-service.md',
  'https://github.com/davidschober/rust-iiif/blob/main/docs/source-service.md',
];

// Profile URI of a search service answered only by this worker (docs/search-service.md).
const SEARCH_PROFILE = 'https://github.com/davidschober/iiif-sw/blob/main/docs/search-service.md';

const VERSION = 'v1';
const TILE_CACHE = `iiif-wasm-tiles-${VERSION}`;
const SOURCE_CACHE = `iiif-wasm-sources-${VERSION}`;
const META_CACHE = `iiif-wasm-meta-${VERSION}`;
const SEARCH_CACHE = `iiif-wasm-search-${VERSION}`; // extracted text per manifest
const INDEX_FORMAT = 2; // bump when crates/iiif-search extracts differently: cached indexes are rebuilt
const SETTINGS_KEY = new URL('__iiif-wasm/settings', self.registration.scope).href;
const ROUTES_KEY = new URL('__iiif-wasm/search-routes', self.registration.scope).href;

// Bytes read first from every source: enough to identify it and, usually, to
// parse a JPEG 2000 main header. Kept small: the JP2 tile-parts of a thumbnail
// are often only a few KB.
const FIRST_READ = 32 * 1024;
const MAX_ROUND_TRIPS = 64; // per render, before giving up
const MAX_OPEN_SOURCES = 6; // decoded sources kept open (LRU)
const MAX_RESOLVED_SERVICES = 500; // image service -> source verdicts kept
const MAX_RECENT_FALLBACKS = 20; // kept for IIIFWasm.stats()
const TRIM_EVERY = 100; // tile cache puts between size checks
const UPGRADED_TILE_SIZE = 512; // tile grid declared in an upgraded info.json
const TILE_MAX_AGE = 86400; // seconds, for rendered tiles
const MAX_SEARCH_ROUTES = 1000; // search/autocomplete URLs remembered, across manifests
const MAX_SEARCHERS = 4; // manifests' search indexes kept in memory (LRU)
const MAX_SEARCH_DOCS = 3000; // documents fetched to index one manifest
const SEARCH_FETCHES = 16; // documents fetched at once while indexing (16: ~2.5x faster than 6 on a 600-page book)
const MAX_PEEK_BYTES = 50 * 1024 * 1024; // larger JSON responses aren't read looking for manifests

const params = new URL(self.location.href).searchParams;
const OPTS = self.IIIF_WASM_CONFIG || {};
const CONFIG = {
  templates: [],
  discover: flag(params, OPTS, 'discover'),
  maxPixels: number(params, OPTS, 'maxPixels', 40_000_000),
  maxSourceBytes: number(params, OPTS, 'maxSourceMB', 200) * 1024 * 1024,
  tileCacheEntries: number(params, OPTS, 'tileCache', 3000),
  // Rewrite a level 0 / untiled info.json that advertises a source so viewers
  // deep-zoom through this worker (the published file stays as it is).
  upgradeInfo: flag(params, OPTS, 'upgradeInfo'),
  tiles: flag(params, OPTS, 'tiles'),
  search: choice(params, OPTS, 'search', ['all', 'client', 'off'], 'all'),
  debug: params.get('debug') === '1' || !!OPTS.debug,
};

const addTemplate = (t) => (CONFIG.templates = withTemplate(CONFIG.templates, t, self.location.origin));
const pair = (s) => s.split('|');
(OPTS.templates || []).forEach(addTemplate);
params.getAll('template').map(pair).forEach(([prefix, source]) => addTemplate({ prefix, source }));
params.getAll('static').map(pair).forEach(([prefix, source]) => addTemplate({ prefix, source, static: true }));
params.getAll('service').map(pair).forEach(([prefix, source]) => addTemplate({ prefix, source: `${source}{id}` }));

const log = (...a) => CONFIG.debug && console.log('[iiif-wasm]', ...a);

// ---------------------------------------------------------------------------
// WASM bootstrap
// ---------------------------------------------------------------------------

// Each bundle's glue is imported only if its feature is on (importScripts only
// works while the worker script first runs). The search WASM itself is fetched
// on the first search, not here.
if (CONFIG.tiles) importScripts(new URL('pkg/iiif_wasm.js', BASE).href);
if (CONFIG.search !== 'off') importScripts(new URL('pkg/iiif_search.js', BASE).href);

// The WASM files are revalidated (a 304 when unchanged), never taken from the HTTP cache unchecked:
// glue imported fresh with an old cached .wasm fails in confusing ways after an upgrade.
const wasmFile = (name) => new Request(new URL(`pkg/${name}`, BASE).href, { cache: 'no-cache' });

let wasm = null; // the wasm_bindgen namespace once initialised
let wasmBroken = !CONFIG.tiles;
const wasmReady = !CONFIG.tiles
  ? Promise.resolve()
  : wasm_bindgen({ module_or_path: wasmFile('iiif_wasm_bg.wasm') })
      .then(() => {
        wasm = wasm_bindgen;
        log('wasm ready');
      })
      .catch((e) => {
        wasmBroken = true;
        console.warn('[iiif-wasm] failed to initialise WebAssembly; passing requests through', e);
      });
const wasmUsable = () => !!wasm && !wasmBroken;

// ---------------------------------------------------------------------------
// State: settings, stats, and what is known about services and sources
// ---------------------------------------------------------------------------

let enabled = true;
let runtimeTemplates = [];
const saveSettings = async () =>
  (await caches.open(META_CACHE)).put(SETTINGS_KEY, new Response(JSON.stringify({ enabled, templates: runtimeTemplates })));
const settingsReady = caches
  .open(META_CACHE)
  .then((c) => c.match(SETTINGS_KEY))
  .then((r) => (r ? r.json() : null))
  .then((s) => {
    if (s && typeof s.enabled === 'boolean') enabled = s.enabled;
    if (s && Array.isArray(s.templates)) {
      runtimeTemplates = s.templates;
      s.templates.forEach(addTemplate);
    }
  })
  .catch(() => {});

const stats = { wasm: 0, cache: 0, server: 0, badRequest: 0, errors: 0, upgradedInfo: 0, sourceBytes: 0, rangeRequests: 0, renderMs: 0 };
const channel = 'BroadcastChannel' in self ? new BroadcastChannel('iiif-wasm') : null;

/** Count one request of `kind` and tell listening pages (IIIFWasm.onTile). */
function report(kind, url, extra = {}) {
  stats[kind] = (stats[kind] || 0) + 1;
  if (channel) channel.postMessage({ type: 'tile', kind, url, stats: { ...stats }, ...extra });
}

const serviceCache = new Map(); // image service base -> Promise<{ source, via, static, expect, reason }>
const noSource = new Set(); // image services known to have no usable source: skipped synchronously
const sources = new Map(); // source URL -> Promise<entry>, in LRU order
const sourceModes = new Map(); // source URL -> how it is read, e.g. "jp2: ranged, tiled"
const recentFallbacks = []; // last few { url, reason }

/** Record what an image service resolves to. */
function setResolution(base, resolution) {
  serviceCache.set(base, Promise.resolve(resolution));
  if (resolution.source) noSource.delete(base);
  else noSource.add(base);
}

/** Forget every service verdict and open source (cached bytes and tiles stay). */
function resetState() {
  for (const entry of sources.values()) entry.then((e) => e.src && e.src.free()).catch(() => {});
  sources.clear();
  sourceModes.clear();
  serviceCache.clear();
  noSource.clear();
}

// ---------------------------------------------------------------------------
// Lifecycle and messages from register.js
// ---------------------------------------------------------------------------

self.addEventListener('install', (event) => {
  event.waitUntil(wasmReady.then(() => self.skipWaiting()));
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    (async () => {
      const keep = new Set([TILE_CACHE, SOURCE_CACHE, META_CACHE, SEARCH_CACHE]);
      for (const name of await caches.keys()) {
        if (name.startsWith('iiif-wasm-') && !keep.has(name)) await caches.delete(name);
      }
      await self.clients.claim();
    })(),
  );
});

self.addEventListener('message', (event) => {
  const msg = event.data || {};
  const reply = (data) => (event.ports && event.ports[0] ? event.ports[0].postMessage(data) : null);
  const handlers = { stats: statsMessage, 'set-enabled': setEnabled, configure, clear };
  const handler = Object.hasOwn(handlers, msg.type) ? handlers[msg.type] : async () => ({ error: 'unknown message' });
  handler(msg)
    .then(reply)
    .catch((e) => reply({ error: String(e) }));
});

async function statsMessage() {
  const services = {};
  for (const [base, p] of serviceCache) {
    const r = await p.catch((e) => ({ source: null, reason: String(e) }));
    services[base] = r.source ? `${r.via}: ${r.source}` : `server (${r.reason})`;
  }
  return {
    version: CLIENT_VERSION,
    enabled,
    stats: { ...stats },
    config: CONFIG,
    wasm: wasmUsable(),
    sources: [...sources.keys()],
    sourceModes: Object.fromEntries(sourceModes),
    services,
    search: await searchStats(),
    recentFallbacks,
  };
}

async function setEnabled(msg) {
  await settingsReady;
  enabled = !!msg.value;
  await saveSettings();
  return { enabled };
}

async function configure(msg) {
  await settingsReady;
  const incoming = (msg.templates || []).filter((t) => t && t.prefix && t.source);
  for (const t of incoming) {
    runtimeTemplates = runtimeTemplates.filter((x) => x.prefix !== t.prefix).concat([t]);
    addTemplate(t);
  }
  if (incoming.length) {
    serviceCache.clear();
    noSource.clear();
    await saveSettings();
  }
  return { templates: CONFIG.templates };
}

async function clear() {
  resetState();
  dropSearchers();
  await Promise.all([TILE_CACHE, SOURCE_CACHE, META_CACHE, SEARCH_CACHE].map((c) => caches.delete(c)));
  await Promise.all([saveSettings(), saveSearchRoutes()]); // META_CACHE also held these
  for (const k of Object.keys(stats)) stats[k] = 0;
  return { cleared: true };
}

// ---------------------------------------------------------------------------
// Request routing
// ---------------------------------------------------------------------------

self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') return;
  const url = new URL(req.url);
  if (url.searchParams.get('iiif-wasm') === 'off') return; // explicit bypass
  const m = CONFIG.tiles && parseIiifUrl(url);
  if (m && !noSource.has(m.base) && (templateFor(CONFIG.templates, m.base) || CONFIG.discover)) {
    event.respondWith(m.info ? handleInfo(req, m) : handleImage(req, url, m));
  } else if (CONFIG.search !== 'off' && req.destination === '') {
    // fetch()/XHR only (not images, scripts or pages): a search request, or a response to peek at for manifests.
    event.respondWith(handleData(event, req, url));
  }
});

const CORS = { 'Access-Control-Allow-Origin': '*', 'Access-Control-Expose-Headers': 'X-IIIF-Renderer' };
const text = (status, body) => new Response(body, { status, headers: { 'Content-Type': 'text/plain', ...CORS } });
const json = (body, renderer) =>
  new Response(body, { headers: { 'Content-Type': 'application/json', ...(renderer ? { 'X-IIIF-Renderer': renderer } : {}), ...CORS } });

// ---------------------------------------------------------------------------
// Source resolution: template -> source image service in info.json -> none
// ---------------------------------------------------------------------------

function resolveService(base) {
  let p = serviceCache.get(base);
  if (!p) {
    p = resolveServiceUncached(base).catch((e) => ({ source: null, reason: String(e) }));
    serviceCache.set(base, p);
    p.then((r) => {
      if (!r.source) noSource.add(base);
    });
    if (serviceCache.size > MAX_RESOLVED_SERVICES) serviceCache.delete(serviceCache.keys().next().value);
  }
  return p;
}

async function resolveServiceUncached(base) {
  await settingsReady;
  const t = templateFor(CONFIG.templates, base);
  if (t) return { source: sourceFromTemplate(t, base), via: 'template', static: t.static };
  if (!CONFIG.discover) return { source: null, reason: 'no template' };
  const info = await fetchInfoJson(`${base}/info.json`);
  return discoverSource(info, `${base}/info.json`, SOURCE_PROFILES);
}

/** info.json for discovery: network first (it may have gained a source), cache when offline. */
async function fetchInfoJson(url) {
  const cache = await caches.open(META_CACHE);
  let res;
  try {
    res = await fetch(url, { mode: 'cors', credentials: 'omit' });
    if (!res.ok) throw new Error(`info.json ${res.status}`);
    cache.put(url, res.clone()).catch(() => {});
  } catch (e) {
    res = await cache.match(url);
    if (!res) throw e;
  }
  return res.json();
}

/** Why an opened source can't stand in for its image service, or null if it can. */
const entryMismatch = (entry, expect) => (entry.src ? sizeMismatch(entry.src, expect) : null);

// ---------------------------------------------------------------------------
// info.json
// ---------------------------------------------------------------------------

async function handleInfo(req, m) {
  // Only templates resolve before the response; discovery happens from it.
  const known = templateFor(CONFIG.templates, m.base) ? resolveService(m.base) : serviceCache.get(m.base);
  const svc = (await known) || { source: null, static: false };
  if (svc.static) return staticInfo(m, svc);
  try {
    return await serverInfo(req, m, svc);
  } catch (err) {
    const offline = await offlineInfo(req, m, svc);
    if (offline) return offline;
    throw err;
  }
}

/** No IIIF server behind this prefix: describe the source ourselves. */
async function staticInfo(m, svc) {
  try {
    await wasmReady;
    const entry = await getSource(svc.source);
    if (entry.passthrough) throw new Error(entry.reason);
    return json(entry.src.infoJson(m.base), 'wasm');
  } catch (e) {
    return text(502, `Cannot open source for ${m.base}: ${e.message || e}`);
  }
}

/** The server's info.json (authoritative: ids, tiles...), upgraded when we can render it. */
async function serverInfo(req, m, svc) {
  const res = await fetch(req);
  if (!res.ok || res.type === 'opaque') return res;
  (await caches.open(META_CACHE)).put(req.url, res.clone()).catch(() => {});
  const info = await res.clone().json().catch(() => null);
  let resolved = svc;
  // A fresh info.json is authoritative for discovery: (re)prime the resolution
  // so tiles don't refetch it and stale verdicts are replaced.
  if (CONFIG.discover && !templateFor(CONFIG.templates, m.base)) {
    resolved = discoverSource(info, req.url, SOURCE_PROFILES);
    setResolution(m.base, resolved);
  }
  return (info && resolved.source && (await upgradeInfo(info, resolved))) || res;
}

/** Offline: the cached info.json, or one synthesised from an already open source. Null if neither. */
async function offlineInfo(req, m, svc) {
  const cached = await (await caches.open(META_CACHE)).match(req.url);
  if (cached) {
    const info = await cached.clone().json().catch(() => null);
    const resolved = svc.source ? svc : discoverSource(info, req.url, SOURCE_PROFILES);
    return (info && resolved.source && (await upgradeInfo(info, resolved))) || cached;
  }
  const entry = svc.source && (await (sources.get(svc.source) || Promise.resolve(null)).catch(() => null));
  return entry && entry.src && entry.src.isOpen ? json(entry.src.infoJson(m.base)) : null;
}

/**
 * A static level 0 service (e.g. GitHub Pages) can publish just preview sizes
 * plus a source image service. For pages controlled by this worker we can do
 * better: declare a tile grid and level 2 features, which the worker renders.
 * Only done when the source actually opens and has the right size, so a viewer
 * is never promised tiles that would 404. Null leaves the response untouched.
 */
async function upgradeInfo(info, resolved) {
  if (!CONFIG.upgradeInfo || !enabled) return null;
  const out = upgradedInfo(info, UPGRADED_TILE_SIZE);
  if (!out) return null;
  try {
    await wasmReady;
    if (!wasmUsable()) return null;
    const entry = await getSource(resolved.source);
    if (entry.passthrough || entryMismatch(entry, resolved.expect)) return null;
  } catch {
    return null;
  }
  stats.upgradedInfo++;
  return json(JSON.stringify(out), 'wasm-upgraded');
}

// ---------------------------------------------------------------------------
// Image requests
// ---------------------------------------------------------------------------

async function handleImage(req, url, m) {
  await settingsReady;
  if (!enabled) return fetch(req);
  const cacheKey = url.origin + url.pathname;
  const t0 = performance.now();
  let svc = { static: false };
  try {
    svc = await resolveService(m.base);
    if (!svc.source) return passthrough(req, cacheKey, svc.reason);

    await wasmReady;
    if (!wasmUsable()) return cannotRender(req, cacheKey, svc, 'wasm unavailable');

    const entry = await getSource(svc.source);
    if (entry.passthrough) return cannotRender(req, cacheKey, svc, entry.reason);
    const mismatch = entryMismatch(entry, svc.expect);
    if (mismatch) {
      // Never render this service from that file (also shown by IIIFWasm.stats()).
      setResolution(m.base, { source: null, reason: mismatch });
      return cannotRender(req, cacheKey, svc, mismatch);
    }

    // Rendered tiles are keyed by the source's validator, so republishing a
    // changed master never serves tiles rendered from the old one.
    const tiles = await caches.open(TILE_CACHE);
    const tileKey = `${cacheKey}?v=${encodeURIComponent(entry.validator)}`;
    const hit = await tiles.match(tileKey);
    if (hit) {
      report('cache', cacheKey);
      return hit;
    }

    const out = await renderWithData(entry, m.params);
    if (out.status === STATUS.BAD_REQUEST) {
      report('badRequest', cacheKey);
      return text(400, out.message);
    }
    if (out.status !== STATUS.OK) return cannotRender(req, cacheKey, svc, `${out.status}: ${out.message}`);

    const res = new Response(out.bytes, {
      status: 200,
      headers: {
        'Content-Type': out.contentType,
        'Content-Length': String(out.bytes.byteLength),
        'Cache-Control': `public, max-age=${TILE_MAX_AGE}`,
        'X-IIIF-Renderer': 'wasm',
        ...CORS,
      },
    });
    tiles.put(tileKey, res.clone()).then(trimTileCache).catch(() => {});
    const ms = performance.now() - t0;
    stats.renderMs += ms;
    report('wasm', cacheKey, { ms: Math.round(ms), source: entry.src.kind });
    return res;
  } catch (err) {
    if (err instanceof WebAssembly.RuntimeError) {
      // A trap leaves the instance in an undefined state; stop using it.
      wasmBroken = true;
      resetState();
    }
    console.warn('[iiif-wasm] render failed', cacheKey, err);
    if (!svc.static) stats.errors++; // cannotRender counts static failures
    return cannotRender(req, cacheKey, svc, String(err));
  }
}

/** A request this worker won't render: the IIIF server's job, or a 502 when there is none (static). */
function cannotRender(req, cacheKey, svc, reason) {
  if (!svc.static) return passthrough(req, cacheKey, reason);
  report('errors', cacheKey, { reason });
  return text(502, `Client-side rendering failed: ${reason}`);
}

async function passthrough(req, url, reason) {
  log('server:', url, reason);
  recentFallbacks.push({ url, reason });
  if (recentFallbacks.length > MAX_RECENT_FALLBACKS) recentFallbacks.shift();
  report('server', url, { reason });
  return fetch(req);
}

// ---------------------------------------------------------------------------
// Sources (one per identifier), kept open in an LRU
// ---------------------------------------------------------------------------

function getSource(key) {
  let p = sources.get(key);
  if (p) {
    sources.delete(key); // refresh LRU position
    sources.set(key, p);
    return p;
  }
  p = openSource(key).catch((e) => ({ passthrough: true, reason: String(e) }));
  sources.set(key, p);
  while (sources.size > MAX_OPEN_SOURCES) {
    const [oldKey, oldP] = sources.entries().next().value;
    sources.delete(oldKey);
    oldP.then((e) => e.src && e.src.free()).catch(() => {});
  }
  return p;
}

/**
 * Open a source: `{ url, validator, length, src, inflight }`, or
 * `{ passthrough: true, reason }` when the server should handle it.
 */
async function openSource(url) {
  // PDFs are paged by the server (`file.pdf:page:N`); never fetch them raw.
  if (url.includes(':page:') || /\.pdf([?#]|$)/i.test(url)) {
    return { passthrough: true, reason: 'pdf' };
  }
  const validator = await sourceValidator(url);
  // The validator ends with the HEAD Content-Length: the file size when a
  // cross-origin host doesn't expose Content-Range (e.g. GitHub Pages).
  const length = Number(validator.slice(validator.lastIndexOf('|') + 1)) || null;
  const entry = { url, inflight: new Map(), validator, length, src: null };

  const first = await fetchFirst(entry);
  const kind = wasm.sniffFormat(first.bytes.subarray(0, 32));
  log('open', url, kind, first.total, 'bytes');
  if (!wasm.canDecode(kind)) return { passthrough: true, reason: `format ${kind}` };

  if (wasm.supportsRanges(kind) && first.total > first.bytes.byteLength) {
    const opened = await openRanged(entry, first);
    if (opened.status === STATUS.OK) {
      sourceModes.set(url, `${kind}: ranged, ${entry.src.mode}`);
      return entry;
    }
    // A JP2 without a tile-part index: download it whole (below).
    if (opened.status !== STATUS.WHOLE) return { passthrough: true, reason: `${opened.status}: ${opened.message}` };
    log('whole', url, opened.message);
  }

  // Formats that need the whole file.
  if (first.total > CONFIG.maxSourceBytes) return { passthrough: true, reason: `source too large (${first.total} bytes)` };
  const bytes = first.total > first.bytes.byteLength ? await fetchWhole(entry, first.bytes) : first.bytes;
  try {
    entry.src = wasm.IiifSource.fromBytes(bytes, CONFIG.maxPixels);
  } catch (e) {
    return { passthrough: true, reason: String(e) };
  }
  sourceModes.set(url, `${kind}: whole file, ${entry.src.mode}`);
  return entry;
}

/** Parse a ranged source's headers. On anything but "ok", `entry.src` is left empty. */
async function openRanged(entry, first) {
  entry.src = wasm.IiifSource.ranged(first.total, CONFIG.maxPixels);
  entry.src.addRange(0, first.bytes);
  const opened = await renderWithData(entry, null);
  if (opened.status !== STATUS.OK) {
    entry.src.free();
    entry.src = null;
  }
  return opened;
}

/**
 * Run `render(params)` (or `open()` when params is null), fetching the byte
 * ranges the decoder asks for, until it produces a final outcome (see readOutcome).
 */
async function renderWithData(entry, params) {
  for (let round = 0; round < MAX_ROUND_TRIPS; round++) {
    const out = readOutcome(params === null ? entry.src.open() : entry.src.render(params));
    if (out.status !== STATUS.NEED) return out;
    await fetchRanges(entry, out.ranges);
  }
  throw new Error('too many data round trips');
}

// ---------------------------------------------------------------------------
// Byte fetching: Cache API first, then HTTP Range requests
// ---------------------------------------------------------------------------

/** Cache API key for bytes of a source, tied to its validator so a changed master is never mixed with stale bytes. */
const sourceKey = (entry, what) => `${entry.url}?iiif-wasm-${what}&v=${encodeURIComponent(entry.validator)}`;
const validatorKey = (url) => `${url}?iiif-wasm-validator`;

/** ETag/Last-Modified/Content-Length of a source, or the last one seen when offline. */
async function sourceValidator(url) {
  try {
    const res = await fetch(url, { method: 'HEAD' });
    if (!res.ok) throw new Error(`HEAD ${res.status}`);
    return [res.headers.get('etag'), res.headers.get('last-modified'), res.headers.get('content-length')].join('|');
  } catch (e) {
    if (e instanceof TypeError) {
      const meta = await (await caches.open(META_CACHE)).match(validatorKey(url));
      if (meta) return meta.text();
    }
    throw e;
  }
}

/** The first bytes of a source and its total size: `{ bytes, total }`. Remembers the validator for offline use. */
async function fetchFirst(entry) {
  const cache = await caches.open(SOURCE_CACHE);
  const key = sourceKey(entry, `range=0-${FIRST_READ}`);
  const [hit, meta] = await Promise.all([cache.match(key), cache.match(`${key}&meta`)]);
  if (hit && meta) return { bytes: new Uint8Array(await hit.arrayBuffer()), total: Number(await meta.text()) };
  const got = await rangeRequest(entry, 0, FIRST_READ);
  Promise.all([
    cache.put(key, new Response(got.bytes.slice())),
    cache.put(`${key}&meta`, new Response(String(got.total))),
    caches.open(META_CACHE).then((m) => m.put(validatorKey(entry.url), new Response(entry.validator))),
  ]).catch(() => {});
  return got;
}

/** Fetch the byte ranges `[start, end)` the decoder asked for (already merged by it) into the source. */
async function fetchRanges(entry, ranges) {
  await Promise.all(
    ranges.map(([a, b]) => {
      const key = `${a}-${b}`;
      if (!entry.inflight.has(key)) {
        const p = fetchRange(entry, a, b)
          .then(({ bytes, offset }) => entry.src && entry.src.addRange(offset, bytes))
          .finally(() => entry.inflight.delete(key));
        entry.inflight.set(key, p);
      }
      return entry.inflight.get(key);
    }),
  );
}

/** Bytes `[a, b)`, Cache API first: `{ bytes, offset }`. */
async function fetchRange(entry, a, b) {
  const cache = await caches.open(SOURCE_CACHE);
  const key = sourceKey(entry, `range=${a}-${b}`);
  const hit = await cache.match(key);
  if (hit) return { bytes: new Uint8Array(await hit.arrayBuffer()), offset: a };
  const got = await rangeRequest(entry, a, b);
  if (got.offset === a) cache.put(key, new Response(got.bytes.slice())).catch(() => {});
  return got;
}

/** One HTTP Range request for `[start, end)`: `{ bytes, total, offset }`. */
async function rangeRequest(entry, start, end) {
  const res = await fetchCounted(entry.url, `bytes=${start}-${end - 1}`);
  const bytes = new Uint8Array(await res.arrayBuffer());
  stats.sourceBytes += bytes.byteLength;
  if (res.status !== 206) {
    // Server ignored the Range header and sent the whole file.
    return { bytes, total: bytes.byteLength, offset: 0 };
  }
  // Cross-origin, Content-Range is only readable if the host lists it in
  // Access-Control-Expose-Headers; fall back to the HEAD Content-Length
  // (always readable). The offset is the one we asked for.
  const cr = res.headers.get('content-range');
  const total = cr ? Number(cr.split('/')[1]) : entry.length;
  if (!Number.isFinite(total) || total <= 0) {
    throw new Error('206 without a readable Content-Range or Content-Length (expose Content-Range via CORS)');
  }
  if (cr && !cr.startsWith(`bytes ${start}-`)) throw new Error(`unexpected Content-Range ${cr}`);
  return { bytes, total, offset: start };
}

/**
 * Whole-file download for formats without random access (JPEG, PNG, JP2 with
 * no tile-part index...). `head` is the first read, so only the rest is fetched.
 */
async function fetchWhole(entry, head) {
  const cache = await caches.open(SOURCE_CACHE);
  const key = sourceKey(entry, 'whole');
  const hit = await cache.match(key);
  if (hit) return new Uint8Array(await hit.arrayBuffer());
  const res = await fetchCounted(entry.url, `bytes=${head.byteLength}-`);
  const rest = new Uint8Array(await res.arrayBuffer());
  stats.sourceBytes += rest.byteLength;
  let buf = rest; // a 200 is the whole file
  if (res.status === 206) {
    buf = new Uint8Array(head.byteLength + rest.byteLength);
    buf.set(head, 0);
    buf.set(rest, head.byteLength);
  }
  cache.put(key, new Response(buf.slice())).catch(() => {});
  return buf;
}

/** GET `url` with a Range header, counted in the stats; throws unless it succeeded. */
async function fetchCounted(url, range) {
  const res = await fetch(url, { headers: { Range: range } });
  stats.rangeRequests++;
  if (!res.ok) throw new Error(`source ${res.status}`);
  return res;
}

// ---------------------------------------------------------------------------
// Tile cache size control (the Cache API has no eviction of its own)
// ---------------------------------------------------------------------------

let putsSinceTrim = 0;
async function trimTileCache() {
  if (++putsSinceTrim < TRIM_EVERY) return;
  putsSinceTrim = 0;
  const cache = await caches.open(TILE_CACHE);
  const keys = await cache.keys(); // insertion order
  const excess = keys.length - CONFIG.tileCacheEntries;
  for (let i = 0; i < excess; i++) await cache.delete(keys[i]);
}

// ---------------------------------------------------------------------------
// Content search (IIIF Content Search 1.0 and 2.0, docs/search-service.md)
//
// A search service URL maps to its manifest (learned from manifests the page
// fetched). The first search of a manifest fetches its text (the manifest, then
// any AnnotationPages, ALTO, hOCR, WebVTT or plain text it links to), indexes it
// in iiif_search and caches the extracted text; later searches are answered
// from memory.
// ---------------------------------------------------------------------------

const routes = new Map(); // search/autocomplete URL (no query) -> route, see IIIFWasmLib.searchRoutes
const searchers = new Map(); // manifest URL -> Promise<{ searcher, entries, ms, docs }>, in LRU order
let lastPeek = Promise.resolve(); // the newest manifest peek, so a search right after its manifest sees the routes

const routesReady =
  CONFIG.search === 'off'
    ? Promise.resolve()
    : caches
        .open(META_CACHE)
        .then((c) => c.match(ROUTES_KEY))
        .then((r) => (r ? r.json() : []))
        .then((list) => list.forEach((r) => routes.set(r.key, r)))
        .catch(() => {});

const saveSearchRoutes = async () =>
  (await caches.open(META_CACHE)).put(ROUTES_KEY, new Response(JSON.stringify([...routes.values()])));

/** A fetch()/XHR request: answer it if it is a known search URL, else pass it on and peek at the response. */
async function handleData(event, req, url) {
  await routesReady;
  // Routes are remembered across worker versions: a server-backed one only counts in 'all' mode.
  const lookup = () => {
    const r = routes.get(routeKey(req.url));
    return r && (r.client || CONFIG.search === 'all') ? r : null;
  };
  let route = lookup();
  if (!route) {
    await lastPeek;
    route = lookup();
  }
  if (route) return handleSearch(req, url, route);
  const res = await fetch(req);
  if (mightBeManifest(res)) {
    // Clone only what will be read to the end: an unread clone keeps the fetch "in flight",
    // which holds up the activation of a new worker version.
    const peek = peekManifest(res.clone());
    lastPeek = peek;
    event.waitUntil(peek);
  }
  return res;
}

/** A readable JSON response small enough to read looking for a manifest. */
const mightBeManifest = (res) =>
  res.ok &&
  res.type !== 'opaque' &&
  /json/i.test(res.headers.get('content-type') || '') &&
  !(Number(res.headers.get('content-length')) > MAX_PEEK_BYTES);

/** If `res` (JSON) is a Presentation 3 manifest, remember the search services it advertises. */
async function peekManifest(res) {
  try {
    const found = searchRoutes(await res.json(), res.url, CONFIG.search, SEARCH_PROFILE);
    if (!found.length) return;
    for (const r of found) {
      routes.delete(r.key); // refresh its position
      routes.set(r.key, r);
    }
    while (routes.size > MAX_SEARCH_ROUTES) routes.delete(routes.keys().next().value);
    log('search services for', res.url, found.map((r) => `${r.kind} v${r.version}${r.client ? ' (client)' : ''}`));
    await saveSearchRoutes();
  } catch {
    // Not JSON, or not a manifest: nothing to remember.
  }
}

async function handleSearch(req, url, route) {
  await settingsReady;
  // A service with a server behind it goes there when client-side work is off or fails;
  // one with this worker's profile has nothing else to answer it.
  const server = !route.client;
  if (server && !enabled) return fetch(req);
  const t0 = performance.now();
  try {
    const { searcher, pageText } = await getSearcher(route.manifest);
    // Only a label and metadata found: the server knows text this page can't reach, so ask it.
    if (server && !pageText) throw new Error('no page text found for this manifest');
    const r = searchRequest(url);
    const body =
      route.kind === 'search'
        ? searcher.search(route.version, r.q, r.url, r.page, r.ignored)
        : searcher.autocomplete(route.version, r.q, r.url, route.searchId, r.min, r.ignored);
    report('search', url.href, { ms: Math.round(performance.now() - t0) });
    return json(body, 'wasm-search');
  } catch (e) {
    const reason = `search: ${e.message || e}`;
    if (server) return passthrough(req, url.href, reason);
    report('errors', url.href, { reason });
    return text(502, `Client-side search failed: ${reason}`);
  }
}

let searchWasmInit = null;
/** The iiif_search namespace, initialised on first use (the WASM is fetched then). */
function searchWasm() {
  searchWasmInit ||= iiif_search({ module_or_path: wasmFile('iiif_search_bg.wasm') })
    .then(() => iiif_search)
    .catch((e) => {
      searchWasmInit = null; // try again next time
      throw e;
    });
  return searchWasmInit;
}

function getSearcher(manifestUrl) {
  let p = searchers.get(manifestUrl);
  if (p) {
    searchers.delete(manifestUrl); // refresh LRU position
  } else {
    p = buildSearcher(manifestUrl);
    p.catch(() => searchers.get(manifestUrl) === p && searchers.delete(manifestUrl));
  }
  searchers.set(manifestUrl, p);
  while (searchers.size > MAX_SEARCHERS) {
    const [oldKey, oldP] = searchers.entries().next().value;
    searchers.delete(oldKey);
    oldP.then((s) => s.searcher.free()).catch(() => {});
  }
  return p;
}

function dropSearchers() {
  for (const p of searchers.values()) p.then((s) => s.searcher.free()).catch(() => {});
  searchers.clear();
}

/**
 * The search index for a manifest: from the Cache API when the manifest is
 * unchanged (same SHA-256), else built by fetching and extracting its text.
 * Offline, the last cached index is used.
 */
async function buildSearcher(manifestUrl) {
  const lib = await searchWasm();
  const t0 = performance.now();
  const cache = await caches.open(SEARCH_CACHE);
  const key = `${manifestUrl}${manifestUrl.includes('?') ? '&' : '?'}iiif-wasm-search`;
  const fromCache = async (hit, why) => {
    const body = await hit.text();
    const searcher = new lib.Searcher(body);
    const pageText = hit.headers.get('X-Page-Text') !== '0';
    log('search index for', manifestUrl, `from cache (${why}):`, searcher.size, 'entries');
    return { searcher, pageText, entries: searcher.size, ms: Math.round(performance.now() - t0), docs: 0, cached: true };
  };
  let text;
  try {
    const res = await fetch(manifestUrl);
    if (!res.ok) throw new Error(`manifest ${res.status}`);
    text = await res.text();
  } catch (e) {
    const hit = await cache.match(key);
    if (hit) return fromCache(hit, 'offline');
    throw e;
  }
  const digest = `${await sha256(text)}/${INDEX_FORMAT}`;
  const hit = await cache.match(key);
  if (hit && hit.headers.get('X-Manifest-SHA256') === digest) return fromCache(hit, 'unchanged');

  const { entries, docs } = await collectEntries(lib, text, manifestUrl);
  const body = JSON.stringify(entries);
  const pageText = hasPageText(entries);
  const headers = { 'X-Manifest-SHA256': digest, 'X-Page-Text': pageText ? '1' : '0' };
  cache.put(key, new Response(body, { headers })).catch(() => {});
  const searcher = new lib.Searcher(body);
  const ms = Math.round(performance.now() - t0);
  log('search index for', manifestUrl, `built in ${ms}ms:`, entries.length, 'entries from', docs, 'documents');
  return { searcher, pageText, entries: entries.length, ms, docs, cached: false };
}

/**
 * Extract the manifest's own text, then fetch what it links to: for each canvas,
 * its documents in order until one yields text (see crates/iiif-search). Entries
 * are returned in canvas order whatever order the fetches finish in.
 */
async function collectEntries(lib, manifestText, manifestUrl) {
  const first = JSON.parse(lib.extract('manifest', manifestText, manifestUrl, ''));
  const entries = first.entries;
  const queue = first.fetches.slice();
  let docs = 0;
  const work = async () => {
    while (queue.length && docs < MAX_SEARCH_DOCS) {
      const fetchSpec = queue.shift();
      for (const doc of fetchSpec.docs) {
        docs++;
        try {
          const res = await fetch(doc.url);
          if (!res.ok) throw new Error(`HTTP ${res.status}`);
          const out = JSON.parse(lib.extract(doc.kind, await res.text(), doc.url, JSON.stringify(fetchSpec)));
          queue.push(...out.fetches);
          for (const e of out.entries) entries.push(e);
          if (out.entries.length) break; // first document with text wins
        } catch (e) {
          log('search: skipped', doc.url, e.message || e);
        }
      }
    }
  };
  await Promise.all(Array.from({ length: SEARCH_FETCHES }, work));
  if (queue.length) log('search: stopped after', MAX_SEARCH_DOCS, 'documents for', manifestUrl);
  const order = canvasOrder(JSON.parse(manifestText));
  const rank = (e) => (order.has(e.canvas) ? order.get(e.canvas) : order.size);
  entries.sort((a, b) => rank(a) - rank(b)); // stable: document order within a canvas
  return { entries, docs };
}

async function sha256(text) {
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text));
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('');
}

/** For IIIFWasm.stats(): the search mode, known services and indexes in memory. */
async function searchStats() {
  const indexes = {};
  for (const [manifest, p] of searchers) {
    const s = await p.catch((e) => ({ error: String(e) }));
    indexes[manifest] = s.error ? s.error : `${s.entries} entries, ${s.cached ? 'from cache' : `${s.docs} documents`}, ${s.ms}ms${s.pageText ? '' : ', no page text'}`;
  }
  const services = {};
  for (const r of routes.values()) services[r.key] = `${r.kind} v${r.version}${r.client ? ' (client only)' : ''} for ${r.manifest}`;
  return { mode: CONFIG.search, services, indexes };
}
