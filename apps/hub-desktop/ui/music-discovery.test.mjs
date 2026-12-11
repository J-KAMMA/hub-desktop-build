import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { compactCount, createMusicDiscovery, loadVariedShelf, readHome, readSuggestions, RADIO_REQUEST_EVENT, workMeta } from './music-discovery.mjs';
import { createMusicHome, createMusicHistory } from './music-home.mjs';

const yt = id => ({ provider: 'youtube', url: `https://music.youtube.com/watch?v=${id}`, embedUrl: `https://www.youtube-nocookie.com/embed/${id}` });
const work = (n, over = {}) => ({ id: `yt-vid${n}`, title: `Song ${n}`, artist: 'Artist', genre: 'ロック', year: 2019, views: 1_234_567, services: [yt(`vid${String(n).padStart(8, '0')}`)], ...over });
const home = {
  shelves: [
    { id: 'popular', title: '人気', spec: 'popular', works: [work(1), work(2)] },
    { id: 'region:ja', title: '日本の曲', spec: 'region:ja', works: [work(3, { year: 0, genre: '音楽' })] },
    { id: 'region:ko', title: 'K-POP', spec: 'region:ko', works: [] },
  ],
  facets: {
    categories: [{ key: 'ロック', count: 12000 }, { key: '未分類', count: 5000 }, { key: 'ポップ', count: 800 }],
    decades: [{ decade: 1990, count: 3 }, { decade: 2020, count: 90000 }, { decade: 1950, count: 1 }],
    regions: [{ region: 'ja', count: 27000 }, { region: 'en', count: 33000 }],
  },
};
const flush = () => new Promise(resolve => setTimeout(resolve, 5));

function fixture(t, overrides = {}, extra = {}) {
  const dom = new JSDOM('<main id="host"></main>', { url: 'http://localhost' });
  const { window } = dom;
  const { document } = window;
  const calls = [];
  const asked = { suggest: [], shelf: [] };
  const discovery = createMusicDiscovery({
    document, win: window, hubAsset: (img, url) => { img.dataset.src = url; },
    loaders: {
      home: async () => home,
      shelf: async (spec, page) => { asked.shelf.push([spec, page]); return { works: [work(10 + page)], hasMore: page < 1 }; },
      suggest: async query => { asked.suggest.push(query); return { artists: [{ key: '米津玄師', name: '米津玄師 (Kenshi Yonezu)' }], works: [{ id: 'yt-x', title: 'Lemon', artist: '米津玄師' }] }; },
      ...overrides,
    },
    ...extra,
    actions: { playWork: item => calls.push(['play', item.id]), playQueue: entries => { calls.push(['queue', entries.map(entry => entry.work.id)]); return true; }, search: query => calls.push(['search', query]) },
  });
  document.getElementById('host').append(discovery.element);
  t.after(() => { discovery.destroy(); window.close(); });
  return { document, window, discovery, calls, asked };
}

test('helpers: short Japanese counts, a year of 0 is not shown, and a stray reply shape is dropped', () => {
  assert.equal(compactCount(950), '950');
  assert.equal(compactCount(12345), '1.2万');
  assert.equal(compactCount(150000), '15万');
  assert.equal(compactCount(1_234_000_000), '12億');
  assert.equal(workMeta({ artist: 'A', genre: 'ロック', year: 2019 }), 'A・ロック・2019');
  assert.equal(workMeta({ artist: 'A', genre: '音楽', year: 0 }), 'A');
  const read = readHome({ shelves: [{ id: 1 }, { id: 'p', title: 'T', spec: 'popular', works: [{ id: 'a', title: 'b', services: [] }, { nope: true }] }], facets: { categories: [{ key: '未分類', count: 1 }, { key: 'ロック', count: 2 }], decades: [{ decade: 1955, count: 1 }, { decade: 1990, count: 2 }], regions: [{ region: 'zz', count: 1 }] } });
  assert.deepEqual(read.shelves.map(shelf => shelf.works.length), [1]);
  assert.deepEqual(read.categories, [{ key: 'ロック', count: 2 }]);
  assert.deepEqual(read.decades, [{ decade: 1990, count: 2 }]);
  assert.deepEqual(read.regions, []);
  assert.deepEqual(readSuggestions({ artists: [{ key: 1 }, { key: 'k', name: 'n' }], works: 'bad' }), { artists: [{ key: 'k', name: 'n' }], works: [] });
});

