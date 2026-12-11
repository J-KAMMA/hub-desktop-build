import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { createP2pMarketView, DEFAULT_CHAIN } from './p2p-market-view.mjs';
import { ORDERS_KEY, addOrder, addressDraft, errorLabel, findEscrowId, loadOrders, removeOrder, sanitizeOrder, saveOrders } from './p2p-market-orders.mjs';
import { marketTreeModel } from './market-tree.mjs';

const ESCROW = `0x${'ab'.repeat(32)}`;
const CONTRACT = `0x${'cd'.repeat(32)}`;
const LISTING = '0123456789abcdef0123456789abcdef';
const listing = (over = {}) => ({
  cid: 'bagaaiera', listingId: LISTING, revision: 1, author: 'did:key:zAuthorAuthorAuthor', actor: 'https://hub.example/users/maki', title: '手作りのスプーン', body: 'カエデ材\n送料込み',
  kind: 'physical', chainId: 43113, network: 'Avalanche Fuji', symbol: 'JPYC', price: '1500000000000000000000', priceText: '1500', payTo: '0x2222222222222222222222222222222222222222',
  issuedAt: '2026-12-08T00:00:00.000Z', expiresAt: '2026-12-15T00:00:00.000Z', own: false, fee: '0', ...over,
});
const memory = () => { const map = new Map(); return { getItem: (k) => map.get(k) ?? null, setItem: (k, v) => map.set(k, String(v)), map }; };
const sleep = (ms = 0) => new Promise((r) => setTimeout(r, ms));
async function settle() { for (let i = 0; i < 5; i += 1) await sleep(0); }

const WALLET = '0x2222222222222222222222222222222222222222';
function mount({ handlers = {}, storage = memory(), actor = 'https://hub.example/users/me', openDm = null } = {}) {
  const { window } = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  const document = window.document;
  const calls = [];
  const dms = [];
  const invoke = async (name, args) => {
    calls.push([name, args]);
    if (!(name in handlers)) throw new Error(`unscripted:${name}`);
    const h = handlers[name];
    return typeof h === 'function' ? h(args) : h;
  };
  const view = createP2pMarketView({ document, host: document.querySelector('#host'), invoke, storage, getActor: async () => actor, openDm: openDm ?? (async (dm) => { dms.push(dm); }), now: () => 1_700_000_000_000 });
  return { document, host: document.querySelector('#host'), view, calls, dms, storage, window };
}
const q = (m, selector) => m.host.querySelector(selector);
const qa = (m, selector) => [...m.host.querySelectorAll(selector)];
const tab = (m, label) => qa(m, '.p2m-tab').find((b) => b.textContent.includes(label));

// ---------------------------------------------------------------------------
// 注文の控え（純粋な部分）
// ---------------------------------------------------------------------------

test('order records keep only a validated shape and never an address or a key', () => {
  const order = sanitizeOrder({ chainId: 43113, escrowId: ESCROW.toUpperCase().replace('0X', '0x'), contractId: CONTRACT, role: 'buyer', listingId: LISTING, revision: 2, title: 'a\nb', priceText: '1500', symbol: 'JPYC', sellerActor: 'https://hub.example/users/maki', createdAt: 5, address: '東京都…', privateKey: 'x' });
  assert.deepEqual(Object.keys(order).sort(), ['chainId', 'contractId', 'createdAt', 'escrowId', 'listingId', 'priceText', 'revision', 'role', 'sellerActor', 'symbol', 'title']);
  assert.equal(order.escrowId, ESCROW);
  assert.equal(order.title, 'a b');
  for (const bad of [null, 'x', {}, { chainId: 0, escrowId: ESCROW, role: 'buyer' }, { chainId: 43113, escrowId: '0x12', role: 'buyer' }, { chainId: 43113, escrowId: ESCROW, role: 'admin' }]) assert.equal(sanitizeOrder(bad), null);
  assert.equal(sanitizeOrder({ chainId: 43113, escrowId: ESCROW, role: 'seller', sellerActor: 'javascript:alert(1)' }).sellerActor, '');
});

