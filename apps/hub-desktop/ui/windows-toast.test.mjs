import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  createToastGate, pollToastCounts, readToastEnabled, writeToastEnabled, toastTargetView,
  TOAST_MERGE_MS, TOAST_STORAGE_KEY,
} from './windows-toast.mjs';

const flush = () => new Promise((resolve) => setImmediate(resolve));

function rig({ enabled = true, active = false } = {}) {
  const s = { t: 1_000_000, enabled, active, shown: [] };
  const gate = createToastGate({
    now: () => s.t, isEnabled: () => s.enabled, isWindowActive: () => s.active,
    show: (kind, count) => { s.shown.push([kind, count]); },
  });
  return { s, gate };
}

test('the first value is a baseline and never a toast, even when large', async () => {
  const { s, gate } = rig();
  assert.equal(gate.observe('notifications', 12), false);
  assert.equal(gate.observe('messages', 4), false);
  await flush();
  assert.deepEqual(s.shown, []);
});

test('an increase while the window is not in front shows one toast with the total', async () => {
  const { s, gate } = rig();
  gate.observe('notifications', 2);
  assert.equal(gate.observe('notifications', 5), true);
  await flush();
  assert.deepEqual(s.shown, [['notifications', 5]]);
});

test('no increase (same or lower) shows nothing and lowers the baseline', async () => {
  const { s, gate } = rig();
  gate.observe('messages', 3);
  assert.equal(gate.observe('messages', 3), false);
  assert.equal(gate.observe('messages', 1), false);
  s.t += TOAST_MERGE_MS + 1;
  assert.equal(gate.observe('messages', 2), true);   // 1 -> 2 is an increase over the lowered baseline
  await flush();
  assert.deepEqual(s.shown, [['messages', 2]]);
});

test('a focused window swallows the increase and takes it as seen', async () => {
  const { s, gate } = rig({ active: true });
  gate.observe('notifications', 1);
  assert.equal(gate.observe('notifications', 4), false);
  s.active = false;
  assert.equal(gate.observe('notifications', 4), false);   // already seen while focused
  assert.equal(gate.observe('notifications', 5), true);
  await flush();
  assert.deepEqual(s.shown, [['notifications', 5]]);
});

test('reset (start, account switch) makes the next value a baseline again', async () => {
  const { s, gate } = rig();
  gate.observe('notifications', 1);
  gate.reset();
  assert.equal(gate.observe('notifications', 9), false);
  await flush();
  assert.deepEqual(s.shown, []);
  assert.equal(gate.observe('notifications', 10), true);
});

test('a burst is merged: one toast per kind per 30 s, then the latest total', async () => {
  const { s, gate } = rig();
  gate.observe('notifications', 0);
  assert.equal(gate.observe('notifications', 1), true);
  s.t += 10_000;
  assert.equal(gate.observe('notifications', 2), false);
  s.t += 10_000;
  assert.equal(gate.observe('notifications', 6), false);
  s.t += 10_001;   // 30.001 s after the toast
  assert.equal(gate.observe('notifications', 6), true);   // the suppressed rise is not lost
  await flush();
  assert.deepEqual(s.shown, [['notifications', 1], ['notifications', 6]]);
});

test('the 30 s window is per kind', async () => {
  const { s, gate } = rig();
  gate.observe('notifications', 0); gate.observe('messages', 0);
  assert.equal(gate.observe('notifications', 1), true);
  assert.equal(gate.observe('messages', 1), true);
  await flush();
  assert.deepEqual(s.shown, [['notifications', 1], ['messages', 1]]);
});

test('with the setting off nothing is shown, and turning it on later does not replay the past', async () => {
  const { s, gate } = rig({ enabled: false });
  gate.observe('messages', 0);
  assert.equal(gate.observe('messages', 3), false);
  s.enabled = true;
  assert.equal(gate.observe('messages', 3), false);
  assert.equal(gate.observe('messages', 4), true);
  await flush();
  assert.deepEqual(s.shown, [['messages', 4]]);
});

