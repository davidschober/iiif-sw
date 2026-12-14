// Shared helpers for the demo pages. No build step, no dependencies.
(function () {
  'use strict';
  // The demo collection: an absolutezero site publishing level 0 info.json files
  // that each advertise a pyramidal TIFF as a source image service.
  const COLLECTION = 'https://davidschober.github.io/absolutezero-nara/iiif/collection.json';
  const root = new URL('..', document.currentScript.src).href;
  const PAGES = [
    ['', 'Overview'],
    ['examples/img.html', '<img> tags'],
    ['examples/mirador.html', 'Mirador'],
    ['examples/clover.html', 'Clover'],
    ['examples/uv.html', 'Universal Viewer'],
    ['https://davidschober.github.io/canopy-nara/', 'Canopy ↗'],
    ['examples/static.html', 'No IIIF server'],
    ['examples/jp2.html', 'JPEG 2000'],
    ['examples/search.html', 'Content search'],
  ];

  function header() {
    const here = location.href.split(/[?#]/)[0].replace(/index\.html$/, '');
    const el = document.createElement('header');
    el.className = 'site';
    el.innerHTML =
      `<a class="brand" href="${root}">iiif-sw</a><nav>` +
      PAGES.map(([href, label]) => {
        const url = new URL(href, root).href;
        return `<a href="${url}"${url === here ? ' aria-current="page"' : ''}>${label.replace('<', '&lt;')}</a>`;
      }).join('') +
      '<a href="https://github.com/davidschober/iiif-sw">GitHub</a></nav>';
    document.body.prepend(el);
  }

  const firstValue = (map) => (map ? (Object.values(map)[0] || [])[0] || '' : '');

  async function manifests() {
    const collection = await (await fetch(COLLECTION)).json();
    return (collection.items || []).map((item) => ({ id: item.id, label: firstValue(item.label) || item.id }));
  }

  /** Toolbar with a manifest picker; calls start(manifestId, all) once the worker controls the page. */
  async function manifestPage(start) {
    header();
    const bar = document.getElementById('toolbar');
    bar.className = 'toolbar';
    bar.innerHTML = '<label for="m">Manifest</label><select id="m"></select><a id="json" href="#">JSON</a><span class="muted" id="mode"></span>';
    const r = await IIIFWasm.ready;
    document.getElementById('mode').textContent = r.active
      ? 'Tiles are rendered in your browser from each image’s source TIFF.'
      : `Service Worker inactive (${r.reason}): the viewer shows the published previews only.`;
    const list = await manifests();
    const select = document.getElementById('m');
    for (const m of list) select.append(new Option(m.label.length > 90 ? m.label.slice(0, 88) + '…' : m.label, m.id));
    const wanted = new URLSearchParams(location.search).get('manifest');
    if (wanted) select.value = wanted;
    const id = select.value || (list[0] && list[0].id);
    document.getElementById('json').href = id;
    select.onchange = () => {
      const p = new URLSearchParams(location.search);
      p.set('manifest', select.value);
      location.search = p.toString();
    };
    start(id, list);
  }

  window.Demo = { COLLECTION, header, manifests, manifestPage };
})();