test('the order list is stored under the hub.-namespaced key, deduplicated and newest first', () => {
  assert.equal(ORDERS_KEY, 'hub.p2pMarket.orders');
  const storage = memory();
  let orders = addOrder([], { chainId: 43113, escrowId: ESCROW, role: 'buyer', title: '一', createdAt: 1 });
  orders = addOrder(orders, { chainId: 43113, escrowId: `0x${'11'.repeat(32)}`, role: 'seller', title: '二', createdAt: 2 });
  orders = addOrder(orders, { chainId: 43113, escrowId: ESCROW, role: 'buyer', priceText: '9' });
  assert.deepEqual(orders.map((o) => o.title), ['一', '二']);
  assert.equal(orders[0].priceText, '9');
  assert.equal(saveOrders(storage, orders), true);
  assert.deepEqual([...storage.map.keys()], [ORDERS_KEY]);
  assert.deepEqual(loadOrders(storage), orders);
  assert.deepEqual(removeOrder(orders, 43113, ESCROW).map((o) => o.title), ['二']);
  assert.deepEqual(loadOrders({ getItem: () => 'not json' }), []);
  assert.deepEqual(loadOrders({ getItem: () => '{"a":1}' }), []);
  assert.deepEqual(loadOrders(null), []);
});

test('the address DM draft carries the order id and leaves the address blank', () => {
  const draft = addressDraft({ title: 'スプーン', escrowId: ESCROW, listingId: LISTING, revision: 1, priceText: '1500', symbol: 'JPYC' });
  assert.ok(draft.includes(ESCROW) && draft.includes('スプーン') && draft.includes('1500 JPYC'));
  assert.ok(draft.split('\n').includes('住所:'), 'the user types the address');
  assert.equal(findEscrowId(draft), ESCROW);
  assert.equal(findEscrowId('no id here'), null);
  assert.equal(findEscrowId(`x ${ESCROW.toUpperCase().replace('0X', '0x')} y`), ESCROW);
});

test('errors become short labels and unknown words are shown as they are', () => {
  assert.equal(errorLabel(new Error('no_root_key')), '根鍵がありません');
  assert.equal(errorLabel('wallet_user_rejected'), '取り消しました');
  assert.equal(errorLabel('media_unavailable:node_storage'), 'ノードを使えません');
  assert.equal(errorLabel('something odd'), 'something odd');
  assert.equal(errorLabel(''), '失敗しました');
});

test('the market tree gets a P2P row only when asked', () => {
  const labels = (model) => model[0].children.map((c) => c.label);
  assert.ok(!labels(marketTreeModel()).includes('P2P'));
  const withP2p = marketTreeModel({ p2p: true })[0].children.find((c) => c.label === 'P2P');
  assert.deepEqual(withP2p.route, { page: 'p2p' });
});

// ---------------------------------------------------------------------------
// 画面
// ---------------------------------------------------------------------------

test('the list shows fee 0 and renders every user string as text, never as markup', async () => {
  const evil = listing({ title: '<img src=x onerror=alert(1)>', body: '<script>alert(1)</script>' });
  const m = mount({ handlers: { p2p_market_list: { enabled: true, items: [evil, listing({ listingId: 'f'.repeat(32), title: '二つ目' })] } } });
  m.view.show('list');
  await settle();
  assert.deepEqual(m.calls[0], ['p2p_market_list', { sync: true }]);
  assert.equal(qa(m, '.p2m-card').length, 2);
  assert.ok(q(m, '.p2m-card').textContent.includes('<img src=x onerror=alert(1)>'));
  assert.equal(m.host.querySelector('img'), null);
  assert.equal(m.host.querySelector('script'), null);
  assert.ok(q(m, '.p2m-fee').textContent.includes('0'));
  q(m, '.p2m-card').click();
  assert.equal(q(m, '.p2m-text').textContent, '<script>alert(1)</script>');
  assert.equal(m.host.querySelector('script'), null);
  const facts = Object.fromEntries(qa(m, '.p2m-facts > div').map((r) => [r.children[0].textContent, r.children[1].textContent]));
  assert.equal(facts['手数料'], '0');
  assert.equal(facts['価格'], '1500 JPYC');
});