test('the home draws the genre, era and country chips and the filled shelves only, with no ingest year', async t => {
  const f = fixture(t);
  await f.discovery.refresh();
  const chipRows = [...f.document.querySelectorAll('.md-chips')].map(row => [...row.children].map(chip => chip.textContent));
  assert.deepEqual(chipRows[0], ['ロック 1.2万', 'ポップ 800']);
  assert.deepEqual(chipRows[1], ['1990年代 3', '2020年代 9万']);
  assert.deepEqual(chipRows[2], ['日本 2.7万', '洋楽 3.3万']);
  assert.deepEqual([...f.document.querySelectorAll('.md-shelf .mh-shelf-title')].map(node => node.textContent), ['人気', '日本の曲']);
  const metas = [...f.document.querySelectorAll('.md-song .mh-song-meta')].map(node => node.textContent);
  assert.equal(metas[0], 'Artist・ロック・2019・123万回');
  assert.equal(metas[2], 'Artist・123万回', 'unknown year and unclassified genre are not shown');
});

test('a chip opens a ranked list, pages on demand, and the song row plays the visible list from that song', async t => {
  const f = fixture(t);
  await f.discovery.refresh();
  f.document.querySelector('.md-chips .md-chip').click();
  await flush();
  assert.deepEqual(f.asked.shelf, [['category:ロック', 0]]);
  assert.equal(f.discovery.view, 'list');
  assert.equal(f.document.querySelector('.md-list-head .mh-shelf-title').textContent, 'ロック');
  f.document.querySelector('.md-more').click();
  await flush();
  assert.deepEqual(f.asked.shelf.at(-1), ['category:ロック', 1]);
  assert.equal(f.document.querySelectorAll('.md-rows .md-song').length, 2);
  assert.equal(f.document.querySelector('.md-more'), null, 'no further page');
  f.document.querySelectorAll('.md-rows .mh-song-open')[1].click();
  assert.deepEqual(f.calls.at(-1), ['queue', ['yt-vid11']]);
  f.document.querySelector('.md-back').click();
  assert.equal(f.discovery.view, 'home');
});

test('autocomplete asks after two characters, waits for a pause, and an artist suggestion opens that artist ranked by views', async t => {
  const f = fixture(t);
  await f.discovery.refresh();
  const input = f.document.querySelector('.md-search input');
  input.value = 'よ';
  input.dispatchEvent(new f.window.Event('input'));
  await new Promise(resolve => setTimeout(resolve, 260));
  assert.deepEqual(f.asked.suggest, [], 'one character asks nothing');
  input.value = 'よねづ';
  input.dispatchEvent(new f.window.Event('input'));
  input.value = 'よねづ';
  input.dispatchEvent(new f.window.Event('input'));
  await new Promise(resolve => setTimeout(resolve, 300));
  assert.deepEqual(f.asked.suggest, ['よねづ'], 'one request after the pause');
  const items = [...f.document.querySelectorAll('.md-suggest-item')];
  assert.deepEqual(items.map(item => item.querySelector('.md-suggest-label').textContent), ['米津玄師 (Kenshi Yonezu)', 'Lemon']);
  items[0].click();
  await flush();
  assert.deepEqual(f.asked.shelf.at(-1), ['artist:米津玄師', 0]);
  assert.equal(f.document.querySelector('.md-list-head .mh-shelf-title').textContent, '米津玄師 (Kenshi Yonezu)');
});

test('the radio entry point: a listener that takes the request keeps the list quiet, otherwise the visible tracks play in order', async t => {
  const f = fixture(t);
  await f.discovery.refresh();
  f.discovery.openShelf('artist:米津玄師', '米津玄師', { artist: { key: '米津玄師', name: '米津玄師' } });
  await flush();
  const requests = [];
  f.window.addEventListener(RADIO_REQUEST_EVENT, event => { requests.push(event.detail); event.preventDefault(); });
  f.document.querySelector('[data-radio-entry]').click();
  assert.deepEqual(requests, [{ kind: 'artist', key: '米津玄師', name: '米津玄師' }]);
  assert.equal(f.calls.length, 0, 'the radio took it');
});

