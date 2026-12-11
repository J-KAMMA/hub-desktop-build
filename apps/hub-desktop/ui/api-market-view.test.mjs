import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { normalizeListing } from './ai-market.mjs';
import { createApiMarketView, filterApiListings, priceText } from './api-market-view.mjs';

const SELLER = '0x1111111111111111111111111111111111111111';
const SPLITTER = '0x2222222222222222222222222222222222222222';
const raw = (n, over = {}) => ({
  id: `00000000-0000-4000-8000-00000000000${n}`, type: 'ai.endpoint', kind: 'ai', purpose: `用途${n}`, providerName: `Prov ${n}`, baseUrl: `https://p${n}.example.com/v1`,
  modelIds: [`m${n}`], network: 'eip155:84532', currency: 'USDC', priceAtomic: 1000 * n, maxPriceAtomic: 10_000 * n, declaredLatencyMs: n === 3 ? null : Math.round(1000 / n),
  dataHandling: { retention: n % 2 === 0, training: n === 1, processingRegion: '日本' }, attested: false, sellerAddress: SELLER, payeeAddress: SPLITTER,
  createdAt: `2026-11-0${n}T00:00:00.000Z`, ...over,
});
const weather = normalizeListing(raw(4, { type: 'api.endpoint', kind: 'weather', modelIds: [], purpose: '天気予報', providerName: 'Wx' }));
const listings = [1, 2, 3].map((n) => normalizeListing(raw(n))).concat(weather);
const ids = (rows) => rows.map((l) => l.id.slice(-1));

test('normalized listings keep the per-call price (never above the maximum), purpose and creation time', () => {
  assert.equal(listings[0].priceAtomic, 1000);
  assert.equal(normalizeListing(raw(1, { priceAtomic: 999_999 })).priceAtomic, 10_000);
  assert.equal(normalizeListing(raw(1, { priceAtomic: undefined })).priceAtomic, 10_000);
  assert.equal(normalizeListing(raw(1, { openapiUrl: 'javascript:alert(1)' })).openapiUrl, null);
  assert.equal(listings[0].purpose, '用途1');
  assert.equal(listings[0].createdAt, '2026-11-01T00:00:00.000Z');
});

test('filters and sorts: newest, price, declared speed (undeclared last), declared data handling, kind and words', () => {
  assert.deepEqual(ids(filterApiListings(listings, { sort: 'newest' })), ['4', '3', '2', '1']);
  assert.deepEqual(ids(filterApiListings(listings)), ['4', '2', '1', '3'], 'おすすめ: declared latency first, then newest');
  assert.deepEqual(ids(filterApiListings(listings, { sort: 'price' })), ['1', '2', '3', '4']);
  assert.deepEqual(ids(filterApiListings(listings, { sort: 'speed' })), ['4', '2', '1', '3']);
  assert.deepEqual(ids(filterApiListings(listings, { noRetention: true, sort: 'price' })), ['1', '3']);
  assert.deepEqual(ids(filterApiListings(listings, { noTraining: true, sort: 'price' })), ['2', '3', '4']);
  assert.deepEqual(ids(filterApiListings(listings, { kind: 'weather' })), ['4']);
  assert.deepEqual(ids(filterApiListings(listings, { q: 'M2' })), ['2']);
  assert.deepEqual(filterApiListings(listings, { attested: true }), []);
});

