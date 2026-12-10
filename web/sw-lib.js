/*
 * Pure helpers for sw.js: IIIF URL parsing, source templates, source discovery,
 * info.json upgrading and reading a WASM Outcome. Nothing here touches Service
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

  /** A boolean option that defaults to on: `name=0` in the worker URL or `false` in the config turns it off. */
  function flag(params, opts, name) {
    const v = params.get(name);
    return v ? v !== '0' : opts[name] !== false;
  }

  /** A positive number option from the worker URL, then the config, then the default. */
  function number(params, opts, name, fallback) {
    const v = Number(params.get(name));
    if (params.get(name) && v > 0) return v;
    return opts[name] > 0 ? opts[name] : fallback;
  }

  const lib = {
    STATUS, parseIiifUrl, normalizeTemplate, withTemplate, templateFor, sourceFromTemplate,
    discoverSource, sizeMismatch, upgradedInfo, readOutcome, flag, number,
  };
  if (typeof module === 'object' && module.exports) module.exports = lib;
  else root.IIIFWasmLib = lib;
})(typeof self !== 'undefined' ? self : globalThis);
