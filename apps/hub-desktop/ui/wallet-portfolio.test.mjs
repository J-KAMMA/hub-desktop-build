import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { ALL_NETWORKS_KEY, JPYC_ADDRESS, PRICE_CONCURRENCY, PRICE_HISTORY_KEY, changePercent, createWalletPortfolio, dayAgoPrice, formatChange, formatValue, portfolioRows, readAllNetworks, readPriceHistory, recordPrice, unitPrice } from './wallet-portfolio.mjs';
import { createWalletNetwork } from './wallet-network.mjs';
import { createRailWallet } from './rail-wallet.mjs';
const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');

const ADDRESS = '0x1111111111111111111111111111111111111111';
const JPYC = '0x2222222222222222222222222222222222222222';
const chains = [
  { chainId: 43114, chainName: 'Avalanche C-Chain', symbol: 'AVAX', mainnet: true, native: { balanceWei: '2000000000000000000' }, tokens: [{ symbol: 'JPYC', address: JPYC, decimals: 18, balanceRaw: '5000000000000000000' }] },
  { chainId: 137, chainName: 'Polygon', symbol: 'POL', mainnet: true, native: { error: 'rpc_unreachable' }, tokens: [{ symbol: 'JPYC', address: JPYC, decimals: 18, error: 'rpc_unreachable' }] },
  { chainId: 1, chainName: 'Ethereum', symbol: 'ETH', mainnet: true, native: { balanceWei: '0' }, tokens: [{ symbol: 'JPYC', address: JPYC, decimals: 18, balanceRaw: '0' }] },
  { chainId: 8453, chainName: 'Base', symbol: 'ETH', mainnet: true, native: { balanceWei: '1000000000000000' }, tokens: [] },
];
const status = {
  address: ADDRESS, chainId: 8453, chainName: 'Base', symbol: 'ETH', mainnet: true, developer: false,
  chains: chains.map(({ chainId, chainName, symbol, mainnet }) => ({ chainId, name: chainName, symbol, mainnet })), tokens: [],
};
const memoryStorage = () => { const map = new Map(); return { getItem: (key) => map.get(key) ?? null, setItem: (key, value) => map.set(key, String(value)), removeItem: (key) => map.delete(key), map }; };
const settle = (ms = 20) => new Promise((resolve) => setTimeout(resolve, ms));

const noPrice = async () => async () => null;

function world() {
  const dom = new JSDOM('<body></body>', { pretendToBeVisual: true });
  return { dom, document: dom.window.document };
}

test('rows: holdings in allowlist order, then the error row, zero rows apart; bad shapes are dropped', () => {
  const rows = portfolioRows([...chains, { chainId: 'x', chainName: 'Bad', symbol: 'B' }, null]);
  assert.deepEqual(rows.holdings.map((row) => `${row.chainName}:${row.symbol}:${row.label}`), ['Avalanche C-Chain:AVAX:2', 'Avalanche C-Chain:JPYC:5', 'Base:ETH:0.001']);
  assert.deepEqual(rows.errors.map((row) => row.chainName), ['Polygon']);
  assert.deepEqual(rows.zero.map((row) => `${row.chainName}:${row.symbol}`), ['Ethereum:ETH', 'Ethereum:JPYC']);
  // A token that fails on a chain whose native read worked leaves the native row and adds one error row.
  const partial = portfolioRows([{ ...chains[0], tokens: [{ symbol: 'JPYC', address: JPYC, decimals: 18, error: 'rpc_bad_response' }] }]);
  assert.equal(partial.holdings.length, 1);
  assert.equal(partial.errors.length, 1);
});