test('without a radio listening, the entry point still plays', async t => {
  const f = fixture(t);
  await f.discovery.refresh();
  f.discovery.openShelf('region:ja', '日本');
  await flush();
  f.document.querySelector('[data-radio-entry]').click();
  assert.deepEqual(f.calls.at(-1), ['queue', ['yt-vid10']]);
});

test('a failing home read leaves an empty search box, not an error page', async t => {
  const f = fixture(t, { home: async () => { throw new Error('offline'); } });
  await f.discovery.refresh();
  assert.ok(f.document.querySelector('.md-search input'));
  assert.equal(f.document.querySelectorAll('.md-shelf').length, 0);
});

test('the music home mounts the discovery section below its own shelves', async t => {
  const dom = new JSDOM('<main id="host"></main>', { url: 'http://localhost' });
  const { window } = dom;
  const { document } = window;
  const discovery = createMusicDiscovery({ document, win: window, hubAsset() {}, loaders: { home: async () => home, shelf: async () => ({ works: [] }), suggest: async () => ({}) }, actions: { playWork() {}, search() {} } });
  const homeView = createMusicHome({ document, host: document.getElementById('host'), hubAsset() {}, history: createMusicHistory(), loaders: { recommended: async () => [], favorites: async () => [], tracks: () => [], peers: async () => [] }, actions: { playWork() {}, playTrack() {}, search() {} }, discovery });
  t.after(() => { homeView.destroy(); window.close(); });
  await homeView.refresh();
  await flush();
  assert.ok(document.querySelector('.mh .md .md-shelf[data-shelf="popular"]'));
  assert.ok(Array.from(document.querySelector('.mh').children).at(-1).classList.contains('md'), 'discovery is last');
});

test('the module reads only the closed read list: no frame, no fetch, no purchase control', () => {
  const source = readFileSync(new URL('./music-discovery.mjs', import.meta.url), 'utf8').split('\n').filter(line => !line.trimStart().startsWith('//')).join('\n');
  assert.doesNotMatch(source, /createElement\(['"]iframe|fetch\(|XMLHttpRequest|カート|購入|checkout/i);
});

test('loadVariedShelf reads a random later page and falls back to the first page when it is empty or fails', async () => {
  const first = [work(1)];
  const asked = [];
  const ok = await loadVariedShelf({ loadPage: async (spec, page) => { asked.push([spec, page]); return { works: [work(20 + page)] }; }, spec: 'popular', first, random: () => 0.5 });
  assert.deepEqual(asked, [['popular', 2]]);
  assert.equal(ok[0].id, 'yt-vid22');
  assert.deepEqual((await loadVariedShelf({ loadPage: async () => ({ works: [] }), spec: 'popular', first, random: () => 0 })), first, 'empty page falls back');
  assert.deepEqual((await loadVariedShelf({ loadPage: async () => { throw Error('down'); }, spec: 'popular', first, random: () => 0.99 })), first, 'failure falls back');
  const pages = new Set();
  for (const r of [0, 0.34, 0.67, 0.999]) await loadVariedShelf({ loadPage: async (_s, page) => { pages.add(page); return { works: [] }; }, spec: 'x', first, random: () => r });
  assert.deepEqual([...pages].sort(), [1, 2, 3], 'never page 0, at most page 3');
});

test('with random set the home shelves come from a varied page, and reroll varies them again; without it nothing changes', async t => {
  const f = fixture(t, {}, { random: () => 0 });
  await f.discovery.refresh();
  assert.deepEqual(f.asked.shelf, [['popular', 1], ['region:ja', 1]], 'only filled shelves are varied');
  assert.deepEqual([...f.document.querySelectorAll('.md-shelf .md-song .mh-song-title')].map(n => n.textContent), ['Song 11', 'Song 11']);
  await f.discovery.reroll();
  assert.equal(f.asked.shelf.length, 4);
  const plain = fixture(t);
  await plain.discovery.refresh();
  assert.deepEqual(plain.asked.shelf, []);
});
