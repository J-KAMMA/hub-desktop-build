import test from 'node:test';
import assert from 'node:assert/strict';
import { fullscreenStripText, installFullscreenStrip } from './browser-fullscreen-strip.mjs';

test('strip text is the origin and the way out, nothing page-controlled beyond a plain origin', () => {
  assert.equal(fullscreenStripText('https://example.com'), 'https://example.com  Escで戻る');
  assert.equal(fullscreenStripText(''), 'Escで戻る');
  assert.equal(fullscreenStripText('javascript:alert(1)'), 'Escで戻る');
  assert.equal(fullscreenStripText('https://a b'), 'Escで戻る');
  assert.equal(fullscreenStripText(null), 'Escで戻る');
});

test('strip appears on enter and disappears on leave', () => {
  const children = [];
  const doc = { body: { append: node => children.push(node) }, createElement: () => ({ style: {}, setAttribute() {}, remove() { children.length = 0; } }) };
  let handler;
  installFullscreenStrip({ doc, listen: (name, fn) => { assert.equal(name, 'browser-fullscreen-notice'); handler = fn; } });
  handler({ payload: 'https://example.com' });
  assert.equal(children.length, 1);
  assert.equal(children[0].textContent, 'https://example.com  Escで戻る');
  handler({ payload: 'https://other.example' });
  assert.equal(children.length, 1);
  handler({ payload: null });
  assert.equal(children.length, 0);
});