test('the all-networks list shows holdings, one compact error row with retry, and a collapsed zero toggle', async (t) => {
  const { dom, document } = world();
  t.after(() => dom.window.close());
  const calls = [];
  const summaries = [];
  const portfolio = createWalletPortfolio({ document, invoke: async (name, args) => { calls.push([name, args]); return { chains }; }, onSummary: (count) => summaries.push(count), loadPrice: noPrice });
  document.body.append(portfolio.element);
  await portfolio.ready;
  const root = portfolio.element;
  const rows = [...root.querySelectorAll('.wallet-portfolio-row')];
  assert.deepEqual(rows.map((row) => row.querySelector('strong').textContent), ['AVAX', 'JPYC', 'ETH']);
  assert.equal(rows[0].querySelector('.wallet-network-badge').textContent, 'A', 'a small network badge sits on the token avatar');
  assert.equal(rows[0].querySelector('.wallet-note').textContent, 'Avalanche C-Chain');
  assert.equal(rows[1].querySelector('.wallet-token-balance').textContent, '5');
  const error = root.querySelector('.wallet-portfolio-error');
  assert.equal(error.querySelector('.wallet-portfolio-error-name').textContent, 'Polygon');
  assert.equal(error.querySelector('.wallet-note').textContent, '—');
  assert.ok(error.querySelector('.wallet-portfolio-retry'));
  assert.equal(root.querySelectorAll('.wallet-portfolio-error').length, 1, 'one row per failed chain');
  const toggle = root.querySelector('.wallet-portfolio-zero-toggle');
  assert.equal(toggle.querySelector('.wallet-portfolio-zero-label').textContent, '残高0のトークン');
  assert.equal(toggle.querySelector('.wallet-portfolio-zero-count').textContent, '2');
  assert.ok(toggle.querySelector('svg.wallet-portfolio-zero-chevron'), 'a chevron marks it as a disclosure row');
  assert.equal(toggle.tagName, 'BUTTON', 'a real button: Enter and Space operate it');
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');
  assert.equal(root.querySelectorAll('.wallet-portfolio-row').length, 3, 'zero rows are hidden');
  toggle.click();
  assert.equal(root.querySelectorAll('.wallet-portfolio-row').length, 5);
  assert.equal(root.querySelector('.wallet-portfolio-zero-toggle').getAttribute('aria-expanded'), 'true');
  assert.deepEqual(summaries.at(-1), 2, 'two networks hold something');
  assert.deepEqual(calls, [['wallet_portfolio', {}]]);
});

test('retry reads only that chain and replaces its error row', async (t) => {
  const { dom, document } = world();
  t.after(() => dom.window.close());
  const calls = [];
  const invoke = async (name, args) => {
    calls.push(args);
    if (args.chainIds) return { chains: [{ ...chains[1], native: { balanceWei: '3000000000000000000' }, tokens: [{ symbol: 'JPYC', address: JPYC, decimals: 18, balanceRaw: '0' }] }] };
    return { chains };
  };
  const portfolio = createWalletPortfolio({ document, invoke, loadPrice: noPrice });
  document.body.append(portfolio.element);
  await portfolio.ready;
  portfolio.element.querySelector('.wallet-portfolio-retry').click();
  await settle();
  assert.deepEqual(calls.at(-1), { chainIds: [137] });
  assert.equal(portfolio.element.querySelector('.wallet-portfolio-error'), null);
  assert.deepEqual([...portfolio.element.querySelectorAll('.wallet-portfolio-row strong')].map((node) => node.textContent), ['AVAX', 'JPYC', 'POL', 'ETH']);
  // A retry that fails again leaves the error row in place.
  const failing = createWalletPortfolio({ document, invoke: async (name, args) => { if (args.chainIds) throw new Error('rpc_unreachable'); return { chains }; }, loadPrice: noPrice });
  document.body.append(failing.element);
  await failing.ready;
  failing.element.querySelector('.wallet-portfolio-retry').click();
  await settle();
  assert.equal(failing.element.querySelectorAll('.wallet-portfolio-error').length, 1);
});

test('selecting すべてのネットワーク is a view filter: no chain switch, remembered under a hub. key; picking the selected chain turns it off', async (t) => {
  const { dom, document } = world();
  t.after(() => dom.window.close());
  const storage = memoryStorage();
  const calls = [];
  const changed = [];
  const build = (allNetworks) => createWalletNetwork({ document, invoke: async (name, args) => { calls.push([name, args]); return {}; }, status, compact: true, showWarning: false, allNetworks, storage, onChanged: (value) => changed.push(value) });
  const picker = build(false);
  document.body.append(picker.element);
  const options = [...picker.list.children];
  assert.equal(options[0].dataset.all, 'true', 'the all-networks entry comes first');
  assert.equal(options[0].textContent, 'すべてのネットワーク');
  options[0].click();
  await settle();
  assert.deepEqual(calls, [], 'no wallet_select_chain');
  assert.equal(storage.map.get(ALL_NETWORKS_KEY), '1');
  assert.ok(ALL_NETWORKS_KEY.startsWith('hub.'));
  assert.deepEqual(changed, [null]);
  assert.equal(readAllNetworks(storage), true);
  const all = build(true);
  document.body.append(all.element);
  assert.match(all.pill.textContent, /すべてのネットワーク/);
  assert.equal(all.list.children[0].getAttribute('aria-selected'), 'true');
  assert.ok([...all.list.children].slice(1).every((item) => item.getAttribute('aria-selected') === 'false'));
  [...all.list.children].find((item) => item.dataset.chainId === '8453').click();
  await settle();
  assert.deepEqual(calls, [], 'choosing the already selected chain leaves the view filter without switching');
  assert.equal(storage.map.has(ALL_NETWORKS_KEY), false);
  assert.deepEqual(changed, [null, null]);
});

