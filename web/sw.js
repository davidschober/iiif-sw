/*
 * IIIF client-side rendering Service Worker.
 *
 *   [ <img> / OpenSeadragon / Mirador / Clover / UV ]
 *        │ GET /iiif/3/{id}/{region}/{size}/{rotation}/{quality}.{format}
 *        ▼
 *   [ this Service Worker ] ── Cache API: rendered tiles + source blocks
 *        │ GET /source/{id}   (HTTP Range for TIFF, whole file otherwise)
 *        ▼
 *   [ iiif_wasm (Rust → WebAssembly) ] decode → region → size → rotate → quality → encode
 *        │
 *        ▼ synthesized 200 response (CORS enabled)
 *
 * Anything the WASM module can't handle (PDF pages, unsupported formats,
 * images over the pixel budget, `?iiif-wasm=off`) goes to the server untouched,
 * so registering this worker can never make a page worse.
 *
 * Configuration comes from the worker URL's query string (set by register.js):
 *   service=<image-service-prefix>|<source-prefix>   (repeatable)
 *   maxPixels=<n>       largest decode/output in pixels (default 40M)
 *   maxSourceMB=<n>     largest non-ranged source to download (default 200)
 *   tileCache=<n>       rendered tiles kept in the Cache API (default 3000)
 *   debug=1
 */

/* global wasm_bindgen */
'use strict';

importScripts('pkg/iiif_wasm.js');

const VERSION = 'v1';
const TILE_CACHE = `iiif-wasm-tiles-${VERSION}`;
const SOURCE_CACHE = `iiif-wasm-sources-${VERSION}`;
const META_CACHE = `iiif-wasm-meta-${VERSION}`;
const SETTINGS_KEY = new URL('__iiif-wasm/settings', self.registration.scope).href;

const params = new URL(self.location.href).searchParams;
const CONFIG = {
  services: parseServices(params.getAll('service')),
  maxPixels: Number(params.get('maxPixels')) || 40_000_000,
  maxSourceBytes: (Number(params.get('maxSourceMB')) || 200) * 1024 * 1024,
  tileCacheEntries: Number(params.get('tileCache')) || 3000,
  maxOpenSources: 6,
  debug: params.get('debug') === '1',
};

function parseServices(list) {
  const origin = self.location.origin;
  const services = list
    .map((s) => s.split('|'))
    .filter((p) => p.length === 2)
    .map(([image, source]) => ({ image: new URL(image, origin).href, source: new URL(source, origin).href }));
  if (!services.length) services.push({ image: `${origin}/iiif/3/`, source: `${origin}/source/` });
  return services;
}

const log = (...a) => CONFIG.debug && console.log('[iiif-wasm]', ...a);

// ---------------------------------------------------------------------------
// WASM bootstrap
// ---------------------------------------------------------------------------

let wasm = null; // the wasm_bindgen namespace once initialised
let wasmBroken = false;
const wasmReady = wasm_bindgen({ module_or_path: 'pkg/iiif_wasm_bg.wasm' })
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
const settingsReady = caches
  .open(META_CACHE)
  .then((c) => c.match(SETTINGS_KEY))
  .then((r) => (r ? r.json() : null))
  .then((s) => {
    if (s && typeof s.enabled === 'boolean') enabled = s.enabled;
  })
  .catch(() => {});

const stats = { wasm: 0, cache: 0, server: 0, badRequest: 0, errors: 0, sourceBytes: 0, rangeRequests: 0, renderMs: 0 };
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
      case 'stats':
        reply({ enabled, stats: { ...stats }, config: CONFIG, wasm: !!wasm && !wasmBroken, sources: [...sources.keys()], recentFallbacks });
        break;
      case 'set-enabled':
        enabled = !!msg.value;
        await (await caches.open(META_CACHE)).put(SETTINGS_KEY, new Response(JSON.stringify({ enabled })));
        reply({ enabled });
        break;
      case 'clear':
        for (const entry of sources.values()) entry.then((e) => e.src && e.src.free()).catch(() => {});
        sources.clear();
        await Promise.all([caches.delete(TILE_CACHE), caches.delete(SOURCE_CACHE)]);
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