test('an empty list and a disabled receive setting show a symbol and a short label', async () => {
  const m = mount({ handlers: { p2p_market_list: { enabled: true, items: [] } } });
  m.view.show('list'); await settle();
  assert.equal(q(m, '.p2m-empty-title').textContent, '出品なし');
  const off = mount({ handlers: { p2p_market_list: { enabled: false, items: [] } } });
  off.view.show('list'); await settle();
  assert.equal(q(off, '.p2m-empty-title').textContent, '受け取りオフ');
  assert.ok(q(off, '.p2m-empty svg'));
});

test('buying sends only the listing id and revision, records the order locally and moves to the orders tab', async () => {
  const bought = { contractId: CONTRACT, escrowId: ESCROW, chainId: 43113, txHashes: ['0x1', '0x2'], state: 'funded' };
  const m = mount({ handlers: {
    p2p_market_list: { enabled: true, items: [listing()] },
    p2p_market_buy: bought,
    p2p_market_order: { chainId: 43113, escrowId: ESCROW, state: 'funded', role: 'buyer', amountText: '1500', symbol: 'JPYC', actions: [] },
  } });
  m.view.show('list'); await settle();
  q(m, '.p2m-card').click();
  q(m, '.p2m-primary').click();
  await settle();
  const buy = m.calls.find(([name]) => name === 'p2p_market_buy');
  assert.deepEqual(buy[1], { listingId: LISTING, revision: 1 }, 'nothing but the id and revision goes to the native side');
  const saved = JSON.parse(m.storage.map.get(ORDERS_KEY));
  assert.equal(saved.length, 1);
  assert.deepEqual([saved[0].role, saved[0].escrowId, saved[0].contractId, saved[0].title, saved[0].sellerActor], ['buyer', ESCROW, CONTRACT, '手作りのスプーン', 'https://hub.example/users/maki']);
  assert.equal(tab(m, '注文').getAttribute('aria-pressed'), 'true');
  assert.equal(qa(m, '.p2m-order').length, 1);
  assert.equal(q(m, '.p2m-state').textContent, '入金済み');
});

test('a refused or failed payment leaves no order and shows a short label', async () => {
  const m = mount({ handlers: { p2p_market_list: { enabled: true, items: [listing()] }, p2p_market_buy: () => { throw new Error('wallet_user_rejected'); } } });
  m.view.show('list'); await settle();
  q(m, '.p2m-card').click();
  q(m, '.p2m-primary').click();
  await settle();
  assert.equal(q(m, '.p2m-msg').textContent, '取り消しました');
  assert.equal(m.storage.map.get(ORDERS_KEY), undefined);
  assert.equal(tab(m, '一覧').getAttribute('aria-pressed'), 'true');
});

test('your own listing offers withdrawal, not purchase', async () => {
  const m = mount({ handlers: { p2p_market_list: { enabled: true, items: [listing({ own: true })] }, p2p_market_withdraw: { withdrawn: true } } });
  m.view.show('list'); await settle();
  q(m, '.p2m-card').click();
  assert.equal(q(m, '.p2m-primary'), null);
  qa(m, '.p2m-btn').find((b) => b.textContent.includes('取り下げ')).click();
  await settle();
  assert.deepEqual(m.calls.find(([n]) => n === 'p2p_market_withdraw')[1], { listingId: LISTING });
});

