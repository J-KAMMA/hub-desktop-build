import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { createRelay, renderRelay, RELAY_QUOTAS } from './dm-relay.mjs';
import { createGroupDm } from './dm-groups.mjs';

const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const flush = () => new Promise((r) => setTimeout(r, 0));

function relayKit(overrides = {}) {
  const calls = [];
  const state = { quotaBytes: 0, ttlMs: 7 * 86400000, usedBytes: 0 };
  const invoke = async (command, args) => {
    calls.push([command, args]);
    if (overrides[command]) return overrides[command](args, state);
    if (command === 'dm_relay_get') return { ...state };
    if (command === 'dm_relay_set') { state.quotaBytes = args.quotaBytes; state.ttlMs = args.ttlMs; return { quotaBytes: state.quotaBytes, ttlMs: state.ttlMs }; }
    throw new Error('unexpected ' + command);
  };
  return { calls, state, invoke };
}

test('relay: off by default, set sends camelCase numbers, a bad value sends nothing', async () => {
  const k = relayKit();
  const r = createRelay({ invoke: k.invoke });
  await r.load();
  assert.equal(r.snapshot().quotaBytes, 0);
  assert.equal(await r.set(-1), false);
  assert.equal(await r.set(Number.NaN), false);
  assert.equal(k.calls.filter((c) => c[0] === 'dm_relay_set').length, 0);
  assert.equal(await r.set(RELAY_QUOTAS[2]), true);
  assert.deepEqual(k.calls.find((c) => c[0] === 'dm_relay_set'), ['dm_relay_set', { quotaBytes: RELAY_QUOTAS[2], ttlMs: 7 * 86400000 }]);
  assert.equal(r.snapshot().quotaBytes, RELAY_QUOTAS[2]);
});

test('relay: turning it off clears the used figure; a Rust refusal stays as a coded error', async () => {
  const k = relayKit({ dm_relay_get: async () => ({ quotaBytes: RELAY_QUOTAS[1], ttlMs: 86400000, usedBytes: 1000 }) });
  const r = createRelay({ invoke: k.invoke });
  await r.load();
  assert.equal(r.snapshot().usedBytes, 1000);
  await r.set(0);
  assert.equal(r.snapshot().usedBytes, 0);
  const bad = createRelay({ invoke: relayKit({ dm_relay_set: async () => { throw 'relay_off'; } }).invoke });
  assert.equal(await bad.set(RELAY_QUOTAS[1]), false);
  assert.equal(bad.snapshot().error, 'relay_off');
});

test('relay view: radios only; the day choice and usage bar appear only when on', async (t) => {
  const w = new JSDOM('<!doctype html><body></body>').window; t.after(() => w.close());
  const picks = [];
  const off = renderRelay(w.document, { quotaBytes: 0, ttlMs: 86400000, usedBytes: 0, error: null }, { onQuota: (v) => picks.push(['q', v]), onTtl: (v) => picks.push(['t', v]) });
  assert.equal(off.querySelectorAll('[data-relay="quota"] input').length, 4);
  assert.equal(off.querySelector('[data-relay="ttl"]'), null);
  assert.equal(off.querySelector('input[value="0"]').checked, true);
  const on = renderRelay(w.document, { quotaBytes: RELAY_QUOTAS[2], ttlMs: 7 * 86400000, usedBytes: 100, error: null }, { onQuota: (v) => picks.push(['q', v]), onTtl: (v) => picks.push(['t', v]) });
  assert.equal(on.querySelectorAll('[data-relay="ttl"] input').length, 3);
  assert.ok(on.querySelector('progress'));
  on.querySelector('[data-relay="ttl"] input[value="2592000000"]').dispatchEvent(new w.Event('change'));
  assert.deepEqual(picks, [['t', 2592000000]]);
});

test('group: file send asks the picker and sends nothing when cancelled; sticker send names the group', async () => {
  const calls = [];
  let path = null;
  const invoke = async (command, args) => {
    calls.push([command, args]);
    if (command === 'dm_group_list') return [{ gref: 'group-001', kind: 'group', name: 'x', admin: true }];
    if (command === 'dm_group_thread') return [];
    if (command === 'dm_group_members') return [];
    return {};
  };
  const g = createGroupDm({ invoke, pickFile: async () => path });
  await g.load();
  assert.equal(await g.sendFile(), false, 'no group is open');
  await g.select('group-001');
  assert.equal(await g.sendFile(), false, 'picker cancelled');
  assert.equal(calls.filter((c) => c[0] === 'dm_group_file_send').length, 0);
  path = 'C:\a\b.txt';
  assert.equal(await g.sendFile(), true);
  assert.deepEqual(calls.find((c) => c[0] === 'dm_group_file_send'), ['dm_group_file_send', { gref: 'group-001', path }]);
  assert.equal(await g.sendSticker('p', 's'), true);
  assert.deepEqual(calls.find((c) => c[0] === 'dm_group_sticker_send'), ['dm_group_sticker_send', { gref: 'group-001', pack: 'p', sticker: 's' }]);
  await flush();
});
