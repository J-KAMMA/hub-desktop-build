import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFileSync } from 'node:fs';
import {
  CAP_ASSETS, atomicText, atomicToUnits, canRaiseCap, capToAtomic, createAutoApprovePanel, tokenOf, unitsToAtomic, createCapPanel, groupUsageByRun, readBudget, spendRows, spendText,
} from './harness-market.mjs';
import { buildPiWorkRequest, piWorkIsTerminal, piWorkStatusLabel } from './pi-work.mjs';
import { createAiUsagePanel } from './ai-usage.mjs';
import { normalizeListing, pickerRows } from './ai-market.mjs';
const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const dom = () => new JSDOM('<!doctype html><body></body>').window.document;

test('caps are decimals converted with each asset\'s own decimals, empty or zero means no cap', () => {
  assert.deepEqual(capToAtomic('5', 'usdc'), { atomic: '5000000', clamped: false });
  assert.deepEqual(capToAtomic('0.5', 'eurc'), { atomic: '500000', clamped: false });
  assert.deepEqual(capToAtomic('1.25', 'jpyc'), { atomic: '1250000000000000000', clamped: false });
  assert.deepEqual(capToAtomic('0.01', 'avax'), { atomic: '10000000000000000', clamped: false });
  assert.deepEqual(capToAtomic('', 'usdc'), { atomic: null });
  assert.deepEqual(capToAtomic('0', 'usdc'), { atomic: null });
  for (const bad of ['-1', '1e3', '1,5', 'abc', '0.0000001', ' ', '1.']) if (bad.trim()) assert.equal(capToAtomic(bad, 'usdc').invalid, true, bad);
  assert.equal(capToAtomic('0.1234567', 'usdc').invalid, true, 'more digits than the asset has');
});

test('every cap is clamped to 10 x the per-call hard cap', () => {
  assert.deepEqual(capToAtomic('1000000', 'usdc'), { atomic: '1000000000', clamped: true }); // 100 x 10 = 1000 USDC
  assert.equal(capToAtomic('1000', 'usdc').clamped, false);
  assert.equal(capToAtomic('1001', 'usdc').atomic, '1000000000');
  assert.equal(capToAtomic('999999', 'jpyc').atomic, (150_000n * 10n ** 18n).toString());
  assert.equal(capToAtomic('999', 'avax').atomic, (100n * 10n ** 18n).toString());
  assert.equal(capToAtomic('5000', 'eurc').atomic, '1000000000');
});

test('readBudget builds the per-asset object the start command takes and never sums assets', () => {
  assert.deepEqual(readBudget({ usdc: '5', jpyc: '', eurc: '', avax: '' }), { budget: { USDC: '5000000' }, clamped: [], invalid: [] });
  assert.deepEqual(readBudget({}).budget, null);
  const mixed = readBudget({ usdc: '2', jpyc: '100', avax: 'x' });
  assert.deepEqual(mixed.budget, { USDC: '2000000', JPYC: (100n * 10n ** 18n).toString() });
  assert.deepEqual(mixed.invalid, ['avax']);
  assert.deepEqual(CAP_ASSETS, ['usdc', 'jpyc', 'eurc', 'avax']);
});

test('spend is shown per asset: settled, plus 未確定 for doubt', () => {
  const summary = { USDC: { cap: '5000000', settled: '1500000', doubt: '200000', reserved: '0' }, JPYC: { cap: '0', settled: '300000000000000000000', doubt: '0', reserved: '0' }, DOGE: { settled: '1' } };
  assert.deepEqual(spendRows(summary).map((r) => [r.symbol, r.settled, r.doubt]), [['USDC', '1.5', '0.2'], ['JPYC', '300', null]]);
  assert.equal(spendText(summary), 'USDC 1.5 · 未確定 0.2 / JPYC 300');
  assert.equal(spendText({}), '');
  assert.equal(spendText(null), '');
  assert.equal(atomicText('not a number', 'usdc'), '0');
});

test('stopped_budget is a finished state with the raise-and-resume action, and nothing else offers it', () => {
  assert.equal(piWorkIsTerminal('stopped_budget'), true);
  assert.equal(piWorkStatusLabel('stopped_budget'), '上限で停止');
  assert.equal(canRaiseCap({ status: 'stopped_budget' }), true);
  for (const status of ['running', 'done', 'failed', 'cancelled']) assert.equal(canRaiseCap({ status }), false, status);
});