test('rail wallet in all-networks mode: count in the hero, holdings listed, send from another chain asks first', async (t) => {
  const { dom, document } = world();
  t.after(() => dom.window.close());
  const storage = memoryStorage();
  storage.setItem(ALL_NETWORKS_KEY, '1');
  const calls = [];
  const invoke = async (name, args) => {
    calls.push([name, args]);
    if (name === 'wallet_status') return status;
    if (name === 'wallet_balance') return { chainId: 8453, balanceWei: '1000000000000000' };
    if (name === 'wallet_portfolio') return { chains };
    if (name === 'hub_client') return { activity: [] };
    if (name === 'wallet_token_balances') throw new Error('not used in all-networks mode');
    if (name === 'wallet_select_chain') return { chainId: args.chainId };
    throw new Error(`unexpected:${name}`);
  };
  let reloads = 0;
  const wallet = createRailWallet({ document, invoke, storage, loadPrice: noPrice, onChanged: () => { reloads += 1; }, describeError: (error) => String(error?.message ?? error) });
  document.body.append(wallet.element);
  await wallet.ready;
  await settle();
  const root = wallet.element;
  assert.match(root.querySelector('.wallet-network-pill').textContent, /すべてのネットワーク/);
  assert.equal(root.querySelector('.wallet-balance').textContent, '2', 'with no price at all, the hero counts networks with holdings');
  assert.equal(root.querySelector('.wallet-unit').textContent, 'ネットワーク');
  assert.equal(root.querySelectorAll('.wallet-portfolio-row').length, 3);
  assert.equal(calls.some(([name]) => name === 'wallet_token_balances'), false);
  // Sending from the Avalanche row (not the selected chain) raises the switch prompt and switches nothing by itself.
  root.querySelector('.wallet-portfolio-row[data-chain-id="43114"] .wallet-portfolio-send').click();
  await settle();
  const dialog = document.querySelector('dialog.wallet-network-dialog');
  assert.ok(dialog, 'the existing explicit switch dialog opens');
  assert.equal(calls.some(([name]) => name === 'wallet_select_chain'), false);
  dialog.querySelector('button.approve').click();
  await settle(40);
  assert.deepEqual(calls.filter(([name]) => name === 'wallet_select_chain'), [['wallet_select_chain', { chainId: 43114 }]]);
  assert.equal(storage.map.has(ALL_NETWORKS_KEY), false, 'after the user switched, the view returns to the selected network');
  assert.equal(reloads, 1);
});

test('rail wallet keeps the single-network view when the filter is off', async (t) => {
  const { dom, document } = world();
  t.after(() => dom.window.close());
  const calls = [];
  const invoke = async (name) => {
    calls.push(name);
    if (name === 'wallet_status') return { ...status, tokens: [{ symbol: 'JPYC', address: JPYC, decimals: 18 }] };
    if (name === 'wallet_balance') return { chainId: 8453, balanceWei: '1000000000000000' };
    if (name === 'wallet_token_balances') return { chainId: 8453, tokens: [{ address: JPYC, balanceRaw: '0' }] };
    if (name === 'hub_client') return { activity: [] };
    throw new Error(`unexpected:${name}`);
  };
  const wallet = createRailWallet({ document, invoke, storage: memoryStorage() });
  document.body.append(wallet.element);
  await wallet.ready;
  await settle();
  assert.equal(calls.includes('wallet_portfolio'), false);
  assert.equal(wallet.element.querySelector('.wallet-balance').textContent, '0.001');
  assert.equal(wallet.element.querySelector('.wallet-unit').textContent, 'ETH');
});

