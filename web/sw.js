/*
 * IIIF client-side rendering Service Worker.
 *
 *   [ <img> / OpenSeadragon / Mirador / Clover / UV ]
 *        │ GET {image-service}/{region}/{size}/{rotation}/{quality}.{format}
 *        ▼
 *   [ this Service Worker ] ── Cache API: rendered tiles + source blocks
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

/* global wasm_bindgen */
'use strict';

const BASE = self.IIIF_WASM_BASE || new URL('.', self.location.href).href;
importScripts(new URL('pkg/iiif_wasm.js', BASE).href);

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

const params = new URL(self.location.href).searchParams;
const OPTS = self.IIIF_WASM_CONFIG || {};
const num = (v) => (v == null || v === '' ? undefined : Number(v));
const CONFIG = {
  templates: [],
  discover: params.get('discover') ? params.get('discover') !== '0' : OPTS.discover !== false,
  maxPixels: num(params.get('maxPixels')) || OPTS.maxPixels || 40_000_000,
  maxSourceBytes: (num(params.get('maxSourceMB')) || OPTS.maxSourceMB || 200) * 1024 * 1024,
  tileCacheEntries: num(params.get('tileCache')) || OPTS.tileCache || 3000,
  maxOpenSources: 6,
  // Rewrite a level 0 / untiled info.json that advertises a source so viewers
  // deep-zoom through this worker (the published file stays as it is).
  upgradeInfo: params.get('upgradeInfo') ? params.get('upgradeInfo') !== '0' : OPTS.upgradeInfo !== false,
  debug: params.get('debug') === '1' || !!OPTS.debug,
};

function addTemplate(t) {
  if (!t || !t.prefix || !t.source) return;
  const tpl = {
    prefix: new URL(t.prefix, self.location.origin).href,
    source: t.source.includes('{id}') ? t.source : `${t.source}{id}`,
    static: !!t.static,
  };
  tpl.source = tpl.source.startsWith('http') ? tpl.source : new URL(tpl.source, self.location.origin).href.replace('%7Bid%7D', '{id}');
  CONFIG.templates = CONFIG.templates.filter((x) => x.prefix !== tpl.prefix);
  CONFIG.templates.push(tpl);
  CONFIG.templates.sort((a, b) => b.prefix.length - a.prefix.length); // most specific first
}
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
    log('wasm ready, block size', wasm.blockSize());
  })
  .catch((e) => {
    wasmBroken = true;
    console.warn('[iiif-wasm] failed to initialise WebAssembly; passing requests through', e);
  });

// ---------------------------------------------------------------------------
// Settings + stats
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

// Bytes read first from every source: enough to identify it and, usually, to
// parse a JPEG 2000 main header. Kept small: the JP2 tile-parts of a thumbnail
// are often only a few KB.
const FIRST_READ = 32 * 1024;

const stats = { wasm: 0, cache: 0, server: 0, badRequest: 0, errors: 0, upgradedInfo: 0, sourceBytes: 0, rangeRequests: 0, renderMs: 0 };
const channel = 'BroadcastChannel' in self ? new BroadcastChannel('iiif-wasm') : null;

function report(kind, url, extra = {}) {
  stats[kind] = (stats[kind] || 0) + 1;
  if (channel) channel.postMessage({ type: 'tile', kind, url, stats: { ...stats }, ...extra });
}