test('the start request carries the budget and the private mark only when given', () => {
  const base = { workspace: 'C:\\w', prompt: 'x', model: 'market:11111111-1111-1111-1111-111111111111/m' };
  assert.equal('budget' in buildPiWorkRequest(base), false);
  assert.equal('privateRun' in buildPiWorkRequest(base), false);
  const request = buildPiWorkRequest({ ...base, budget: { USDC: '5000000' }, privateRun: true });
  assert.deepEqual(request.budget, { USDC: '5000000' });
  assert.equal(request.privateRun, true);
  assert.equal(buildPiWorkRequest({ ...base, budget: null }).budget, undefined);
  const resumed = buildPiWorkRequest({ ...base, resumeRunId: 'r1', budget: { USDC: '9000000' } });
  assert.equal(resumed.resumeRunId, 'r1');
  assert.equal(resumed.budget.USDC, '9000000');
});

test('the cap panel is hidden until released, reads caps and the private mark, and flags bad input', () => {
  const document = dom();
  const panel = createCapPanel(document);
  document.body.append(panel.root);
  assert.equal(panel.root.hidden, true);
  panel.show(true);
  assert.equal(panel.root.hidden, false);
  const input = (id) => panel.root.querySelector(`input[data-asset="${id}"]`);
  input('usdc').value = '2.5'; input('avax').value = '0.1';
  panel.root.querySelector('input[type="checkbox"]').checked = true;
  const read = panel.read();
  assert.deepEqual(read.budget, { USDC: '2500000', AVAX: '100000000000000000' });
  assert.equal(read.privateRun, true);
  input('jpyc').value = 'oops';
  assert.deepEqual(panel.read().invalid, ['jpyc']);
  assert.equal(input('jpyc').classList.contains('is-invalid'), true);
  input('usdc').value = '999999'; input('usdc').dispatchEvent(new document.defaultView.Event('blur'));
  assert.equal(input('usdc').value, '1000', 'the field shows the clamped value');
  panel.show(false);
  assert.equal(panel.root.hidden, true);
});

test('the cap panel has labels only: no explanatory sentences', () => {
  const document = dom();
  const panel = createCapPanel(document);
  assert.ok(panel.root.textContent.length < 40, panel.root.textContent);
});

test('units convert to atomic by the token\'s own decimals and refuse excess fraction digits', () => {
  assert.deepEqual(unitsToAtomic('1.5', 6), { atomic: '1500000' });
  assert.deepEqual(unitsToAtomic('0.000001', 6), { atomic: '1' });
  assert.deepEqual(unitsToAtomic('2', 18), { atomic: '2000000000000000000' });
  assert.deepEqual(unitsToAtomic('7', 0), { atomic: '7' });
  assert.equal(unitsToAtomic('0.0000001', 6).invalid, true, 'a seventh fraction digit of a 6-decimal token');
  assert.equal(unitsToAtomic('1.5', 0).invalid, true);
  assert.deepEqual(unitsToAtomic('', 6), { atomic: null });
  assert.deepEqual(unitsToAtomic('0', 6), { atomic: null });
  for (const bad of ['-1', '1e3', '1,5', 'abc', '1.', '.5', ' 1 2 ']) assert.equal(unitsToAtomic(bad, 6).invalid, true, bad);
  assert.equal(unitsToAtomic('1', 37).invalid, true);
  assert.equal(unitsToAtomic('340282366920938463463374607431768211456', 0).invalid, true, 'beyond 128 bits');
  assert.equal(atomicToUnits('1500000', 6), '1.5');
  assert.equal(atomicToUnits('1000000000000000000', 18), '1');
  assert.equal(atomicToUnits('1', 18), '0.000000000000000001');
  assert.equal(atomicToUnits('x', 6), '0');
  assert.equal(tokenOf('NATIVE'), '0x0000000000000000000000000000000000000000');
  assert.equal(tokenOf('0xB97EF9Ef8734C71904D8002F8b6Bc66Dd9c48a6E'), '0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e');
  assert.equal(tokenOf('0x123'), null);
});

const TOKEN = '0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e';
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

