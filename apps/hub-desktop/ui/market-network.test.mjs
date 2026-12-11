import { test } from 'node:test';
import assert from 'node:assert/strict';
import { JSDOM } from 'jsdom';
import { cleanOrigin, comparator, createMarketMerger, localFilter, remoteProductHref, validateRemoteItem } from './market-network.mjs';
import { normalizeProduct } from './market-model.mjs';
import { createMarketBrowse } from './market-browse.mjs';
import { createMarketLists, createSavedSync, entryKey, parseEntry, LIST_MAX } from './market-saved.mjs';
import { createMarketProductPage } from './market-product.mjs';

const B = 'https://b.example';
const C = 'https://c.example';
const product = (id, over = {}) => ({ id, title: `t-${id}`, fulfillmentType: 'digital', priceJpyc: 100, createdAt: '2026-12-01T00:00:00.000Z', ...over });
const memory = () => { const map = new Map(); return { getItem: k => (map.has(k) ? map.get(k) : null), setItem: (k, v) => map.set(k, String(v)), removeItem: k => map.delete(k), map }; };

// ---- validation: other Hubs are untrusted ----
test('validateRemoteItem rebuilds from a whitelist: no images, links or unknown fields; hubOrigin is ours', () => {
  const dirty = { ...product('p1'), imageUrl: 'https://evil.example/x.png', images: ['https://evil.example/y'], link: 'https://evil.example', hubOrigin: 'https://evil.example', payoutWallet: '0x1', description: 'ok', seller: { publicName: 'S', legalDisplayUrl: 'https://evil.example', id: 'x' }, taxIncluded: { status: 'determined', priceJpyc: 110, extra: 1 } };
  const clean = validateRemoteItem(B, dirty);
  assert.deepEqual(Object.keys(clean).sort(), ['createdAt', 'description', 'fulfillmentType', 'hubOrigin', 'id', 'priceJpyc', 'seller', 'taxIncluded', 'title']);
  assert.equal(clean.hubOrigin, B);
  assert.deepEqual(clean.seller, { publicName: 'S' });
  assert.deepEqual(clean.taxIncluded, { status: 'determined', priceJpyc: 110 });
  const tile = normalizeProduct(clean);
  assert.equal(tile.origin, B); assert.equal(tile.key, `${B}|p1`); assert.deepEqual(tile.images, []);
});

test('validateRemoteItem drops malformed items and refuses bad origins', () => {
  for (const bad of [null, 'x', {}, product('a/b'), product('a b'), product('x', { title: ' ' }), product('x', { title: 'a\u0000' }), product('x', { fulfillmentType: 'evil' }),
    product('x', { priceJpyc: -1 }), product('x', { priceJpyc: 1.5 }), product('x', { priceJpyc: '5' }), product('x', { createdAt: '' }), product('x', { id: 'x'.repeat(129) })]) {
    assert.equal(validateRemoteItem(B, bad), null, JSON.stringify(bad));
  }
  assert.equal(validateRemoteItem('http://b.example', product('a')), null);
  assert.equal(validateRemoteItem('https://b.example/path', product('a')), null);
  assert.equal(validateRemoteItem('javascript:alert(1)', product('a')), null);
  assert.ok(validateRemoteItem('http://127.0.0.1:3030', product('a')));
  assert.equal(cleanOrigin('https://u:p@b.example'), '');
});

test('the only link to another Hub product is https on that Hub origin', () => {
  assert.equal(remoteProductHref(B, 'p1'), `${B}/market/products/p1`);
  for (const bad of ['../x', 'a/b', 'a?b', '']) assert.equal(remoteProductHref(B, bad), '');
  assert.equal(remoteProductHref('http://b.example', 'p1'), '');
  assert.equal(remoteProductHref('https://b.example/x', 'p1'), '');
});

// ---- merge ----
function world(spec, { pageSize = 2, failFrom = {} } = {}) {
  const log = [];
  const order = (rows, how) => rows.map(raw => normalizeProduct({ ...raw })).sort(comparator(how)).map(item => item.raw);
  const read = async (source, params) => {
    log.push([source.origin, params.before]);
    const rows = spec[source.origin];
    if (!rows) throw new Error('down');
    const offset = params.before ? Number(params.before) : 0;
    if (failFrom[source.origin] !== undefined && offset >= failFrom[source.origin]) throw new Error('down later');
    const sorted = params.sort === 'popular' ? rows : order(rows, params.sort);
    const slice = sorted.slice(offset, offset + pageSize);
    const next = offset + pageSize < sorted.length ? String(offset + pageSize) : null;
    return { items: slice, nextCursor: next, hasMore: next !== null };
  };
  const sources = () => Object.keys(spec).map(origin => ({ origin }));
  return { log, merger: createMarketMerger({ sources, read, normalize: raw => normalizeProduct(raw), pageSize: 3 }) };
}
const all = async (merger, params) => {
  let page = await merger.start(params); const items = [...page.items];
  while (page.hasMore) { page = await merger.more(); items.push(...page.items); if (!page.items.length && page.hasMore) throw new Error('stuck'); }
  return { items, failures: page.failures };
};
const idsOf = items => items.map(item => item.key);

