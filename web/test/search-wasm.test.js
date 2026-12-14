// Smoke test for the content search bundle (web/pkg/iiif_search*), loaded the way
// the Service Worker loads it: a classic script that defines the `iiif_search` global.
//   ./scripts/build-wasm.sh && node --test 'web/test/*.test.js'
// Skipped when the bundle hasn't been built.
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const PKG = path.join(__dirname, '..', 'pkg');
const FIXTURES = path.join(__dirname, '..', '..', 'crates', 'iiif-search', 'tests', 'fixtures');
const built = fs.existsSync(path.join(PKG, 'iiif_search_bg.wasm'));

function load() {
  const ctx = vm.createContext({ TextEncoder, TextDecoder, WebAssembly, console });
  vm.runInContext(fs.readFileSync(path.join(PKG, 'iiif_search.js'), 'utf8') + '\nglobalThis.iiif_search = iiif_search;', ctx);
  // The options object must come from the script's own realm (the glue checks its prototype).
  const opts = vm.runInContext('({})', ctx);
  opts.module = fs.readFileSync(path.join(PKG, 'iiif_search_bg.wasm'));
  ctx.iiif_search.initSync(opts);
  return ctx.iiif_search;
}

test('search bundle: extract, search and autocomplete a glamscribe manifest', { skip: !built && 'web/pkg not built' }, () => {
  const s = load();
  const manifest = fs.readFileSync(path.join(FIXTURES, 'glamscribe-manifest.json'), 'utf8');
  const out = JSON.parse(s.extract('manifest', manifest, 'manifest.json', ''));
  assert.equal(out.entries.length, 16);
  assert.deepEqual(out.fetches, []);

  const searcher = new s.Searcher(JSON.stringify(out.entries));
  assert.equal(searcher.size, 16);

  const v2 = JSON.parse(searcher.search(2, '"by the post"', 'search/2?q=x', 0, ['motivation']));
  assert.equal(v2.type, 'AnnotationPage');
  assert.equal(v2.partOf.total, 1);
  assert.equal(v2.items[0].body.value, 'by the Post');
  assert.deepEqual(v2.ignored, ['motivation']);

  const v1 = JSON.parse(searcher.search(1, 'bearer', 'search/1?q=bearer', 0, []));
  assert.equal(v1['@type'], 'sc:AnnotationList');
  assert.equal(v1.hits[0].match, 'bearer');

  const terms = JSON.parse(searcher.autocomplete(2, 'som', 'auto?q=som', 'search/2', 1, []));
  assert.deepEqual(terms.items, [{ value: 'sombe', total: 3 }]);
  searcher.free();
});

test('search bundle: ALTO through a fetch, and errors become exceptions', { skip: !built && 'web/pkg not built' }, () => {
  const s = load();
  const canvas = 'https://glamscribe.com/iiif/items/36025a541fdce226/canvas/0';
  const fetch = JSON.stringify({ canvas, width: 5855, height: 8848, docs: [] });
  const alto = fs.readFileSync(path.join(FIXTURES, 'glamscribe-alto.xml'), 'utf8');
  const { entries } = JSON.parse(s.extract('alto', alto, 'alto.xml', fetch));
  const searcher = new s.Searcher(JSON.stringify(entries));
  const v2 = JSON.parse(searcher.search(2, 'minnocks', 'q', 0, []));
  assert.equal(v2.items[0].target, `${canvas}#xywh=1007,529,1145,272`);
  assert.throws(() => s.extract('manifest', '{not json', 'bad.json', ''), /bad\.json/);
  assert.throws(() => s.extract('pdf', '', 'x', ''), /kind pdf/);
});
