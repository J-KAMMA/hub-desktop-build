import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFileSync } from 'node:fs';
import { actorOk, createAiWalletPanel, percentToBps, readStatus } from './ai-wallet-panel.mjs';
import { paymentRows } from './wallet-payment-history.mjs';
const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const dom = () => new JSDOM('<!doctype html><body></body>').window.document;
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

const JPYC = '0xd0a851d6a9e7c8b7c4c7f9a2e2a4c5e9b8a7d6c5';
const USDC = '0x5425890298aed601595a70ab815c96711a31bc65';
const ADDRESS = '0x9858effd232b4033e47d90003d41ec34ecaeda94';

const status = (over = {}) => ({
  on: false, address: ADDRESS, chains: [43113],
  caps: [{ chainId: 43113, token: JPYC, symbol: 'JPYC', decimals: 18, perPayment: '1500000000000000000', perDay: '10000000000000000000', spentToday: '2000000000000000000' }],
  listing: { priceCap: '5000000000000000000', countCap: 5, actor: '', symbol: 'JPYC', decimals: 18, chainId: 43113, token: JPYC },
  tokens: [{ chainId: 43113, token: JPYC, symbol: 'JPYC', decimals: 18 }, { chainId: 43113, token: USDC, symbol: 'USDC', decimals: 6 }],
  ...over,
});

function harness(initial = status(), extra = {}) {
  const document = dom();
  const calls = [];
  let current = initial;
  const invoke = async (name, args) => {
    calls.push([name, args]);
    if (name === 'ai_wallet_status') return current;
    if (name === 'ai_wallet_set_on') current = { ...current, on: args.on };
    if (extra.fail === name) throw new Error('x');
    return undefined;
  };
  const panel = createAiWalletPanel({ document, invoke, ...extra.deps });
  document.body.append(panel.element);
  return { document, calls, panel, set: (next) => { current = next; } };
}

test('the status of the device is cut down to what the card draws and bad rows are dropped', () => {
  const clean = readStatus(status());
  assert.equal(clean.address, ADDRESS);
  assert.equal(clean.caps.length, 1);
  assert.equal(clean.tokens.length, 2);
  const dirty = readStatus(status({
    address: 'nope',
    caps: [{ chainId: 'x', token: JPYC, perPayment: '1', perDay: '1' }, { chainId: 1, token: 'bad', perPayment: '1', perDay: '1' }, { chainId: 43113, token: JPYC, perPayment: '-1', perDay: '1' }],
    tokens: [{ chainId: 1, token: JPYC, symbol: 'a b', decimals: 6 }, { chainId: 1, token: JPYC, symbol: 'OK', decimals: 99 }],
    listing: { priceCap: 'x', countCap: 1, decimals: 18 },
  }));
  assert.equal(dirty.address, '');
  assert.deepEqual([dirty.caps, dirty.tokens, dirty.listing], [[], [], null]);
  assert.equal(readStatus(null), null);
  assert.equal(readStatus('x'), null);
});

test('the switch is off until the device says on, and a press sets exactly that value', async () => {
  const { panel, calls, document } = harness();
  const toggle = panel.element.querySelector('[role="switch"]');
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  await panel.refresh();
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  toggle.click(); await settle(); await settle();
  assert.deepEqual(calls.find(([name]) => name === 'ai_wallet_set_on'), ['ai_wallet_set_on', { on: true }]);
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
  toggle.click(); await settle(); await settle();
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  void document;
});

test('a card with no answer from the device stays hidden and shows nothing', async () => {
  const { panel } = harness();
  assert.equal(panel.element.hidden, true, 'hidden until the device has answered');
  await panel.refresh();
  assert.equal(panel.element.hidden, false);
  const failing = createAiWalletPanel({ document: dom(), invoke: async () => { throw new Error('x'); } });
  await failing.refresh();
  assert.equal(failing.element.hidden, true);
});

test('the address is shown short, copied whole and offered as a recipient only on request', async () => {
  const copied = [], sent = [];
  const { panel } = harness(status(), { deps: { copy: async (text) => { copied.push(text); }, onSend: (address) => sent.push(address) } });
  await panel.refresh();
  const row = panel.element.querySelector('.piw-ai-wallet-address');
  assert.equal(row.hidden, false);
  assert.equal(row.querySelector('strong').textContent, '0x9858…da94');
  assert.equal(copied.length + sent.length, 0, 'nothing happens before a press');
  const [copyButton, sendButton] = row.querySelectorAll('button');
  copyButton.click(); await settle();
  sendButton.click();
  assert.deepEqual([copied, sent], [[ADDRESS], [ADDRESS]]);
  // no seed: no address row; no handlers: no buttons
  const bare = harness(status({ address: null }));
  await bare.panel.refresh();
  assert.equal(bare.panel.element.querySelector('.piw-ai-wallet-address').hidden, true);
  const plain = harness();
  await plain.panel.refresh();
  assert.deepEqual([...plain.panel.element.querySelectorAll('.piw-ai-wallet-address button')].map((b) => b.hidden), [true, true]);
});