test('the sell form passes text, kind and price with the own actor URL; the signing is native', async () => {
  const m = mount({ handlers: { wallet_status: { address: WALLET }, p2p_market_list: { enabled: true, items: [] }, p2p_market_publish: { listingId: LISTING, revision: 1, cid: 'bag' } } });
  m.view.show('sell'); await settle();
  assert.equal(q(m, '.p2m-addr .p2m-label').textContent, '公開されるアドレス', 'the address that becomes public is shown before signing');
  assert.equal(q(m, '.p2m-addr-value').textContent, WALLET);
  assert.equal(m.calls.some(([n]) => n === 'p2p_market_publish'), false);
  const [title, body, price] = [q(m, 'input[aria-label="題"]'), q(m, 'textarea'), q(m, 'input[aria-label="価格"]')];
  title.value = 'スプーン'; body.value = 'カエデ'; price.value = ' 12.5 ';
  q(m, 'select').value = 'digital';
  assert.ok(q(m, '.p2m-fee'), 'fee 0 is shown on the form');
  q(m, 'form').dispatchEvent(new m.window.Event('submit', { cancelable: true, bubbles: true }));
  await settle();
  const sent = m.calls.find(([n]) => n === 'p2p_market_publish');
  assert.deepEqual(sent[1], { title: 'スプーン', body: 'カエデ', kind: 'digital', price: '12.5', actor: 'https://hub.example/users/me' });
  assert.equal(tab(m, '一覧').getAttribute('aria-pressed'), 'true', 'after publishing the list is shown');
});

test('without a root key the sell form refuses with a short label', async () => {
  const m = mount({ handlers: { wallet_status: { address: WALLET }, p2p_market_list: { enabled: true, items: [] }, p2p_market_publish: () => { throw new Error('no_root_key'); } } });
  m.view.show('sell'); await settle();
  q(m, 'form').dispatchEvent(new m.window.Event('submit', { cancelable: true, bubbles: true }));
  await settle();
  assert.equal(q(m, '.p2m-msg').textContent, '根鍵がありません');
  const noProfile = mount({ actor: null, handlers: { wallet_status: { address: WALLET }, p2p_market_list: { enabled: true, items: [] }, p2p_market_publish: {} } });
  noProfile.view.show('sell'); await settle();
  q(noProfile, 'form').dispatchEvent(new noProfile.window.Event('submit', { cancelable: true, bubbles: true }));
  await settle();
  assert.equal(noProfile.calls.some(([n]) => n === 'p2p_market_publish'), false, 'nothing is signed without an actor');
  assert.equal(q(noProfile, '.p2m-msg').textContent, 'Hubのプロフィールが必要です');
});

test('nothing is signed when the address that would become public cannot be read', async () => {
  const m = mount({ handlers: { wallet_status: () => { throw new Error('wallet_locked'); }, p2p_market_list: { enabled: true, items: [] }, p2p_market_publish: {} } });
  m.view.show('sell'); await settle();
  assert.equal(q(m, '.p2m-addr-value').textContent, '—');
  q(m, 'form').dispatchEvent(new m.window.Event('submit', { cancelable: true, bubbles: true }));
  await settle();
  assert.equal(m.calls.some(([n]) => n === 'p2p_market_publish'), false);
  assert.equal(q(m, '.p2m-msg').textContent, 'アドレスが正しくありません');
});

test('a failed seller lookup shows the existing error and opens nothing', async () => {
  const storage = memory();
  saveOrders(storage, [{ chainId: 43113, escrowId: ESCROW, contractId: CONTRACT, role: 'buyer', listingId: LISTING, revision: 1, title: 'スプーン', priceText: '1500', symbol: 'JPYC', sellerActor: 'https://hub.example/users/maki', createdAt: 1 }]);
  const m = mount({ storage, openDm: async () => { throw new Error('p2p_dm_unresolved'); }, handlers: { p2p_market_order: { chainId: 43113, escrowId: ESCROW, state: 'funded', role: 'buyer', actions: [] } } });
  m.view.show('orders'); await settle();
  q(m, '.p2m-btn[data-dm]').click();
  await settle();
  assert.equal(q(m, '.p2m-msg').textContent, '売り手を特定できません');
  assert.equal(m.dms.length, 0);
});