test('wallet auto-approve: the device lists its tokens in their own units; a new row reads symbol and decimals from the chain first', async () => {
  const document = dom();
  const calls = [];
  let items = [{ chainId: 43114, token: TOKEN, symbol: 'USDC', decimals: 6, perPayment: '1500000', perDay: '10000000' }];
  const invoke = async (name, args) => {
    calls.push([name, args]);
    if (name === 'wallet_auto_approve_list') return items;
    if (name === 'wallet_auto_approve_token_info') return args.token === TOKEN ? { symbol: 'USDC', decimals: 6 } : (() => { throw new Error('rpc_unavailable'); })();
    if (name === 'wallet_auto_approve_set') items = [...items, { chainId: args.chainId, token: args.token, symbol: 'USDC', decimals: 6, perPayment: args.perPayment, perDay: args.perDay }];
    if (name === 'wallet_auto_approve_remove') items = items.filter((i) => i.token !== args.token);
    return undefined;
  };
  const panel = createAutoApprovePanel({ document, invoke });
  document.body.append(panel.element);
  assert.equal(panel.element.hidden, true);
  assert.deepEqual([...panel.element.querySelectorAll('input')].map((i) => i.value), ['', '', '']);
  await panel.refresh();
  const lines = [...panel.element.querySelectorAll('.piw-market-limit[data-token]')];
  assert.equal(lines.length, 1);
  assert.match(lines[0].textContent, /USDC/);
  assert.match(lines[0].textContent, /Avalanche/);
  assert.match(lines[0].textContent, /1回 1\.5/);
  assert.match(lines[0].textContent, /1日 10/);
  const add = panel.element.querySelector('.piw-market-limit-add');
  const [tokenInput, onceInput, dayInput] = add.querySelectorAll('input');
  const saveButton = add.querySelector('button');
  assert.equal(saveButton.disabled, true, 'nothing to save before the chain has answered');
  // an address no two hosts agree on: unverified, refused
  tokenInput.value = '0x1111111111111111111111111111111111111111';
  tokenInput.dispatchEvent(new document.defaultView.Event('change'));
  await settle();
  assert.equal(add.querySelector('.piw-market-limit-info').textContent, '未確認');
  assert.equal(saveButton.disabled, true);
  // a token the chain answers for
  tokenInput.value = TOKEN.toUpperCase().replace('0X', '0x');
  tokenInput.dispatchEvent(new document.defaultView.Event('change'));
  await settle();
  assert.equal(add.querySelector('.piw-market-limit-info').textContent, 'USDC · 6');
  assert.equal(saveButton.disabled, false);
  assert.deepEqual(calls.filter(([name]) => name === 'wallet_auto_approve_token_info').at(-1)[1], { chainId: 43114, token: TOKEN });
  // too many fraction digits for this token: not sent
  onceInput.value = '1.0000001'; dayInput.value = '10';
  saveButton.click();
  await settle();
  assert.equal(calls.some(([name]) => name === 'wallet_auto_approve_set'), false);
  assert.equal(panel.element.querySelector('[role="status"]').textContent, '入力を確認してください');
  onceInput.value = '1'; dayInput.value = '10';
  saveButton.click();
  await settle();
  assert.deepEqual(calls.find(([name]) => name === 'wallet_auto_approve_set'), ['wallet_auto_approve_set', { chainId: 43114, token: TOKEN, perPayment: '1000000', perDay: '10000000' }]);
  assert.equal(tokenInput.value, '');
  // empty or zero on either side is not a limit
  tokenInput.value = TOKEN; tokenInput.dispatchEvent(new document.defaultView.Event('change')); await settle();
  onceInput.value = '1'; dayInput.value = '';
  saveButton.click();
  await settle();
  assert.equal(calls.filter(([name]) => name === 'wallet_auto_approve_set').length, 1);
  // removing a token
  await panel.refresh();
  panel.element.querySelector('.piw-market-limit[data-token] button').click();
  await settle();
  assert.deepEqual(calls.find(([name]) => name === 'wallet_auto_approve_remove'), ['wallet_auto_approve_remove', { chainId: 43114, token: TOKEN }]);
  // malformed rows from the device are dropped
  items = [{ chainId: 'x', token: TOKEN, perPayment: '1', perDay: '1' }, { chainId: 1, token: 'nope', perPayment: '1', perDay: '1' }, { chainId: 1, token: TOKEN, perPayment: '-1', perDay: '1' }];
  await panel.refresh();
  assert.equal(panel.element.querySelectorAll('.piw-market-limit[data-token]').length, 0);
});

test('the auto-approve panel carries no explanatory sentences and never writes a saved figure back into the page as text it did not list', async () => {
  const document = dom();
  const panel = createAutoApprovePanel({ document, invoke: async (name) => (name === 'wallet_auto_approve_list' ? [] : undefined) });
  await panel.refresh();
  for (const el of panel.element.querySelectorAll('*')) if (el.tagName !== 'OPTION' && el.tagName !== 'SELECT') assert.ok([...el.childNodes].filter((n) => n.nodeType === 3).map((n) => n.textContent).join('').length <= 12, el.textContent);
});