test('total: rows are priced at most three at a time, summed in yen through JPYC, and an unpriced row adds nothing', async (t) => {
  const { dom, document } = world();
  t.after(() => dom.window.close());
  const asked = [];
  let running = 0, peak = 0;
  const price = async (chainId, token, amount) => {
    asked.push([chainId, token.toLowerCase(), String(amount)]);
    running += 1; peak = Math.max(peak, running);
    await settle(5);
    running -= 1;
    if (token === JPYC_ADDRESS && chainId === 43114) return 6_400n; // 1 JPYC = 0.0064 USDC
    if (chainId === 43114 && /^0x0{40}$/.test(token)) return 64_000_000n; // 2 AVAX = 64 USDC
    if (chainId === 43114 && token === JPYC) return 32_000n; // 5 JPYC
    return null; // Base ETH: no price
  };
  const totals = [];
  const many = [...chains, ...[10, 42161, 56].map((chainId) => ({ chainId, chainName: `C${chainId}`, symbol: 'X', mainnet: true, native: { balanceWei: '1' }, tokens: [] }))];
  const portfolio = createWalletPortfolio({ document, invoke: async () => ({ chains: many }), onTotal: (total) => totals.push(total), loadPrice: async () => price });
  await portfolio.ready;
  for (let i = 0; i < 50 && totals.at(-1)?.pending !== false; i += 1) await settle(10);
  assert.ok(peak <= PRICE_CONCURRENCY, `at most ${PRICE_CONCURRENCY} at once, saw ${peak}`);
  assert.deepEqual(totals.at(-1), { text: '¥10,005', pending: false, change: null }, '(64 + 0.032) USDC / 0.0064');
  assert.ok(totals.some((total) => total.pending), 'the hero is marked while rows are still being priced');
  const rows = [...portfolio.element.querySelectorAll('.wallet-portfolio-row')];
  assert.equal(rows[0].querySelector('.wallet-token-value').textContent, '¥10,000');
  assert.equal(rows[1].querySelector('.wallet-token-value').textContent, '¥5');
  assert.equal(portfolio.element.querySelector('.wallet-portfolio-row[data-chain-id="8453"] .wallet-token-value'), null, 'no price, no amount');
  assert.ok(asked.some(([, token]) => token === JPYC_ADDRESS.toLowerCase()), 'the yen rate comes from JPYC');
  assert.equal(asked.some(([, , amount]) => amount === '0'), false, 'zero balances are not priced');
});

test('total falls back to dollars without a JPYC price, and to nothing when no row has a price', async () => {
  assert.equal(formatValue(1_234_560_000n, null), '$1,234.56');
  assert.equal(formatValue(64_000n, 6_400n), '¥10');
  assert.equal(formatValue(3_200n, 6_400n), '¥0.5');
  assert.equal(formatValue(null, 6_400n), '');
});

test('rail wallet in all-networks mode puts the total in the hero', async (t) => {
  const { dom, document } = world();
  t.after(() => dom.window.close());
  const storage = memoryStorage();
  storage.setItem(ALL_NETWORKS_KEY, '1');
  const invoke = async (name) => {
    if (name === 'wallet_status') return status;
    if (name === 'wallet_balance') return { chainId: 8453, balanceWei: '1000000000000000' };
    if (name === 'wallet_portfolio') return { chains };
    if (name === 'hub_client') return { activity: [] };
    throw new Error(`unexpected:${name}`);
  };
  const price = async (chainId, token) => (token === JPYC_ADDRESS && chainId === 43114 ? 6_400n : chainId === 43114 ? 640_000n : null);
  const wallet = createRailWallet({ document, invoke, storage, loadPrice: async () => price, describeError: String });
  document.body.append(wallet.element);
  await wallet.ready;
  for (let i = 0; i < 50 && !wallet.element.querySelector('.wallet-balance').textContent.startsWith('¥'); i += 1) await settle(10);
  await settle(30);
  assert.equal(wallet.element.querySelector('.wallet-balance').textContent, '¥200');
  assert.equal(wallet.element.querySelector('.wallet-unit').hidden, true);
  assert.equal(wallet.element.querySelector('.wallet-balance').classList.contains('is-pending'), false);
});

test('前日比: unit price, hourly records kept 30 h, and the record nearest 24 h ago', () => {
  const H = 3_600_000, now = 100 * H, key = `43114:${JPYC}`;
  assert.equal(unitPrice(2_000_000n, '2000000000000000000'), 1_000_000n, '2 tokens worth 2 USDC is 1 USDC each');
  assert.equal(unitPrice(1n, '0'), null);
  let h = recordPrice({}, key, 900n, now - 30.5 * H);
  h = recordPrice(h, key, 1_000n, now - 24.5 * H);
  h = recordPrice(h, key, 1_050n, now - 24.4 * H);
  assert.equal(h[key].length, 2, 'at most one record per hour');
  h = recordPrice(h, key, 1_100n, now);
  assert.equal(h[key].some((r) => r.p === '900'), false, 'records older than 30 h are dropped when a new one is written');
  assert.equal(dayAgoPrice(h[key], now), 1_000n);
  assert.equal(dayAgoPrice([{ t: now - 10 * H, p: '5' }], now), null, 'no record in the 20-28 h window, no change');
  assert.equal(changePercent(1_100n, 1_000n), 10);
  assert.equal(changePercent(1_000n, 0n), null);
  assert.deepEqual(formatChange(10), { text: '+10.00%', trend: 'up' });
  assert.deepEqual(formatChange(-2.345), { text: '−2.35%', trend: 'down' });
  assert.deepEqual(formatChange(0.001), { text: '0.00%', trend: 'flat' });
  assert.equal(formatChange(null), null);
});

