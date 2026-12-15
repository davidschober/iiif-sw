/*
 * Pure helpers for sw.js: IIIF URL parsing, source templates, source discovery,
 * info.json upgrading, reading a WASM Outcome, and content search routing. Nothing here touches Service
 * Worker or WASM state, so the tests in web/test can load it in Node.
 *
 * Loaded by sw.js with importScripts (as self.IIIFWasmLib); in Node, require() it.
 */
(function (root) {
  'use strict';

  /** `Outcome.status` values (see crates/iiif-wasm/src/lib.rs). */
  const STATUS = Object.freeze({
    OK: 'ok',
    NEED: 'need', // fetch `ranges`, then retry
    WHOLE: 'whole', // download the whole file and reopen it in memory
    FALLBACK: 'fallback', // valid request the module won't render
    BAD_REQUEST: 'bad_request',
    ERROR: 'error',
  });

  const QUALITY_FORMAT = /^(default|color|gray|bitonal)\.(jpg|jpeg|png|webp|gif|tif|tiff|jp2|pdf)$/;
  const ROTATION = /^!?\d+(\.\d+)?$/;

  /**
   * Recognise IIIF Image API URLs on any host:
   *   {base}/info.json                                   -> { base, info: true }
   *   {base}/{region}/{size}/{rotation}/{quality}.{fmt}  -> { base, params }
   *   anything else                                      -> null
   */
  function parseIiifUrl(url) {
    const path = url.origin + url.pathname;
    if (path.endsWith('/info.json')) {
      const base = path.slice(0, -'/info.json'.length);
      return base.length > url.origin.length + 1 ? { base, info: true } : null;
    }
    const segs = path.split('/');
    if (segs.length < 8) return null; // "https:", "", host, id, + 4 params
    let tail;
    try {
      tail = segs.slice(-4).map(decodeURIComponent);
    } catch {
      return null;
    }
    if (!QUALITY_FORMAT.test(tail[3]) || !ROTATION.test(tail[2])) return null;
    return { base: segs.slice(0, -4).join('/'), params: tail.join('/') };
  }

  /**
   * A template as the worker uses it: absolute prefix, absolute source with
   * `{id}` (appended when missing), `static` as a boolean. Null if incomplete.
   */
  function normalizeTemplate(t, origin) {
    if (!t || !t.prefix || !t.source) return null;
    const source = t.source.includes('{id}') ? t.source : `${t.source}{id}`;
    return {
      prefix: new URL(t.prefix, origin).href,
      source: source.startsWith('http') ? source : new URL(source, origin).href.replace('%7Bid%7D', '{id}'),
      static: !!t.static,
    };
  }

  /** `templates` with `t` added (replacing one with the same prefix), most specific prefix first. */
  function withTemplate(templates, t, origin) {
    const tpl = normalizeTemplate(t, origin);
    if (!tpl) return templates;
    return [...templates.filter((x) => x.prefix !== tpl.prefix), tpl].sort((a, b) => b.prefix.length - a.prefix.length);
  }

  function templateFor(templates, base) {
    return templates.find((t) => (base + '/').startsWith(t.prefix));
  }

  /** The source URL a template gives an image service. */
  function sourceFromTemplate(t, base) {
    const id = (base + '/').slice(t.prefix.length).replace(/\/$/, '');
    return t.source.replace('{id}', id);
  }

  /**
   * The source image service advertised in info.json (`profile` in `profiles`,
   * docs/source-service.md), as a resolution:
   *   { source, via: 'service', expect: { width, height } }  or  { source: null, reason }.
   * `expect` is the full-resolution size the file must have to be used.
   */
  function discoverSource(info, infoUrl, profiles) {
    if (!info || typeof info !== 'object') return { source: null, reason: 'unreadable info.json' };
    const id = (o) => o.id || o['@id'];
    const size = (o) => (Number.isInteger(o.width) && Number.isInteger(o.height) ? { width: o.width, height: o.height } : null);
    const infoSize = size(info);
    const svc = [].concat(info.service || []).find((s) => s && id(s) && [].concat(s.profile || []).some((p) => profiles.includes(p)));
    if (!svc) return { source: null, reason: 'no source image service in info.json' };
    const declared = size(svc);
    if (declared && infoSize && (declared.width !== infoSize.width || declared.height !== infoSize.height)) {
      return { source: null, reason: `source service is ${declared.width}x${declared.height}, info.json ${infoSize.width}x${infoSize.height}` };
    }
    return { source: new URL(id(svc), infoUrl).href, via: 'service', expect: declared || infoSize };
  }

  /** Why a source of `size` can't stand in for an image service of `expect`, or null if it can. */
  function sizeMismatch(size, expect) {
    if (!expect || !size.width || !size.height) return null;
    return size.width === expect.width && size.height === expect.height
      ? null
      : `source is ${size.width}x${size.height}, info.json ${expect.width}x${expect.height}`;
  }

  const LEVEL2_FEATURES = [
    'regionByPct', 'regionByPx', 'regionSquare', 'sizeByW', 'sizeByH', 'sizeByPct', 'sizeByWh',
    'sizeByConfinedWh', 'sizeUpscaling', 'rotationBy90s', 'rotationArbitrary', 'mirroring',
  ];

  /**
   * A level 0 or untiled info.json rewritten to declare a `tile`-pixel grid and
   * level 2 features, which the worker renders. Null when the service is already
   * tiled above level 0, or has no size.
   */
  function upgradedInfo(info, tile) {
    const tiled = Array.isArray(info.tiles) && info.tiles.length > 0;
    const level0 = /level0/.test(String(info.profile || ''));
    if ((tiled && !level0) || !info.width || !info.height) return null;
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
    return out;
  }

  /**
   * Copy a WASM `Outcome` into a plain object and free it:
   * { status, message, ranges: [[start, end], ...], contentType, bytes }.
   * `bytes` is only set for "ok".
   */
  function readOutcome(out) {
    try {
      const flat = Array.from(out.ranges);
      const ranges = [];
      for (let i = 0; i + 1 < flat.length; i += 2) ranges.push([flat[i], flat[i + 1]]);
      const status = out.status;
      return {
        status,
        message: out.message,
        ranges,
        contentType: out.contentType,
        bytes: status === STATUS.OK ? out.takeBytes() : null,
      };
    } finally {
      out.free();
    }
  }

  /** A boolean option that defaults to on: `name=0` (or `off`, `false`) in the worker URL or `false` in the config turns it off. */
  function flag(params, opts, name) {
    const v = params.get(name);
    return v ? !['0', 'off', 'false'].includes(v) : opts[name] !== false;
  }

  /** One of `allowed` from the worker URL, then the config, then `fallback`. */
  function choice(params, opts, name, allowed, fallback) {
    for (const v of [params.get(name), opts[name]]) if (allowed.includes(v)) return v;
    return fallback;
  }

  // ---------------------------------------------------------------------------
  // Content search (docs/search-service.md)
  // ---------------------------------------------------------------------------

  const asList = (v) => (Array.isArray(v) ? v : v ? [v] : []);
  const idOf = (o) => o && (o.id || o['@id']);
  const profilesOf = (o) => asList(o && o.profile);
  const typeOf = (o) => o && (o.type || o['@type']);

  /** The URL a search request is matched on: origin + path, no query. */
  function routeKey(u) {
    try {
      const url = new URL(u);
      return url.origin + url.pathname;
    } catch {
      return null;
    }
  }

  /** Search API version of a search service (1 or 2), or 0 if it isn't one. */
  function searchVersion(s) {
    const type = typeOf(s);
    if (type === 'SearchService2') return 2;
    if (type === 'SearchService1') return 1;
    return profilesOf(s).some((p) => /^https?:\/\/iiif\.io\/api\/search\/[01]\/search$/.test(p)) ? 1 : 0;
  }

  /** Version of an autocomplete service (1 or 2), or 0. */
  function autocompleteVersion(s) {
    const type = typeOf(s);
    if (type === 'AutoCompleteService2') return 2;
    if (type === 'AutoCompleteService1') return 1;
    return profilesOf(s).some((p) => /^https?:\/\/iiif\.io\/api\/search\/[01]\/autocomplete$/.test(p)) ? 1 : 0;
  }

  /**
   * The search and autocomplete endpoints a Presentation 3 manifest advertises
   * that this worker answers, in `mode` ('all' | 'client' | 'off'):
   *   [{ key, manifest, version, kind: 'search' | 'autocomplete', searchId, client }]
   * `client` services carry this worker's search profile and have no server
   * behind them; other search services are answered (offloaded) only in 'all' mode.
   */
  function searchRoutes(manifest, manifestUrl, mode, profile) {
    if (mode === 'off' || !manifest || typeOf(manifest) !== 'Manifest') return [];
    const routes = [];
    for (const s of asList(manifest.service)) {
      const version = searchVersion(s);
      const key = routeKey(idOf(s));
      if (!version || !key) continue;
      const client = profilesOf(s).includes(profile);
      if (!client && mode !== 'all') continue;
      const searchId = idOf(s);
      routes.push({ key, manifest: manifestUrl, version, kind: 'search', searchId, client });
      for (const a of asList(s.service)) {
        const aVersion = autocompleteVersion(a);
        const aKey = routeKey(idOf(a));
        if (aVersion && aKey) routes.push({ key: aKey, manifest: manifestUrl, version: aVersion, kind: 'autocomplete', searchId, client });
      }
    }
    return routes;
  }

  /** Search request parameters this engine doesn't support: reported as `ignored`. */
  const UNSUPPORTED_PARAMS = ['motivation', 'date', 'user', 'uri'];

  /** `{ q, page, min, ignored, url }` from a search or autocomplete request URL (`url` without `page`). */
  function searchRequest(url) {
    const p = url.searchParams;
    const self = new URL(url.href);
    self.searchParams.delete('page');
    return {
      q: p.get('q') || '',
      page: Math.max(0, Math.floor(Number(p.get('page')) || 0)),
      min: Math.max(1, Math.floor(Number(p.get('min')) || 1)),
      ignored: UNSUPPORTED_PARAMS.filter((k) => p.get(k)),
      url: self.href,
    };
  }

  /** Canvas ids of a manifest in order: hits are sorted by canvas, whatever order their text arrived in. */
  function canvasOrder(manifest) {
    const order = new Map();
    for (const c of asList(manifest && manifest.items)) if (idOf(c) && !order.has(idOf(c))) order.set(idOf(c), order.size);
    return order;
  }

  /**
   * Whether search entries include text of the book itself, not only the label, summary and
   * metadata the manifest describes it with (crates/iiif-search gives those ids ending in
   * /label, /summary or /metadata/N, targeting the whole canvas (bare, or its full #xywh box),
   * with no word boxes).
   */
  function hasPageText(entries) {
    const whole = (e) => e.target === e.canvas || /^#xywh=0,0,\d+,\d+$/.test(e.target.slice(e.canvas.length));
    const descriptive = (e) => whole(e) && !(e.words && e.words.length) && /\/(label|summary|metadata\/\d+)$/.test(e.id);
    return asList(entries).some((e) => !descriptive(e));
  }

  /** A positive number option from the worker URL, then the config, then the default. */
  function number(params, opts, name, fallback) {
    const v = Number(params.get(name));
    if (params.get(name) && v > 0) return v;
    return opts[name] > 0 ? opts[name] : fallback;
  }

  const lib = {
    STATUS, parseIiifUrl, normalizeTemplate, withTemplate, templateFor, sourceFromTemplate,
    discoverSource, sizeMismatch, upgradedInfo, readOutcome, flag, choice, number,
    routeKey, searchRoutes, searchRequest, canvasOrder, hasPageText,
  };
  if (typeof module === 'object' && module.exports) module.exports = lib;
  else root.IIIFWasmLib = lib;
})(typeof self !== 'undefined' ? self : globalThis);
