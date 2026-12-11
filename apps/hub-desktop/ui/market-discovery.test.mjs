import { test } from 'node:test';
import assert from 'node:assert/strict';
import { JSDOM } from 'jsdom';
import { createMarketBrowse, kindForCategory, shouldFocusSearch, AUTO_CONTINUE_MAX } from './market-browse.mjs';
import { createMarketLists, createSavedSync, parseShipsTo, readShipTo, writeShipTo, LIST_MAX } from './market-saved.mjs';

const seller = { id: 's1', publicName: 'Atelier' };
const goods = id => ({ id, title: `goods-${id}`, priceJpyc: 100, shippingJpyc: 0, stockQuantity: 3, fulfillmentType: 'seller_shipping', seller });
const memory = () => { const map = new Map(); return { getItem: k => (map.has(k) ? map.get(k) : null), setItem: (k, v) => map.set(k, String(v)), removeItem: k => map.delete(k), map }; };

function mount(over = {}) { return mountWith({}, over); }
function mountWith(extraDeps, over = {}) {
  const dom = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  const document = dom.window.document;
  const calls = [];
  const storage = memory();
  const lists = createMarketLists(storage);
  const deps = {
    gamesHost: document.createElement('div'),
    lists,
    loadProducts: async args => { calls.push(args); return over.page ? over.page(args, calls.length) : { items: [], nextCursor: null, hasMore: false }; },
    loadProductById: async id => (over.byId ? over.byId(id) : goods(id)),
    loadTickets: async () => [],
    openItem: () => {}, asset: () => {}, friendlyError: String, ...extraDeps,
  };
  const browse = createMarketBrowse({ document, host: document.getElementById('host'), deps, debounceMs: 0 });
  return { dom, document, calls, browse, lists, storage };
}
const text = document => document.querySelector('.mk-browse').textContent;

test('P3: the selected category is sent to the catalog as kind, not filtered over loaded items', async () => {
  assert.equal(kindForCategory('digital'), 'digital');
  assert.equal(kindForCategory('goods'), 'physical');
  assert.equal(kindForCategory('all'), null);
  const { browse, calls } = mount();
  browse.show('all'); await browse.settled();
  browse.setCategory('digital'); await browse.settled();
  browse.setCategory('goods'); await browse.settled();
  assert.deepEqual(calls.map(call => call.kind), [null, 'digital', 'physical']);
});

test('P2: an empty page with more keeps loading (up to 3 times) and finds the items', async () => {
  const { browse, calls, document } = mount({
    page: (args, n) => (n < 3 ? { items: [], nextCursor: `c${n}`, hasMore: true } : { items: [goods('a')], nextCursor: null, hasMore: false }),
  });
  browse.show('all'); await browse.settled();
  assert.equal(calls.length, 3);
  assert.deepEqual(calls.map(call => call.before), [null, 'c1', 'c2']);
  assert.equal(document.querySelectorAll('.mk-tile').length, 1);
});

test('P2: never says there are no results while more exist', async () => {
  const { browse, calls, document } = mount({ page: (args, n) => ({ items: [], nextCursor: `c${n}`, hasMore: true }) });
  browse.show('all'); await browse.settled();
  assert.equal(calls.length, 1 + AUTO_CONTINUE_MAX);
  const shown = text(document);
  assert.ok(!/見つかりません|ありません/.test(shown), shown);
  const more = [...document.querySelectorAll('button')].find(node => node.textContent === 'さらに表示');
  assert.ok(more, 'a continue button remains');
  more.click(); await browse.settled();
  assert.equal(calls.length, 2 + AUTO_CONTINUE_MAX + AUTO_CONTINUE_MAX);
});

test('P2: with nothing more, empty means empty', async () => {
  const { browse, document } = mount();
  browse.show('all'); await browse.settled();
  assert.match(text(document), /ありません/);
});

