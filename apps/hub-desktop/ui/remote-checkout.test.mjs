import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { checkedAddress, createRemoteCheckout, isRemoteOrigin, remoteErrorText } from './remote-checkout.mjs';
import { validateRemoteItem } from './market-network.mjs';
import { normalizeProduct } from './market-model.mjs';
import { createMarketLists } from './market-saved.mjs';
import { createMarketProductPage } from './market-product.mjs';

const B = 'https://b.example';
const ORDER = '6f1c2e3a-4b5d-4c6e-8f70-112233445566';
const HASH = `0x${'ab'.repeat(32)}`;
const memory = () => { const map = new Map(); return { getItem: k => (map.has(k) ? map.get(k) : null), setItem: (k, v) => map.set(k, String(v)), removeItem: k => map.delete(k) }; };
const tick = () => new Promise(resolve => setTimeout(resolve, 0));

function fakeInvoke({ start = 'signed_out', polls = ['pending', 'registered'], plan = {}, ships = false, orders = [] } = {}) {
  const calls = [];
  let state = start;
  const status = () => ({ origin: B, state, userCode: state === 'pending' ? '4821' : null, expiresAt: null, shippingAddress: ships });
  const invoke = async (name, args) => {
    calls.push([name, args]);
    if (name === 'remote_hub_account_status') return status();
    if (name === 'remote_hub_account_connect') { state = 'pending'; return status(); }
    if (name === 'remote_hub_account_poll') { state = polls.shift() ?? state; return status(); }
    if (name === 'remote_hub_account_forget') { state = 'signed_out'; return null; }
    if (name === 'remote_purchase_order') return { origin: B, orderId: ORDER, chainId: 43113, symbol: 'USDC', amount: '2.5', ...plan };
    if (name === 'remote_purchase_pay') return { transactionHash: HASH, submitted: true };
    if (name === 'remote_purchase_orders') return orders;
    if (name === 'remote_purchase_resubmit') return { transactionHash: HASH, submitted: true };
    throw new Error(`unexpected ${name}`);
  };
  return { invoke, calls };
}

test('connect runs that Hub\'s own link: connect, then poll until registered; updates are reported', async () => {
  const f = fakeInvoke();
  const remote = createRemoteCheckout({ invoke: f.invoke, wait: async () => {} });
  assert.equal(remote.status(B), null);
  assert.equal((await remote.refresh(B)).state, 'signed_out');
  const seen = [];
  const done = await remote.connect(B, s => seen.push(s.state));
  assert.equal(done.state, 'registered');
  assert.deepEqual(seen, ['pending', 'pending', 'registered']);
  assert.deepEqual(f.calls.map(c => c[0]), ['remote_hub_account_status', 'remote_hub_account_connect', 'remote_hub_account_poll', 'remote_hub_account_poll']);
  assert.ok(f.calls.every(([, args]) => args.origin === B));
});

test('buy sends only origin, product id, country and order id; never the main-Hub checkout or a raw wallet call', async () => {
  const f = fakeInvoke({ start: 'registered' });
  const remote = createRemoteCheckout({ invoke: f.invoke });
  await assert.rejects(remote.buy({ origin: B, productId: 'p1', billingCountry: 'JP' }), /desktop_not_connected/);
  await remote.refresh(B);
  const out = await remote.buy({ origin: B, productId: 'p1', billingCountry: 'JP' });
  assert.deepEqual(out, { orderId: ORDER, transactionHash: HASH, submitted: true });
  const names = f.calls.map(c => c[0]);
  assert.deepEqual(names, ['remote_hub_account_status', 'remote_purchase_order', 'remote_purchase_pay']);
  assert.deepEqual(f.calls[1][1], { origin: B, productId: 'p1', billingCountry: 'JP' });
  assert.deepEqual(f.calls[2][1], { origin: B, orderId: ORDER });
  for (const forbidden of ['purchase_order', 'wallet_send_contract', 'commerce_order_submit', 'desktop_account_status', 'begin_desktop_account']) assert.ok(!names.includes(forbidden), forbidden);
});