test('orders show the next action per role, press it with the order id, and refresh the state', async () => {
  const storage = memory();
  saveOrders(storage, [{ chainId: 43113, escrowId: ESCROW, contractId: CONTRACT, role: 'seller', listingId: LISTING, revision: 1, title: 'スプーン', priceText: '1500', symbol: 'JPYC', sellerActor: '', createdAt: 1 }]);
  let state = 'funded';
  const m = mount({ storage, handlers: {
    p2p_market_order: () => ({ chainId: 43113, escrowId: ESCROW, state, role: 'seller', amountText: '1500', symbol: 'JPYC', actions: state === 'funded' ? [{ name: 'markShipped', label: '出荷済みにする' }, { name: 'refundBySeller', label: '買い手へ返金する' }] : [] }),
    p2p_market_act: () => { state = 'shipped'; return { txHash: '0x9', action: 'markShipped' }; },
  } });
  m.view.show('orders'); await settle();
  assert.deepEqual(qa(m, '.p2m-btn[data-action]').map((b) => b.dataset.action), ['markShipped', 'refundBySeller']);
  assert.equal(q(m, '.p2m-order .p2m-badge').textContent, '売り');
  assert.equal(qa(m, '.p2m-btn[data-dm]').length, 0, 'the seller side has no address button');
  q(m, '.p2m-btn[data-action="markShipped"]').click();
  await settle();
  assert.deepEqual(m.calls.find(([n]) => n === 'p2p_market_act')[1], { chainId: 43113, action: 'markShipped', escrowId: ESCROW });
  assert.equal(q(m, '.p2m-state').textContent, '出荷済み');
  assert.equal(qa(m, '.p2m-btn[data-action]').length, 0);
});

test('the buyer opens a DM draft to the seller with the address left blank', async () => {
  const storage = memory();
  saveOrders(storage, [{ chainId: 43113, escrowId: ESCROW, contractId: CONTRACT, role: 'buyer', listingId: LISTING, revision: 1, title: 'スプーン', priceText: '1500', symbol: 'JPYC', sellerActor: 'https://hub.example/users/maki', createdAt: 1 }]);
  const m = mount({ storage, handlers: { p2p_market_order: { chainId: 43113, escrowId: ESCROW, state: 'funded', role: 'buyer', actions: [] } } });
  m.view.show('orders'); await settle();
  q(m, '.p2m-btn[data-dm]').click();
  await settle();
  assert.equal(m.dms.length, 1);
  assert.equal(m.dms[0].actor, 'https://hub.example/users/maki');
  assert.ok(m.dms[0].text.includes(ESCROW) && m.dms[0].text.split('\n').includes('住所:'));
});

test('a buyer of a funded order gets one button that sends only the network and the order id; nothing else, nowhere else', async () => {
  const storage = memory();
  const row = (role, escrowId) => ({ chainId: 43113, escrowId, contractId: CONTRACT, role, listingId: LISTING, revision: 1, title: 'データ', priceText: '10', symbol: 'JPYC', sellerActor: 'https://hub.example/users/maki', createdAt: 1 });
  const OTHER = `0x${'11'.repeat(32)}`;
  saveOrders(storage, [row('buyer', ESCROW), row('seller', OTHER)]);
  let outcome = 'ok';
  const m = mount({ storage, handlers: {
    p2p_market_order: (args) => ({ chainId: 43113, escrowId: args.escrowId, state: 'funded', role: args.escrowId === ESCROW ? 'buyer' : 'seller', actions: [] }),
    p2p_market_request_delivery: () => { if (outcome !== 'ok') throw new Error(outcome); return { escrowId: ESCROW, deliveryRequested: true }; },
  } });
  m.view.show('orders'); await settle();
  const buttons = qa(m, '.p2m-btn[data-delivery]');
  assert.equal(buttons.length, 1, 'only the buyer row has it');
  assert.equal(buttons[0].textContent, '受け取りを依頼');
  assert.ok(buttons[0].querySelector('svg'), 'a symbol, not a sentence');
  outcome = 'dm_disabled';
  buttons[0].click(); await settle();
  assert.equal(q(m, '.p2m-msg').textContent, 'DMがオフです');
  assert.equal(qa(m, '.p2m-asked').length, 0);
  outcome = 'ok';
  q(m, '.p2m-btn[data-delivery]').click(); await settle();
  const sent = m.calls.filter(([name]) => name === 'p2p_market_request_delivery');
  assert.deepEqual(sent.at(-1), ['p2p_market_request_delivery', { chainId: 43113, escrowId: ESCROW }], 'the window passes the order only');
  assert.equal(q(m, '.p2m-msg').textContent, '依頼しました');
  assert.equal(q(m, '.p2m-asked').textContent, '依頼済み');
});

