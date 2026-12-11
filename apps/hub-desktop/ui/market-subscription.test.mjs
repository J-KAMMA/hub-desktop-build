import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import { approveData, BASE, formatAtomic, parseList, parseNoticeFlags, cancelData, createMarketSubscription, legalLines, listMessage, parseOffer, parsePrepare, paths, subscribeData } from './market-subscription.mjs';

// Minimal DOM: just enough for the module's element helpers.
class Node_ {
  constructor(tag) { this.tag = tag; this.children = []; this.attrs = {}; this.listeners = {}; this.className = ''; this.textContent = ''; this.disabled = false; this.checked = false; this.value = ''; this.dataset = {}; this.hidden = false; }
  append(...n) { this.children.push(...n); }
  replaceChildren(...n) { this.children = n; }
  setAttribute(k, v) { this.attrs[k] = v; }
  addEventListener(t, f) { (this.listeners[t] ??= []).push(f); }
  async fire(t) { for (const f of this.listeners[t] ?? []) await f({ target: this }); }
  all() { return [this, ...this.children.flatMap(c => (c instanceof Node_ ? c.all() : []))]; }
  get text() { return this.all().map(n => n.textContent).join('|'); }
}
const document = { createElement: tag => new Node_(tag) };
const find = (root, pred) => root.all().find(pred);
const tick = async () => { for (let i = 0; i < 20; i += 1) await Promise.resolve(); };

const A = '0x1111111111111111111111111111111111111111';
const B = '0x2222222222222222222222222222222222222222';
const PAYER = '0x3333333333333333333333333333333333333333';
const MAX = (2n ** 256n - 1n).toString();
const offer = { id: 'o1', productId: 'p1', title: '茶', kind: 'goods', periodDays: 30, quantityPerCycle: 1, token: { symbol: 'JPYC', decimals: 18, address: A }, amountAtomic: '500', displayAmount: '500', chainId: 43113, contractAddress: B, approveAtomic: MAX };
const prepared = {
  subscriptionId: 's1', subscriptionToken: 'tok', contractAddress: B, chainId: 43113, tokenAddress: A, approveAtomic: MAX,
  terms: { token: A, payee: B, amount: '500', feeBaseAmount: '500', period: 2592000, mode: 0, ref: `0x${'ab'.repeat(32)}` },
  authorization: { nonce: '7', deadline: 1800000000, signature: '0x1234' }, firstDue: 0, escrowAuth: { deadline: 0, signature: '0x' },
};

test('paths and the personal-sign text match the Commerce contract', () => {
  assert.equal(BASE, '/shopping/api/commerce/api/v1/market-subscriptions');
  assert.equal(paths.prepare('o1'), `${BASE}/offers/o1/prepare`);
  assert.equal(paths.list, `${BASE}/subscriptions/list`);
  assert.equal(listMessage('0xABC', 1700000000, 'n'), 'JKAMMA subscriptions\n0xabc\n1700000000\nn');
});

test('legal lines: the fields, the until-cancel allowance, and no invented fixed total', () => {
  const lines = legalLines(parseOffer({ offer }));
  assert.deepEqual(lines.map(l => l.key), ['quantity', 'price', 'period', 'total', 'allowance', 'cancel']);
  assert.equal(lines[3].value, '解約するまで毎期 500 JPYC');
  assert.equal(lines[4].value, '解約までずっと');
  assert.equal(lines[5].value, 'マイページの定期購入一覧から、いつでも解約');
  assert.equal(parseOffer({ offer: { ...offer, chainId: 1 } }), null);
  assert.equal(parseOffer({ offer: { ...offer, approveAtomic: '1500' } }), null); // the approval is the maximum only
  assert.equal(parsePrepare({ ...prepared, approveAtomic: '1500' }), null);
  assert.equal(parseOffer({ offer: null }), null);
});