/** Split a URL into { service, identifier, params | info }. */
function matchIiif(url) {
  const service = CONFIG.services.find((s) => url.href.startsWith(s.image));
  if (!service) return null;
  const rest = url.href.slice(service.image.length).split(/[?#]/)[0];
  const segs = rest.split('/');
  if (segs.length >= 2 && segs[segs.length - 1] === 'info.json') {
    return { service, identifier: segs.slice(0, -1).join('/'), info: true };
  }
  if (segs.length >= 5 && /^[a-z]+\.[a-z0-9]+$/.test(segs[segs.length - 1])) {
    let decoded;
    try {
      decoded = segs.slice(-4).map(decodeURIComponent).join('/');
    } catch {
      return null;
    }
    return { service, identifier: segs.slice(0, -4).join('/'), params: decoded };
  }
  return null;
}

self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') return;
  const url = new URL(req.url);
  if (url.searchParams.get('iiif-wasm') === 'off') return; // explicit bypass
  const m = matchIiif(url);
  if (!m) return;
  if (m.info) {
    event.respondWith(handleInfo(req, m));
  } else {
    event.respondWith(handleImage(req, url, m));
  }
});

const CORS = { 'Access-Control-Allow-Origin': '*', 'Access-Control-Expose-Headers': 'X-IIIF-Renderer' };

async function handleInfo(req, m) {
  // Network first: the server's info.json is authoritative (ids, tiles...).
  const cache = await caches.open(META_CACHE);
  try {
    const res = await fetch(req);
    if (res.ok) cache.put(req.url, res.clone());
    return res;
  } catch (err) {
    const cached = await cache.match(req.url);
    if (cached) return cached;
    // Offline and never seen: synthesise from an already-open source.
    const entry = sources.get(sourceUrl(m));
    const e = entry && (await entry.catch(() => null));
    if (e && e.src && e.src.isOpen) {
      const id = m.service.image + m.identifier;
      return new Response(e.src.infoJson(id), { headers: { 'Content-Type': 'application/json', ...CORS } });
    }
    throw err;
  }
}