test('no delivery button once the order is shipped or settled', async () => {
  const storage = memory();
  saveOrders(storage, [{ chainId: 43113, escrowId: ESCROW, contractId: CONTRACT, role: 'buyer', listingId: LISTING, revision: 1, title: 'データ', priceText: '10', symbol: 'JPYC', sellerActor: 'https://hub.example/users/maki', createdAt: 1 }]);
  for (const stateName of ['shipped', 'released', 'refunded', 'none']) {
    const m = mount({ storage, handlers: { p2p_market_order: { chainId: 43113, escrowId: ESCROW, state: stateName, role: 'buyer', actions: [] } } });
    m.view.show('orders'); await settle();
    assert.equal(qa(m, '.p2m-btn[data-delivery]').length, 0, stateName);
  }
});

test('a seller adds an order by pasting its id; orders of other wallets are not kept', async () => {
  const m = mount({ handlers: { p2p_market_order: (args) => (args.escrowId === ESCROW ? { chainId: 43113, escrowId: ESCROW, state: 'funded', role: 'seller', amountText: '1500', symbol: 'JPYC', actions: [] } : { chainId: 43113, escrowId: args.escrowId, state: 'funded', role: null, actions: [] }) } });
  m.view.show('orders'); await settle();
  const input = q(m, '.p2m-add input');
  input.value = 'まだ住所は後で。注文ID 0x12';
  q(m, '.p2m-add').dispatchEvent(new m.window.Event('submit', { cancelable: true, bubbles: true }));
  await settle();
  assert.equal(q(m, '.p2m-msg').textContent, '注文IDが正しくありません');
  q(m, '.p2m-add input').value = `注文ID ${`0x${'77'.repeat(32)}`}`;
  q(m, '.p2m-add').dispatchEvent(new m.window.Event('submit', { cancelable: true, bubbles: true }));
  await settle();
  assert.equal(q(m, '.p2m-msg').textContent, '自分の注文ではありません');
  assert.equal(m.storage.map.get(ORDERS_KEY), undefined);
  q(m, '.p2m-add input').value = `買い手より\n注文ID ${ESCROW}`;
  q(m, '.p2m-add').dispatchEvent(new m.window.Event('submit', { cancelable: true, bubbles: true }));
  await settle();
  const saved = JSON.parse(m.storage.map.get(ORDERS_KEY));
  assert.deepEqual([saved.length, saved[0].role, saved[0].chainId], [1, 'seller', DEFAULT_CHAIN]);
  assert.equal(qa(m, '.p2m-order').length, 1);
});

// ---------------------------------------------------------------------------
// 紹介（docs/hub-referrals/DESIGN.md）
// ---------------------------------------------------------------------------

const REFERRER = `0x${'ab'.repeat(20)}`;
const submitSell = async (m) => { q(m, 'form').dispatchEvent(new m.window.Event('submit', { cancelable: true, bubbles: true })); await settle(); };

test('the referral rate field exists only when the list says referral is on', async () => {
  const off = mount({ handlers: { wallet_status: { address: WALLET }, p2p_market_list: { enabled: true, items: [], referral: false } } });
  off.view.show('sell'); await settle();
  assert.equal(q(off, 'input[aria-label="紹介率 %"]'), null);
  const on = mount({ handlers: { wallet_status: { address: WALLET }, p2p_market_list: { enabled: true, items: [], referral: true } } });
  on.view.show('sell'); await settle();
  const field = q(on, 'input[aria-label="紹介率 %"]');
  assert.ok(field);
  assert.equal(field.placeholder, '紹介率 %');
  assert.equal(field.value, '');
});