test('calldata equals the viem encoding of the contract ABI', () => {
  const p = { ...prepared, authorization: { ...prepared.authorization, signature: `0x${'cd'.repeat(65)}` }, escrowAuth: { deadline: 1800000000, signature: `0x${'ef'.repeat(65)}` }, terms: { ...prepared.terms, mode: 1 } };
  const expected = '0xdfc31ffb0000000000000000000000001111111111111111111111111111111111111111000000000000000000000000222222222222222222222222222222222222222200000000000000000000000000000000000000000000000000000000000001f400000000000000000000000000000000000000000000000000000000000001f40000000000000000000000000000000000000000000000000000000000278d000000000000000000000000000000000000000000000000000000000000000001abababababababababababababababababababababababababababababababab0000000000000000000000000000000000000000000000000000000000000140000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000002200000000000000000000000000000000000000000000000000000000000000007000000000000000000000000000000000000000000000000000000006b49d20000000000000000000000000000000000000000000000000000000000000000600000000000000000000000000000000000000000000000000000000000000041cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000006b49d20000000000000000000000000000000000000000000000000000000000000000400000000000000000000000000000000000000000000000000000000000000041efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef00000000000000000000000000000000000000000000000000000000000000';
  assert.equal(subscribeData(p), expected);
  assert.equal(cancelData('42'), `0x40e58ee5${'0'.repeat(62)}2a`);
  assert.equal(approveData(B, '1500').slice(0, 10), '0x095ea7b3');
  assert.throws(() => cancelData('-1'));
  assert.equal(parsePrepare({ ...prepared, chainId: 1 }), null);
});

function makeDeps(handlers) {
  const sent = []; const requests = []; const signed = [];
  return {
    sent, requests, signed,
    deps: {
      request: async (method, path, body, options) => { requests.push({ method, path, body, options }); return handlers(method, path, body); },
      account: async () => PAYER,
      sendContract: async tx => { sent.push(tx); return `0x${'a'.repeat(64)}`; },
      signMessage: async (summary, message) => { signed.push(message); return '0xsig'; },
      pollMs: 0, pollLimit: 3, now: () => 1700000000000, nonce: () => 'n0',
    },
  };
}

test('subscribe button: hidden without an offer; legal screen, then approve + subscribe + confirm', async () => {
  const none = makeDeps(async () => ({ ok: true, status: 200, body: { offer: null } }));
  const hostNone = new Node_('div');
  const { loaded: l0 } = createMarketSubscription({ document, deps: none.deps }).renderSubscribeButton(hostNone, { productId: 'p1' });
  await l0;
  assert.equal(find(hostNone, n => n.tag === 'button'), undefined);

  const ok = makeDeps(async (method, path) => {
    if (path.includes('/offers/by-product/')) return { ok: true, status: 200, body: { offer } };
    if (path.endsWith('/prepare')) return { ok: true, status: 201, body: prepared };
    if (path.endsWith('/confirm')) return { ok: true, status: 200, body: { status: 'active' } };
    return { ok: false, status: 404, body: null };
  });
  const host = new Node_('div');
  const { loaded } = createMarketSubscription({ document, deps: ok.deps }).renderSubscribeButton(host, { productId: 'p1' });
  await loaded;
  await find(host, n => n.tag === 'button').fire('click');
  await tick();
  assert.ok(ok.requests.some(r => r.method === 'POST' && r.path.endsWith('/offers/o1/prepare')));
  for (const part of ['許可', '解約までずっと', '1回あたりの数量', '1回あたりの価格', '期間', '解約するまで毎期 500 JPYC', 'マイページの定期購入一覧から、いつでも解約']) assert.ok(host.text.includes(part), part);
  assert.equal(ok.sent.length, 0);
  await find(host, n => n.tag === 'button' && n.textContent === '申し込む').fire('click');
  await tick();
  assert.deepEqual(ok.sent.map(s => s.to), [A, B]);
  assert.ok(ok.sent[0].data.startsWith('0x095ea7b3'));
  assert.equal(ok.sent[0].data, approveData(B, MAX)); // the maximum, to the subscription contract only
  assert.ok(ok.sent[0].data.endsWith('f'.repeat(64)));
  assert.ok(ok.sent[0].data.startsWith(`0x095ea7b3${'0'.repeat(24)}${B.slice(2)}`));
  assert.ok(ok.sent[1].data.startsWith('0xdfc31ffb'));
  assert.ok(ok.requests.some(r => r.method === 'POST' && r.path.endsWith('/subscriptions/s1/confirm') && r.body.payerAddress === PAYER));
  assert.equal(find(host, n => n.textContent === '✓') !== undefined, true);
});

test('subscribe button: a rejected verification ends in a failure mark', async () => {
  const bad = makeDeps(async (method, path) => {
    if (path.includes('/offers/by-product/')) return { ok: true, status: 200, body: { offer } };
    if (path.endsWith('/prepare')) return { ok: true, status: 201, body: prepared };
    return { ok: false, status: 422, body: { verification: 'rejected' } };
  });
  const host = new Node_('div');
  const { loaded } = createMarketSubscription({ document, deps: bad.deps }).renderSubscribeButton(host, { productId: 'p1' });
  await loaded;
  await find(host, n => n.tag === 'button').fire('click');
  await tick();
  await find(host, n => n.textContent === '申し込む').fire('click');
  await tick();
  assert.ok(find(host, n => n.textContent === '⚠'));
});

