import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { ALL_NETWORKS_KEY } from './wallet-portfolio.mjs';
import { createRailWallet } from './rail-wallet.mjs';
const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');

// 2026-12-10 UI audit, finding 4: the right-panel wallet showed a total and a holding next to "まだ残高がありません", with 送る disabled.
const ADDRESS = '0x1111111111111111111111111111111111111111';
const JPYC = '0x2222222222222222222222222222222222222222';
const chains = [
  { chainId: 43114, chainName: 'Avalanche C-Chain', symbol: 'AVAX', mainnet: true, native: { balanceWei: '8853000000000000' }, tokens: [] },
  { chainId: 1, chainName: 'Ethereum', symbol: 'ETH', mainnet: true, native: { balanceWei: '0' }, tokens: [] },
];
const status = {
  address: ADDRESS, chainId: 1, chainName: 'Ethereum', symbol: 'ETH', mainnet: true, developer: false,
  chains: chains.map(({ chainId, chainName, symbol, mainnet }) => ({ chainId, name: chainName, symbol, mainnet })),
  tokens: [{ symbol: 'JPYC', address: JPYC, decimals: 18 }],
};
const memoryStorage = () => { const map = new Map(); return { getItem: (key) => map.get(key) ?? null, setItem: (key, value) => map.set(key, String(value)), removeItem: (key) => map.delete(key), map }; };
const noPrice = async () => async () => null;
const settle = (ms = 30) => new Promise((resolve) => setTimeout(resolve, ms));

function build({ all, tokenRaw = '0', portfolio = chains, slowPortfolio = false }) {
  const dom = new JSDOM('<body></body>', { pretendToBeVisual: true });
  const { document } = dom.window;
  const storage = memoryStorage();
  if (all) storage.setItem(ALL_NETWORKS_KEY, '1');
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const invoke = async (name) => {
    if (name === 'wallet_status') return status;
    if (name === 'wallet_balance') return { chainId: 1, balanceWei: '0' };
    if (name === 'wallet_token_balances') return { chainId: 1, tokens: [{ address: JPYC, balanceRaw: tokenRaw }] };
    if (name === 'wallet_portfolio') { if (slowPortfolio) await gate; return { chains: portfolio }; }
    if (name === 'hub_client') return { activity: [] };
    throw new Error(`unexpected:${name}`);
  };
  const wallet = createRailWallet({ document, invoke, storage, loadPrice: noPrice, describeError: String });
  document.body.append(wallet.element);
  return { dom, document, wallet, release };
}
const parts = (root) => ({
  state: root.querySelector('.wallet-balance-state'),
  send: root.querySelector('.rail-wallet-send'),
});

test('funds on another network: no empty-state line, Send enabled, and it points at the token list instead of opening a zero-balance sheet', async (t) => {
  const f = build({ all: true });
  t.after(() => f.dom.window.close());
  await f.wallet.ready; await settle();
  const { state, send } = parts(f.wallet.element);
  assert.equal(state.hidden, true, 'a holding is on screen, so the empty line stays away');
  assert.doesNotMatch(state.textContent, /まだ残高がありません/);
  assert.equal(send.disabled, false);
  send.click();
  assert.equal(f.wallet.element.querySelector('.rail-wallet-send-sheet').hidden, true, 'no send sheet for the empty selected network (nothing is signed or prepared)');
  assert.equal(f.wallet.element.querySelector('#rail-wallet-tab-tokens').getAttribute('aria-selected'), 'true');
});

test('while the all-networks list is still loading the empty line is not shown', async (t) => {
  const f = build({ all: true, slowPortfolio: true });
  t.after(() => f.dom.window.close());
  await settle();
  const { state, send } = parts(f.wallet.element);
  assert.doesNotMatch(state.textContent, /まだ残高がありません/, 'loading is not empty');
  assert.equal(send.disabled, true);
  f.release();
  await settle(60);
  assert.equal(state.hidden, true);
  assert.equal(send.disabled, false);
});

test('a token balance on the selected network also keeps the empty line away; Send stays disabled with its reason in the title', async (t) => {
  const f = build({ all: false, tokenRaw: '12000000000000000000' });
  t.after(() => f.dom.window.close());
  await f.wallet.ready; await settle();
  const { state, send } = parts(f.wallet.element);
  assert.equal(state.hidden, true);
  assert.equal(send.disabled, true, 'a native send needs native funds; nothing else is enabled');
  assert.match(send.title, /残高がないため送れません/);
});

test('with every balance zero the empty line appears and Send stays disabled', async (t) => {
  for (const all of [false, true]) {
    const f = build({ all, tokenRaw: '0', portfolio: [{ ...chains[0], native: { balanceWei: '0' } }, chains[1]] });
    t.after(() => f.dom.window.close());
    await f.wallet.ready; await settle();
    const { state, send } = parts(f.wallet.element);
    assert.equal(state.hidden, false, `all=${all}`);
    assert.match(state.textContent, /まだ残高がありません/);
    assert.equal(send.disabled, true);
  }
});