test('publish passes referralBps only when it is above zero and refuses a bad rate', async () => {
  const handlers = { wallet_status: { address: WALLET }, p2p_market_list: { enabled: true, items: [], referral: true }, p2p_market_publish: { listingId: LISTING, revision: 1, cid: 'bag' } };
  const m = mount({ handlers });
  m.view.show('sell'); await settle();
  q(m, 'input[aria-label="紹介率 %"]').value = '12.5';
  await submitSell(m);
  assert.deepEqual(m.calls.find(([n]) => n === 'p2p_market_publish')[1], { title: '', body: '', kind: 'physical', price: '', actor: 'https://hub.example/users/me', referralBps: 1250 });
  const zero = mount({ handlers });
  zero.view.show('sell'); await settle();
  await submitSell(zero);
  assert.equal('referralBps' in zero.calls.find(([n]) => n === 'p2p_market_publish')[1], false, 'empty means none');
  const bad = mount({ handlers });
  bad.view.show('sell'); await settle();
  q(bad, 'input[aria-label="紹介率 %"]').value = '100.5';
  await submitSell(bad);
  assert.equal(bad.calls.some(([n]) => n === 'p2p_market_publish'), false);
  assert.equal(q(bad, '.p2m-msg').textContent, '紹介率が正しくありません');
  const off = mount({ handlers: { ...handlers, p2p_market_list: { enabled: true, items: [], referral: false } } });
  off.view.show('sell'); await settle();
  await submitSell(off);
  assert.equal('referralBps' in off.calls.find(([n]) => n === 'p2p_market_publish')[1], false);
});

test('detail shows the rate badge and a copy-link button only when referral is on', async () => {
  const items = [listing({ referralBps: 1250 })];
  const on = mount({ handlers: { p2p_market_list: { enabled: true, items, referral: true }, p2p_market_referral_link: () => ({ link: `https://hub.example/p2p/listing/${LISTING}?rev=1#ref=${REFERRER}` }) } });
  on.view.show('list'); await settle();
  q(on, '.p2m-card').click();
  assert.equal(q(on, '.p2m-ref-badge').textContent, '紹介 12.5%');
  const copyButton = q(on, '.p2m-btn[data-copy-link]');
  assert.equal(copyButton.textContent, '紹介リンクをコピー');
  assert.ok(copyButton.querySelector('svg'));
  assert.equal(copyButton.dataset.act, '1');
  const off = mount({ handlers: { p2p_market_list: { enabled: true, items, referral: false } } });
  off.view.show('list'); await settle();
  q(off, '.p2m-card').click();
  assert.equal(q(off, '.p2m-ref-badge'), null);
  assert.equal(q(off, '.p2m-btn[data-copy-link]'), null);
});

test('the copy button asks Rust for the link and copies exactly that text', async () => {
  const copied = [];
  const link = `https://hub.example/p2p/listing/${LISTING}?rev=1#ref=${REFERRER}`;
  const { window } = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  const calls = [];
  const invoke = async (name, args) => { calls.push([name, args]); if (name === 'p2p_market_list') return { enabled: true, items: [listing()], referral: true }; if (name === 'p2p_market_referral_link') return { link }; throw new Error('unscripted'); };
  const view = createP2pMarketView({ document: window.document, host: window.document.querySelector('#host'), invoke, copy: async (text) => { copied.push(text); } });
  view.show('list'); await settle();
  const host = window.document.querySelector('#host');
  host.querySelector('.p2m-card').click();
  host.querySelector('.p2m-btn[data-copy-link]').click();
  await settle();
  assert.deepEqual(calls.find(([n]) => n === 'p2p_market_referral_link')[1], { listingId: LISTING, revision: 1 });
  assert.deepEqual(copied, [link]);
  assert.equal(host.querySelector('.p2m-msg').textContent, 'コピーしました');
  const failing = createP2pMarketView({ document: window.document, host: window.document.createElement('div'), invoke, copy: async () => { throw new Error('denied'); } });
  failing.show('list'); await settle();
  failing.element.querySelector('.p2m-card').click();
  failing.element.querySelector('.p2m-btn[data-copy-link]').click();
  await settle();
  assert.equal(failing.element.querySelector('.p2m-msg').textContent, 'コピーできません');
});