// ---------------------------------------------------------------------------
// Lifecycle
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
  (async () => {
    switch (msg.type) {
      case 'stats': {
        const services = {};
        for (const [base, p] of serviceCache) {
          const r = await p.catch((e) => ({ source: null, reason: String(e) }));
          services[base] = r.source ? `${r.via}: ${r.source}` : `server (${r.reason})`;
        }
        reply({ version: CLIENT_VERSION, enabled, stats: { ...stats }, config: CONFIG, wasm: !!wasm && !wasmBroken, sources: [...sources.keys()], sourceModes: Object.fromEntries(sourceModes), services, recentFallbacks });
        break;
      }
      case 'set-enabled':
        await settingsReady;
        enabled = !!msg.value;
        await saveSettings();
        reply({ enabled });
        break;
      case 'configure': {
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
        reply({ templates: CONFIG.templates });
        break;
      }
      case 'clear':
        for (const entry of sources.values()) entry.then((e) => e.src && e.src.free()).catch(() => {});
        sources.clear();
        sourceModes.clear();
        serviceCache.clear();
        noSource.clear();
        await Promise.all([caches.delete(TILE_CACHE), caches.delete(SOURCE_CACHE), caches.delete(META_CACHE)]);
        await saveSettings(); // META_CACHE also held settings
        for (const k of Object.keys(stats)) stats[k] = 0;
        reply({ cleared: true });
        break;
      default:
        reply({ error: 'unknown message' });
    }
  })().catch((e) => reply({ error: String(e) }));
});

// ---------------------------------------------------------------------------
// Request routing
// ---------------------------------------------------------------------------

const QUALITY_FORMAT = /^(default|color|gray|bitonal)\.(jpg|jpeg|png|webp|gif|tif|tiff|jp2|pdf)$/;
const ROTATION = /^!?\d+(\.\d+)?$/;

/**
 * Recognise IIIF Image API URLs on any host:
 *   {base}/info.json                                   -> { base, info: true }
 *   {base}/{region}/{size}/{rotation}/{quality}.{fmt}  -> { base, params }
 */
function parseIiifUrl(url) {
  const path = url.origin + url.pathname;
  if (path.endsWith('/info.json')) {
    const base = path.slice(0, -'/info.json'.length);
    return base.length > url.origin.length + 1 ? { base, info: true } : null;
  }
  const segs = path.split('/');
  if (segs.length < 8) return null; // "https:", "", host, id, + 4 params
  const tail = segs.slice(-4);
  if (!QUALITY_FORMAT.test(tail[3]) || !ROTATION.test(decodeURIComponentSafe(tail[2]))) return null;
  let decoded;
  try {
    decoded = tail.map(decodeURIComponent).join('/');
  } catch {
    return null;
  }
  return { base: segs.slice(0, -4).join('/'), params: decoded };
}

function decodeURIComponentSafe(s) {
  try {
    return decodeURIComponent(s);
  } catch {
    return s;
  }
}

function templateFor(base) {
  return CONFIG.templates.find((t) => (base + '/').startsWith(t.prefix));
}

// Image services already known to have no usable source: skip them synchronously.
const noSource = new Set();

self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') return;
  const url = new URL(req.url);
  if (url.searchParams.get('iiif-wasm') === 'off') return; // explicit bypass
  const m = parseIiifUrl(url);
  if (!m || noSource.has(m.base)) return;
  if (!templateFor(m.base) && !CONFIG.discover) return;
  if (m.info) {
    event.respondWith(handleInfo(req, m));
  } else {
    event.respondWith(handleImage(req, url, m));
  }
});

const CORS = { 'Access-Control-Allow-Origin': '*', 'Access-Control-Expose-Headers': 'X-IIIF-Renderer' };

// ---------------------------------------------------------------------------
// Source resolution: template -> source image service in info.json -> none
// ---------------------------------------------------------------------------

const serviceCache = new Map(); // image service base -> Promise<{ source, via, static, reason }>

function resolveService(base) {
  let p = serviceCache.get(base);
  if (!p) {
    p = resolveServiceUncached(base).catch((e) => ({ source: null, reason: String(e) }));
    serviceCache.set(base, p);
    p.then((r) => {
      if (!r.source) noSource.add(base);
    });
    if (serviceCache.size > 500) serviceCache.delete(serviceCache.keys().next().value);
  }
  return p;
}

async function resolveServiceUncached(base) {
  await settingsReady;
  const t = templateFor(base);
  if (t) {
    const id = (base + '/').slice(t.prefix.length).replace(/\/$/, '');
    return { source: t.source.replace('{id}', id), via: 'template', static: t.static };
  }
  if (!CONFIG.discover) return { source: null, reason: 'no template' };
  const info = await fetchInfoJson(`${base}/info.json`);
  return discoverSource(info, `${base}/info.json`);
}