function mount(overrides = {}) {
  const { window } = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  const document = window.document;
  const host = document.querySelector('#host');
  const used = [];
  const asked = [];
  const view = createApiMarketView({
    document, host, getListings: () => listings,
    market: { confirmUse: async (l) => { asked.push(l.id); return overrides.agree ?? true; } },
    onUse: (l, model) => used.push([l.id, model]),
    ...overrides.deps,
  });
  view.render();
  return { document, host, view, used, asked };
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const names = (host) => [...host.querySelectorAll('.amv-card-name')].map((n) => n.textContent);
const chipByText = (host, text) => [...host.querySelectorAll('.amv-pick')].find((b) => b.textContent.trim().startsWith(text));

test('the list is a search bar, kind chips with counts, filter chips, a result bar and a card grid; no explanatory text', () => {
  const { host } = mount();
  const search = host.querySelector('.amv-search');
  assert.equal(search.placeholder, 'API を探す');
  assert.deepEqual([...host.querySelectorAll('.amv-rail')[0].querySelectorAll('.amv-pick')].map((b) => b.textContent), ['すべて', 'AI 3', '天気 1']);
  assert.deepEqual([...host.querySelectorAll('.amv-rail')[1].querySelectorAll('.amv-pick')].map((b) => b.textContent.trim()), ['月額あり', '前払いあり', '支払い確認済み', '保存しない', '学習に使わない', '〜 価格']);
  assert.equal(host.querySelector('.amv-clear'), null);
  assert.equal(host.querySelector('.amv-count').textContent, '4 件');
  assert.deepEqual([...host.querySelector('.amv-sort-select').options].map((o) => o.textContent), ['おすすめ', '新しい順', '安い順', '速い順']);
  assert.equal(host.querySelectorAll('.amv-card').length, 4);
  assert.deepEqual(names(host), ['Wx', 'Prov 2', 'Prov 1', 'Prov 3']);
  const first = host.querySelector('.amv-card');
  assert.equal(first.tagName, 'BUTTON');
  assert.match(first.textContent, /天気予報/);
  assert.match(first.textContent, /0\.004USDC \/ 回/);
  assert.match(first.textContent, /テスト網/);
  assert.equal(host.querySelector('.amv-find p:not(.amv-count):not(.amv-empty-title)'), null, 'no explanatory paragraphs');
  assert.equal(host.querySelector('.amv-filters, .amv-row, .amv-help'), null);
});

test('chips filter in place, the clear link appears and resets, kind counts follow the chips', () => {
  const { host } = mount();
  chipByText(host, '保存しない').click();
  assert.deepEqual(names(host), ['Prov 1', 'Prov 3']);
  assert.equal(host.querySelector('.amv-count').textContent, '2 件');
  assert.equal(chipByText(host, '保存しない').getAttribute('aria-pressed'), 'true');
  assert.ok(host.querySelector('.amv-clear'));
  assert.equal(chipByText(host, 'AI').textContent, 'AI 2');
  assert.equal(chipByText(host, '天気'), undefined, 'kinds with 0 listings are hidden');
  chipByText(host, 'AI').click();
  assert.equal(chipByText(host, 'AI').getAttribute('aria-pressed'), 'true');
  host.querySelector('.amv-clear').click();
  assert.equal(host.querySelector('.amv-clear'), null);
  assert.equal(host.querySelectorAll('.amv-card').length, 3, 'the kind stays; the chips are cleared');
  chipByText(host, '支払い確認済み').click();
  assert.match(host.textContent, /見つかりません/);
});

test('the price chip cycles 0.01 → 0.1 → 1 → off', () => {
  const { host } = mount();
  const chip = () => [...host.querySelectorAll('.amv-rail')[1].querySelectorAll('.amv-pick')].find((b) => /〜/.test(b.textContent));
  chip().click();
  assert.equal(chip().textContent, '〜0.01');
  assert.equal(host.querySelectorAll('.amv-card').length, 4);
  chip().click();
  assert.equal(chip().textContent, '〜0.1');
  chip().click(); chip().click();
  assert.equal(chip().textContent, '〜 価格');
  assert.equal(chip().getAttribute('aria-pressed'), 'false');
});

test('the sort select reorders; typing is debounced and keeps the search field; the empty state clears everything', async () => {
  const { host } = mount();
  const select = host.querySelector('.amv-sort-select');
  select.value = 'price';
  select.dispatchEvent(new host.ownerDocument.defaultView.Event('change'));
  assert.deepEqual(names(host), ['Prov 1', 'Prov 2', 'Prov 3', 'Wx']);
  const search = host.querySelector('.amv-search');
  search.value = 'ｚｚｚ';
  search.dispatchEvent(new host.ownerDocument.defaultView.Event('input'));
  assert.equal(host.querySelectorAll('.amv-card').length, 4, 'not applied before the debounce');
  await sleep(220);
  assert.equal(host.querySelector('.amv-search'), search);
  assert.match(host.textContent, /見つかりません/);
  assert.equal(host.querySelector('.amv-count').textContent, '0 件');
  [...host.querySelectorAll('.amv-empty button')][0].click();
  assert.equal(host.querySelectorAll('.amv-card').length, 4);
  assert.equal(host.querySelector('.amv-sort-select').value, 'price', 'sort survives clearing');
});

test('the last search, filters and sort are remembered for the next mount (localStorage)', async () => {
  const dom = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  const make = () => { const host = dom.window.document.querySelector('#host'); const view = createApiMarketView({ document: dom.window.document, host, getListings: () => listings }); view.render(); return { host, view }; };
  const a = make();
  chipByText(a.host, '保存しない').click();
  const search = a.host.querySelector('.amv-search'); search.value = 'prov'; search.dispatchEvent(new dom.window.Event('input'));
  await sleep(220);
  const b = make();
  assert.equal(b.host.querySelector('.amv-search').value, 'prov');
  assert.equal(chipByText(b.host, '保存しない').getAttribute('aria-pressed'), 'true');
  assert.deepEqual(names(b.host), ['Prov 1', 'Prov 3']);
  dom.window.localStorage.setItem('amv.find.v1', '{"kind":"nope","sort":"x","maxPrice":5}');
  assert.equal(make().host.querySelectorAll('.amv-card').length, 4, 'invalid saved values are ignored');
});

test('the detail shows the maximum before use, marks the declaration, and uses only after the disclosure is agreed', async () => {
  const { host, used, asked } = mount();
  [...host.querySelectorAll('.amv-card')].find((r) => /Prov 2/.test(r.textContent)).click();
  assert.match(host.textContent, /都度払い/);
  assert.match(host.textContent, /0\.02 USDC（テスト用）/);
  assert.match(host.textContent, /これは提供者の申告で、jkamma は確認していません。/);
  host.querySelector('.amv-btn-primary').click();
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(asked, [listings[1].id]);
  assert.deepEqual(used, [[listings[1].id, 'm2']]);
  host.querySelector('.amv-back').click();
  assert.equal(host.querySelectorAll('.amv-card').length, 4);
});

test('a refused disclosure does not use the endpoint; other kinds have no AI button', async () => {
  const { host, used } = mount({ agree: false });
  [...host.querySelectorAll('.amv-card')][1].click();
  host.querySelector('.amv-btn-primary').click();
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(used, []);
  assert.match(host.textContent, /使うのをやめました/);
  host.querySelector('.amv-back').click();
  host.querySelector('.amv-card').click();
  assert.equal(host.querySelector('.amv-btn-primary'), null);
});

test('the css uses tokens only, keeps gold to lines and text, and draws no shadows or gradients', () => {
  const css = readFileSync(new URL('./api-market-view.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  assert.doesNotMatch(css, /#[0-9a-fA-F]{3,8}\b|\brgba?\(|\bhsla?\(|\bwhite(?![-\w])|\bblack(?![-\w])/);
  assert.doesNotMatch(css, /box-shadow|gradient|transform/);
  assert.doesNotMatch(css, /background(?:-color)?\s*:\s*var\(--emphasis\)/);
  assert.doesNotMatch(css, /font-weight\s*:\s*(500|600|650)\b/);
});

test('the market tree shows the API market row only when app.js asks for it', async () => {
  const { marketTreeModel } = await import('./market-tree.mjs');
  const labels = (model) => model[0].children.map((c) => c.label);
  assert.ok(!labels(marketTreeModel()).includes('APIの窓口'));
  const children = marketTreeModel({ apiMarket: true })[0].children;
  const row = children.find((c) => c.route.page === 'api');
  assert.deepEqual([row.label, row.route], ['APIの窓口', { page: 'api' }]);
  assert.ok(!labels(marketTreeModel()).includes('APIの購入'));
  // ライブラリ（page: 'purchased'）と同時に現在にならないよう、APIの行は page: 'api' の枝で分ける。
  assert.deepEqual(children.slice(-2).map((c) => [c.label, c.route]), [['APIの購入', { page: 'api', category: 'purchased' }], ['APIの売上', { page: 'api', category: 'sales' }]]);
});

const tick = () => new Promise((r) => setTimeout(r, 0));
const minePayload = (over = {}) => ({
  address: SELLER,
  using: [
    { listingId: listings[1].id, providerName: 'Prov 2', network: 'eip155:84532', monthly: { active: true, expiresAt: 1_800_000_000, quota: 100 }, channel: { status: 'open', remainingAtomic: '750000', depositAtomic: '1000000' }, channelError: null, spentThisMonthAtomic: '2500' },
    { listingId: listings[0].id, providerName: 'Prov 1', network: 'eip155:84532', monthly: null, channel: null, channelError: null, spentThisMonthAtomic: '1000' },
  ],
  selling: [{ key: 'k', listingIds: [listings[2].id], providerName: 'Prov 3', network: 'eip155:84532', splitter: SPLITTER, deployed: true, balanceAtomic: '12340000', error: null }],
  ...over,
});
function mountMine({ data = minePayload(), collect = async () => ({ sellerAtomic: '12216600' }), load } = {}) {
  const calls = { load: [], collect: [] };
  const m = mount({ deps: {
    mine: {
      load: async (ls) => { calls.load.push(ls.map((l) => l.id)); return load ? load(ls) : data; },
      collect: async (l) => { calls.collect.push(l.id); return collect(l); },
    },
  } });
  return { ...m, calls };
}

test('購入済み and 売上 render as compact cards with badges, balance, month spend and buttons', async () => {
  const { view, host, calls } = mountMine();
  view.showMine('purchased'); await tick();
  assert.equal(calls.load.length, 1);
  assert.equal(host.dataset.page, 'purchased');
  let sections = host.querySelectorAll('.amv-mine-section');
  assert.deepEqual([...sections].map((s) => s.getAttribute('aria-label')), ['購入済み']);
  const cards = sections[0].querySelectorAll('.amv-mine-card');
  assert.equal(cards.length, 2);
  assert.match(cards[0].textContent, /Prov 2/);
  assert.deepEqual([...cards[0].querySelectorAll('.amv-badge')].map((b) => b.textContent), ['月額', '前払い']);
  assert.match(cards[0].textContent, /残高 0\.75 USDC/);
  assert.match(cards[0].textContent, /今月 0\.0025 USDC/);
  assert.deepEqual([...cards[1].querySelectorAll('.amv-badge')].map((b) => b.textContent), ['都度']);
  view.showMine('sales'); await tick();
  assert.equal(host.dataset.page, 'sales');
  sections = host.querySelectorAll('.amv-mine-section');
  assert.deepEqual([...sections].map((s) => s.getAttribute('aria-label')), ['売上']);
  const sell = sections[0].querySelectorAll('.amv-mine-card');
  assert.equal(sell.length, 1);
  assert.match(sell[0].textContent, /受け取れる 12\.34 USDC/);
  assert.equal(sell[0].querySelector('button').textContent, '受け取る');
  assert.equal(host.querySelector('.amv-mine p:not(.amv-mine-facts):not(.amv-plan-status)'), null, 'no explanatory paragraphs');
});

test('購入済み: 開く goes to the listing detail; the empty state is an icon and one short phrase', async () => {
  const { view, host } = mountMine();
  view.showMine(); await tick();
  [...host.querySelectorAll('.amv-mine-card button')].find((b) => b.textContent === '開く').click();
  assert.equal(view.state().page, 'list');
  assert.equal(view.state().openId, listings[1].id);
  assert.ok(host.querySelector('.amv-detail'));
  const empty = mountMine({ data: { address: SELLER, using: [], selling: [] } });
  empty.view.showMine('purchased'); await tick();
  const boxes = [...empty.host.querySelectorAll('.amv-mine-empty')];
  empty.view.showMine('sales'); await tick();
  boxes.push(...empty.host.querySelectorAll('.amv-mine-empty'));
  assert.equal(boxes.length, 2);
  for (const box of boxes) { assert.ok(box.querySelector('svg')); assert.equal(box.querySelector('span').textContent, 'まだありません'); }
  assert.equal(empty.host.querySelectorAll('.amv-mine-card').length, 0);
});

test('売上: 受け取る calls market_collect for the selling listing, shows the result, and reloads', async () => {
  const { view, host, calls } = mountMine();
  view.showMine('sales'); await tick();
  [...host.querySelectorAll('.amv-mine-card button')].find((b) => b.textContent === '受け取る').click();
  await tick(); await tick();
  assert.deepEqual(calls.collect, [listings[2].id]);
  assert.equal(calls.load.length, 2);
  assert.match(host.querySelector('[role="status"]').textContent, /受け取りました 12\.2166 USDC/);
});

test('売上: errors are short labels; zero or unreadable balances cannot be collected; a failed load keeps the page', async () => {
  const failing = mountMine({ collect: async () => { throw new Error('market_nothing_to_collect'); } });
  failing.view.showMine('sales'); await tick();
  [...failing.host.querySelectorAll('.amv-mine-card button')].find((b) => b.textContent === '受け取る').click();
  await tick(); await tick();
  assert.match(failing.host.querySelector('[role="status"]').textContent, /受け取る額がありません/);
  for (const sell of [{ balanceAtomic: '0', error: null }, { balanceAtomic: null, error: 'mock_no_answer' }]) {
    const data = minePayload({ selling: [{ key: 'k', listingIds: [listings[2].id], providerName: 'Prov 3', network: 'eip155:84532', splitter: SPLITTER, deployed: true, ...sell }] });
    const m = mountMine({ data });
    m.view.showMine('sales'); await tick();
    assert.equal([...m.host.querySelectorAll('.amv-mine-card button')].find((b) => b.textContent === '受け取る').disabled, true);
  }
  const broken = mountMine({ load: async () => { throw new Error('wallet_unavailable'); } });
  broken.view.showMine(); await tick();
  assert.ok(broken.host.querySelector('.amv-mine'));
  assert.ok(broken.host.querySelector('[role="status"]').textContent.length > 0);
});

test('購入済み・売上: without a wallet command (no mine dep) the list stays; the page and the list switch with showList', async () => {
  const plain = mount();
  plain.view.showMine();
  assert.ok(plain.host.querySelector('.amv-find'), 'falls back to the list');
  const { view, host } = mountMine();
  view.showMine(); await tick();
  view.showList();
  assert.ok(host.querySelector('.amv-find'));
  assert.equal(host.dataset.page, 'list');
});

test('a prepaid card asks for ten calls at least, and only shows a deposit this device has no record of', async () => {
  const { window } = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  const listing = normalizeListing(raw(5, { prepaid: { pricePerCallAtomic: 20_000, channelContract: SPLITTER } }));
  assert.equal(listing.prepaid.pricePerCallAtomic, 20_000);
  const show = async (channel) => {
    const host = window.document.createElement('div'); window.document.body.replaceChildren(host);
    const opened = [];
    const view = createApiMarketView({ document: window.document, host, getListings: () => [listing], market: { confirmUse: async () => true },
      plans: { status: async () => ({ monthly: null, channel }), open: async (l, a) => opened.push(a) } });
    view.open(listing.id);
    await new Promise((r) => setTimeout(r, 0));
    return { card: host.querySelector('.amv-plan-prepaid'), opened };
  };
  const { card, opened } = await show({ status: 'none' });
  const input = card.querySelector('.amv-plan-amount-input');
  assert.equal(input.min, '0.2');
  input.value = '0.19'; card.querySelector('.amv-plan-cta').click(); await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(opened, []);
  input.value = '0.2'; card.querySelector('.amv-plan-cta').click(); await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(opened, ['200000']);
  const lost = (await show({ status: 'open', usable: false, depositAtomic: '500000', remainingAtomic: null })).card;
  assert.equal(lost.querySelector('.amv-plan-amount-input'), null);
  assert.match(lost.textContent, /0\.5/);
  assert.match(lost.textContent, /この端末では使えません/);
  assert.match(lost.textContent, /預け入れ 0\.5/);
  assert.doesNotMatch(lost.textContent, /残高/);
  assert.match(lost.textContent, /締めを申し出る/);
});

const tickNow = () => new Promise((r) => setTimeout(r, 0));
test('試す: 新しく払う appears only after a taken payment, and repeats the same call with payAgain', async () => {
  const calls = [];
  let fail = 'market_payment_unresolved';
  const { view, host, window } = (() => {
    const m = mount({ deps: { request: async (l, call) => { calls.push(call); if (fail) throw fail; return { status: 200, body: 'ok', paidAtomic: '0', paymentMode: 'free' }; } } });
    return { ...m, window: m.document.defaultView };
  })();
  view.open(weather.id);
  const form = host.querySelector('.amv-call');
  const again = [...form.querySelectorAll('button')].find((b) => b.textContent === '新しく払う');
  const submit = async () => { form.dispatchEvent(new window.Event('submit', { cancelable: true })); await tickNow(); await tickNow(); };
  assert.equal(again.hidden, true);
  form.querySelector('.amv-call-path').value = '/x';
  await submit();
  assert.equal(again.hidden, true);
  fail = 'market_payment_taken';
  await submit();
  assert.equal(again.hidden, false);
  assert.match(form.textContent, /前の支払いは済んでいます/);
  // What was sent is paid again, whatever the fields say by now.
  form.querySelector('.amv-call-path').value = '/other';
  fail = '';
  again.click(); await tickNow(); await tickNow();
  assert.equal(again.hidden, true);
  assert.deepEqual(calls.map((c) => [c.path, c.payAgain]), [['/x', undefined], ['/x', undefined], ['/x', true]]);
});

test('月額: 新しく払う appears next to the button after a taken payment only', async () => {
  const listing = normalizeListing(raw(6, { monthly: { priceAtomic: 5_000_000, quota: null } }));
  const { window } = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  const host = window.document.querySelector('#host');
  const asked = [];
  const view = createApiMarketView({ document: window.document, host, getListings: () => [listing], market: { confirmUse: async () => true },
    plans: { status: async () => ({ monthly: null, channel: null }), subscribe: async (l, path, again) => { asked.push(again); throw again ? 'wallet_user_rejected' : 'market_payment_taken'; } } });
  view.open(listing.id); await tickNow();
  const card = host.querySelector('.amv-plan-monthly');
  const find = (text) => [...card.querySelectorAll('button')].find((b) => b.textContent === text);
  assert.equal(find('新しく払う'), undefined);
  find('月額を始める').click(); await tickNow(); await tickNow();
  find('新しく払う').click(); await tickNow(); await tickNow();
  assert.deepEqual(asked, [false, true]);
  assert.equal(find('新しく払う'), undefined);
});

test('購入済み: another device\'s prepaid is a deposit that cannot be used here, not a balance', async () => {
  const { window } = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  const host = window.document.querySelector('#host');
  const channel = { status: 'open', usable: false, remainingAtomic: null, depositAtomic: '1500000' };
  const view = createApiMarketView({ document: window.document, host, getListings: () => listings, mine: { load: async () => ({ using: [{ listingId: listings[0].id, providerName: 'P', network: 'eip155:43113', monthly: null, channel, channelError: null, spentThisMonthAtomic: '0' }], selling: [] }) } });
  view.showMine(); await tickNow();
  const card = host.querySelector('.amv-mine-card').textContent;
  assert.match(card, /預け入れ 1\.5 USDC/);
  assert.match(card, /この端末では使えません/);
  assert.doesNotMatch(card, /残高/);
});

test('a price says real USDC on mainnet and test USDC on a testnet', () => {
  assert.equal(priceText(1_500_000, 'eip155:43114'), '1.5 USDC');
  assert.doesNotMatch(priceText(1_500_000, 'eip155:43114'), /テスト/);
  for (const network of ['eip155:43113', 'eip155:84532']) assert.equal(priceText(10_000, network), '0.01 USDC（テスト用）');
});

test('試す: a paid call of 10000 atomic units shows as paid, a zero or malformed amount shows no payment (G-M1)', async () => {
  const show = async (paidAtomic) => {
    const m = mount({ deps: { request: async () => ({ status: 200, body: 'ok', paidAtomic, paymentMode: 'direct' }) } });
    m.view.open(weather.id);
    const form = m.host.querySelector('.amv-call');
    form.querySelector('.amv-call-path').value = '/x';
    form.dispatchEvent(new m.document.defaultView.Event('submit', { cancelable: true }));
    await tickNow(); await tickNow();
    return m.host.textContent;
  };
  assert.match(await show('10000'), /を支払いました/);
  assert.doesNotMatch(await show('10000'), /支払いなし/);
  assert.match(await show('0'), /支払いなし/);
  assert.match(await show('abc'), /支払いなし/);
});

test('売上: a seller holding only AVAX can collect, and the other assets are listed (G-M1)', async () => {
  const data = minePayload({ selling: [{ key: 'k', listingIds: [listings[2].id], providerName: 'Prov 3', network: 'eip155:43113', splitter: SPLITTER, deployed: true, balanceAtomic: '0', balances: [{ asset: 'avax', atomic: '1500000000000000000' }, { asset: 'jpyc', atomic: '0' }], error: null }] });
  const { view, host } = mountMine({ data });
  view.showMine('sales'); await tick();
  const card = host.querySelector('.amv-mine-card');
  assert.match(card.textContent, /受け取れる 1\.5 AVAX/);
  assert.doesNotMatch(card.textContent, /JPYC/);
  assert.equal([...card.querySelectorAll('button')].find((b) => b.textContent === '受け取る').disabled, false);
});

test('the lost-backslash pattern never returns in the market UI files (G-M1)', () => {
  for (const file of ['api-market-view.mjs', 'api-market-assets.mjs', 'api-market-search.mjs', 'ai-market.mjs']) {
    const source = readFileSync(new URL(`./${file}`, import.meta.url), 'utf8');
    assert.doesNotMatch(source, /\/\^?(\[[^\]]*\])?d[*+{]/, `${file}: a regex starts with a bare d quantifier (lost backslash before d)`);
    assert.doesNotMatch(source, /\/\^s[*+]|\(\/s\+\//, `${file}: a bare s quantifier (lost backslash before s)`);
  }
});