test('seller toggle sends the offer with the seller session', async () => {
  const h = makeDeps(async (method) => (method === 'GET' ? { ok: true, status: 200, body: { offers: [] } } : { ok: true, status: 200, body: { offer: {} } }));
  const host = new Node_('div');
  const { loaded, box } = createMarketSubscription({ document, deps: h.deps }).renderSellerToggle(host, { productId: 'p1', kind: 'digital' });
  await loaded;
  const check = find(box, n => n.tag === 'input' && n.attrs['aria-label'] === '定期購入');
  check.checked = true;
  await check.fire('change');
  const put = h.requests.find(r => r.method === 'PUT');
  assert.deepEqual(put.body, { productId: 'p1', kind: 'digital', periodDays: 30, enabled: true });
  assert.equal(put.options.seller, true);
});

test('seller toggle switches the kind and sends the Music creator only for membership', async () => {
  const h = makeDeps(async (method) => (method === 'GET' ? { ok: true, status: 200, body: { offers: [] } } : { ok: true, status: 200, body: { offer: {} } }));
  const host = new Node_('div');
  const { loaded, box } = createMarketSubscription({ document, deps: h.deps }).renderSellerToggle(host, { productId: 'p1', kind: 'goods' });
  await loaded;
  const music = find(box, n => n.tag === 'input' && n.attrs['aria-label'] === 'Music');
  assert.equal(music.hidden, true);
  await find(box, n => n.attrs['aria-label'] === 'メンバーシップ').fire('click');
  assert.equal(music.hidden, false);
  music.value = 'creator-9';
  const check = find(box, n => n.tag === 'input' && n.attrs['aria-label'] === '定期購入');
  check.checked = true;
  await check.fire('change');
  assert.deepEqual(h.requests.find(r => r.method === 'PUT').body, { productId: 'p1', kind: 'membership', periodDays: 30, enabled: true, musicCreatorId: 'creator-9' });
});

test('list: revoke sits beside cancel (no re-approve), orders open the tracker, the notice relay sends no body', async () => {
  const opened = [];
  let relayed = 0;
  const row = { id: 's1', title: '茶', kind: 'goods', status: 'active', periodDays: 30, displayAmount: '500', tokenSymbol: 'JPYC', nextDueAt: 1800000000, noticeScheduled: true, contractAddress: B, onchainId: '9', tokenAddress: A, orders: [{ orderId: '11111111-1111-4111-8111-111111111111', orderToken: 'tok-1', pullCount: 1, paidAt: 1 }, { orderId: 'bad', orderToken: 't', pullCount: 1 }] };
  const h = makeDeps(async (method, path) => {
    if (path === paths.list) return { ok: true, status: 200, body: { subscriptions: [row] } };
    if (path === paths.notices) return { ok: true, status: 200, body: { charge: true } };
    return { ok: false, status: 404, body: null };
  });
  h.deps.openOrder = (id, token) => opened.push([id, token]);
  h.deps.relayNotice = async () => { relayed += 1; };
  const host = new Node_('div');
  const view = createMarketSubscription({ document, deps: h.deps }).renderList(host);
  await view.load();
  await tick();
  assert.equal(relayed, 1);
  assert.deepEqual(h.requests.find(r => r.path === paths.notices).body, { payerAddress: PAYER, issuedAt: 1700000000, nonce: 'n0', signature: '0xsig' });
  await find(host, n => n.attrs['aria-label'] === '1回目の注文').fire('click');
  assert.deepEqual(opened, [['11111111-1111-4111-8111-111111111111', 'tok-1']]);
  assert.equal(find(host, n => n.attrs['aria-label'] === '2回目の注文'), undefined);
  assert.equal(find(host, n => n.attrs['aria-label'] === '許可を足す'), undefined);
  await find(host, n => n.attrs['aria-label'] === '許可を取り消す').fire('click');
  assert.equal(h.sent[0].to, A);
  assert.equal(h.sent[0].data, approveData(B, '0')); // revoke: approve 0
});

test('parsing: flags and the amount formatter', () => {
  assert.equal(parseList({ subscriptions: [{ id: 's', kind: 'goods', status: 'active', periodDays: 30, orders: 'x' }] })[0].orders.length, 0);
  assert.deepEqual(parseNoticeFlags({ charge: true }), { charge: true });
  assert.deepEqual(parseNoticeFlags(null), { charge: false });
  assert.equal(formatAtomic('1500500000000000000000', 18), '1500.5');
});