/**
 * The source image service advertised in info.json (`profile` in
 * SOURCE_PROFILES, docs/source-service.md), as a resolution:
 *   { source, via: 'service', expect: { width, height } }  or  { source: null, reason }.
 * `expect` is the full-resolution size the file must have to be used.
 */
function discoverSource(info, infoUrl) {
  if (!info || typeof info !== 'object') return { source: null, reason: 'unreadable info.json' };
  const id = (o) => o.id || o['@id'];
  const size = (o) => (Number.isInteger(o.width) && Number.isInteger(o.height) ? { width: o.width, height: o.height } : null);
  const infoSize = size(info);

  const profiles = (s) => [].concat(s.profile || []);
  const svc = [].concat(info.service || []).find((s) => s && id(s) && profiles(s).some((p) => SOURCE_PROFILES.includes(p)));
  if (!svc) return { source: null, reason: 'no source image service in info.json' };
  const declared = size(svc);
  if (declared && infoSize && (declared.width !== infoSize.width || declared.height !== infoSize.height)) {
    return { source: null, reason: `source service is ${declared.width}x${declared.height}, info.json ${infoSize.width}x${infoSize.height}` };
  }
  return { source: new URL(id(svc), infoUrl).href, via: 'service', expect: declared || infoSize };
}

/** Why an opened source can't stand in for its image service, or null if it can. */
function sizeMismatch(entry, expect) {
  if (!expect || !entry.src) return null;
  const { width, height } = entry.src;
  if (!width || !height) return null; // not known until opened; open() ran in openSource
  return width === expect.width && height === expect.height
    ? null
    : `source is ${width}x${height}, info.json ${expect.width}x${expect.height}`;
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

async function handleInfo(req, m) {
  // Only templates matter here; discovery happens from the response below.
  const svc = templateFor(m.base)
    ? await resolveService(m.base)
    : (await (serviceCache.get(m.base) || Promise.resolve(null))) || { source: null, static: false };
  const cache = await caches.open(META_CACHE);

  if (svc.static) {
    // No IIIF server behind this prefix: describe the source ourselves.
    try {
      await wasmReady;
      const entry = await getSource(svc.source);
      if (entry.passthrough) throw new Error(entry.reason);
      return new Response(entry.src.infoJson(m.base), {
        headers: { 'Content-Type': 'application/json', 'X-IIIF-Renderer': 'wasm', ...CORS },
      });
    } catch (e) {
      return new Response(`Cannot open source for ${m.base}: ${e.message || e}`, { status: 502, headers: CORS });
    }
  }

  // Network first: the server's info.json is authoritative (ids, tiles...).
  try {
    const res = await fetch(req);
    if (res.ok && res.type !== 'opaque') {
      cache.put(req.url, res.clone()).catch(() => {});
      const info = await res.clone().json().catch(() => null);
      let resolved = svc;
      // A fresh info.json is authoritative for discovery: (re)prime the
      // resolution so tiles don't refetch it and stale verdicts are replaced.
      if (CONFIG.discover && !templateFor(m.base)) {
        resolved = discoverSource(info, req.url);
        serviceCache.set(m.base, Promise.resolve(resolved));
        if (resolved.source) noSource.delete(m.base);
        else noSource.add(m.base);
      }
      const upgraded = info && resolved.source ? await upgradeInfo(info, resolved) : null;
      if (upgraded) return upgraded;
    }
    return res;
  } catch (err) {
    const cached = await cache.match(req.url);
    if (cached) {
      const info = await cached.clone().json().catch(() => null);
      const resolved = svc.source ? svc : discoverSource(info, req.url);
      return (info && resolved.source && (await upgradeInfo(info, resolved))) || cached;
    }
    // Offline and never seen: synthesise from an already-open source.
    const entry = svc.source && sources.get(svc.source);
    const e = entry && (await entry.catch(() => null));
    if (e && e.src && e.src.isOpen) {
      return new Response(e.src.infoJson(m.base), { headers: { 'Content-Type': 'application/json', ...CORS } });
    }
    throw err;
  }
}

const LEVEL2_FEATURES = [
  'regionByPct', 'regionByPx', 'regionSquare', 'sizeByW', 'sizeByH', 'sizeByPct', 'sizeByWh',
  'sizeByConfinedWh', 'sizeUpscaling', 'rotationBy90s', 'rotationArbitrary', 'mirroring',
];

/**
 * A static level 0 service (e.g. GitHub Pages) can publish just preview sizes
 * plus a source image service. For pages controlled by this worker we
 * can do better: declare a tile grid and level 2 features, which the worker
 * renders. Only done when the source actually opens and has the right size,
 * so a viewer is never promised tiles that would 404.
 * `resolved` is a resolution ({ source, expect }). Returns null to leave the
 * response untouched.
 */
async function upgradeInfo(info, resolved) {
  if (!CONFIG.upgradeInfo || !enabled) return null;
  const tiled = Array.isArray(info.tiles) && info.tiles.length > 0;
  const level0 = /level0/.test(String(info.profile || ''));
  if (tiled && !level0) return null; // already a capable server
  if (!info.width || !info.height) return null;
  try {
    await wasmReady;
    if (wasmBroken || !wasm) return null;
    const entry = await getSource(resolved.source);
    if (entry.passthrough || sizeMismatch(entry, resolved.expect)) return null;
  } catch {
    return null;
  }
  const tile = 512;
  const scaleFactors = [1];
  while (Math.ceil(info.width / scaleFactors.at(-1)) > tile || Math.ceil(info.height / scaleFactors.at(-1)) > tile) {
    scaleFactors.push(scaleFactors.at(-1) * 2);
  }
  const v3 = !info['@id'];
  // Replace the published preview sizes with one size per scale factor. Viewers
  // (OpenSeadragon) read `sizes` as the exact level sizes when the counts line up,
  // so previews that don't match the scale factors would distort every tile.
  const sizes = scaleFactors
    .slice(1)
    .reverse()
    .map((sf) => ({ ...(v3 ? { type: 'Size' } : {}), width: Math.ceil(info.width / sf), height: Math.ceil(info.height / sf) }));
  const out = { ...info, tiles: [{ width: tile, height: tile, scaleFactors }], sizes };
  if (!sizes.length) delete out.sizes;
  if (v3) {
    out.profile = 'level2';
    out.extraFeatures = [...new Set([...(info.extraFeatures || []), ...LEVEL2_FEATURES])];
    out.extraQualities = [...new Set([...(info.extraQualities || []), 'color', 'gray', 'bitonal'])];
    out.extraFormats = [...new Set([...(info.extraFormats || []), 'png', 'webp'])];
  } else {
    out.profile = ['http://iiif.io/api/image/2/level2.json'];
  }
  stats.upgradedInfo = (stats.upgradedInfo || 0) + 1;
  return new Response(JSON.stringify(out), {
    headers: { 'Content-Type': 'application/json', 'X-IIIF-Renderer': 'wasm-upgraded', ...CORS },
  });
}

async function handleImage(req, url, m) {
  await settingsReady;
  if (!enabled) return fetch(req);
  const cacheKey = url.origin + url.pathname;
  const t0 = performance.now();
  let svc = { static: false };
  // With no IIIF server behind a static prefix there is nothing to fall back to.
  const fallback = (reason) =>
    svc.static
      ? (report('errors', cacheKey, { reason }),
        new Response(`Client-side rendering failed: ${reason}`, { status: 502, headers: { 'Content-Type': 'text/plain', ...CORS } }))
      : passthrough(req, cacheKey, reason);

  try {
    svc = await resolveService(m.base);
    if (!svc.source) return passthrough(req, cacheKey, svc.reason);

    await wasmReady;
    if (wasmBroken || !wasm) return fallback('wasm unavailable');

    const entry = await getSource(svc.source);
    if (entry.passthrough) return fallback(entry.reason);
    const mismatch = sizeMismatch(entry, svc.expect);
    if (mismatch) {
      // Never render this service from that file (also shown by IIIFWasm.stats()).
      serviceCache.set(m.base, Promise.resolve({ source: null, reason: mismatch }));
      noSource.add(m.base);
      return fallback(mismatch);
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
    if (out.status === 'ok') {
      const body = out.takeBytes();
      const headers = {
        'Content-Type': out.contentType,
        'Content-Length': String(body.byteLength),
        'Cache-Control': 'public, max-age=86400',
        'X-IIIF-Renderer': 'wasm',
        ...CORS,
      };
      out.free();
      const res = new Response(body, { status: 200, headers });
      tiles.put(tileKey, res.clone()).then(trimTileCache).catch(() => {});
      const ms = performance.now() - t0;
      stats.renderMs += ms;
      report('wasm', cacheKey, { ms: Math.round(ms), source: entry.src.kind });
      return res;
    }
    if (out.status === 'bad_request') {
      const msg = out.message;
      out.free();
      report('badRequest', cacheKey);
      return new Response(msg, { status: 400, headers: { 'Content-Type': 'text/plain', ...CORS } });
    }
    const reason = `${out.status}: ${out.message}`;
    out.free();
    return fallback(reason);
  } catch (err) {
    if (err instanceof WebAssembly.RuntimeError) {
      // A trap leaves the instance in an undefined state; stop using it.
      wasmBroken = true;
      sources.clear();
    }
    stats.errors++;
    console.warn('[iiif-wasm] render failed', cacheKey, err);
    return fallback(String(err));
  }
}

const recentFallbacks = []; // last few { url, reason } for debugging via IIIFWasm.stats()

async function passthrough(req, url, reason) {
  log('server:', url, reason);
  recentFallbacks.push({ url, reason });
  if (recentFallbacks.length > 20) recentFallbacks.shift();
  report('server', url, { reason });
  return fetch(req);
}

// ---------------------------------------------------------------------------
// Sources (one per identifier), kept open in an LRU
// ---------------------------------------------------------------------------

const sources = new Map(); // sourceUrl -> Promise<entry>
// sourceUrl -> how it is read, e.g. "jp2: ranged, tiled" (shown by IIIFWasm.stats()).
const sourceModes = new Map();

function getSource(key) {
  let p = sources.get(key);
  if (p) {
    sources.delete(key); // refresh LRU position
    sources.set(key, p);
    return p;
  }
  p = openSource(key).catch((e) => ({ passthrough: true, reason: String(e) }));
  sources.set(key, p);
  while (sources.size > CONFIG.maxOpenSources) {
    const [oldKey, oldP] = sources.entries().next().value;
    sources.delete(oldKey);
    oldP.then((e) => e.src && e.src.free()).catch(() => {});
  }
  return p;
}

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

  const first = await fetchRange(entry, 0, FIRST_READ, true);
  const total = first.total;
  const kind = wasm.sniffFormat(first.bytes.subarray(0, 32));
  log('open', url, kind, total, 'bytes');

  if (!wasm.canDecode(kind)) return { passthrough: true, reason: `format ${kind}` };

  if (wasm.supportsRanges(kind) && total > first.bytes.byteLength) {
    entry.src = wasm.IiifSource.ranged(total, CONFIG.maxPixels);
    entry.src.addRange(0, first.bytes);
    const opened = await renderWithData(entry, null);
    const status = opened.status;
    const reason = `${status}: ${opened.message}`;
    opened.free();
    if (status === 'ok') {
      sourceModes.set(url, `${kind}: ranged, ${entry.src.mode}`);
      return entry;
    }
    entry.src.free();
    entry.src = null;
    // A JP2 without a tile-part index: download it whole (below).
    if (status !== 'whole') return { passthrough: true, reason };
    log('whole', url, reason);
  }

  // Formats that need the whole file.
  if (total > CONFIG.maxSourceBytes) return { passthrough: true, reason: `source too large (${total} bytes)` };
  let bytes = first.bytes;
  if (total > bytes.byteLength) bytes = await fetchWhole(entry, first.bytes);
  try {
    entry.src = wasm.IiifSource.fromBytes(bytes, CONFIG.maxPixels);
  } catch (e) {
    return { passthrough: true, reason: String(e) };
  }
  sourceModes.set(url, `${kind}: whole file, ${entry.src.mode}`);
  return entry;
}

/**
 * Run `render(params)` (or `open()` when params is null), fetching any byte
 * blocks the decoder asks for, until it produces a final outcome.
 */
async function renderWithData(entry, params) {
  for (let round = 0; round < 64; round++) {
    const out = params === null ? entry.src.open() : entry.src.render(params);
    if (out.status !== 'need') return out;
    const blocks = Array.from(out.blocks);
    const flat = Array.from(out.ranges);
    out.free();
    const ranges = [];
    for (let i = 0; i + 1 < flat.length; i += 2) ranges.push([flat[i], flat[i + 1]]);
    await Promise.all([blocks.length && fetchBlocks(entry, blocks), ranges.length && fetchRanges(entry, ranges)]);
  }
  throw new Error('too many data round trips');
}

// ---------------------------------------------------------------------------
// Byte fetching: Cache API first, then HTTP Range requests (coalesced)
// ---------------------------------------------------------------------------

const blockKey = (entry, i) => `${entry.url}?iiif-wasm-block=${i}&v=${encodeURIComponent(entry.validator)}`;
const rangeKey = (entry, a, b) => `${entry.url}?iiif-wasm-range=${a}-${b}&v=${encodeURIComponent(entry.validator)}`;

/** Last-Modified/Content-Length validator; cached blocks are keyed by it so a changed master is never mixed with stale bytes. */
async function sourceValidator(url) {
  try {
    const res = await fetch(url, { method: 'HEAD' });
    if (!res.ok) throw new Error(`HEAD ${res.status}`);
    return [res.headers.get('etag'), res.headers.get('last-modified'), res.headers.get('content-length')].join('|');
  } catch (e) {
    if (e instanceof TypeError) {
      // Offline: fall back to the last validator we saw.
      const meta = await (await caches.open(META_CACHE)).match(`${url}?iiif-wasm-validator`);
      if (meta) return meta.text();
    }
    throw e;
  }
}

async function rememberValidator(entry) {
  const meta = await caches.open(META_CACHE);
  await meta.put(`${entry.url}?iiif-wasm-validator`, new Response(entry.validator));
}

async function fetchBlocks(entry, blocks) {
  const cache = await caches.open(SOURCE_CACHE);
  const missing = [];
  await Promise.all(
    blocks.map(async (i) => {
      if (entry.inflight.has(i)) return entry.inflight.get(i);
      const hit = await cache.match(blockKey(entry, i));
      if (hit) {
        entry.src.addBlocks(i, new Uint8Array(await hit.arrayBuffer()));
      } else {
        missing.push(i);
      }
    }),
  );
  missing.sort((a, b) => a - b);
  // Coalesce consecutive blocks into single Range requests.
  const runs = [];
  for (const i of missing) {
    const last = runs[runs.length - 1];
    if (last && last[1] === i - 1) last[1] = i;
    else runs.push([i, i]);
  }
  await Promise.all(
    runs.map(([a, b]) => {
      const p = fetchBlockRange(entry, a, b).then(({ bytes, firstBlock }) => {
        if (entry.src) entry.src.addBlocks(firstBlock, bytes);
      });
      for (let i = a; i <= b; i++) entry.inflight.set(i, p);
      return p.finally(() => {
        for (let i = a; i <= b; i++) entry.inflight.delete(i);
      });
    }),
  );
  // Blocks that were already in flight from another request.
  await Promise.all(blocks.map((i) => entry.inflight.get(i)).filter(Boolean));
}

/** Fetch blocks a..b (inclusive). Returns { bytes, firstBlock }. */
async function fetchBlockRange(entry, a, b) {
  const BS = wasm.blockSize();
  const cache = await caches.open(SOURCE_CACHE);
  const { bytes, total, offset } = await rangeRequest(entry, a * BS, (b + 1) * BS);

  // Store each complete block (and the trailing partial block at EOF).
  const puts = [];
  for (let pos = 0; pos < bytes.byteLength; pos += BS) {
    const i = (offset + pos) / BS;
    const chunk = bytes.subarray(pos, Math.min(pos + BS, bytes.byteLength));
    if (chunk.byteLength === BS || offset + pos + chunk.byteLength === total) {
      puts.push(cache.put(blockKey(entry, i), new Response(chunk.slice())));
    }
  }
  Promise.all(puts).catch(() => {});
  return { bytes, firstBlock: offset / BS };
}

/** Fetch the byte ranges `[start, end)` a JP2 asked for (already merged by the decoder). */
async function fetchRanges(entry, ranges) {
  await Promise.all(
    ranges.map(([a, b]) => {
      const key = `${a}-${b}`;
      if (!entry.inflight.has(key)) {
        const p = fetchRange(entry, a, b, false)
          .then(({ bytes, offset }) => entry.src && entry.src.addRange(offset, bytes))
          .finally(() => entry.inflight.delete(key));
        entry.inflight.set(key, p);
      }
      return entry.inflight.get(key);
    }),
  );
}

/**
 * Fetch bytes `[a, b)`, Cache API first. The first read of a source also
 * records the file's total size. Returns { bytes, total, offset }.
 */
async function fetchRange(entry, a, b, isFirst) {
  const cache = await caches.open(SOURCE_CACHE);
  const key = rangeKey(entry, a, b);
  const hit = await cache.match(key);
  const meta = isFirst ? await cache.match(`${key}&meta`) : null;
  if (hit && (!isFirst || meta)) {
    return { bytes: new Uint8Array(await hit.arrayBuffer()), total: meta ? Number(await meta.text()) : entry.length, offset: a };
  }
  const got = await rangeRequest(entry, a, b);
  const puts = [];
  if (got.offset === a) puts.push(cache.put(key, new Response(got.bytes.slice())));
  if (isFirst) {
    puts.push(cache.put(`${key}&meta`, new Response(String(got.total))));
    puts.push(rememberValidator(entry));
  }
  Promise.all(puts).catch(() => {});
  return got;
}

/** One HTTP Range request for `[start, end)`. Returns { bytes, total, offset }. */
async function rangeRequest(entry, start, end) {
  const res = await fetch(entry.url, { headers: { Range: `bytes=${start}-${end - 1}` } });
  stats.rangeRequests++;
  if (!res.ok) throw new Error(`source ${res.status}`);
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
  const key = `${entry.url}?iiif-wasm-whole&v=${encodeURIComponent(entry.validator)}`;
  const hit = await cache.match(key);
  if (hit) return new Uint8Array(await hit.arrayBuffer());
  const res = await fetch(entry.url, { headers: { Range: `bytes=${head.byteLength}-` } });
  if (!res.ok) throw new Error(`source ${res.status}`);
  const rest = new Uint8Array(await res.arrayBuffer());
  stats.rangeRequests++;
  stats.sourceBytes += rest.byteLength;
  let buf = rest;
  if (res.status === 206) {
    buf = new Uint8Array(head.byteLength + rest.byteLength);
    buf.set(head, 0);
    buf.set(rest, head.byteLength);
  }
  cache.put(key, new Response(buf.slice())).catch(() => {});
  return buf;
}

// ---------------------------------------------------------------------------
// Tile cache size control (the Cache API has no eviction of its own)
// ---------------------------------------------------------------------------

let putsSinceTrim = 0;
async function trimTileCache() {
  if (++putsSinceTrim < 100) return;
  putsSinceTrim = 0;
  const cache = await caches.open(TILE_CACHE);
  const keys = await cache.keys(); // insertion order
  const excess = keys.length - CONFIG.tileCacheEntries;
  for (let i = 0; i < excess; i++) await cache.delete(keys[i]);
}