test('a plan for another origin is refused before paying; bad inputs never reach Rust', async () => {
  const f = fakeInvoke({ start: 'registered', plan: { origin: 'https://evil.example' } });
  const remote = createRemoteCheckout({ invoke: f.invoke });
  await remote.refresh(B);
  await assert.rejects(remote.buy({ origin: B, productId: 'p1', billingCountry: 'JP' }), /remote_purchase_mismatch/);
  assert.ok(!f.calls.some(c => c[0] === 'remote_purchase_pay'));
  await assert.rejects(remote.buy({ origin: B, productId: '../x', billingCountry: 'JP' }), /params_invalid/);
  await assert.rejects(remote.refresh('javascript:alert(1)'), /origin_invalid/);
  assert.equal(isRemoteOrigin('https://b.example/x'), false);
  assert.equal(isRemoteOrigin('http://evil.example'), false);
  assert.equal(remoteErrorText(new Error('wallet_chain_switch_required:43113')), 'ウォレットのネットワークを切り替えてください');
});

function page(remote, extra = {}) {
  const dom = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  const document = dom.window.document;
  const bought = [];
  const view = createMarketProductPage({ document, host: document.getElementById('host'), deps: {
    asset: () => {}, lists: createMarketLists(memory()),
    addToCart: async () => { throw new Error('no cart'); }, goCheckout: () => { throw new Error('no checkout'); }, openWeb: () => { throw new Error('no web'); },
    loadReviews: async () => { throw new Error('no'); }, mountSubscribe: () => { throw new Error('no'); },
    buyDigital: async () => { throw new Error('main-Hub digital checkout must not run'); },
    remoteStatus: origin => remote.status(origin), connectHub: (origin, onUpdate) => remote.connect(origin, onUpdate), forgetHub: origin => remote.forget(origin),
    buyRemote: async (item, shippingAddress = null) => { bought.push(item.origin); return remote.buy({ origin: item.origin, productId: item.id, billingCountry: 'JP', shippingAddress }); },
    keptOrders: origin => remote.kept(origin), payKept: (origin, id) => remote.pay(origin, id), resubmitKept: (origin, id) => remote.resubmit(origin, id),
    remoteError: remoteErrorText, ...extra,
  } });
  return { document, view, bought };
}
const remoteDigital = () => normalizeProduct(validateRemoteItem(B, { id: 'p1', title: 't', fulfillmentType: 'digital', priceJpyc: 100, createdAt: '2026-12-01T00:00:00.000Z' }));

test('buy box: not connected → このHubに接続 → code while pending → connected → 購入 labelled with the seller Hub', async () => {
  const f = fakeInvoke({ polls: ['pending', 'registered'] });
  let release;
  const gate = new Promise(resolve => { release = resolve; });
  let waits = 0;
  const remote = createRemoteCheckout({ invoke: f.invoke, wait: async () => { waits += 1; if (waits === 1) await gate; } });
  const { document, view, bought } = page(remote);
  view.show(remoteDigital(), {});
  assert.equal(document.querySelector('[data-connect-hub]').textContent, 'このHubに接続');
  assert.equal(document.querySelector('[data-remote-buy]'), null);
  document.querySelector('[data-connect-hub]').click();
  await tick(); await tick();
  assert.equal(document.querySelector('.mk-connect-code')?.textContent, '4821');
  release();
  for (let i = 0; i < 10 && !document.querySelector('[data-remote-buy]'); i += 1) await tick();
  const buy = document.querySelector('[data-remote-buy]');
  assert.ok(buy, 'buy button after connecting');
  assert.equal(buy.textContent, '購入');
  assert.equal(buy.getAttribute('aria-label'), '購入（b.example）');
  assert.equal(document.querySelector('.mk-buy .mk-tile-hub-name').textContent, 'b.example');
  assert.ok(document.querySelector('[data-forget-hub]'));
  assert.equal(document.querySelector('[data-connect-hub]'), null);
  buy.click();
  for (let i = 0; i < 10 && !f.calls.some(c => c[0] === 'remote_purchase_pay'); i += 1) await tick();
  assert.deepEqual(bought, [B]);
  assert.ok(f.calls.some(c => c[0] === 'remote_purchase_pay'));
});

test('connected but not digital: no buy button, the cart and checkout of this Hub are never offered', async () => {
  const f = fakeInvoke({ start: 'registered' });
  const remote = createRemoteCheckout({ invoke: f.invoke });
  await remote.refresh(B);
  const { document, view } = page(remote);
  view.show(normalizeProduct(validateRemoteItem(B, { id: 'p2', title: 't', fulfillmentType: 'seller_shipping', stockQuantity: 3, priceJpyc: 100, createdAt: '2026-12-01T00:00:00.000Z' })), {});
  assert.equal(document.querySelector('[data-remote-buy]'), null);
  assert.equal(document.querySelector('[data-connect-hub]'), null);
  assert.ok(![...document.querySelectorAll('.mk-buy button')].some(b => /カート|購入手続き/.test(b.textContent)));
});