test('newest first merges by listing time across Hubs, not round-robin, and keeps every item once', async () => {
  const spec = {
    '': [product('m1', { createdAt: '2026-12-10T00:00:00Z' }), product('m2', { createdAt: '2026-12-09T00:00:00Z' }), product('m3', { createdAt: '2026-12-01T00:00:00Z' })],
    [B]: [{ ...product('b1', { createdAt: '2026-12-11T00:00:00Z' }), hubOrigin: B }, { ...product('b2', { createdAt: '2026-12-10T00:00:00Z' }), hubOrigin: B }, { ...product('b3', { createdAt: '2026-12-08T00:00:00Z' }), hubOrigin: B }, { ...product('b4', { createdAt: '2026-12-07T00:00:00Z' }), hubOrigin: B }],
  };
  const { merger } = world(spec);
  const { items } = await all(merger, { sort: 'new' });
  assert.deepEqual(idsOf(items), ['https://b.example|b1', 'm1', 'https://b.example|b2', 'm2', 'https://b.example|b3', 'https://b.example|b4', 'm3']); // b2 and m1 share an instant: main Hub first, then origin+id
  // ties on the same instant order by origin then id
  const tie = world({ '': [product('z', { createdAt: '2026-12-01T00:00:00Z' })], [B]: [{ ...product('a', { createdAt: '2026-12-01T00:00:00Z' }), hubOrigin: B }] });
  assert.deepEqual(idsOf((await all(tie.merger, { sort: 'new' })).items), ['z', 'https://b.example|a']);
});

test('merged order equals the global sort for every page size (k-way merge is exact)', async () => {
  const rows = (origin, n, seed) => Array.from({ length: n }, (_, i) => ({ ...product(`${origin ? 'x' : 'y'}${i}`, { createdAt: new Date(Date.UTC(2026, 11, 1) + ((i * 7919 + seed) % 97) * 3600_000).toISOString(), priceJpyc: (i * 31 + seed) % 50 }), ...(origin ? { hubOrigin: origin } : {}) }));
  const spec = { '': rows('', 9, 3), [B]: rows(B, 7, 11), [C]: rows(C, 5, 29) };
  for (const sortKey of ['new', 'price_asc', 'price_desc']) {
    const { merger } = world(spec);
    const got = idsOf((await all(merger, { sort: sortKey })).items);
    const expected = idsOf(Object.values(spec).flat().map(raw => normalizeProduct(raw)).sort(comparator(sortKey)));
    assert.deepEqual(got, expected, sortKey);
    assert.equal(new Set(got).size, got.length);
  }
});

test('an item is emitted only when every unfinished Hub has a buffered candidate (next page is read first)', async () => {
  const spec = { '': [product('m1', { createdAt: '2026-12-05T00:00:00Z' }), product('m2', { createdAt: '2026-12-04T00:00:00Z' }), product('m3', { createdAt: '2026-12-03T00:00:00Z' })], [B]: [{ ...product('b1', { createdAt: '2026-12-02T00:00:00Z' }), hubOrigin: B }] };
  const { merger, log } = world(spec, { pageSize: 1 });
  const first = await merger.start({ sort: 'new' });
  assert.deepEqual(idsOf(first.items), ['m1', 'm2', 'm3']);
  assert.ok(first.hasMore); // b1 is still buffered
  assert.deepEqual(log.slice(0, 2).map(entry => entry[0]).sort(), ['', 'https://b.example']);
  assert.ok(log.filter(entry => entry[0] === '').length >= 3);
});

test('prices sort by price only; other currencies are grouped after the display currency and never converted', () => {
  const mk = (id, price, currency) => normalizeProduct({ id, title: id, fulfillmentType: 'digital', priceJpyc: price, createdAt: '2026-12-01T00:00:00Z', ...(currency ? { currency } : {}) });
  const rows = [mk('a', 500), mk('b', 5, 'USDC'), mk('c', 100), mk('d', 1, 'USDC')];
  assert.deepEqual([...rows].sort(comparator('price_asc')).map(item => item.id), ['c', 'a', 'd', 'b']);
  assert.deepEqual([...rows].sort(comparator('price_desc')).map(item => item.id), ['a', 'c', 'b', 'd']);
});