async function handleImage(req, url, m) {
  await settingsReady;
  if (!enabled) return fetch(req);
  const cacheKey = url.origin + url.pathname;
  const t0 = performance.now();

  try {
    const tiles = await caches.open(TILE_CACHE);
    const hit = await tiles.match(cacheKey);
    if (hit) {
      report('cache', cacheKey);
      return hit;
    }

    await wasmReady;
    if (wasmBroken || !wasm) return passthrough(req, cacheKey, 'wasm unavailable');

    const entry = await getSource(m);
    if (entry.passthrough) return passthrough(req, cacheKey, entry.reason);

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
      tiles.put(cacheKey, res.clone()).then(trimTileCache).catch(() => {});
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
    return passthrough(req, cacheKey, reason);
  } catch (err) {
    if (err instanceof WebAssembly.RuntimeError) {
      // A trap leaves the instance in an undefined state; stop using it.
      wasmBroken = true;
      sources.clear();
    }
    stats.errors++;
    console.warn('[iiif-wasm] render failed, using server', cacheKey, err);
    return passthrough(req, cacheKey, String(err));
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

function sourceUrl(m) {
  return m.service.source + m.identifier;
}

function getSource(m) {
  const key = sourceUrl(m);
  let p = sources.get(key);
  if (p) {
    sources.delete(key); // refresh LRU position
    sources.set(key, p);
    return p;
  }
  p = openSource(key, m.identifier).catch((e) => ({ passthrough: true, reason: String(e) }));
  sources.set(key, p);
  while (sources.size > CONFIG.maxOpenSources) {
    const [oldKey, oldP] = sources.entries().next().value;
    sources.delete(oldKey);
    oldP.then((e) => e.src && e.src.free()).catch(() => {});
  }
  return p;
}

async function openSource(url, identifier) {
  // PDFs are paged by the server (`file.pdf:page:N`); never fetch them raw.
  if (identifier.includes(':page:') || /\.pdf$/i.test(identifier)) {
    return { passthrough: true, reason: 'pdf' };
  }
  const validator = await sourceValidator(url);
  const entry = { url, inflight: new Map(), validator, src: null };

  const first = await fetchBlockRange(entry, 0, 0, true);
  const total = first.total;
  const kind = wasm.sniffFormat(first.bytes.subarray(0, 32));
  log('open', url, kind, total, 'bytes');

  if (!wasm.canDecode(kind)) return { passthrough: true, reason: `format ${kind}` };

  if (wasm.supportsRanges(kind) && total > first.bytes.byteLength) {
    entry.src = wasm.IiifSource.ranged(total, CONFIG.maxPixels);
    entry.src.addBlocks(0, first.bytes);
    const opened = await renderWithData(entry, null);
    if (opened.status !== 'ok') {
      const reason = `${opened.status}: ${opened.message}`;
      opened.free();
      entry.src.free();
      return { passthrough: true, reason };
    }
    opened.free();
    return entry;
  }

  // Formats that need the whole file.
  if (total > CONFIG.maxSourceBytes) return { passthrough: true, reason: `source too large (${total} bytes)` };
  let bytes = first.bytes;
  if (total > bytes.byteLength) bytes = await fetchWhole(entry);
  try {
    entry.src = wasm.IiifSource.fromBytes(bytes, CONFIG.maxPixels);
  } catch (e) {
    return { passthrough: true, reason: String(e) };
  }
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
    out.free();
    await fetchBlocks(entry, blocks);
  }
  throw new Error('too many data round trips');
}

// ---------------------------------------------------------------------------
// Byte fetching: Cache API first, then HTTP Range requests (coalesced)
// ---------------------------------------------------------------------------

const blockKey = (entry, i) => `${entry.url}?iiif-wasm-block=${i}&v=${encodeURIComponent(entry.validator)}`;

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
      const p = fetchBlockRange(entry, a, b, false).then(({ bytes, firstBlock }) => {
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

/** Fetch blocks a..b (inclusive). Returns { bytes, total }. */
async function fetchBlockRange(entry, a, b, isFirst) {
  const BS = wasm.blockSize();
  const cache = await caches.open(SOURCE_CACHE);

  if (isFirst) {
    const hit = await cache.match(blockKey(entry, 0));
    const meta = await cache.match(`${blockKey(entry, 0)}&meta`);
    if (hit && meta) {
      return { bytes: new Uint8Array(await hit.arrayBuffer()), total: Number(await meta.text()), firstBlock: 0 };
    }
  }

  const start = a * BS;
  const end = (b + 1) * BS - 1;
  const res = await fetch(entry.url, { headers: { Range: `bytes=${start}-${end}` } });
  stats.rangeRequests++;
  if (!res.ok) throw new Error(`source ${res.status}`);
  const bytes = new Uint8Array(await res.arrayBuffer());
  stats.sourceBytes += bytes.byteLength;

  let total;
  let offset = start;
  if (res.status === 206) {
    const cr = res.headers.get('content-range') || '';
    total = Number(cr.split('/')[1]);
    if (!Number.isFinite(total)) throw new Error('missing Content-Range total');
  } else {
    // Server ignored the Range header and sent the whole file.
    total = bytes.byteLength;
    offset = 0;
  }

  // Store each complete block (and the trailing partial block at EOF).
  const puts = [];
  for (let pos = 0; pos < bytes.byteLength; pos += BS) {
    const i = (offset + pos) / BS;
    const chunk = bytes.subarray(pos, Math.min(pos + BS, bytes.byteLength));
    if (chunk.byteLength === BS || offset + pos + chunk.byteLength === total) {
      puts.push(cache.put(blockKey(entry, i), new Response(chunk.slice())));
    }
  }
  if (isFirst) {
    puts.push(cache.put(`${blockKey(entry, 0)}&meta`, new Response(String(total))));
    puts.push(rememberValidator(entry));
  }
  Promise.all(puts).catch(() => {});

  return { bytes, total, firstBlock: offset / BS };
}

/** Whole-file download for formats without random access (JPEG, PNG, JP2...). */
async function fetchWhole(entry) {
  const cache = await caches.open(SOURCE_CACHE);
  const key = `${entry.url}?iiif-wasm-whole&v=${encodeURIComponent(entry.validator)}`;
  const hit = await cache.match(key);
  if (hit) return new Uint8Array(await hit.arrayBuffer());
  const res = await fetch(entry.url);
  if (!res.ok) throw new Error(`source ${res.status}`);
  const buf = await res.arrayBuffer();
  stats.sourceBytes += buf.byteLength;
  cache.put(key, new Response(buf.slice(0))).catch(() => {});
  return new Uint8Array(buf);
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
