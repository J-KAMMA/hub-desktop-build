import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { renderMusicLibrary } from './music-library.mjs';
import { renderContentLibrary } from './content-library.mjs';
import { createLibrary, renderPurchased } from './market-me.mjs';

const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');

// 末尾の目印が見えたと知らせるだけの IntersectionObserver。
function fixture(t) {
  const dom = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  t.after(() => dom.window.close());
  const observers = [];
  dom.window.IntersectionObserver = class { constructor(callback, options) { this.callback = callback; this.options = options; this.targets = new Set(); observers.push(this); } observe(node) { this.targets.add(node); } unobserve(node) { this.targets.delete(node); } disconnect() { this.targets.clear(); } };
  const see = () => { for (const observer of observers) if (observer.targets.size) observer.callback([{ isIntersecting: true }]); };
  return { document: dom.window.document, host: dom.window.document.querySelector('#host'), observers, see };
}
const settle = () => new Promise(resolve => setTimeout(resolve, 0));
const work = id => ({ id, title: id, artist: 'A', album: 'B', services: [], description: 'd', genre: 'g', year: 2026 });
const musicPage = (ids, offset = 0) => { const selected = ids.slice(offset, offset + 50); return { favoriteIds: ids, works: selected.map(work), unavailableIds: [], nextOffset: offset + 50 < ids.length ? offset + 50 : null, total: ids.length }; };

test('music favorites append the next page on scroll and keep the existing rows', async t => {
  const f = fixture(t), ids = Array.from({ length: 120 }, (_, i) => `work-${i}`);
  const invoke = async (_command, args) => musicPage(ids, args.name === 'music_library_page' ? Number(args.ids[0]) : 0);
  const view = renderMusicLibrary({ document: f.document, host: f.host, invoke, onOpen() {}, onPlay() {} });
  await view.ready;
  const rows = () => [...f.host.querySelectorAll('[data-music-work-id]')];
  const first = rows()[0];
  assert.equal(rows().length, 50);
  f.see(); await settle();
  assert.equal(rows().length, 100);
  assert.equal(rows()[0], first, 'the first row is the same node: nothing was rebuilt');
  f.see(); await settle();
  assert.equal(rows().length, 120);
  assert.equal(f.host.querySelector('.library-end').hidden, true);
  f.see(); await settle();
  assert.equal(rows().length, 120);
  view.destroy();
});

test('music favorites keep a button as the keyboard fallback and it stays enabled', async t => {
  const f = fixture(t), ids = Array.from({ length: 60 }, (_, i) => `work-${i}`);
  const view = renderMusicLibrary({ document: f.document, host: f.host, invoke: async (_c, args) => musicPage(ids, args.name === 'music_library_page' ? Number(args.ids[0]) : 0), onOpen() {}, onPlay() {} });
  await view.ready;
  const more = [...f.host.querySelectorAll('button')].find(node => node.textContent === '続きを表示');
  assert.ok(more.classList.contains('library-end__btn'));
  assert.equal(more.disabled, false);
  more.onclick(); await settle();
  assert.equal(f.host.querySelectorAll('[data-music-work-id]').length, 60);
});

test('saved articles and watch-later append by cursor on scroll', async t => {
  for (const kind of ['article', 'video']) {
    const f = fixture(t);
    const entries = (from, n) => Array.from({ length: n }, (_, i) => ({ id: `${kind}-${from + i}`, title: `T${from + i}` }));
    const invoke = async (_command, args) => {
      const after = args.ids?.[0];
      const body = after ? { nextCursor: null, [kind === 'article' ? 'articles' : 'savedVideos']: entries(100, 30) } : { nextCursor: kind === 'article' ? 'cursor-1' : '2026-10-05T00:00:00.000Z|video-99', [kind === 'article' ? 'articles' : 'savedVideos']: entries(0, 100) };
      return body;
    };
    const view = renderContentLibrary({ document: f.document, host: f.host, kind, invoke, onOpen() {} });
    await view.ready;
    const rows = () => [...f.host.querySelectorAll('[data-content-id]')];
    const first = rows()[0];
    assert.equal(rows().length, 100);
    f.see(); await settle();
    assert.equal(rows().length, 130);
    assert.equal(rows()[0], first);
    view.destroy();
  }
});

const digital = n => Array.from({ length: n }, (_, i) => ({ id: `o${i}`, title: `音源${i}`, status: 'paid', fulfillmentType: 'digital', amountJpyc: 100, quantity: 1, createdAt: new Date(Date.UTC(2026, 10, 1) - i * 60000).toISOString() }));
const deps = { statusText: value => value, openOrder() {}, openWeb() {} };

test('purchased digital items past the first 20 are appended on scroll, not cut', async t => {
  const f = fixture(t);
  renderPurchased({ document: f.document, host: f.host, receipts: digital(45), deps });
  const rows = () => [...f.host.querySelectorAll('.mk-row')];
  const first = rows()[0];
  assert.equal(rows().length, 20);
  f.see();
  assert.equal(rows().length, 40);
  f.see();
  assert.equal(rows().length, 45);
  assert.equal(rows()[0], first);
  assert.equal(f.host.querySelector('.library-end').hidden, true);
  assert.equal(f.host.textContent.includes('残りは'), false);
});

test('library digital list reaches every purchase and shows no marker when one page is enough', async t => {
  const f = fixture(t);
  const lib = createLibrary({ document: f.document, host: f.host, deps, kind: 'digital' });
  lib.set({ receipts: digital(10) });
  assert.equal(f.host.querySelector('.library-end'), null);
  lib.set({ receipts: digital(70) });
  const rows = () => f.host.querySelectorAll('.mk-lib-rows .mk-row').length;
  assert.equal(rows(), 20);
  f.see(); f.see(); f.see();
  assert.equal(rows(), 70);
});