test('popular merges each Hub own rank as a position inside that Hub, ties by recency', async () => {
  const small = [product('s1', { createdAt: '2026-12-01T00:00:00Z' }), product('s2', { createdAt: '2026-12-01T00:00:00Z' })].map(raw => ({ ...raw, hubOrigin: B }));
  const big = Array.from({ length: 4 }, (_, i) => product(`g${i}`, { createdAt: '2026-12-02T00:00:00Z' }));
  const { merger } = world({ '': big, [B]: small });
  const { items } = await all(merger, { sort: 'popular' });
  // rank 0 of each Hub first (the big Hub is newer), then by position; nothing compares raw popularity
  assert.deepEqual(idsOf(items).slice(0, 2), ['g0', 'https://b.example|s1']);
  assert.equal(new Set(idsOf(items)).size, 6);
});

test('one failing Hub does not block the others, at the first page or later; failures are named', async () => {
  const spec = { '': [product('m1'), product('m2'), product('m3')], [C]: [{ ...product('c1'), hubOrigin: C }] };
  const down = world({ ...spec, [B]: null });
  const first = await down.merger.start({ sort: 'new' });
  assert.deepEqual(first.failures, [B]);
  assert.ok(first.items.length >= 1);
  const later = world({ '': spec[''], [B]: [{ ...product('b1'), hubOrigin: B }, { ...product('b2'), hubOrigin: B }, { ...product('b3'), hubOrigin: B }] }, { pageSize: 1, failFrom: { [B]: 1 } });
  const got = await all(later.merger, { sort: 'new' });
  assert.deepEqual(got.failures, [B]);
  assert.ok(idsOf(got.items).includes('m3'));
  assert.ok(idsOf(got.items).includes('m1'));
});

test('local filters mirror the server rules without reordering', () => {
  const rows = [{ id: 'a', stockQuantity: 0, shippingJpyc: 0 }, { id: 'b', stockQuantity: 2, shippingJpyc: 300 }, { id: 'c' }, { id: 'd', stockQuantity: 1, shippingJpyc: 0 }];
  assert.deepEqual(localFilter(rows, { inStock: true }).map(r => r.id), ['b', 'c', 'd']);
  assert.deepEqual(localFilter(rows, { freeShipping: true }).map(r => r.id), ['a', 'c', 'd']);
  assert.deepEqual(localFilter(rows, { inStock: true, freeShipping: true }).map(r => r.id), ['c', 'd']);
});

// ---- saved / recent keyed by origin + product ----
test('saved and recent: plain ids stay valid as main-Hub entries; other Hubs are origin-keyed; the server only sees main ids', () => {
  const storage = memory();
  storage.setItem('hub.market.saved', JSON.stringify(['old1', 'old2']));
  storage.setItem('hub.market.recent', JSON.stringify(['old1']));
  const changes = [];
  const lists = createMarketLists(storage, { onSavedChange: change => changes.push(change) });
  assert.deepEqual(lists.saved(), ['old1', 'old2']);
  assert.deepEqual(parseEntry('old1'), { origin: '', id: 'old1' });
  const remote = validateRemoteItem(B, product('p1'));
  assert.equal(lists.toggleSaved('p1', B, remote), true);
  assert.equal(lists.toggleSaved('p1', '', null), true); // same id on the main Hub is a different entry
  assert.deepEqual(changes, [{ id: 'p1', saved: true }]);
  assert.deepEqual(lists.savedEntries(), ['p1', `${B}|p1`, 'old1', 'old2']);
  assert.deepEqual(lists.saved(), ['p1', 'old1', 'old2']);
  assert.equal(lists.isSaved('p1', B), true);
  assert.equal(lists.snapshot(entryKey('p1', B)).hubOrigin, B);
  // sync merge never touches or reveals other-Hub entries
  assert.deepEqual(lists.mergeSaved(['srv']), ['p1', 'old1', 'old2', 'srv']);
  assert.ok(lists.savedEntries().includes(`${B}|p1`));
  lists.toggleSaved('p1', B);
  assert.equal(lists.snapshot(entryKey('p1', B)), null); // snapshot pruned once no list holds it
});

test('server sync sends only main-Hub ids', async () => {
  const lists = createMarketLists(memory());
  lists.toggleSaved('p1', B, validateRemoteItem(B, product('p1')));
  lists.toggleSaved('m1');
  const sent = [];
  const sync = createSavedSync({ lists, signedIn: () => true, invoke: async (name, args) => { sent.push([name, args]); return { items: [] }; } });
  await sync.pull();
  assert.deepEqual(sent[0][1].options.ids, ['m1']);
});

