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
 * When loaded through a shim on another origin, set `self.IIIF_WASM_BASE` to the
 * directory containing this file so the WASM bundle can be found.
 */

/* global wasm_bindgen, IIIFWasmLib */
'use strict';

const BASE = self.IIIF_WASM_BASE || new URL('.', self.location.href).href;
importScripts(new URL('sw-lib.js', BASE).href, new URL('pkg/iiif_wasm.js', BASE).href);
const { STATUS, parseIiifUrl, withTemplate, templateFor, sourceFromTemplate, discoverSource, sizeMismatch, upgradedInfo, readOutcome, flag, number } =
  IIIFWasmLib;

// Release version, stamped by scripts/package-client.sh (reported by IIIFWasm.stats()).
const CLIENT_VERSION = 'dev';
// Profile URIs that identify a source image service (docs/source-service.md):
// the current one, and the one used before 0.2.3 (when the spec lived in rust-iiif).
const SOURCE_PROFILES = [
  'https://github.com/davidschober/iiif-sw/blob/main/docs/source-service.md',
  'https://github.com/davidschober/rust-iiif/blob/main/docs/source-service.md',
];

const VERSION = 'v1';
const TILE_CACHE = `iiif-wasm-tiles-${VERSION}`;
const SOURCE_CACHE = `iiif-wasm-sources-${VERSION}`;
const META_CACHE = `iiif-wasm-meta-${VERSION}`;
const SETTINGS_KEY = new URL('__iiif-wasm/settings', self.registration.scope).href;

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

let wasm = null; // the wasm_bindgen namespace once initialised
let wasmBroken = false;
const wasmReady = wasm_bindgen({ module_or_path: new URL('pkg/iiif_wasm_bg.wasm', BASE).href })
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
      const keep = new Set([TILE_CACHE, SOURCE_CACHE, META_CACHE]);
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
  await Promise.all([caches.delete(TILE_CACHE), caches.delete(SOURCE_CACHE), caches.delete(META_CACHE)]);
  await saveSettings(); // META_CACHE also held settings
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
  const m = parseIiifUrl(url);
  if (!m || noSource.has(m.base)) return;
  if (!templateFor(CONFIG.templates, m.base) && !CONFIG.discover) return;
  event.respondWith(m.info ? handleInfo(req, m) : handleImage(req, url, m));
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