test('unknown kinds and bad counts are ignored', async () => {
  const { s, gate } = rig();
  for (const bad of [NaN, -1, '3', null, undefined, Infinity]) assert.equal(gate.observe('notifications', bad), false);
  assert.equal(gate.observe('profile', 5), false);
  assert.equal(gate.observe('profile', 6), false);
  await flush();
  assert.deepEqual(s.shown, []);
});

test('only a kind and an integer count ever reach the toast, never names or text', async () => {
  const { s, gate } = rig();
  const summary = (n) => ({
    unreadNotifications: n, unreadMessages: n,
    profile: { id: 'p-secret', handle: 'alice', displayName: 'Alice Example' },
    latestMessage: { from: 'Bob', text: 'secret dm body' }, latestPost: 'private post text',
  });
  const polled = [];
  for (const n of [0, 2]) {
    polled.push(await pollToastCounts({ gate, load: async () => summary(n) }));
    s.t += TOAST_MERGE_MS + 1;
  }
  await flush();
  assert.deepEqual(polled, [true, true]);
  assert.equal(s.shown.length, 2);
  for (const args of s.shown) {
    assert.equal(args.length, 2);
    assert.ok(['notifications', 'messages'].includes(args[0]));
    assert.ok(Number.isInteger(args[1]));
    assert.ok(!JSON.stringify(args).match(/alice|Bob|secret|p-secret/i));
  }
});

test('a failed read, or an account that changed mid-read, observes nothing', async () => {
  const { s, gate } = rig();
  await pollToastCounts({ gate, load: async () => ({ unreadNotifications: 0, unreadMessages: 0 }) });
  assert.equal(await pollToastCounts({ gate, load: async () => { throw new Error('offline'); } }), false);
  assert.equal(await pollToastCounts({ gate, load: async () => ({ unreadNotifications: 9, unreadMessages: 9 }), isCurrent: () => false }), false);
  assert.equal(await pollToastCounts({ gate, load: async () => null }), false);
  await flush();
  assert.deepEqual(s.shown, []);
  assert.equal(await pollToastCounts({ gate, load: async () => ({ unreadNotifications: 1, unreadMessages: 0 }) }), true);
  await flush();
  assert.deepEqual(s.shown, [['notifications', 1]]);
});

test('a failing show never breaks the poll', async () => {
  const gate = createToastGate({ isWindowActive: () => false, show: async () => { throw new Error('native_unavailable'); } });
  gate.observe('messages', 0);
  assert.equal(gate.observe('messages', 1), true);
  await flush();
});

test('the setting defaults to on and is stored under a hub. key', () => {
  const store = new Map();
  const storage = { getItem: (k) => (store.has(k) ? store.get(k) : null), setItem: (k, v) => store.set(k, v) };
  assert.ok(TOAST_STORAGE_KEY.startsWith('hub.'));
  assert.equal(readToastEnabled(storage), true);
  writeToastEnabled(storage, false);
  assert.equal(readToastEnabled(storage), false);
  writeToastEnabled(storage, true);
  assert.equal(readToastEnabled(storage), true);
  assert.equal(readToastEnabled({ getItem() { throw new Error('blocked'); } }), true);
});

test('a click target is only one of the two kind tags', () => {
  assert.equal(toastTargetView('notifications'), 'notifications');
  assert.equal(toastTargetView('messages'), 'messages');
  for (const bad of [undefined, null, '', 'home', 'ai', 'messages?x=1', { view: 'messages' }]) assert.equal(toastTargetView(bad), null);
});

test('app.js wires the row, the toast command and the click event', () => {
  const app = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  assert.match(app, /label: "Windows の通知"/);
  assert.match(app, /invoke\("windows_toast_show", \{ kind, count \}\)/);
  assert.match(app, /listen\("hub-toast-activated"/);
  const row = app.slice(app.indexOf('label: "Windows の通知"') - 120, app.indexOf('label: "Windows の通知"') + 220);
  assert.ok(!/desc:/.test(row), 'the row has no explanatory copy');
  assert.ok(!/#[0-9a-fA-F]{3,8}\b|rgb\(/.test(readFileSync(new URL('./windows-toast.mjs', import.meta.url), 'utf8')), 'no raw colours');
});