test('main-Hub product buy box is unchanged: cart and checkout for goods, digital checkout for digital, no remote controls', () => {
  const remote = createRemoteCheckout({ invoke: async () => { throw new Error('remote must not be called for main-Hub items'); } });
  const { document, view } = page(remote, { buyDigital: async () => {}, mountSubscribe: () => {}, loadReviews: async () => ({ reviews: [] }) });
  view.show(normalizeProduct({ id: '11111111-1111-4111-8111-111111111111', title: 'g', fulfillmentType: 'seller_shipping', stockQuantity: 5, priceJpyc: 100, createdAt: '2026-12-01T00:00:00.000Z' }), {});
  const labels = [...document.querySelectorAll('.mk-buy-actions .mk-btn')].map(b => b.textContent);
  assert.deepEqual(labels, ['カートに入れる', '購入手続きへ']);
  assert.equal(document.querySelector('[data-connect-hub], [data-remote-buy], [data-forget-hub]'), null);
  const digital = normalizeProduct({ id: '22222222-2222-4222-8222-222222222222', title: 'd', fulfillmentType: 'digital', priceJpyc: 100, createdAt: '2026-12-01T00:00:00.000Z', tokenPrices: [{ chainId: 43113, tokenAddress: `0x${'5'.repeat(40)}`, amountAtomic: '1' }] });
  view.show(digital, {});
  assert.equal(document.querySelector('.mk-buy-actions .mk-btn-primary').textContent, '購入');
  assert.equal(document.querySelector('[data-remote-buy]'), null);
});

