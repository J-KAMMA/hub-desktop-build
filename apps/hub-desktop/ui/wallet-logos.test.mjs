import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync, existsSync } from 'node:fs';
import { createRequire } from 'node:module';
import { applyLogo, chainLogo, nativeLogo, tokenLogo, TOKEN_LOGO_COUNT, LOGO_FILES } from './wallet-logos.mjs';
import { createWalletPortfolio } from './wallet-portfolio.mjs';
import { createWalletNetwork, createWalletTokens } from './wallet-network.mjs';
const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');

const USDC = tokenLogo(1, '0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48');
const ETH = nativeLogo('ETH');
const AVAX = nativeLogo('AVAX');
const POL = nativeLogo('POL');

const dir = new URL('./logos/', import.meta.url);
const webps = readdirSync(dir).filter((name) => name.endsWith('.webp'));
const sources = readFileSync(new URL('SOURCES.md', dir), 'utf8');

test('every mapped logo is bundled, and every bundled file is mapped', () => {
  for (const file of LOGO_FILES) assert.ok(existsSync(new URL(file, dir)), file);
  assert.deepEqual([...webps].sort(), [...LOGO_FILES].sort());
  assert.deepEqual(readdirSync(dir).filter((n) => !n.endsWith('.webp')), ['SOURCES.md']);
});

test('bundled files are small WebP files, and the bundle stays under 8 MB', () => {
  let total = 0;
  for (const name of webps) {
    const b = readFileSync(new URL(name, dir));
    total += b.length;
    assert.equal(b.subarray(0, 4).toString('latin1'), 'RIFF', name);
    assert.equal(b.subarray(8, 12).toString('latin1'), 'WEBP', name);
    assert.ok(b.length < 20 * 1024, name + ' size');
  }
  assert.ok(total < 8 * 1024 * 1024, 'total ' + total);
});

test('SOURCES.md states the policy and has a row with an origin URL for every file', () => {
  assert.match(sources, /third-party trademarks, used only to identify the asset; not covered by the AGPL; owner decision 2026-12-08/i);
  for (const name of webps) assert.ok(sources.includes(`| ${name} | https://`), name);
});

test('coverage: every supported chain with a source, the native coins, and most listed tokens have an image', () => {
  for (const id of [1, 10, 56, 100, 137, 143, 146, 324, 999, 1329, 5000, 8453, 42161, 42220, 43114, 59144, 534352, 8217]) assert.ok(chainLogo(id), String(id));
  for (const id of [43113, 80002, 84532, 1001]) assert.equal(chainLogo(id), chainLogo({ 43113: 43114, 80002: 137, 84532: 8453, 1001: 8217 }[id]), String(id));
  for (const s of ['ETH', 'AVAX', 'POL', 'BNB', 'CELO', 'xDAI', 'MON', 'KAIA', 'HYPE', 'SOL', 'BTC']) assert.ok(nativeLogo(s), s);
  for (const id of [130, 480, 7777777, 57073]) assert.equal(chainLogo(id), null, String(id));
  assert.ok(TOKEN_LOGO_COUNT >= 1700, String(TOKEN_LOGO_COUNT));
});

test('logo constants are real, distinct files', () => {
  assert.equal(new Set([USDC, ETH, AVAX, POL]).size, 4);
  for (const f of [USDC, ETH, AVAX, POL]) assert.match(f, /^\.\/logos\/[\w-]+\.webp$/);
});

test('lookups: known chains and native coins only, unknown ones stay letters', () => {
  assert.equal(chainLogo(137), chainLogo(80002));
  assert.equal(chainLogo('1'), nativeLogo('ETH'));
  assert.equal(chainLogo(8453) !== null, true);
  assert.equal(chainLogo(999999), null);
  assert.equal(nativeLogo('POL'), chainLogo(137));
  assert.equal(nativeLogo('JPYC'), null);
  assert.equal(nativeLogo('constructor'), null);
});

test('tokenLogo: canonical addresses match in any case, everything else is null', () => {
  assert.equal(tokenLogo(1, '0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48'), USDC);
  assert.equal(tokenLogo('1', '0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48'), USDC);
  assert.equal(tokenLogo(1, '0xA0B86991C6218B36C1D19D4A2E9EB0CE3606EB48'), USDC);
  assert.ok(tokenLogo(43114, '0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e'));
  assert.ok(tokenLogo(8453, '0x4200000000000000000000000000000000000006'));
  assert.ok(tokenLogo(43114, '0xB31f66AA3C1e785363F0875A1B74E27b85FD66c7'));
  assert.ok(tokenLogo(137, '0x0d500B1d8E8eF31E21C99d1Db9A6444d3ADf1270'));
  assert.ok(tokenLogo(1, '0xdAC17F958D2ee523a2206206994597C13D831ec7'));
  // same address on a chain where it is not listed, unknown address, and symbol-like input
  assert.equal(tokenLogo(8453, '0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48'), null);
  assert.equal(tokenLogo(1, '0x00000000000000000000000000000000000000aa'), null);
  assert.equal(tokenLogo(1, 'USDC'), null);
  assert.equal(tokenLogo(1, undefined), null);
  assert.equal(tokenLogo(1, '0xE7C3D8C9a439feDe00D2600032D5dB0Be71C3c29'), null); // JPYC on Ethereum is not in the token list
  assert.equal(tokenLogo(43114, '0xE7C3D8C9a439feDe00D2600032D5dB0Be71C3c29'), null); // JPYC: no image source found
  assert.ok(TOKEN_LOGO_COUNT >= 1700);
});