test('AIの購入: its own switch, off by default, the device value is what shows', async () => {
  const document = dom();
  const calls = [];
  let stored = false;
  const invoke = async (name, args) => {
    calls.push([name, args]);
    if (name === 'wallet_agent_purchases_set') stored = args.on;
    if (name === 'wallet_agent_purchases_get') return stored;
    return name === 'wallet_auto_approve_list' ? [] : undefined;
  };
  const panel = createAutoApprovePanel({ document, invoke });
  const toggle = panel.element.querySelector('[role="switch"]');
  assert.equal(toggle.textContent, 'AIの購入');
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  await panel.refresh();
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  toggle.click();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual(calls.find(([name]) => name === 'wallet_agent_purchases_set'), ['wallet_agent_purchases_set', { on: true }]);
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
  toggle.click();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(stored, false);
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  const failing = createAutoApprovePanel({ document, invoke: async (name) => { if (name === 'wallet_agent_purchases_get') throw new Error('x'); return {}; } });
  await failing.refresh();
  assert.equal(failing.element.querySelector('[role="switch"]').getAttribute('aria-checked'), 'false', 'an unreadable value shows off');
});

test('usage rows of market runs are grouped by the local run id', () => {
  const rows = [
    { source: 'market', model: 'a', runs: 2, paidAtomic: 100, run: 'r1' }, { source: 'market', model: 'b', runs: 1, paidAtomic: 50, run: 'r1' },
    { source: 'market', model: 'a', runs: 1, paidAtomic: 7, run: 'r2' }, { source: 'market', model: 'a', runs: 1, paidAtomic: 3 }, { source: 'chat', model: 'x', runs: 1, run: 'r1' },
  ];
  const groups = groupUsageByRun(rows);
  assert.deepEqual(groups.map((g) => [g.run, g.paidAtomic, g.calls]), [['r1', 150n, 3], ['r2', 7n, 1]]);
});

test('the usage panel lists market spend per run', async () => {
  const document = dom();
  const invoke = async (name) => name === 'pi_work_list' ? [] : { rows: [{ source: 'market', model: 'm', requests: 2, inputTokens: 0, outputTokens: 0, paidAtomic: '1500000', network: 'eip155:43114', run: 'abcd1234-ef' }] };
  const panel = createAiUsagePanel({ document, invoke });
  await panel.refresh();
  const list = panel.element.querySelector('.ai-usage-runs');
  assert.ok(list, 'the per-run list exists');
  assert.match(list.textContent, /abcd1234/);
  assert.match(list.textContent, /1\.5 USDC/);
});

test('only AI listings that declare tools reach the harness picker', () => {
  const raw = (tools) => ({ type: 'ai.endpoint', id: '11111111-1111-1111-1111-111111111111', baseUrl: 'https://example.com/v1', modelIds: ['m'], network: 'eip155:43114', maxPriceAtomic: 1000, sellerAddress: `0x${'1'.repeat(40)}`, payeeAddress: `0x${'2'.repeat(40)}`, providerName: 'P', dataHandling: { retention: false, training: false, processingRegion: 'jp' }, ...(tools === undefined ? {} : { tools }) });
  const withTools = normalizeListing(raw(true)), without = normalizeListing(raw(undefined));
  assert.equal(withTools.tools, true);
  assert.equal(without.tools, false);
  assert.equal(pickerRows([withTools, without]).length, 2, 'unchanged outside the harness');
  assert.deepEqual(pickerRows([withTools, without], { toolsOnly: true }).map((r) => r.listing.tools), [true]);
});

test('app.js wires the panels behind the release flag and the new commands exist natively', () => {
  const app = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  const native = readFileSync(new URL('../src-tauri/src/lib.rs', import.meta.url), 'utf8');
  assert.match(app, /invokeWork\("harness_market_released"\)/);
  assert.match(app, /harnessReleased \? caps\.budget : null/);
  assert.match(app, /上限を上げて再開/);
  assert.match(app, /toolsOnly: \(\) => harnessReleased/);
  for (const name of ['harness_market_released', 'market_run_spend', 'wallet_auto_approve_set', 'wallet_auto_approve_remove', 'wallet_auto_approve_list', 'wallet_auto_approve_token_info', 'wallet_agent_purchases_set', 'wallet_agent_purchases_get'])assert.match(native, new RegExp(`fn ${name}\\(`), name);
});