test('list: signs the challenge, shows rows and cancels on chain', async () => {
  const h = makeDeps(async (method, path) => (path === paths.list
    ? { ok: true, status: 200, body: { subscriptions: [{ id: 's1', title: '茶', kind: 'goods', status: 'active', periodDays: 30, displayAmount: '500', tokenSymbol: 'JPYC', nextDueAt: 1800000000, noticeScheduled: false, contractAddress: B, onchainId: '9' }] } }
    : { ok: false, status: 404, body: null }));
  const host = new Node_('div');
  const view = createMarketSubscription({ document, deps: h.deps }).renderList(host);
  await view.load();
  assert.equal(h.signed[0], listMessage(PAYER, 1700000000, 'n0'));
  assert.deepEqual(h.requests[0].body, { payerAddress: PAYER, issuedAt: 1700000000, nonce: 'n0', signature: '0xsig' });
  assert.ok(host.text.includes('茶'));
  await find(host, n => n.tag === 'button' && n.textContent === '解約').fire('click');
  assert.equal(h.sent[0].to, B);
  assert.equal(h.sent[0].data, cancelData('9'));
  assert.ok(host.text.includes('解約済み'));
});

test('module has no raw invoke, commerce_ command or colour literal', () => {
  const js = readFileSync(new URL('./market-subscription.mjs', import.meta.url), 'utf8').replace(/^\s*\/\/.*$/gm, '');
  const css = readFileSync(new URL('./market-subscription.css', import.meta.url), 'utf8');
  assert.equal(/invoke\(|open_external|commerce_/u.test(js), false);
  assert.equal(/#[0-9a-fA-F]{3,8}\b|rgba?\(|hsla?\(|:\s*(?:white|black)\b/u.test(css.replace(/\/\*[\s\S]*?\*\//gu, '')), false);
});

test('physical product: the address is confirmed first and only the opaque grant id reaches Commerce', async () => {
  const calls = [];
  let prepares = 0;
  const h = makeDeps(async (method, path, body) => {
    if (path.includes('/offers/by-product/')) return { ok: true, status: 200, body: { offer } };
    if (path.endsWith('/prepare')) { prepares += 1; calls.push(body); return prepares === 1 ? { ok: false, status: 400, body: { error: 'fulfillment_required' } } : { ok: true, status: 201, body: prepared }; }
    return { ok: false, status: 404, body: null };
  });
  const identity = [];
  h.deps.identityRecurring = async (action, params) => {
    identity.push([action, params]);
    if (action === 'pick') return { quoteId: 'quote-12345678', buyerAccountId: 'buyer-12345678', addressId: 'addr-12345678' };
    return { grantId: 'grant-12345678' };
  };
  const host = new Node_('div');
  const { loaded } = createMarketSubscription({ document, deps: h.deps }).renderSubscribeButton(host, { productId: 'p1' });
  await loaded;
  await find(host, n => n.tag === 'button').fire('click');
  await tick();
  assert.deepEqual(identity.map(i => i[0]), ['pick', 'create']);
  assert.deepEqual(calls[1], { payerAddress: PAYER, fulfillmentGrantId: 'grant-12345678' });
  assert.ok(!JSON.stringify(calls[1]).match(/addr-|quote-|buyer-/));
});

test('list: the address button re-points the grant at the confirmed address', async () => {
  const row = { id: 's1', title: '茶', kind: 'goods', status: 'active', periodDays: 30, displayAmount: '500', tokenSymbol: 'JPYC', nextDueAt: 1800000000, contractAddress: B, onchainId: '9', fulfillmentGrantId: 'grant-12345678', orders: [] };
  const h = makeDeps(async (method, path) => (path === paths.list ? { ok: true, status: 200, body: { subscriptions: [row, { ...row, id: 's2', fulfillmentGrantId: 'bad id' }] } } : { ok: true, status: 200, body: {} }));
  const identity = [];
  h.deps.identityRecurring = async (action, params) => { identity.push([action, params]); return action === 'pick' ? { buyerAccountId: 'buyer-12345678', addressId: 'addr-12345678' } : { ok: true }; };
  const host = new Node_('div');
  const view = createMarketSubscription({ document, deps: h.deps }).renderList(host);
  await view.load();
  await tick();
  const buttons = host.all().filter(n => n.attrs['aria-label'] === '配送先を変える');
  assert.equal(buttons.length, 1);
  await buttons[0].fire('click');
  await tick();
  assert.deepEqual(identity, [['pick', { fulfillmentMode: 'seller_shipping' }], ['address', { grantId: 'grant-12345678', buyerAccountId: 'buyer-12345678', addressId: 'addr-12345678' }]]);
  assert.equal(find(host, n => n.attrs['aria-label'] === '配送先を変える').textContent, '✓');
});
