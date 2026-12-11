import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { createDoubtPanel, doubtRows } from './harness-market.mjs';
import { createPaymentHistory, paymentRows, PAGE } from './wallet-payment-history.mjs';
const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const dom = () => new JSDOM('<!doctype html><body></body>').window.document;
const tick = () => new Promise((resolve) => setTimeout(resolve, 0));
const PAYEE = '0x1111111111111111111111111111111111111111';
const row = (n, over = {}) => ({ at: '2026-11-30T01:02:03Z', kind: n % 2 ? 'auto' : 'approved', asset: 'USDC', atomic: String(n * 1000000), chainId: 43114, payee: PAYEE, ...over });

test('payment rows: decimal amounts per asset, short payee, 自動 only for auto, bad rows dropped', () => {
  const rows = paymentRows([
    row(1), row(2, { asset: 'JPYC', atomic: '1500000000000000000' }), row(3, { asset: 'DOGE' }), row(4, { atomic: '-5' }), row(5, { kind: 'x' }), null,
    row(6, { asset: 'AVAX', atomic: '10000000000000000' }),
  ]);
  assert.deepEqual(rows.map((r) => [r.asset, r.amount, r.auto, r.payee]), [
    ['USDC', '1', true, '0x1111…1111'], ['JPYC', '1.5', false, '0x1111…1111'], ['AVAX', '0.01', false, '0x1111…1111'],
  ]);
  assert.deepEqual(paymentRows('x'), []);
});

test('the history is read page by page, newest first as the command returns it, and shows the 自動 badge', async () => {
  const document = dom();
  const calls = [];
  const invoke = async (name, args) => {
    calls.push([name, args]);
    return args.offset === 0 ? { rows: Array.from({ length: PAGE }, (_, i) => row(i + 1)), total: PAGE + 1, hasMore: true } : { rows: [row(99)], total: PAGE + 1, hasMore: false };
  };
  const history = createPaymentHistory({ document, invoke });
  document.body.append(history.element);
  await history.ready;
  assert.deepEqual(calls, [['wallet_payment_history', { offset: 0, limit: PAGE }]]);
  const lines = history.element.querySelectorAll('.wallet-payment-row');
  assert.equal(lines.length, PAGE);
  assert.equal(history.element.querySelectorAll('.wallet-payment-badge').length, PAGE / 2);
  const more = history.element.querySelector('button[aria-label="さらに表示"]');
  assert.equal(more.hidden, false);
  more.click();
  await tick();
  assert.deepEqual(calls[1], ['wallet_payment_history', { offset: PAGE, limit: PAGE }]);
  assert.equal(history.element.querySelectorAll('.wallet-payment-row').length, PAGE + 1);
  assert.equal(more.hidden, true);
  assert.equal(JSON.stringify(history.element.outerHTML).includes('signature'), false);
});

test('an empty or failing history says so in one short line', async () => {
  const empty = createPaymentHistory({ document: dom(), invoke: async () => ({ rows: [], total: 0, hasMore: false }) });
  await empty.ready;
  assert.equal(empty.element.querySelector('[role="status"]').textContent, '支払いはまだありません');
  const failing = createPaymentHistory({ document: dom(), invoke: async () => { throw new Error('x'); } });
  await failing.ready;
  assert.equal(failing.element.querySelector('[role="status"]').textContent, '履歴を取得できませんでした');
});

const doubt = (over = {}) => ({ runId: '6f1f3b0e-8c1d-4c3e-9a55-0d7f4c1a2b10', id: 2, asset: 'USDC', amount: '30000', label: 'Seller', payTo: PAYEE, validBefore: 1_800_000_000, at: 1_799_999_000, canCheck: true, busy: false, ...over });

test('doubt rows keep only well-formed entries and print decimals', () => {
  const rows = doubtRows([doubt(), doubt({ asset: 'XXX' }), doubt({ amount: 'abc' }), doubt({ id: 1.5 }), doubt({ label: '', asset: 'JPYC', amount: '2500000000000000000', canCheck: false })]);
  assert.deepEqual(rows.map((r) => [r.asset, r.amount, r.who, r.canCheck]), [['USDC', '0.03', 'Seller', true], ['JPYC', '2.5', '0x1111…1111', false]]);
});

test('the doubt panel: hidden when empty; 確認 asks the chain, 支払い済みにする settles; neither offers unpaid', async () => {
  const document = dom();
  let list = [doubt(), doubt({ id: 3, canCheck: false, label: 'Other' })];
  const calls = [];
  let answer = { result: 'released' };
  const invoke = async (name, args) => {
    calls.push([name, args]);
    if (name === 'market_doubts') return list;
    if (name === 'market_doubt_resolve') { list = list.filter((d) => d.id !== args.id); return answer; }
    throw new Error('unexpected');
  };
  const panel = createDoubtPanel({ document, invoke });
  document.body.append(panel.element);
  assert.equal(panel.element.hidden, true, 'hidden until it has something to show');
  assert.equal(await panel.refresh(), 2);
  assert.equal(panel.element.hidden, false);
  const lines = [...panel.element.querySelectorAll('.piw-doubt')];
  assert.deepEqual([...lines[0].querySelectorAll('button')].map((b) => b.textContent), ['確認', '支払い済みにする']);
  assert.equal(lines[1].querySelector('[data-action="check"]').disabled, true, 'no recorded voucher: nothing to check on chain');
  assert.equal(lines[1].querySelector('[data-action="settled"]').disabled, false);
  assert.equal(JSON.stringify(panel.element.textContent).includes('未払い'), false);
  lines[0].querySelector('[data-action="check"]').click();
  await tick(); await tick();
  assert.deepEqual(calls.find(([n]) => n === 'market_doubt_resolve'), ['market_doubt_resolve', { runId: doubt().runId, id: 2, how: 'check' }]);
  assert.equal(panel.element.querySelector('[role="status"]').textContent, '戻しました');
  assert.equal(panel.element.querySelectorAll('.piw-doubt').length, 1);
  panel.element.querySelector('[data-action="settled"]').click();
  await tick(); await tick();
  assert.equal(calls.filter(([n]) => n === 'market_doubt_resolve').at(-1)[1].how, 'settled');
  assert.equal(panel.element.querySelectorAll('.piw-doubt').length, 0);
});

test('an unchanged or failed check says so and leaves the row', async () => {
  const document = dom();
  let reply = { result: 'unchanged', reason: 'not_expired' };
  const invoke = async (name) => {
    if (name === 'market_doubts') return [doubt()];
    if (reply instanceof Error) throw reply;
    return reply;
  };
  const panel = createDoubtPanel({ document, invoke });
  await panel.refresh();
  panel.element.querySelector('[data-action="check"]').click();
  await tick(); await tick();
  assert.equal(panel.element.querySelector('[role="status"]').textContent, 'まだ確定できません（期限前）');
  assert.equal(panel.element.querySelectorAll('.piw-doubt').length, 1);
  reply = new Error('market_run_busy');
  panel.element.querySelector('[data-action="check"]').click();
  await tick(); await tick();
  assert.equal(panel.element.querySelector('[role="status"]').textContent, '確認できませんでした');
  assert.equal(panel.element.querySelectorAll('.piw-doubt').length, 1);
});