test('limits are listed in each token\'s own units and set through the device with atomic strings', async () => {
  const { panel, calls } = harness();
  await panel.refresh();
  const line = panel.element.querySelector('.piw-market-limit[data-token]');
  assert.match(line.textContent, /JPYC/);
  assert.match(line.textContent, /Fuji/);
  assert.match(line.textContent, /1回 1\.5/);
  assert.match(line.textContent, /1日 10/);
  assert.match(line.textContent, /今日 2/);
  const add = panel.element.querySelector('.piw-market-limit-add');
  const select = add.querySelector('select');
  assert.deepEqual([...select.options].map((o) => o.textContent), ['JPYC · Avalanche Fuji', 'USDC · Avalanche Fuji']);
  const [onceInput, dayInput] = add.querySelectorAll('input');
  const save = add.querySelector('button');
  select.value = `43113:${USDC}`;
  // too many places, empty, a day below the payment: nothing is sent
  for (const [a, b] of [['1.0000001', '10'], ['1', ''], ['5', '1'], ['0', '0'], ['x', '1']]) {
    onceInput.value = a; dayInput.value = b;
    save.click(); await settle();
    assert.equal(panel.element.querySelector('[role="status"]').textContent, '入力を確認してください', `${a}/${b}`);
  }
  assert.equal(calls.some(([name]) => name === 'ai_wallet_cap_set'), false);
  onceInput.value = '1'; dayInput.value = '10';
  save.click(); await settle(); await settle();
  assert.deepEqual(calls.find(([name]) => name === 'ai_wallet_cap_set'), ['ai_wallet_cap_set', { chainId: 43113, token: USDC, perPayment: '1000000', perDay: '10000000' }]);
  assert.equal(onceInput.value, '');
  // removing a limit sends zero for both
  panel.element.querySelector('.piw-market-limit[data-token] button').click(); await settle(); await settle();
  assert.deepEqual(calls.filter(([name]) => name === 'ai_wallet_cap_set').at(-1), ['ai_wallet_cap_set', { chainId: 43113, token: JPYC, perPayment: '0', perDay: '0' }]);
});

test('listing limits: price in the token\'s units, a count of 1 to 50 and an https actor URL', async () => {
  const { panel, calls } = harness();
  await panel.refresh();
  const row = panel.element.querySelector('.piw-ai-wallet-listing');
  const [priceInput, countInput, actorInput] = row.querySelectorAll('input');
  const save = row.querySelector('button');
  assert.equal(priceInput.value, '5');
  assert.equal(countInput.value, '5');
  for (const [p, c, a] of [['1.0000000000000000001', '5', ''], ['1', '0', ''], ['1', '51', ''], ['1', 'x', ''], ['1', '5', 'http://example.com/u'], ['1', '5', 'https://u:p@example.com/u'], ['0', '5', '']]) {
    priceInput.value = p; countInput.value = c; actorInput.value = a;
    save.click(); await settle();
    assert.equal(calls.some(([name]) => name === 'ai_wallet_listing_set'), false, `${p}/${c}/${a}`);
  }
  priceInput.value = '2.5'; countInput.value = '3'; actorInput.value = ' https://hub.example/users/maki ';
  save.click(); await settle(); await settle();
  assert.deepEqual(calls.find(([name]) => name === 'ai_wallet_listing_set'), ['ai_wallet_listing_set', { priceCap: '2500000000000000000', countCap: 3, actor: 'https://hub.example/users/maki', maxReferralBps: null }]);
  // the referral ceiling is empty by default, takes percent with two decimals, and anything else is not sent
  const refInput = row.querySelectorAll('input')[3];
  assert.equal(refInput.value, '');
  for (const bad of ['101', '-1', 'x', '1.234', '100.01']) {
    refInput.value = bad; calls.length = 0;
    save.click(); await settle();
    assert.equal(calls.some(([name]) => name === 'ai_wallet_listing_set'), false, bad);
  }
  refInput.value = '12.5'; calls.length = 0;
  save.click(); await settle(); await settle();
  assert.equal(calls.find(([name]) => name === 'ai_wallet_listing_set')[1].maxReferralBps, 1250);
  assert.equal(percentToBps('100'), 10000);
  assert.equal(percentToBps('0'), 0);
  assert.equal(actorOk(''), true);
  assert.equal(actorOk('https://hub.example/users/maki'), true);
  assert.equal(actorOk('javascript:alert(1)'), false);
  assert.equal(actorOk('https://localhost/u'), false);
});

test('a refusal from the device shows one short word and never the device\'s own text', async () => {
  const { panel } = harness(status(), { fail: 'ai_wallet_set_on' });
  await panel.refresh();
  panel.element.querySelector('[role="switch"]').click(); await settle(); await settle();
  assert.equal(panel.element.querySelector('[role="status"]').textContent, '保存できませんでした');
});

test('the card has no explanatory sentences, writes only text nodes and uses no raw colours or markup', async () => {
  const { panel } = harness();
  await panel.refresh();
  for (const el of panel.element.querySelectorAll('*')) {
    if (el.tagName === 'OPTION' || el.tagName === 'SELECT') continue;
    assert.ok([...el.childNodes].filter((n) => n.nodeType === 3).map((n) => n.textContent).join('').length <= 14, el.textContent);
  }
  const source = readFileSync(new URL('./ai-wallet-panel.mjs', import.meta.url), 'utf8');
  assert.equal(/innerHTML|outerHTML|insertAdjacentHTML|document\.write|#[0-9a-fA-F]{3,8}\b|rgb\(|hsl\(/u.test(source), false);
  assert.equal(/\.style\b|setAttribute\(['"]style/u.test(source), false);
});

test('the wallet history marks a payment of the AI account with its own badge', () => {
  const rows = paymentRows([
    { kind: 'ai', asset: 'JPYC', atomic: '1000000000000000000', payee: '0x2222222222222222222222222222222222222222', at: '2026-12-08T00:00:00Z' },
    { kind: 'auto', asset: 'JPYC', atomic: '1', payee: '0x2222222222222222222222222222222222222222', at: '2026-12-08T00:00:00Z' },
    { kind: 'other', asset: 'JPYC', atomic: '1', payee: '0x2222222222222222222222222222222222222222', at: '2026-12-08T00:00:00Z' },
  ]);
  assert.deepEqual(rows.map((r) => [r.auto, r.ai]), [[false, true], [true, false]]);
});