test('stored snapshots are untrusted: a tampered one is dropped on read, entries are shape-checked, the list is capped', () => {
  const storage = memory();
  const lists = createMarketLists(storage);
  lists.toggleSaved('p1', B, validateRemoteItem(B, product('p1')));
  const snaps = JSON.parse(storage.getItem('hub.market.remote'));
  snaps[`${B}|p1`].imageUrl = 'https://evil.example/x'; snaps[`${B}|p1`].priceJpyc = 'free';
  storage.setItem('hub.market.remote', JSON.stringify(snaps));
  assert.equal(lists.snapshot(`${B}|p1`), null);
  storage.setItem('hub.market.saved', JSON.stringify(['javascript:alert(1)|x', 'http://evil.example|x', `${B}/path|x`, `${B}|a/b`, 5, null, 'ok']));
  assert.deepEqual(lists.savedEntries(), ['ok']);
  for (let i = 0; i < LIST_MAX + 5; i++) lists.pushRecent(`r${i}`);
  assert.equal(lists.recentEntries().length, LIST_MAX);
});

// ---- UI ----
function mount(over = {}) {
  const dom = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  const document = dom.window.document;
  const lists = createMarketLists(memory());
  const opened = [];
  const calls = [];
  const deps = { gamesHost: document.createElement('div'), lists, loadProducts: async args => { calls.push(args); return over.page(args, calls.length); }, loadProductById: async id => product(id), loadTickets: async () => [], openItem: item => opened.push(item), asset: () => {}, friendlyError: String };
  const browse = createMarketBrowse({ document, host: document.getElementById('host'), deps, debounceMs: 0 });
  return { document, browse, lists, opened, calls };
}
const remoteRaw = id => validateRemoteItem(B, product(id));

test('every tile from another Hub shows its source Hub; main tiles do not; failures show a marker that retries', async () => {
  const { document, browse, calls } = mount({ page: () => ({ items: [product('m1'), remoteRaw('b1')], nextCursor: null, hasMore: false, failures: [C] }) });
  browse.show('all'); await browse.settled();
  const tiles = [...document.querySelectorAll('.mk-tile')];
  assert.equal(tiles.length, 2);
  assert.deepEqual(tiles.map(tile => tile.querySelector('.mk-tile-hub-name')?.textContent ?? null), [null, 'b.example']);
  assert.equal(tiles[1].querySelector('.mk-tile-hub').getAttribute('translate'), 'no');
  const marker = document.querySelector('.mk-hub-fail');
  assert.equal(marker.dataset.origin, C);
  assert.equal(document.querySelector('.mk-hub-fail-name').textContent, 'c.example');
  marker.click(); await browse.settled();
  assert.equal(calls.length, 2); // retry = a fresh load
});

test('opening and saving another Hub tile keeps the origin; same id on two Hubs are two tiles', async () => {
  const { document, browse, lists, opened } = mount({ page: () => ({ items: [product('same'), remoteRaw('same')], nextCursor: null, hasMore: false }) });
  browse.show('all'); await browse.settled();
  const wraps = [...document.querySelectorAll('.mk-tile-wrap')];
  assert.equal(wraps.length, 2);
  wraps[1].querySelector('.mk-tile').click();
  assert.equal(opened[0].origin, B);
  assert.deepEqual(lists.recentEntries(), [`${B}|same`]);
  wraps[1].querySelector('.mk-heart').click();
  assert.equal(lists.isSaved('same', B), true); assert.equal(lists.isSaved('same', ''), false);
  browse.setSavedOnly(true); await new Promise(resolve => setTimeout(resolve, 10));
  assert.equal(document.querySelectorAll('.mk-tile').length, 1);
  assert.equal(document.querySelector('.mk-tile').dataset.origin, B);
});

test('another Hub product page has no cart or checkout through this Hub: it offers connecting to that Hub', () => {
  const dom = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  const document = dom.window.document;
  const connected = [];
  const lists = createMarketLists(memory());
  const page = createMarketProductPage({ document, host: document.getElementById('host'), deps: { asset: () => {}, lists, addToCart: async () => { throw new Error('no'); }, goCheckout: () => { throw new Error('no'); }, openWeb: () => { throw new Error('no'); }, loadReviews: async () => { throw new Error('no'); }, connectHub: origin => connected.push(origin), mountSubscribe: () => { throw new Error('no'); } } });
  page.show(normalizeProduct(validateRemoteItem(B, product('p1', { fulfillmentType: 'seller_shipping', stockQuantity: 5 }))), {});
  assert.equal(document.querySelectorAll('.mk-buy .mk-btn').length, 1);
  assert.equal(document.querySelector('.mk-tile-hub-name').textContent, 'b.example');
  document.querySelector('[data-connect-hub]').click();
  assert.deepEqual(connected, [B]);
  assert.deepEqual(lists.recentEntries(), [`${B}|p1`]);
});