test('前日比: saved history is shape-checked and the rail shows per-row and total change', async (t) => {
  const storage = memoryStorage();
  storage.setItem(PRICE_HISTORY_KEY, JSON.stringify({ bad: [{ t: 1, p: '1' }], [`1:${JPYC}`]: [{ t: 'x', p: '1' }, { t: 5, p: '7' }] }));
  assert.deepEqual(readPriceHistory(storage), { [`1:${JPYC}`]: [{ t: 5, p: '7' }] });
  storage.setItem(PRICE_HISTORY_KEY, '{oops');
  assert.deepEqual(readPriceHistory(storage), {});

  const { dom, document } = world();
  t.after(() => dom.window.close());
  const H = 3_600_000, now = 1_000 * H;
  // AVAX was 0.30 USDC a day ago and is 0.32 now: +6.666…% shown as +6.67%. JPYC has no record, so it shows no change.
  storage.setItem(PRICE_HISTORY_KEY, JSON.stringify({ ['43114:0x0000000000000000000000000000000000000000']: [{ t: now - 24 * H, p: '300000' }] }));
  const totals = [];
  const price = async (chainId, token, amount) => (token === JPYC_ADDRESS ? 6_400n : chainId === 43114 && /^0x0+$/.test(token) ? 640_000n : chainId === 43114 ? 32_000n : null);
  const portfolio = createWalletPortfolio({ document, storage, now: () => now, invoke: async () => ({ chains }), onTotal: (total) => totals.push(total), loadPrice: async () => price });
  await portfolio.ready;
  for (let i = 0; i < 50 && totals.at(-1)?.pending !== false; i += 1) await settle(10);
  const avax = portfolio.element.querySelector('.wallet-portfolio-row[data-chain-id="43114"] .wallet-token-change');
  assert.equal(avax.textContent, '+6.67%');
  assert.equal(avax.dataset.trend, 'up');
  assert.deepEqual(totals.at(-1).change, { text: '+6.67%', trend: 'up' }, 'the total compares only rows that have a record');
  const saved = JSON.parse(storage.getItem(PRICE_HISTORY_KEY));
  assert.equal(saved['43114:0x0000000000000000000000000000000000000000'].at(-1).p, '320000', 'today is recorded for tomorrow');
});

test('前日比: the pool oracle (priceChange24h) wins over the device record, and null falls back to it', async (t) => {
  const { dom, document } = world();
  t.after(() => dom.window.close());
  const H = 3_600_000, now = 1_000 * H, storage = memoryStorage();
  storage.setItem(PRICE_HISTORY_KEY, JSON.stringify({ ['43114:0x0000000000000000000000000000000000000000']: [{ t: now - 24 * H, p: '300000' }], [`43114:${JPYC}`]: [{ t: now - 24 * H, p: '1' }] }));
  const price = async (chainId, token) => (token === JPYC_ADDRESS ? 6_400n : chainId === 43114 && /^0x0+$/.test(token) ? 640_000n : chainId === 43114 ? 32_000n : null);
  const change = async (chainId, token) => (/^0x0+$/.test(token) ? { now: 1n, past: 1n, changeBps: -250 } : null);
  const totals = [];
  const portfolio = createWalletPortfolio({ document, storage, now: () => now, invoke: async () => ({ chains }), onTotal: (total) => totals.push(total), loadPrice: async () => price, loadChange: async () => change });
  await portfolio.ready;
  for (let i = 0; i < 50 && totals.at(-1)?.pending !== false; i += 1) await settle(10);
  await settle(30);
  const avax = portfolio.element.querySelector('.wallet-portfolio-row[data-chain-id="43114"] .wallet-token-change');
  assert.equal(avax.textContent, '−2.50%', 'oracle -2.5% beats the device record (+6.67%)');
  assert.equal(avax.dataset.trend, 'down');
});
