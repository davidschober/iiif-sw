// Tests for web/sw-lib.js, the pure helpers of the Service Worker.
//   node --test 'web/test/*.test.js'
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const lib = require('../sw-lib.js');

const PROFILE = 'https://github.com/davidschober/iiif-sw/blob/main/docs/source-service.md';

test('parseIiifUrl recognises info.json and image requests', () => {
  const u = (s) => lib.parseIiifUrl(new URL(s));
  assert.deepEqual(u('https://x.org/iiif/3/a%2Fb/info.json'), { base: 'https://x.org/iiif/3/a%2Fb', info: true });
  assert.deepEqual(u('https://x.org/iiif/3/id/full/max/0/default.jpg?x=1'), {
    base: 'https://x.org/iiif/3/id',
    params: 'full/max/0/default.jpg',
  });
  assert.equal(u('https://x.org/iiif/3/id/0,0,10,10/%5E10,/!90/gray.png').params, '0,0,10,10/^10,/!90/gray.png');
  assert.equal(u('https://x.org/info.json'), null, 'no identifier');
  assert.equal(u('https://x.org/full/max/0/default.jpg'), null, 'no identifier before the parameters');
  assert.equal(u('https://x.org/iiif/3/id/full/max/0/fancy.jpg'), null, 'unknown quality');
  assert.equal(u('https://x.org/iiif/3/id/full/max/sideways/default.jpg'), null, 'bad rotation');
  assert.equal(u('https://x.org/iiif/3/id/full/%E0%A4%A/0/default.jpg'), null, 'bad escape');
  assert.equal(u('https://x.org/site/page.html'), null);
});

test('templates are normalised, replaced by prefix and matched most specific first', () => {
  const origin = 'https://site.org';
  let ts = [];
  ts = lib.withTemplate(ts, { prefix: '/iiif/', source: '/files/' }, origin);
  ts = lib.withTemplate(ts, { prefix: '/iiif/special/', source: 'https://cdn.org/{id}.tif', static: true }, origin);
  ts = lib.withTemplate(ts, { prefix: '/iiif/', source: '/other/{id}' }, origin);
  ts = lib.withTemplate(ts, { prefix: '/incomplete/' }, origin);
  assert.deepEqual(ts, [
    { prefix: 'https://site.org/iiif/special/', source: 'https://cdn.org/{id}.tif', static: true },
    { prefix: 'https://site.org/iiif/', source: 'https://site.org/other/{id}', static: false },
  ]);
  const t = lib.templateFor(ts, 'https://site.org/iiif/special/a/b');
  assert.equal(lib.sourceFromTemplate(t, 'https://site.org/iiif/special/a/b'), 'https://cdn.org/a/b.tif');
  assert.equal(lib.templateFor(ts, 'https://site.org/iiif/x').static, false);
  assert.equal(lib.templateFor(ts, 'https://site.org/elsewhere/x'), undefined);
  assert.equal(lib.normalizeTemplate({ prefix: '/p/', source: '/s/' }, origin).source, 'https://site.org/s/{id}');
});

test('discoverSource finds the source image service and checks its size', () => {
  const info = (svc) => ({ id: 'https://x.org/iiif/a', width: 100, height: 50, service: svc });
  const svc = { id: 'source.tif', type: 'ImageSource1', profile: PROFILE, width: 100, height: 50 };
  assert.deepEqual(lib.discoverSource(info([svc]), 'https://x.org/iiif/a/info.json', [PROFILE]), {
    source: 'https://x.org/iiif/a/source.tif',
    via: 'service',
    expect: { width: 100, height: 50 },
  });
  assert.equal(lib.discoverSource(info(svc), 'https://x.org/i', [PROFILE]).source, 'https://x.org/source.tif', 'single object');
  assert.match(lib.discoverSource(info([{ ...svc, width: 99 }]), 'https://x.org/i', [PROFILE]).reason, /99x50/);
  assert.equal(lib.discoverSource(info([{ ...svc, profile: 'other' }]), 'https://x.org/i', [PROFILE]).source, null);
  assert.equal(lib.discoverSource(null, 'https://x.org/i', [PROFILE]).reason, 'unreadable info.json');
});

test('sizeMismatch', () => {
  assert.equal(lib.sizeMismatch({ width: 10, height: 5 }, { width: 10, height: 5 }), null);
  assert.equal(lib.sizeMismatch({ width: 10, height: 5 }, null), null);
  assert.equal(lib.sizeMismatch({ width: 0, height: 0 }, { width: 10, height: 5 }), null, 'not known yet');
  assert.equal(lib.sizeMismatch({ width: 10, height: 6 }, { width: 10, height: 5 }), 'source is 10x6, info.json 10x5');
});

test('upgradedInfo declares a tile grid and level 2 on a level 0 service', () => {
  const info = { id: 'x', profile: 'level0', width: 3000, height: 2030, sizes: [{ width: 300, height: 203 }] };
  const out = lib.upgradedInfo(info, 512);
  assert.deepEqual(out.tiles, [{ width: 512, height: 512, scaleFactors: [1, 2, 4, 8] }]);
  assert.deepEqual(out.sizes.map((s) => s.width), [375, 750, 1500]);
  assert.equal(out.profile, 'level2');
  assert.ok(out.extraFeatures.includes('rotationArbitrary'));
  const v2 = lib.upgradedInfo({ '@id': 'x', profile: ['http://iiif.io/api/image/2/level0.json'], width: 100, height: 100 }, 512);
  assert.deepEqual(v2.profile, ['http://iiif.io/api/image/2/level2.json']);
  assert.equal(v2.sizes, undefined, 'one tile: no extra sizes');
  assert.equal(lib.upgradedInfo({ profile: 'level2', tiles: [{ width: 256 }], width: 9, height: 9 }, 512), null);
  assert.equal(lib.upgradedInfo({ profile: 'level0' }, 512), null, 'no size');
});

test('readOutcome copies an Outcome, pairs its ranges and frees it', () => {
  const fake = (o) => ({ ...o, freed: false, free() { this.freed = true; }, takeBytes: () => new Uint8Array([1, 2]) });
  const need = fake({ status: 'need', message: 'need 2 range(s)', ranges: new Float64Array([0, 10, 20, 30]), contentType: '' });
  assert.deepEqual(lib.readOutcome(need), { status: 'need', message: 'need 2 range(s)', ranges: [[0, 10], [20, 30]], contentType: '', bytes: null });
  assert.ok(need.freed);
  const ok = fake({ status: lib.STATUS.OK, message: '', ranges: [], contentType: 'image/png' });
  assert.deepEqual(Array.from(lib.readOutcome(ok).bytes), [1, 2]);
  assert.ok(ok.freed);
});

test('flag and number options', () => {
  const p = (s) => new URLSearchParams(s);
  assert.equal(lib.flag(p(''), {}, 'discover'), true);
  assert.equal(lib.flag(p('discover=0'), {}, 'discover'), false);
  assert.equal(lib.flag(p(''), { discover: false }, 'discover'), false);
  assert.equal(lib.flag(p('discover=1'), { discover: false }, 'discover'), true, 'the URL wins');
  assert.equal(lib.number(p('maxPixels=5'), { maxPixels: 7 }, 'maxPixels', 9), 5);
  assert.equal(lib.number(p(''), { maxPixels: 7 }, 'maxPixels', 9), 7);
  assert.equal(lib.number(p('maxPixels=nope'), {}, 'maxPixels', 9), 9);
});
