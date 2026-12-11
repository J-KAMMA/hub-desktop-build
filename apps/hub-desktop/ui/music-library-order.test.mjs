import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { renderMusicLibrary } from './music-library.mjs';
import { sortItems, recencyRanks, groupWorks, groupRank, defaultSort, readChoice, LIBRARY_TABS, LIBRARY_SORTS, TAB_KEY, SORT_KEY } from './music-library-order.mjs';
const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');

const uuid = n => `music:0f8fad5b-d9cb-469f-a165-70867728950${n}`;
const work = (id, title, artist, album) => ({ id, title, artist, album, services: [], description: 'd', genre: 'g', year: 2026 });
const library = [work(uuid(1), 'Charlie', 'Zed', 'A1'), work(uuid(2), 'Alpha', 'Yan', 'B1'), work(uuid(3), 'Bravo', 'Zed', 'A1')];

test('sortItems: recent keeps unplayed in added order, name uses Japanese collation', () => {
  const ranks = recencyRanks([uuid(3), uuid(1), uuid(3)]);
  const ids = library.map(w => w.id);
  assert.deepEqual(sortItems(ids, 'recent', { rank: id => ranks.get(id) ?? Infinity }), [uuid(3), uuid(1), uuid(2)]);
  assert.deepEqual(sortItems(ids, 'added'), ids);
  assert.deepEqual(sortItems(library, 'name', { name: w => w.title }).map(w => w.title), ['Alpha', 'Bravo', 'Charlie']);
  assert.equal(defaultSort(true), 'recent');
  assert.equal(defaultSort(false), 'added');
});

test('groupWorks groups by artist and album and ranks by most recent track', () => {
  const ranks = recencyRanks([uuid(2)]);
  const artists = groupWorks(library, 'artists');
  assert.deepEqual(artists.map(g => [g.name, g.works.length]), [['Zed', 2], ['Yan', 1]]);
  assert.deepEqual(sortItems(artists, 'recent', { rank: g => groupRank(g, ranks) }).map(g => g.name), ['Yan', 'Zed']);
  assert.deepEqual(groupWorks(library, 'albums').map(g => [g.name, g.sub]), [['A1', 'Zed'], ['B1', 'Yan']]);
  assert.equal(groupWorks([work('x', 't', 'a', '')], 'albums').length, 0);
});

test('readChoice accepts only known ids', () => {
  const store = { getItem: key => ({ k: 'artists', bad: 'zzz' })[key] };
  assert.equal(readChoice(store, 'k', LIBRARY_TABS), 'artists');
  assert.equal(readChoice(store, 'bad', LIBRARY_TABS), null);
  assert.equal(readChoice({ getItem() { throw Error('x'); } }, 'k', LIBRARY_TABS), null);
});

async function mount(t, { recent = [], stored = {} } = {}) {
  const dom = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  t.after(() => dom.window.close());
  const store = new Map(Object.entries(stored));
  const storage = { getItem: key => store.get(key) ?? null, setItem: (key, value) => store.set(key, value) };
  const document = dom.window.document, host = document.querySelector('#host'), played = [];
  const ids = library.map(w => w.id);
  const invoke = async () => ({ favoriteIds: ids, works: library, unavailableIds: [], nextOffset: null, total: ids.length });
  const view = renderMusicLibrary({ document, host, invoke, onOpen() {}, onPlay: (w, queue) => played.push({ w, queue }), recentIds: () => recent, storage });
  await view.ready;
  const titles = () => [...host.querySelectorAll('[data-music-work-id] strong')].map(n => n.textContent);
  return { host, store, played, titles, document };
}

test('library defaults to recently played when history exists, then persists the chosen sort and tab', async t => {
  const m = await mount(t, { recent: [uuid(3), uuid(2)] });
  assert.deepEqual(m.titles(), ['Bravo', 'Alpha', 'Charlie']);
  assert.equal(m.host.querySelector('select').value, 'recent');
  const select = m.host.querySelector('select');
  select.value = 'name'; select.onchange();
  assert.deepEqual(m.titles(), ['Alpha', 'Bravo', 'Charlie']);
  assert.equal(m.store.get(SORT_KEY), 'name');
  select.value = 'added'; select.onchange();
  assert.deepEqual(m.titles(), ['Charlie', 'Alpha', 'Bravo']);
  assert.deepEqual([...m.host.querySelectorAll('select option')].map(o => o.textContent), LIBRARY_SORTS.map(s => s.label));
});

test('without history the default is added order; tabs switch artists and albums in one click and persist', async t => {
  const m = await mount(t);
  assert.deepEqual(m.titles(), ['Charlie', 'Alpha', 'Bravo']);
  const tabs = [...m.host.querySelectorAll('[role="tab"]')];
  assert.deepEqual(tabs.map(n => n.textContent), LIBRARY_TABS.map(x => x.label));
  tabs[1].onclick();
  assert.equal(m.store.get(TAB_KEY), 'artists');
  assert.equal(tabs[1].getAttribute('aria-selected'), 'true');
  const rows = [...m.host.querySelectorAll('[data-music-group]')];
  assert.deepEqual(rows.map(n => n.querySelector('strong').textContent), ['Zed', 'Yan']);
  await rows[0].querySelector('button').onclick();
  assert.deepEqual(m.played[0].queue.map(w => w.title), ['Charlie', 'Bravo']);
  tabs[2].onclick();
  assert.deepEqual([...m.host.querySelectorAll('[data-music-group] strong')].map(n => n.textContent), ['A1', 'B1']);
});

test('stored tab is restored and an unknown stored value is ignored', async t => {
  const a = await mount(t, { stored: { [TAB_KEY]: 'albums' } });
  assert.ok(a.host.querySelector('[data-music-group]'));
  const b = await mount(t, { stored: { [TAB_KEY]: 'nope', [SORT_KEY]: 'nope' } });
  assert.equal(b.host.querySelector('[role="tab"][aria-selected="true"]').textContent, '曲');
});