test('product page and remote checkout stay off the network and off the main-Hub purchase commands', () => {
  const product = readFileSync(new URL('./market-product.mjs', import.meta.url), 'utf8');
  assert.ok(!/\binvoke\(|open_external\(/.test(product));
  const remote = readFileSync(new URL('./remote-checkout.mjs', import.meta.url), 'utf8');
  const commands = [...remote.matchAll(/invoke\('([a-z_]+)'/g)].map(m => m[1]).sort();
  assert.deepEqual([...new Set(commands)], ['remote_hub_account_connect', 'remote_hub_account_forget', 'remote_hub_account_poll', 'remote_hub_account_status', 'remote_purchase_order', 'remote_purchase_orders', 'remote_purchase_pay', 'remote_purchase_resubmit']);
  assert.ok(!/fetch\(|XMLHttpRequest|wallet_send/.test(remote));
});

// ---- physical goods with a typed address, kept orders (2026-12-12)

const ADDRESS = { name: '山田 太郎', postalCode: '100-0001', country: 'JP', region: '東京都', locality: '千代田区', line1: '千代田1-1' };
const remoteGoods = () => normalizeProduct(validateRemoteItem(B, { id: 'p2', title: 't', fulfillmentType: 'seller_shipping', stockQuantity: 3, priceJpyc: 100, createdAt: '2026-12-01T00:00:00.000Z' }));

test('the address is shape-checked on the device; bad or extra fields never leave the window', () => {
  assert.deepEqual(checkedAddress({ ...ADDRESS, line2: '  ', phone: '', email: 'x@y' }), ADDRESS);
  for (const bad of [{ ...ADDRESS, name: '' }, { ...ADDRESS, country: 'jp' }, { ...ADDRESS, postalCode: '100/1' }, { ...ADDRESS, line1: 'a\u202eb' }, { ...ADDRESS, phone: 'call' }, null]) {
    assert.throws(() => checkedAddress(bad), /remote_purchase_address_invalid/);
  }
});

test('an address goes only in that Hub\'s order and only when that Hub takes typed addresses', async () => {
  const refusing = fakeInvoke({ start: 'registered', ships: false });
  const r1 = createRemoteCheckout({ invoke: refusing.invoke });
  await r1.refresh(B);
  await assert.rejects(r1.buy({ origin: B, productId: 'p2', billingCountry: 'JP', shippingAddress: ADDRESS }), /physical_unsupported/);
  assert.ok(!refusing.calls.some(c => c[0] === 'remote_purchase_order'), 'nothing sent to a Hub that does not take addresses');
  const f = fakeInvoke({ start: 'registered', ships: true });
  const remote = createRemoteCheckout({ invoke: f.invoke });
  await remote.refresh(B);
  await remote.buy({ origin: B, productId: 'p2', billingCountry: 'JP', shippingAddress: { ...ADDRESS, email: 'no' } });
  const order = f.calls.find(c => c[0] === 'remote_purchase_order')[1];
  assert.deepEqual(order, { origin: B, productId: 'p2', billingCountry: 'JP', shippingAddress: ADDRESS });
  assert.deepEqual(f.calls.find(c => c[0] === 'remote_purchase_pay')[1], { origin: B, orderId: ORDER });
  // A digital order carries no address key at all.
  await remote.buy({ origin: B, productId: 'p1', billingCountry: 'JP' });
  assert.ok(!('shippingAddress' in f.calls.filter(c => c[0] === 'remote_purchase_order')[1][1]));
});

test('buy box for goods: an address form only when that Hub takes addresses; submit sends it and clears it', async () => {
  const f = fakeInvoke({ start: 'registered', ships: true });
  const remote = createRemoteCheckout({ invoke: f.invoke });
  await remote.refresh(B);
  const { document, view, bought } = page(remote);
  view.show(remoteGoods(), {});
  const form = document.querySelector('[data-remote-address]');
  assert.ok(form, 'address form');
  assert.equal(form.dataset.remoteAddress, B);
  assert.equal(document.querySelector('.mk-buy .mk-tile-hub-name').textContent, 'b.example');
  for (const [k, v] of Object.entries(ADDRESS)) { const input = form.querySelector(`[name="${k}"]`); input.value = v; input.dispatchEvent(new document.defaultView.Event('input')); }
  assert.equal(form.querySelector('[data-remote-buy]').getAttribute('aria-label'), '購入（b.example）');
  form.dispatchEvent(new document.defaultView.Event('submit', { cancelable: true }));
  for (let i = 0; i < 10 && !f.calls.some(c => c[0] === 'remote_purchase_pay'); i += 1) await tick();
  assert.deepEqual(bought, [B]);
  assert.deepEqual(f.calls.find(c => c[0] === 'remote_purchase_order')[1].shippingAddress, ADDRESS);
  await tick();
  assert.equal(document.querySelector('[name="name"]')?.value ?? '', '', 'address not kept after sending');
  // The same goods on a Hub that does not take addresses: no form, no buy.
  const g = fakeInvoke({ start: 'registered', ships: false });
  const r2 = createRemoteCheckout({ invoke: g.invoke });
  await r2.refresh(B);
  const p2 = page(r2);
  p2.view.show(remoteGoods(), {});
  assert.equal(p2.document.querySelector('[data-remote-address], [data-remote-buy]'), null);
});

test('kept orders: unpaid → 支払う, sent but unreported → 報告し直す, done → 購入済み; the window never sees a token', async () => {
  const order = state => ({ origin: B, orderId: ORDER, productId: 'p1', title: 't', state, amount: '2.5', symbol: 'USDC', accessToken: 'leak' });
  for (const [state, selector, command] of [['awaiting_payment', '[data-pay-kept]', 'remote_purchase_pay'], ['paid', '[data-resubmit-kept]', 'remote_purchase_resubmit']]) {
    const f = fakeInvoke({ start: 'registered', orders: [order(state)] });
    const remote = createRemoteCheckout({ invoke: f.invoke });
    await remote.refresh(B);
    const kept = await remote.orders(B);
    assert.ok(!JSON.stringify(kept).includes('leak'));
    const { document, view } = page(remote);
    view.show(remoteDigital(), {});
    const button = document.querySelector(selector);
    assert.ok(button, state);
    assert.equal(document.querySelector('[data-remote-buy]'), null);
    button.click();
    for (let i = 0; i < 10 && !f.calls.some(c => c[0] === command); i += 1) await tick();
    assert.deepEqual(f.calls.find(c => c[0] === command)[1], { origin: B, orderId: ORDER });
  }
  const f = fakeInvoke({ start: 'registered', orders: [order('submitted'), { ...order('paid'), origin: 'https://evil.example' }] });
  const remote = createRemoteCheckout({ invoke: f.invoke });
  await remote.refresh(B);
  assert.equal((await remote.orders(B)).length, 1, 'orders of another origin are dropped');
  const { document, view } = page(remote);
  view.show(remoteDigital(), {});
  assert.ok([...document.querySelectorAll('.mk-buy output')].some(o => o.textContent === '購入済み'));
  assert.equal(document.querySelector('[data-remote-buy], [data-pay-kept], [data-resubmit-kept]'), null);
});