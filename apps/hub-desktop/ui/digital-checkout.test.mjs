import assert from 'node:assert/strict';
import test from 'node:test';
import { createDigitalCheckout, digitalErrorText, digitalFujiToken } from './digital-checkout.mjs';
import { createPurchaseUnlock } from './purchase-unlock.mjs';
import { createV3Refund } from './v3-refund.mjs';

const TOKEN = `0x${'a1'.repeat(20)}`;
const V3 = '0xcda8c98c757b28da8f41e5ea8d4060ead0eaa59c';
const HASH = n => `0x${String(n).repeat(64)}`;
const plan = (over = {}) => ({
  index: 3, orderId: 'ord_1', accessToken: 'tok', chainId: 43113, tokenContract: TOKEN, amountAtomic: '1000000', expiresAt: new Date(Date.now() + 600000).toISOString(),
  approval: { to: TOKEN, data: '0x095ea7b3' + '00'.repeat(64) }, payment: { to: V3, data: '0xabcdef01' + '00'.repeat(64) }, ...over,
});
const base = { productId: 'p1', title: '作品', token: TOKEN, billingCountry: 'JP' };

function rig({ order = plan(), failAt = null } = {}) {
  const calls = [];
  let sends = 0;
  const invoke = async (name, args) => {
    calls.push([name, args]);
    if (name === 'purchase_order') return order;
    if (name === 'wallet_send_contract') { sends += 1; if (failAt === sends) throw failAt === 1 ? 'wallet_user_rejected' : 'boom'; return HASH(sends); }
    return {};
  };
  return { calls, invoke };
}

test('buy runs order, approve, pay, submit, finish in that order with recovery phases', async () => {
  const { calls, invoke } = rig();
  const result = await createDigitalCheckout({ invoke }).buy(base);
  assert.deepEqual(calls.map(c => c[0]), ['purchase_order', 'wallet_send_contract', 'wallet_send_contract', 'commerce_order_submit', 'purchase_finish']);
  assert.equal(calls[1][1].recoveryPhase, 'approval');
  assert.equal(calls[2][1].recoveryPhase, 'payment');
  assert.equal(calls[1][1].to, TOKEN);
  assert.equal(calls[2][1].to, V3);
  assert.equal(calls[2][1].valueWei, '0x0');
  assert.deepEqual(calls[3][1], { orderId: 'ord_1', accessToken: 'tok', transactionHash: HASH(2) });
  assert.deepEqual(calls[4][1], { index: 3, orderId: 'ord_1' });
  assert.equal(result.transactionHash, HASH(2));
});

test('a rejected approval stops everything and reports the closed code', async () => {
  const { calls, invoke } = rig({ failAt: 1 });
  await assert.rejects(createDigitalCheckout({ invoke }).buy(base), { message: 'wallet_user_rejected' });
  assert.equal(calls.filter(c => c[0] === 'wallet_send_contract').length, 1);
  assert.equal(calls.some(c => c[0] === 'commerce_order_submit'), false);
});

test('an unknown wallet failure is reported as unknown, not as a plain failure', async () => {
  const { invoke } = rig({ failAt: 2 });
  await assert.rejects(createDigitalCheckout({ invoke }).buy(base), { message: 'digital_checkout_unknown' });
});

test('a plan that does not match the contract rules is refused before any signature', async () => {
  for (const bad of [plan({ chainId: 1 }), plan({ approval: { to: V3, data: '0x00' } }), plan({ amountAtomic: '0' }), plan({ accessToken: '' }), plan({ payment: { to: 'nope', data: '0x00' } })]) {
    const { calls, invoke } = rig({ order: bad });
    await assert.rejects(createDigitalCheckout({ invoke }).buy(base), { message: 'digital_checkout_invalid' });
    assert.equal(calls.some(c => c[0] === 'wallet_send_contract'), false);
  }
});

