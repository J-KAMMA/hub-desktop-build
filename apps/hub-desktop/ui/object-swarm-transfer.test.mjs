import test from 'node:test';
import assert from 'node:assert/strict';
import { ObjectSwarmProtocol, OBJECT_LABEL, MESSAGE_MAX, MAX_DOCS, SYNCS_PER_LINK } from './object-swarm-transfer.mjs';

const swarm = 'c'.repeat(64);
const flush = async () => { for (let i = 0; i < 10; i++) await new Promise((r) => setImmediate(r)); };

function pair({ serveB, timeout = 50 } = {}) {
  const make = () => ({ sent: [], closed: false, send(d) { this.sent.push(d); }, close() { this.closed = true; } });
  const ca = make(), cb = make();
  const a = new ObjectSwarmProtocol({ channel: ca, swarm, timeout });
  const b = new ObjectSwarmProtocol({ channel: cb, swarm, serve: serveB, timeout });
  const pump = () => { for (const d of ca.sent.splice(0)) b.onMessage(d); for (const d of cb.sent.splice(0)) a.onMessage(d); };
  return { a, b, ca, cb, pump };
}

test('the label is hub-object-v1', () => assert.equal(OBJECT_LABEL, 'hub-object-v1'));

test('hello with the same swarm makes both sides ready; a different swarm closes', () => {
  const { a, b, ca, pump } = pair();
  let ready = 0; a.onReady = () => ready++; b.onReady = () => ready++;
  pump();
  assert.equal(ready, 2);
  const stray = new ObjectSwarmProtocol({ channel: { send() {}, close() { this.closed = true; } }, swarm });
  stray.onMessage(JSON.stringify({ t: 'hello', v: 1, swarm: 'd'.repeat(64) }));
  assert.equal(stray.closed, true);
  assert.equal(ca.closed, false);
});

test('a sync returns the served posts and tombstones, one JSON message each, then end', async () => {
  const served = { posts: [{ type: 'hub.post.signed', n: 1 }, { type: 'hub.post.signed', n: 2 }], tombs: [{ type: 'hub.post.signed.tombstone' }] };
  const { a, cb, pump } = pair({ serveB: async () => served });
  pump();
  const got = a.request();
  pump(); await flush(); pump();
  assert.deepEqual(await got, served);
  assert.ok(cb.sent.length === 0, 'everything was delivered');
});

test('serve failures come back as missing / rate / busy; anything else is missing', async () => {
  for (const [thrown, expected] of [['missing', 'missing'], ['rate', 'rate'], ['weird', 'missing']]) {
    const { a, pump } = pair({ serveB: async () => { throw thrown; } });
    pump();
    const got = a.request();
    pump(); await flush(); pump();
    await assert.rejects(got, new RegExp(expected));
  }
});

test('a link serves at most two syncs, and a second one while serving is busy', async () => {
  const { a, b, pump } = pair({ serveB: async () => ({ posts: [], tombs: [] }) });
  pump();
  for (let i = 0; i < SYNCS_PER_LINK; i++) { const p = a.request(); pump(); await flush(); pump(); await p; }
  const third = assert.rejects(a.request(), /rate/);
  pump(); await flush(); pump();
  await third;
  assert.equal(b.closed, false);
});

test('only text frames are accepted: binary, oversize, non-JSON and unknown types close the link', () => {
  for (const bad of [new ArrayBuffer(4), 'x'.repeat(MESSAGE_MAX + 1), 'not json', JSON.stringify({ t: 'sync' }) && '[1]', JSON.stringify({ t: 'bogus' })]) {
    const { a, pump } = pair();
    pump();
    a.onMessage(bad);
    assert.equal(a.closed, true, String(bad).slice(0, 20));
  }
});

test('an unsolicited, wrongly numbered, malformed or miscounted answer closes the link', async () => {
  const { a, pump } = pair();
  pump();
  a.onMessage(JSON.stringify({ t: 'doc', rid: 0, k: 'post', doc: {} }));
  assert.equal(a.closed, true, 'doc without a request');
  for (const msg of [{ t: 'doc', rid: 9, k: 'post', doc: {} }, { t: 'doc', rid: 0, k: 'other', doc: {} }, { t: 'doc', rid: 0, k: 'post', doc: [1] }, { t: 'end', rid: 0, n: 5 }]) {
    const { a: x, pump: p2 } = pair();
    p2();
    const waiting = x.request().catch(() => {});
    x.onMessage(JSON.stringify(msg));
    assert.equal(x.closed, true, JSON.stringify(msg));
    await waiting;
  }
});

test('more than the allowed number of documents closes the link', async () => {
  const { a, pump } = pair();
  pump();
  const waiting = a.request().catch(() => {});
  for (let i = 0; i <= MAX_DOCS; i++) a.onMessage(JSON.stringify({ t: 'doc', rid: 0, k: 'post', doc: { i } }));
  assert.equal(a.closed, true);
  await waiting;
});

test('a document too big for one message is not sent', async () => {
  const big = { type: 'hub.post.signed', body: 'x'.repeat(MESSAGE_MAX) };
  const { a, pump } = pair({ serveB: async () => ({ posts: [big, { ok: 1 }], tombs: [] }) });
  pump();
  const got = a.request(); pump(); await flush(); pump();
  assert.deepEqual((await got).posts, [{ ok: 1 }]);
});

test('a request that gets no answer times out', async () => {
  const { a, pump } = pair({ timeout: 20 });
  pump();
  await assert.rejects(a.request(), /timeout/);
});

test('the module carries no bytes of media: it only moves JSON documents', async () => {
  const source = (await import('node:fs')).readFileSync(new URL('./object-swarm-transfer.mjs', import.meta.url), 'utf8');
  assert.ok(!/ArrayBuffer|Uint8Array|Blob/.test(source.replace(/^\/\/.*$/gm, '')));
});
