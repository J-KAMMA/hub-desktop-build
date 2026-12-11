import test from 'node:test';
import assert from 'node:assert/strict';
import { JSDOM } from 'jsdom';
import { createPeerPosts, fillWhenOriginFails, normalizePeerItems, PEER_SLOW_MS } from './peer-posts.mjs';

const CID = 'b' + 'a'.repeat(60);
const DID = 'did:key:zDn' + 'a'.repeat(44);
const item = (extra = {}) => ({ cid: CID, post: 'p-1', author: DID, issuedAt: '2026-12-03T00:00:00.000Z', title: 't', body: 'hello', attachments: [], viaPeers: true, ...extra });
const answer = (items, enabled = true) => ({ enabled, items });

test('anonymous mode: a peer post with image attachments issues no image request of any kind', async () => {
  const { readFileSync } = await import('node:fs');
  const document = new JSDOM('<main></main>').window.document;
  const calls = [];
  const { card } = createPeerPosts({ invoke: async (...args) => { calls.push(args); return null; }, document });
  const attachments = [{ type: 'image', id: 'img-1' }, { type: 'image', id: 'img-2' }];
  const node = card(normalizePeerItems(answer([item({ attachments })]))[0]);
  assert.equal(node.querySelector('img, video, audio, source, iframe, a, [src], [href], [style]'), null, 'no node that could load anything');
  assert.deepEqual(calls, [], 'rendering a card calls nothing');
  const source = readFileSync(new URL('./peer-posts.mjs', import.meta.url), 'utf8');
  assert.doesNotMatch(source, /\bfetch\s*\(|new Image|XMLHttpRequest|\.src\s*=|setAttribute\(\s*['"](src|href)/u, 'the module has no way to load an image');
});

test('only well-formed, enabled answers become items; everything else is dropped quietly', () => {
  assert.equal(normalizePeerItems(answer([item()], false)).length, 0);
  assert.equal(normalizePeerItems(null).length, 0);
  const out = normalizePeerItems(answer([item(), item({ cid: 'nope' }), item({ author: 'did:web:x' }), item({ issuedAt: 'never' }), null, 'x']));
  assert.equal(out.length, 1);
  assert.equal(out[0].viaPeers, true);
});

test('a card shows text only (never markup) and says it came from peers with a verified signature', () => {
  const document = new JSDOM('<main></main>').window.document;
  const { card } = createPeerPosts({ invoke: async () => null, document });
  const node = card(normalizePeerItems(answer([item({ body: '<img src=x onerror=alert(1)>', title: '<b>t</b>' })]))[0]);
  assert.equal(node.querySelector('img'), null);
  assert.equal(node.querySelector('b'), null);
  assert.match(node.textContent, /<img src=x onerror=alert\(1\)>/);
  assert.match(node.querySelector('.peer-post-origin').textContent, /仲間の端末から受け取り（署名を確認済み）/);
  assert.equal(node.dataset.viaPeers, 'true');
});

test('load asks Rust for the peer feed, with sync only when told to, and survives a failing command', async () => {
  const document = new JSDOM('').window.document;
  const calls = [];
  const posts = createPeerPosts({ invoke: async (name, args) => { calls.push([name, args]); return answer([item()]); }, document });
  assert.equal((await posts.load()).length, 1);
  await posts.load({ sync: true });
  assert.deepEqual(calls, [['object_posts_peer_feed', { sync: false }], ['object_posts_peer_feed', { sync: true }]]);
  assert.deepEqual(await createPeerPosts({ invoke: async () => { throw Error('x'); }, document }).load(), []);
});

function harness(primary, items = [item()]) {
  const timers = []; const shown = []; let loads = 0;
  const fake = { set: (f, ms) => { timers.push({ f, ms, live: true }); return timers.length - 1; }, clear: (t) => { timers[t].live = false; } };
  const run = fillWhenOriginFails({ primary, load: async ({ sync }) => { assert.equal(sync, true); loads++; return items; }, show: (i, why) => shown.push([i.length, why]), slowMs: PEER_SLOW_MS, timers: fake });
  return { run, timers, shown, loads: () => loads };
}
const tick = async () => { for (let i = 0; i < 5; i++) await new Promise((r) => setImmediate(r)); };

test('when the origin fails, peers fill the timeline once and the failure still surfaces', async () => {
  const h = harness(Promise.reject(Error('hub down')));
  await assert.rejects(h.run, /hub down/);
  assert.deepEqual(h.shown, [[1, 'failed']]);
  assert.equal(h.loads(), 1);
});

test('when the origin is slow, peers fill after the delay; a later failure does not fill twice', async () => {
  let fail;
  const h = harness(new Promise((_, bad) => { fail = bad; }));
  assert.equal(h.timers[0].ms, PEER_SLOW_MS);
  h.timers[0].f(); await tick();
  assert.deepEqual(h.shown, [[1, 'slow']]);
  fail(Error('late'));
  await assert.rejects(h.run, /late/);
  assert.equal(h.loads(), 1);
});

test('when the origin answers in time, peers are never asked', async () => {
  const h = harness(Promise.resolve('ok'));
  assert.equal(await h.run, 'ok');
  assert.equal(h.timers[0].live, false);
  h.timers[0].f(); await tick();
  assert.equal(h.loads(), 0);
  assert.deepEqual(h.shown, []);
});

test('nothing is shown when there is nothing from peers (setting off, no peers, or the view changed)', async () => {
  const h = harness(Promise.reject(Error('x')), []);
  await assert.rejects(h.run);
  assert.deepEqual(h.shown, []);
});
