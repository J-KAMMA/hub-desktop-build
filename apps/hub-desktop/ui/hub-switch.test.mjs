// 上の帯の「接続するHub」ボタン（2026-12-07）。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { createHubSwitch, hubSwitchLabel, hubSwitchRows } from './hub-switch.mjs';

const BASE = 'https://hub.jkamma.com', A = 'https://a.example', B = 'https://b.example';

test('label shows the selected Hub, or the main Hub with +N when all are shown', () => {
  assert.deepEqual(hubSwitchLabel({ base: BASE, sources: [], selected: 'all' }), { text: 'hub.jkamma.com', extra: 0 });
  assert.deepEqual(hubSwitchLabel({ base: BASE, sources: [A, B], selected: 'all' }), { text: 'hub.jkamma.com', extra: 2 });
  assert.deepEqual(hubSwitchLabel({ base: BASE, sources: [A], selected: A }), { text: 'a.example', extra: 0 });
});

test('rows: "all" only when other Hubs exist, the main Hub first, the current one checked', () => {
  assert.deepEqual(hubSwitchRows({ base: BASE, sources: [], selected: 'all' }).map((r) => [r.value, r.current]), [[BASE, true]]);
  assert.deepEqual(hubSwitchRows({ base: BASE, sources: [A], selected: A }).map((r) => [r.value, r.current]), [['all', false], [BASE, false], [A, true]]);
});

test('picking a row filters the feed through the network; the last row opens Hub management', () => {
  const dom = new JSDOM('<!doctype html><body></body>');
  const { document } = dom.window;
  let state = { base: BASE, sources: [A], selected: 'all' }, listener = null, managed = 0, picked = null;
  const network = {
    hubs: () => state,
    selectFeedHub: (value) => { state = { ...state, selected: value }; listener?.(); return true; },
    onHubs: (fn) => { listener = fn; return () => { listener = null; }; },
    manage: () => { managed++; },
  };
  const sw = createHubSwitch({ document, network, onPicked: (v) => { picked = v; } });
  document.body.append(sw.element);
  assert.equal(sw.button.querySelector('.hub-switch-name').textContent, 'hub.jkamma.com');
  assert.equal(sw.button.querySelector('.hub-switch-count').textContent, '+1');
  sw.button.click();
  const items = [...document.querySelectorAll('.hub-switch-item')];
  assert.deepEqual(items.map((i) => i.textContent), ['すべてのHub', 'hub.jkamma.com', 'a.example', 'Hubを追加']);
  items[2].click();
  assert.equal(picked, A);
  assert.equal(sw.button.querySelector('.hub-switch-name').textContent, 'a.example');
  assert.equal(document.querySelector('.hub-switch-menu'), null, 'menu closes after a pick');
  sw.button.click();
  document.querySelector('.hub-switch-add').click();
  assert.equal(managed, 1);
});

test('P2P is an entry in the Hub menu (keyboard-operable, own icon, aria-label) and no longer a market sidebar row', () => {
  const dom = new JSDOM('<!doctype html><body></body>');
  const { document } = dom.window;
  const state = { base: BASE, sources: [A], selected: 'all' };
  let opened = 0, active = false;
  const network = { hubs: () => state, selectFeedHub: () => true, onHubs: () => () => {}, manage() {} };
  const sw = createHubSwitch({ document, network, onP2p: () => { opened++; }, p2pActive: () => active });
  document.body.append(sw.element);
  sw.button.click();
  const items = [...document.querySelectorAll('.hub-switch-item')];
  assert.deepEqual(items.map((i) => i.textContent), ['すべてのHub', 'hub.jkamma.com', 'a.example', 'P2P', 'Hubを追加'], 'all first, each Hub, then P2P');
  const p2p = document.querySelector('.hub-switch-p2p');
  assert.equal(p2p.tagName, 'BUTTON');
  assert.equal(p2p.getAttribute('aria-label'), 'P2P（端末どうしの直接取引）');
  assert.ok(p2p.querySelector('svg'));
  assert.notEqual(p2p.querySelector('svg').innerHTML, sw.button.querySelector('svg').innerHTML, 'a different icon from the Hub mark');
  p2p.click();
  assert.equal(opened, 1);
  assert.equal(document.querySelector('.hub-switch-menu'), null);
  active = true;
  sw.button.click();
  assert.equal(document.querySelector('.hub-switch-p2p').getAttribute('aria-checked'), 'true');
  const app = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  assert.doesNotMatch(app, /marketTreeModel\(\{[^}]*p2p: true/);
  const bare = createHubSwitch({ document, network });
  document.body.append(bare.element);
  bare.close(); sw.close();
  bare.button.click();
  assert.equal(document.querySelector('.hub-switch-p2p'), null, 'no P2P row unless the app wires it');
});

test('the toolbar holds the Hub switch; language stays in settings > appearance', () => {
  const html = readFileSync(new URL('./index.html', import.meta.url), 'utf8');
  const app = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  assert.ok(html.includes('id="toolbar-hub"') && !html.includes('toolbar-language'));
  assert.ok(app.includes('createHubSwitch({ document, network: hubNetwork'));
  assert.ok(app.includes('settingsPanels.appearance.element.prepend(createLanguageRow('));
});
