import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFileSync } from 'node:fs';
import { mountSwapView } from './swap-view.mjs';
const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');

const ADDRESS = '0x1111111111111111111111111111111111111111';

test('without a device wallet the view says so and builds nothing', async () => {
  const { document } = new JSDOM('<body><div id="r"></div></body>').window;
  const root = document.querySelector('#r');
  await mountSwapView({ document, root, invoke: async () => ({ address: null }) });
  assert.match(root.textContent, /ウォレットを作ると使えます/);
  assert.equal(root.querySelector('.rail-swap-sheet'), null);
});

test('the view mounts the swap sheet once and keeps it on reopen, and rebuilds when the wallet network changes', async () => {
  const { document } = new JSDOM('<body><section class="view" id="v"><div id="r"></div></section></body>', { url: 'http://tauri.localhost/' }).window;
  const root = document.querySelector('#r');
  let chainId = 8453;
  const invoke = async (name) => (name === 'wallet_status' ? { address: ADDRESS, chainId } : null);
  await mountSwapView({ document, root, invoke });
  const first = root.querySelector('.rail-swap-sheet.swap-view-sheet');
  assert.ok(first);
  assert.equal(document.querySelector('#v').style.maxWidth, '1160px', 'the swap panel widens past the 600px default');
  await mountSwapView({ document, root, invoke });
  assert.equal(root.querySelector('.rail-swap-sheet'), first, 'reopening keeps the same sheet');
  chainId = 42161;
  await mountSwapView({ document, root, invoke });
  assert.notEqual(root.querySelector('.rail-swap-sheet'), first);
});

test('swap has a left-rail button again (12/05), and the wallet main row gets no swap button', () => {
  const html = readFileSync(new URL('./index.html', import.meta.url), 'utf8');
  // 2026-12-05: 交換はウォレットの右列の一枚。左の列の記号は無く、内部の名前 swap は隠れた登録簿に残る。
  assert.match(html, /<nav id="primary-nav"[\s\S]*?data-view="swap"/);
  assert.match(html.match(/<nav class="icon-rail"[\s\S]*?<\/nav>/)[0], /data-view="swap"/); // 12/05 左の列に戻した
  assert.match(html, /<section class="view" data-feature="dex" id="view-swap" data-view-panel="swap" aria-label="交換・ブリッジ">/);
  const wallet = readFileSync(new URL('./rail-wallet.mjs', import.meta.url), 'utf8');
  assert.doesNotMatch(wallet, /swap-view/);
});
