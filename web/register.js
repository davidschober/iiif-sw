/*
 * Drop-in registration for client-side IIIF rendering.
 *
 *   <script src="/iiif-wasm/register.js" data-badge></script>
 *   <script>
 *     IIIFWasm.ready.then(() => startMyViewer());
 *   </script>
 *
 * Optional data attributes:
 *   data-template="<image-service prefix>|<source URL template with {id}>"
 *                 Map image services to raw source files, e.g.
 *                 "https://iiif.x.org/iiif/3/|https://bucket.s3.amazonaws.com/{id}".
 *                 Separate several pairs with spaces. Without a template the worker
 *                 looks for a source image service in each service's info.json
 *                 (docs/source-service.md).
 *   data-static="<prefix>|<source template>"   like data-template, but there is no IIIF
 *                 server behind the prefix: the worker also answers info.json.
 *   data-service="<prefix>|<source prefix>"    shorthand for data-template="<prefix>|<source prefix>{id}"
 *   data-sw="/iiif-sw.js"   same-origin worker URL. Needed when this script is loaded from
 *                 another origin (CDN or image server): host a one-line shim at that URL:
 *                   self.IIIF_WASM_BASE = 'https://cdn.example/iiif-wasm/';
 *                   importScripts(self.IIIF_WASM_BASE + 'sw.js');
 *   data-scope="/"          Service Worker scope (default "/" for the bundled worker, retried as
 *                 the worker's own directory if the server doesn't allow it; the shim's
 *                 directory when data-sw is used, e.g. a GitHub Pages project path)
 *   data-max-pixels="40000000"
 *   data-search="all"       IIIF Content Search answered in the browser (docs/search-service.md):
 *                 all     (default) services with the iiif-sw search profile, and other advertised
 *                         search services too (falling back to their server on any failure)
 *                 client  only services with the iiif-sw search profile (keep your search server)
 *                 off     no search: the worker only handles tiles
 *   data-tiles="off"        no client-side tile rendering (search only; the image WASM isn't loaded)
 *   data-no-discover        don't fetch info.json looking for source files
 *   data-debug              verbose console logging in the worker
 *   data-badge              show a small live status panel (WASM / cache / server counts)
 *   data-reload             on a visitor's first page view the worker isn't controlling the page
 *                 yet, so viewers that start immediately (and can't wait for IIIFWasm.ready)
 *                 only see what the server publishes. Reload once when the worker takes over.
 *
 * `IIIFWasm.ready` always resolves (never rejects): if Service Workers are
 * unavailable the page simply keeps using the server for every tile.
 */
