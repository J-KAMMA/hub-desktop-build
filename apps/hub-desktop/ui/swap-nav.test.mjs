// Pressing 交換 again while already on the swap screen must rebuild it: a first mount whose
// wallet answer never came left the screen empty, and the same-view shortcut never retried.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const app = readFileSync(new URL('./app.js', import.meta.url), 'utf8');

test('the same-view shortcut remounts the swap screen', () => {
  const start = app.indexOf('async function navigateFrom(');
  const shortcut = app.slice(start, app.indexOf('return;', app.indexOf('if (view === currentView', start)));
  assert.match(shortcut, /if \(view === "swap"\) mountSwapScreen\(\);/);
});

test('normal navigation mounts through the same helper', () => {
  assert.match(app, /function mountSwapScreen\(\) \{\s*if \(!buildFeatures\.dex\) return;\s*void import\("\.\/swap-view\.mjs"\)/);
  assert.equal(app.match(/mountSwapView\(\{/g).length, 1);
  assert.match(app, /if \(view === "swap"\) mountSwapScreen\(\);\s*\n\s*if \(view === "compute"\)/);
});