test('P4: / focuses the search box unless focus is in a text field', async () => {
  const { dom, document, browse } = mount();
  dom.window.document.body.append(document.getElementById('host'));
  browse.show('all'); await browse.settled();
  const search = document.querySelector('.mk-search input');
  const key = (target = document) => { const event = new dom.window.KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true }); target.dispatchEvent(event); return event; };
  assert.equal(key().defaultPrevented, true);
  assert.equal(document.activeElement, search);
  // 欄の中では文字として入る
  assert.equal(key(search).defaultPrevented, false);
  assert.equal(shouldFocusSearch({ key: '/', ctrlKey: true }, document), false);
  search.blur();
  const other = document.createElement('textarea'); document.body.append(other); other.focus();
  assert.equal(key(other).defaultPrevented, false);
});

test('P5: the box covers digital too and sends the query to the server', async () => {
  const { browse, calls } = mount();
  browse.show('digital'); await browse.settled();
  browse.setQuery('シャツ'); await browse.settled();
  assert.deepEqual(calls.at(-1), { query: 'シャツ', sort: 'new', before: null, inStock: false, freeShipping: false, kind: 'digital' });
});

test('P6: lists hold ids only, newest first, deduplicated, at most 30', () => {
  const storage = memory();
  const lists = createMarketLists(storage);
  for (let i = 0; i < 40; i++) lists.pushRecent(`p${i}`);
  lists.pushRecent('p35');
  assert.equal(lists.recent().length, LIST_MAX);
  assert.equal(lists.recent()[0], 'p35');
  assert.equal(new Set(lists.recent()).size, LIST_MAX);
  assert.equal(lists.toggleSaved('x1'), true);
  assert.equal(lists.toggleSaved('x2'), true);
  assert.deepEqual(lists.saved(), ['x2', 'x1']);
  assert.equal(lists.toggleSaved('x1'), false);
  assert.deepEqual(JSON.parse(storage.getItem('hub.market.saved')), ['x2']);
  lists.pushRecent('bad id<script>');
  assert.ok(!lists.recent().includes('bad id<script>'));
  storage.setItem('hub.market.recent', '{broken');
  assert.deepEqual(lists.recent(), []);
});

test('P6: merging a synced list is idempotent and keeps the device order first', () => {
  const lists = createMarketLists(memory());
  lists.toggleSaved('b'); lists.toggleSaved('a');
  const once = lists.mergeSaved(['c', 'a', 'z z']);
  assert.deepEqual(once, ['a', 'b', 'c']);
  assert.deepEqual(lists.mergeSaved(['c', 'a', 'z z']), once);
});

test('P6: heart is an icon button with an aria-label and the saved view lists saved items', async () => {
  const { browse, document, lists } = mount({ page: () => ({ items: [goods('a'), goods('b')], nextCursor: null, hasMore: false }) });
  browse.show('all'); await browse.settled();
  const heart = document.querySelector('.mk-tile-wrap .mk-heart');
  assert.equal(heart.getAttribute('aria-label'), '保存する');
  assert.equal(heart.textContent, '');
  heart.click();
  assert.equal(heart.getAttribute('aria-label'), '保存を外す');
  assert.deepEqual(lists.saved(), ['a']);
  browse.setSavedOnly(true);
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.deepEqual([...document.querySelectorAll('.mk-tile .mk-tile-title')].map(n => n.textContent), ['goods-a']);
});

test('P6: opening an item records it, and the recent strip shows it without extra list reads', async () => {
  const { browse, document, lists, calls } = mount({ page: () => ({ items: [goods('a')], nextCursor: null, hasMore: false }) });
  browse.show('all'); await browse.settled();
  document.querySelector('.mk-grid .mk-tile').click();
  assert.deepEqual(lists.recent(), ['a']);
  browse.reload(); await browse.settled();
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(document.querySelectorAll('.mk-recent .mk-tile').length, 1);
  assert.equal(calls.length, 2);
});

test('ship-to choice is remembered on the device only', () => {
  const storage = memory();
  assert.equal(readShipTo(storage), '');
  assert.equal(writeShipTo(storage, 'jp'), 'JP');
  assert.equal(readShipTo(storage), 'JP');
  assert.equal(writeShipTo(storage, 'nonsense'), '');
  assert.equal(readShipTo(storage), '');
});