(function () {
  'use strict';
  const script = document.currentScript;
  const ds = (script && script.dataset) || {};
  const base = new URL('.', script ? script.src : location.href);

  // Only process-wide options go in the worker URL (changing it re-installs the
  // worker); per-page source templates are sent at runtime with 'configure'.
  const swUrl = new URL(ds.sw || 'sw.js', ds.sw ? location.href : base);
  if (ds.maxPixels) swUrl.searchParams.set('maxPixels', ds.maxPixels);
  if ('noDiscover' in ds) swUrl.searchParams.set('discover', '0');
  if ('debug' in ds) swUrl.searchParams.set('debug', '1');
  if (ds.search) swUrl.searchParams.set('search', ds.search);
  if (ds.tiles) swUrl.searchParams.set('tiles', ds.tiles);
  // A worker may only control paths at or below its own directory unless the
  // server sends `Service-Worker-Allowed` (rust-iiif does; GitHub Pages can't).
  // Default: the whole origin for the bundled worker, the shim's directory for data-sw.
  const dirScope = new URL('./', swUrl).pathname;
  const scope = ds.scope || (ds.sw ? dirScope : '/');

  const pairs = (v) => (v || '').split(/\s+/).filter(Boolean).map((p) => p.split('|')).filter((p) => p.length === 2);
  const abs = (u) => new URL(u, location.href).href.replace('%7Bid%7D', '{id}');
  const templates = [
    ...pairs(ds.template).map(([prefix, source]) => ({ prefix: abs(prefix), source: abs(source) })),
    ...pairs(ds.service).map(([prefix, source]) => ({ prefix: abs(prefix), source: abs(source) + '{id}' })),
    ...pairs(ds.static).map(([prefix, source]) => ({ prefix: abs(prefix), source: abs(source), static: true })),
  ];

  const listeners = new Set();
  if ('BroadcastChannel' in window) {
    new BroadcastChannel('iiif-wasm').onmessage = (e) => listeners.forEach((fn) => fn(e.data));
  }

  function send(msg) {
    const ctrl = navigator.serviceWorker && navigator.serviceWorker.controller;
    if (!ctrl) return Promise.resolve(null);
    return new Promise((resolve) => {
      const ch = new MessageChannel();
      ch.port1.onmessage = (e) => resolve(e.data);
      ctrl.postMessage(msg, [ch.port2]);
      setTimeout(() => resolve(null), 3000);
    });
  }

  const wasControlled = !!(navigator.serviceWorker && navigator.serviceWorker.controller);

  const ready = (async () => {
    if (!('serviceWorker' in navigator)) return { active: false, reason: 'Service Workers not supported' };
    if (!window.isSecureContext) return { active: false, reason: 'needs https:// or localhost' };
    if (new URL(swUrl).origin !== location.origin) {
      return { active: false, reason: 'worker must be same-origin: host a shim and set data-sw (see register.js)' };
    }
    try {
      let registration;
      try {
        // updateViaCache 'none': update checks fetch sw.js and everything it imports (sw-lib.js,
        // the WASM glue, a site's shim's sw.js) past the HTTP cache, so a new release never runs
        // with a stale piece of the last one.
        registration = await navigator.serviceWorker.register(swUrl.href, { scope, updateViaCache: 'none' });
      } catch (e) {
        if (ds.scope || scope === dirScope) throw e;
        // Scope not allowed by the server: fall back to the worker's directory.
        registration = await navigator.serviceWorker.register(swUrl.href, { scope: dirScope, updateViaCache: 'none' });
      }
      if (!navigator.serviceWorker.controller) {
        // First visit: wait for the worker to claim this page (or give up quietly).
        await new Promise((resolve) => {
          navigator.serviceWorker.addEventListener('controllerchange', resolve, { once: true });
          setTimeout(resolve, 5000);
        });
      }
      const active = !!navigator.serviceWorker.controller;
      if (active && templates.length) await send({ type: 'configure', templates });
      if (active && !wasControlled && 'reload' in ds) {
        // Once per tab session, so a worker that never sticks can't cause a loop.
        let reloaded = true;
        try {
          reloaded = sessionStorage.getItem('iiif-wasm-reloaded') === '1';
          sessionStorage.setItem('iiif-wasm-reloaded', '1');
        } catch (_) {}
        if (!reloaded) {
          location.reload();
          return new Promise(() => {}); // the page is going away
        }
      }
      return {
        active,
        registration,
        reason: active ? '' : 'page not controlled (hard reload bypasses Service Workers - reload normally)',
      };
    } catch (e) {
      console.warn('[iiif-wasm] registration failed', e);
      return { active: false, reason: String(e) };
    }
  })();

  const api = {
    ready,
    /** { version, enabled, stats, config, wasm, sources, services } from the worker. */
    stats: () => send({ type: 'stats' }),
    /** Turn client-side rendering on/off (persists across reloads). */
    setEnabled: (value) => send({ type: 'set-enabled', value }),
    /** Drop all cached tiles and source bytes. */
    clearCache: () => send({ type: 'clear' }),
    /** Subscribe to per-request events: { kind: 'wasm'|'cache'|'server'|'badRequest'|'search'|'errors', url, ms, stats }. */
    onTile: (fn) => (listeners.add(fn), () => listeners.delete(fn)),
    /** Add source templates at runtime: [{ prefix, source, static }]. */
    configure: (templates) => send({ type: 'configure', templates }),
    /** URL that always goes to the server (bypasses the worker). */
    serverUrl: (url) => {
      const u = new URL(url, location.href);
      u.searchParams.set('iiif-wasm', 'off');
      return u.href;
    },
  };
  window.IIIFWasm = api;

  if ('badge' in ds) {
    const mount = () => mountBadge(api);
    if (document.body) mount();
    else document.addEventListener('DOMContentLoaded', mount);
  }

  function mountBadge(api) {
    const el = document.createElement('div');
    el.setAttribute('role', 'status');
    el.style.cssText = [
      'position:fixed', 'right:12px', 'bottom:12px', 'z-index:2147483647',
      'font:12px/1.4 ui-monospace,SFMono-Regular,Menlo,monospace', 'color:#e8eaed',
      'background:rgba(20,22,26,.92)', 'border:1px solid rgba(255,255,255,.15)', 'border-radius:8px',
      'padding:8px 10px', 'box-shadow:0 4px 16px rgba(0,0,0,.3)', 'min-width:210px', 'max-width:calc(100vw - 24px)',
    ].join(';');
    el.innerHTML =
      '<div style="display:flex;justify-content:space-between;gap:8px;align-items:center">' +
      '<strong>IIIF WASM</strong><span data-k="state">starting…</span></div>' +
      '<div data-k="counts" style="margin-top:4px">wasm 0 · cache 0 · server 0</div>' +
      '<div data-k="last" style="opacity:.7;white-space:nowrap;overflow:hidden;text-overflow:ellipsis"></div>' +
      '<div style="display:flex;gap:6px;margin-top:6px">' +
      '<button data-k="toggle" type="button">Disable</button><button data-k="clear" type="button">Clear cache</button></div>';
    for (const b of el.querySelectorAll('button')) {
      b.style.cssText = 'font:inherit;color:inherit;background:rgba(255,255,255,.1);border:1px solid rgba(255,255,255,.2);border-radius:4px;padding:2px 8px;cursor:pointer';
    }
    document.body.appendChild(el);
    const $ = (k) => el.querySelector(`[data-k="${k}"]`);
    let enabled = true;
    const showEnabled = (on) => {
      enabled = on;
      $('state').textContent = on ? 'active' : 'disabled';
      $('state').style.color = on ? '#81c995' : '#fbbc04';
      $('toggle').textContent = on ? 'Disable' : 'Enable';
    };
    const paint = (s) => {
      if (!s) return;
      $('counts').textContent =
        `wasm ${s.wasm || 0} · cache ${s.cache || 0} · server ${s.server || 0}` + (s.search ? ` · search ${s.search}` : '');
    };
    api.ready.then(async (r) => {
      if (!r.active) {
        $('state').textContent = 'inactive';
        $('last').textContent = r.reason;
        $('state').style.color = '#fbbc04';
        return;
      }
      const info = await api.stats();
      showEnabled(!info || info.enabled);
      if (info) paint(info.stats);
    });
    api.onTile((e) => {
      paint(e.stats);
      const name = decodeURIComponent(e.url.split('/iiif/3/').pop() || e.url);
      $('last').textContent = `${e.kind}${e.ms != null ? ` ${e.ms}ms` : ''} ${name}`;
      $('last').title = e.reason || '';
    });
    $('toggle').onclick = async () => {
      await api.setEnabled(!enabled);
      showEnabled(!enabled);
    };
    $('clear').onclick = async () => {
      await api.clearCache();
      paint({});
      $('last').textContent = 'cache cleared';
    };
  }
})();