test('openListing attaches the referrer in memory, buy passes it, and closing drops it', async () => {
  const bought = { contractId: CONTRACT, escrowId: ESCROW, chainId: 43113, txHashes: [], state: 'funded', referrer: REFERRER };
  const m = mount({ handlers: {
    p2p_market_list: { enabled: true, items: [listing({ referralBps: 500 })], referral: true },
    p2p_market_buy: bought,
    p2p_market_order: { chainId: 43113, escrowId: ESCROW, state: 'funded', role: 'buyer', actions: [] },
  } });
  await m.view.openListing({ listingId: LISTING, revision: 1, referrer: REFERRER });
  assert.equal(tab(m, '一覧').getAttribute('aria-pressed'), 'true');
  assert.equal(q(m, '.p2m-detail-title').textContent, '手作りのスプーン', 'the listing detail is open');
  assert.ok(q(m, '.p2m-referrer-value').textContent.includes('…'), 'short form of the address');
  assert.equal(m.storage.map.size, 0, 'nothing stored');
  q(m, '.p2m-primary').click();
  await settle();
  assert.deepEqual(m.calls.find(([n]) => n === 'p2p_market_buy')[1], { listingId: LISTING, revision: 1, referrer: REFERRER });
  assert.equal(m.view.state.referrer.size, 0, 'dropped once the order is placed');

  const closing = mount({ handlers: { p2p_market_list: { enabled: true, items: [listing()], referral: true } } });
  await closing.view.openListing({ listingId: LISTING, revision: 1, referrer: REFERRER });
  q(closing, '.p2m-icon[aria-label="戻る"]').click();
  assert.equal(closing.view.state.referrer.size, 0);
  q(closing, '.p2m-card').click();
  assert.equal(q(closing, '.p2m-referrer'), null);

  const removed = mount({ handlers: { p2p_market_list: { enabled: true, items: [listing()], referral: true } } });
  await removed.view.openListing({ listingId: LISTING, revision: 1, referrer: REFERRER });
  q(removed, '.p2m-referrer-remove').click();
  assert.equal(q(removed, '.p2m-referrer'), null);
  assert.equal(removed.view.state.referrer.size, 0);

  const other = mount({ handlers: { p2p_market_list: { enabled: true, items: [listing(), listing({ listingId: 'f'.repeat(32) })], referral: true } } });
  await other.view.openListing({ listingId: LISTING, revision: 1, referrer: REFERRER });
  other.view.show('list');
  assert.equal(other.view.state.referrer.size, 1, 'show(list) keeps the open listing');
  other.view.show('sell');
  assert.equal(other.view.state.referrer.size, 0, 'leaving the list drops it');
});

test('without referral nothing is shown or passed, even when a referrer was attached', async () => {
  const m = mount({ handlers: { p2p_market_list: { enabled: true, items: [listing()], referral: false }, p2p_market_buy: { contractId: CONTRACT, escrowId: ESCROW, chainId: 43113, txHashes: [], state: 'funded', referrer: null }, p2p_market_order: { chainId: 43113, escrowId: ESCROW, state: 'funded', role: 'buyer', actions: [] } } });
  await m.view.openListing({ listingId: LISTING, revision: 1, referrer: REFERRER });
  assert.equal(q(m, '.p2m-referrer'), null);
  q(m, '.p2m-primary').click();
  await settle();
  assert.deepEqual(m.calls.find(([n]) => n === 'p2p_market_buy')[1], { listingId: LISTING, revision: 1 });
});

test('the stylesheet uses semantic tokens only and the view builds its text without innerHTML', () => {
  const css = readFileSync(new URL('./p2p-market-view.css', import.meta.url), 'utf8');
  const code = css.replace(/\/\*[\s\S]*?\*\//g, '');
  assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(code), false, 'no raw hex');
  assert.equal(/\b(?:rgb|rgba|hsl|hsla)\(/.test(code), false, 'no raw colour functions');
  assert.equal(/:\s*(?:white|black)\b/.test(code), false, 'no white/black keywords');
  for (const file of ['./p2p-market-view.mjs', './p2p-market-orders.mjs']) {
    const source = readFileSync(new URL(file, import.meta.url), 'utf8');
    assert.equal(/innerHTML|insertAdjacentHTML|outerHTML|document\.write/.test(source), false, `${file} writes text only`);
  }
});