test('portfolio and token list: a fake USDC at an unknown address keeps its letter', async () => {
  const { document } = new JSDOM('<body></body>').window;
  const real = '0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48';
  const fake = '0x1111111111111111111111111111111111111111';
  const chains = [{ chainId: 1, chainName: 'Ethereum', symbol: 'ETH', native: { balanceWei: '0' }, tokens: [
    { symbol: 'USDC', address: real, decimals: 6, balanceRaw: '1000000' },
    { symbol: 'USDC', address: fake, decimals: 6, balanceRaw: '2000000' },
  ] }];
  const p = createWalletPortfolio({ document, invoke: async () => ({ chains }) });
  await p.ready;
  const avatars = [...p.element.querySelectorAll('.wallet-portfolio-row')].filter((r) => r.querySelector('strong').textContent === 'USDC').map((r) => r.querySelector('.wallet-token-avatar'));
  assert.equal(avatars.length, 2);
  const srcs = avatars.map((a) => a.querySelector(':scope > img')?.getAttribute('src') ?? null);
  assert.equal(srcs.filter((s) => s === USDC).length, 1);
  assert.equal(srcs.filter((s) => s === null).length, 1);
  const status = { chainId: 1, chainName: 'Ethereum', symbol: 'ETH', tokens: [{ symbol: 'USDC', address: real, decimals: 6 }, { symbol: 'USDC', address: fake, decimals: 6 }] };
  const list = createWalletTokens({ document, invoke: async () => ({ chainId: 1, tokens: [] }), status });
  const marks = [...list.element.querySelectorAll('.wallet-token-avatar')].map((a) => a.querySelector('img')?.getAttribute('src') ?? null);
  assert.deepEqual(marks, [USDC, null]);
});

test('applyLogo overlays an img and restores the letter on error', () => {
  const { document } = new JSDOM('<body></body>').window;
  const el = document.createElement('span');
  el.textContent = 'P';
  applyLogo(el, POL);
  const img = el.querySelector('img');
  assert.equal(img.getAttribute('alt'), '');
  assert.equal(img.getAttribute('src'), POL);
  assert.ok(el.classList.contains('has-logo'));
  img.onerror();
  assert.equal(el.querySelector('img'), null);
  assert.ok(!el.classList.contains('has-logo'));
  assert.equal(el.textContent, 'P');
  const plain = document.createElement('span');
  applyLogo(plain, null);
  assert.equal(plain.querySelector('img'), null);
});

test('portfolio: native rows and badges get logos, tokens and unknown chains keep letters', async () => {
  const { document } = new JSDOM('<body></body>').window;
  const chains = [
    { chainId: 137, chainName: 'Polygon', symbol: 'POL', native: { balanceWei: '1000000000000000000' }, tokens: [{ symbol: 'JPYC', decimals: 18, balanceRaw: '5000000000000000000' }] },
    { chainId: 8453, chainName: 'Base', symbol: 'ETH', native: { balanceWei: '1000000000000000000' }, tokens: [] },
  ];
  const p = createWalletPortfolio({ document, invoke: async () => ({ chains }) });
  await p.ready;
  const rows = [...p.element.querySelectorAll('.wallet-portfolio-row')];
  const byName = (symbol, chain) => rows.find((r) => r.querySelector('strong').textContent === symbol && r.dataset.chainId === String(chain));
  const polAvatar = byName('POL', 137).querySelector('.wallet-token-avatar');
  assert.equal(polAvatar.querySelector(':scope > img').getAttribute('src'), POL);
  assert.equal(polAvatar.querySelector('.wallet-network-badge img').getAttribute('src'), POL);
  const jpyc = byName('JPYC', 137).querySelector('.wallet-token-avatar');
  assert.equal(jpyc.querySelector(':scope > img'), null);
  assert.equal(jpyc.firstChild.textContent, 'J');
  const base = byName('ETH', 8453).querySelector('.wallet-token-avatar');
  assert.equal(base.querySelector(':scope > img').getAttribute('src'), ETH);
  const badge = base.querySelector('.wallet-network-badge');
  assert.equal(badge.querySelector('img').getAttribute('src'), chainLogo(8453));
});

test('network pill and options use chain logos with letter fallback', () => {
  const { document } = new JSDOM('<body></body>').window;
  const status = {
    chainId: 137, chainName: 'Polygon', symbol: 'POL', mainnet: true, developer: false, tokens: [],
    chains: [{ chainId: 137, name: 'Polygon', symbol: 'POL', mainnet: true }, { chainId: 8453, name: 'Base', symbol: 'ETH', mainnet: true }],
  };
  const picker = createWalletNetwork({ document, invoke: async () => ({}), status, compact: true, allNetworks: false, storage: null });
  assert.equal(picker.pill.querySelector('.wallet-chain-mark img').getAttribute('src'), POL);
  const options = [...picker.list.querySelectorAll('.wallet-network-option:not(.wallet-network-option-all)')];
  assert.equal(options[0].querySelector('.wallet-chain-mark img').getAttribute('src'), POL);
  assert.equal(options[1].querySelector('.wallet-chain-mark img').getAttribute('src'), chainLogo(8453));
});