test('an expired plan never reaches the wallet; a second call while busy is refused', async () => {
  const expired = rig({ order: plan({ expiresAt: new Date(Date.now() - 1000).toISOString() }) });
  await assert.rejects(createDigitalCheckout({ invoke: expired.invoke }).buy(base), { message: 'digital_checkout_expired' });
  assert.equal(expired.calls.some(c => c[0] === 'wallet_send_contract'), false);
  let release;
  const slow = createDigitalCheckout({ invoke: () => new Promise((resolve, reject) => { release = () => reject('stop'); }) });
  const first = slow.buy(base);
  await assert.rejects(slow.buy(base), { message: 'digital_checkout_busy' });
  release();
  await first.catch(() => {});
});

test('bad input is refused without touching the native side', async () => {
  const { calls, invoke } = rig();
  const checkout = createDigitalCheckout({ invoke });
  for (const bad of [{ ...base, token: 'x' }, { ...base, billingCountry: 'jp' }, { ...base, productId: 1 }]) await assert.rejects(checkout.buy(bad), { message: 'digital_checkout_invalid' });
  assert.equal(calls.length, 0);
});

test('digitalFujiToken needs a digital product with a Fuji price', () => {
  const raw = { fulfillmentType: 'digital', tokenPrices: [{ chainId: 43114, tokenAddress: TOKEN, amountAtomic: '5' }, { chainId: 43113, tokenAddress: TOKEN.toUpperCase().replace('0X', '0x'), amountAtomic: '7' }] };
  assert.equal(digitalFujiToken(raw), TOKEN);
  assert.equal(digitalFujiToken({ ...raw, fulfillmentType: 'seller_shipping' }), null);
  assert.equal(digitalFujiToken({ fulfillmentType: 'digital', tokenPrices: [{ chainId: 43113, tokenAddress: TOKEN, amountAtomic: '0' }] }), null);
  assert.equal(digitalErrorText('wallet_user_rejected'), '取り消しました');
  assert.equal(digitalErrorText('weird'), '購入できませんでした');
});

test('unlock tries each gate once, reloads only when opened, and retries after unavailable', async () => {
  const answers = ['none', 'opened', 'unavailable', 'opened'];
  const seen = [];
  const unlock = createPurchaseUnlock({ invoke: async (name, args) => { seen.push([name, args]); return answers.shift(); } });
  let reloads = 0;
  assert.equal(await unlock.attempt('gate_a', () => { reloads += 1; }), 'none');
  assert.equal(await unlock.attempt('gate_a', () => { reloads += 1; }), 'skipped');
  assert.equal(await unlock.attempt('gate_b', () => { reloads += 1; }), 'opened');
  assert.equal(reloads, 1);
  assert.equal(await unlock.attempt('gate_c', () => { reloads += 1; }), 'unavailable');
  assert.equal(await unlock.attempt('gate_c', () => { reloads += 1; }), 'opened');
  assert.equal(reloads, 2);
  assert.equal(await unlock.attempt('bad id!', () => {}), 'skipped');
  assert.deepEqual(seen[0], ['purchase_unlock', { gateId: 'gate_a' }]);
  assert.equal(await createPurchaseUnlock({ invoke: async () => { throw 'x'; } }).attempt('g', () => {}), 'none');
});

const ORDER = '0123abcd-0123-4abc-8def-0123456789ab';
const refundPlan = (over = {}) => ({ orderId: ORDER, chainId: 43113, contract: V3, amountAtomic: '1000000', expiresAt: new Date(Date.now() + 600000).toISOString(),
  approval: { to: TOKEN, data: '0x095ea7b3' + '00'.repeat(64) }, refund: { to: V3, data: '0x12345678' + '00'.repeat(64) }, ...over });

test('v3 refund sends the exact approval then the refund, from the prepared plan only', async () => {
  const calls = [];
  const invoke = async (name, args) => { calls.push([name, args]); return name === 'purchase_v4_refund_prepare' ? refundPlan() : HASH(calls.length); };
  const result = await createV3Refund({ invoke }).refund(ORDER);
  assert.deepEqual(calls.map(c => c[0]), ['purchase_v4_refund_prepare', 'wallet_send_contract', 'wallet_send_contract']);
  assert.deepEqual(calls[0][1], { orderId: ORDER, amountAtomic: null });
  assert.equal(calls[1][1].to, TOKEN);
  assert.equal(calls[2][1].to, V3);
  assert.equal(result.orderId, ORDER);
});