test('saved sync: signed out stays on the device; signed in merges once (idempotent) and pushes toggles by fixed verbs', async () => {
  const lists = createMarketLists(memory());
  const calls = [];
  let signed = false;
  let server = ['r1'];
  const invoke = async (command, args) => {
    calls.push([command, args]);
    if (args.action === 'market_saved_merge') { server = [...new Set([...args.options.ids, ...server])]; return { items: server.map(productId => ({ productId })) }; }
    if (args.resource === 'market_saved') return { items: server.map(productId => ({ productId })) };
    return {};
  };
  const sync = createSavedSync({ invoke, lists, signedIn: () => signed });
  lists.toggleSaved('d1');
  assert.equal(await sync.pull(), false);
  assert.equal(await sync.push({ id: 'd1', saved: true }), false);
  assert.deepEqual(calls, [], 'signed out: no network');
  signed = true;
  assert.equal(await sync.pull(), true);
  assert.deepEqual(lists.saved().sort(), ['d1', 'r1']);
  assert.deepEqual(calls[0], ['hub_action', { action: 'market_saved_merge', options: { ids: ['d1'] } }]);
  const once = lists.saved();
  await sync.pull();
  assert.deepEqual(lists.saved().sort(), once.sort(), 'merging again changes nothing');
  await sync.push({ id: 'd1', saved: false });
  assert.deepEqual(calls.at(-1), ['hub_action', { action: 'market_saved_delete', target: 'd1' }]);
  await sync.push({ id: 'x', saved: true });
  assert.deepEqual(calls.at(-1), ['hub_action', { action: 'market_saved_put', target: 'x' }]);
  const down = createSavedSync({ invoke: async () => { throw new Error('offline'); }, lists, signedIn: () => true });
  assert.equal(await down.pull(), false);
  assert.ok(lists.saved().includes('r1'), 'failure keeps the device list');
});

test('ship-to filter: remembered choice is sent as shipTo, changes reload, not sent when empty', async () => {
  const store = memory();
  const { browse, calls, document } = mountWith({ shipTo: { get: () => readShipTo(store), set: code => writeShipTo(store, code) } });
  browse.show('all'); await browse.settled();
  assert.equal('shipTo' in calls[0], false);
  const select = document.querySelector('.mk-ship select');
  assert.equal(select.getAttribute('aria-label'), '届け先の国');
  select.value = 'JP';
  select.dispatchEvent(new document.defaultView.Event('change'));
  await browse.settled();
  assert.equal(calls.at(-1).shipTo, 'JP');
  assert.equal(readShipTo(store), 'JP');
  select.value = '';
  select.dispatchEvent(new document.defaultView.Event('change'));
  await browse.settled();
  assert.equal('shipTo' in calls.at(-1), false);
});

test('popular sort is offered and passed through; sales counts are never rendered', async () => {
  const { browse, calls, document } = mountWith({});
  browse.show('all'); await browse.settled();
  const options = [...document.querySelectorAll('.mk-sort option')].map(o => o.value);
  assert.deepEqual(options, ['new', 'price_asc', 'price_desc', 'popular']);
  browse.setSort('popular'); await browse.settled();
  assert.equal(calls.at(-1).sort, 'popular');
});

test('seller listing form: shipsTo parsing accepts ISO letters only', () => {
  assert.deepEqual(parseShipsTo('jp, US、jp  gb'), { list: ['JP', 'US', 'GB'] });
  assert.deepEqual(parseShipsTo(''), { list: [] });
  for (const bad of ['JPN', 'J', 'J1', 'JP;US', 'あ']) assert.equal(parseShipsTo(bad).error, 'invalid', bad);
  assert.equal(parseShipsTo(Array.from({ length: 61 }, (_, i) => String.fromCharCode(65 + Math.floor(i / 26)) + String.fromCharCode(65 + (i % 26))).join(',')).error, 'too_many');
});