test('v4 refund passes a partial amount, sends the revoke after a completing refund and survives a failing revoke', async () => {
  const revoke = { to: V3, data: '0x7c1b8e0d' + '00'.repeat(192) };
  const calls = [];
  const invoke = async (name, args) => { calls.push([name, args]); return name === 'purchase_v4_refund_prepare' ? refundPlan({ revoke }) : HASH(calls.length); };
  const waits = [];
  const done = await createV3Refund({ invoke, wait: async ms => { waits.push(ms); } }).refund(ORDER, '250000');
  assert.deepEqual(calls[0], ['purchase_v4_refund_prepare', { orderId: ORDER, amountAtomic: '250000' }]);
  assert.deepEqual(calls.slice(1).map(c => c[1].to), [TOKEN, V3, V3]);
  assert.equal(calls[3][1].data, revoke.data);
  assert.match(done.revokeHash, /^0x[0-9a-f]{64}$/);
  // 取り消しが通らなくても返金の結果は返り、ユーザーが断ったら再試行しない。
  let sends = 0;
  const failing = async name => { if (name === 'purchase_v4_refund_prepare') return refundPlan({ revoke }); sends += 1; if (sends > 2) throw 'wallet_fee_unavailable'; return HASH(sends); };
  const late = await createV3Refund({ invoke: failing, wait: async () => {} }).refund(ORDER);
  assert.equal(late.revokeHash, null);
  assert.equal(sends, 2 + 6);
  let declined = 0;
  const rejecting = async name => { if (name === 'purchase_v4_refund_prepare') return refundPlan({ revoke }); declined += 1; if (declined > 2) throw 'wallet_user_rejected'; return HASH(declined); };
  assert.equal((await createV3Refund({ invoke: rejecting, wait: async () => {} }).refund(ORDER)).revokeHash, null);
  assert.equal(declined, 3);
});

test('v4 refund falls back to the legacy prepare only for a full refund of an order that is not V4', async () => {
  const calls = [];
  const invoke = async name => { calls.push(name); if (name === 'purchase_v4_refund_prepare') throw 'marketplace_v4_order_required'; return name === 'purchase_v3_refund_prepare' ? refundPlan() : HASH(calls.length); };
  await createV3Refund({ invoke }).refund(ORDER);
  assert.deepEqual(calls, ['purchase_v4_refund_prepare', 'purchase_v3_refund_prepare', 'wallet_send_contract', 'wallet_send_contract']);
  const partial = [];
  await assert.rejects(createV3Refund({ invoke: async name => { partial.push(name); throw 'marketplace_v4_order_required'; } }).refund(ORDER, '5'));
  assert.deepEqual(partial, ['purchase_v4_refund_prepare']);
  for (const bad of ['0', '01', '1.5', '-1', 'abc', 5]) await assert.rejects(createV3Refund({ invoke: async () => refundPlan() }).refund(ORDER, bad), { message: 'v3_refund_invalid' });
  // 全額でない（revoke がある）のに V4 以外の道で来た計画や、別契約への取り消しは通さない。
  await assert.rejects(createV3Refund({ invoke: async () => refundPlan({ revoke: { to: 'x', data: '0x' } }) }).refund(ORDER), { message: 'v3_refund_invalid' });
});
test('v3 refund refuses a mismatched plan before signing and a bad order id before preparing', async () => {
  for (const bad of [refundPlan({ chainId: 1 }), refundPlan({ orderId: 'other' }), refundPlan({ refund: { to: TOKEN, data: '0x00' } })]) {
    const calls = [];
    const invoke = async (name, args) => { calls.push(name); return bad; };
    await assert.rejects(createV3Refund({ invoke }).refund(ORDER), { message: 'v3_refund_invalid' });
    assert.equal(calls.includes('wallet_send_contract'), false);
  }
  const none = [];
  await assert.rejects(createV3Refund({ invoke: async n => { none.push(n); } }).refund('x'), { message: 'v3_refund_invalid' });
  assert.equal(none.length, 0);
});
