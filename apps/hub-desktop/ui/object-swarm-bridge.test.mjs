import test from 'node:test';
import assert from 'node:assert/strict';
import { startObjectSwarmBridge, LINK_LIFETIME, LINK_IDLE } from './object-swarm-bridge.mjs';
import { OBJECT_LABEL } from './object-swarm-transfer.mjs';

const PRINT = Array.from({ length: 32 }, (_, i) => i.toString(16).padStart(2, '0')).join(':').toUpperCase();
const OTHER = PRINT.replace(/^00/, 'ff');
const sdp = (extra = '', print = PRINT) => `v=0\r\na=fingerprint:sha-256 ${print}\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n${extra}`;
const conn = (n) => String(n).padStart(32, '0');
const swarm = 'a'.repeat(64);
const TURN = [{ urls: ['turn:t.example:3478'], username: 'u', credential: 'c' }];
const flush = async () => { for (let i = 0; i < 10; i++) await new Promise((r) => setImmediate(r)); };

class FakeChannel { constructor(label) { this.label = label; this.sent = []; this.closed = false; } send(d) { this.sent.push(d); } close() { this.closed = true; } }
const created = [];
class FakePC {
  constructor(config) { this.config = config; this.channels = []; this.transceivers = []; this.iceGatheringState = 'complete'; this.closed = false; this.localDescription = null; this.remoteDescription = null; created.push(this); }
  createDataChannel(label) { const c = new FakeChannel(label); this.channels.push(c); return c; }
  async createOffer() { return { type: 'offer', sdp: sdp() }; }
  async createAnswer() { return { type: 'answer', sdp: sdp() }; }
  async setLocalDescription(d) { this.localDescription = d; }
  async setRemoteDescription(d) { this.remoteDescription = { type: d.type, sdp: d.sdp }; }
  getTransceivers() { return this.transceivers; }
  addEventListener() {}
  removeEventListener() {}
  close() { this.closed = true; }
}

async function setup(options = {}) {
  created.length = 0;
  const calls = [], handlers = {}, timers = [];
  const invoke = async (name, args) => { calls.push({ name, args }); if (options.invoke) return options.invoke(name, args); if (name === 'object_swarm_attach') return { attached: true }; return undefined; };
  const listen = async (name, handler) => { handlers[name] = handler; return () => { delete handlers[name]; }; };
  const fakeTimers = { set: (f, ms) => { timers.push({ f, ms, live: true }); return timers.length - 1; }, clear: (t) => { if (timers[t]) timers[t].live = false; } };
  const bridge = await startObjectSwarmBridge({ invoke, listen, RTCPeerConnection: FakePC, timers: fakeTimers });
  return { bridge, calls, handlers, timers, find: (name) => calls.filter((c) => c.name === name) };
}
const connect = (id, extra = {}) => ({ conn: conn(id), role: 'offer', swarm, relayOnly: true, iceServers: TURN, ...extra });

test('the web build (no Tauri) does nothing', async () => {
  assert.equal(await startObjectSwarmBridge({}), null);
  assert.equal(await startObjectSwarmBridge({ invoke() {}, listen() {} }), null);
});

test('it attaches to Rust and listens for the four object-swarm events only', async () => {
  const s = await setup();
  assert.deepEqual(s.bridge.status, { attached: true });
  assert.deepEqual(Object.keys(s.handlers).sort(), ['object-swarm:close', 'object-swarm:connect', 'object-swarm:request', 'object-swarm:signal']);
});

test('the offer side opens a channel labelled hub-object-v1 over relay only and hands its SDP to Rust', async () => {
  const s = await setup();
  await s.handlers['object-swarm:connect'](connect(1));
  await flush();
  const pc = created[0];
  assert.equal(pc.config.iceTransportPolicy, 'relay');
  assert.equal(pc.channels[0].label, OBJECT_LABEL);
  assert.equal(s.find('object_swarm_signal_out')[0].args.kind, 'offer');
  assert.equal(s.find('object_swarm_fail').length, 0);
});

test('relay only without a TURN server is never turned into a direct connection', async () => {
  const s = await setup();
  await s.handlers['object-swarm:connect'](connect(2, { iceServers: [] }));
  await flush();
  assert.equal(created.length, 0);
  assert.equal(s.find('object_swarm_fail')[0].args.reason, 'config');
});

test('the answer side pins the fingerprint of the offer it was given and refuses media sections', async () => {
  const s = await setup();
  await s.handlers['object-swarm:connect']({ ...connect(3, { role: 'answer' }), offer: sdp() });
  await flush();
  assert.equal(s.find('object_swarm_signal_out')[0].args.kind, 'answer');
  const bad = await setup();
  await bad.handlers['object-swarm:connect']({ ...connect(4, { role: 'answer' }), offer: sdp('m=video 9 RTP/AVP 96\r\n') });
  await flush();
  assert.equal(bad.find('object_swarm_fail')[0].args.reason, 'connect');
});

test('an answer with a different fingerprint than the one it was set with is refused', async () => {
  const s = await setup();
  await s.handlers['object-swarm:connect'](connect(5));
  await flush();
  created[0].remoteDescription = null;
  const original = created[0].setRemoteDescription.bind(created[0]);
  created[0].setRemoteDescription = async (d) => { await original(d); created[0].remoteDescription.sdp = sdp('', OTHER); };
  await s.handlers['object-swarm:signal']({ conn: conn(5), kind: 'answer', sdp: sdp() });
  await flush();
  assert.equal(s.find('object_swarm_fail')[0].args.reason, 'pin');
});

test('a channel with another label, or a media transceiver, is closed', async () => {
  const s = await setup();
  await s.handlers['object-swarm:connect']({ ...connect(6, { role: 'answer' }), offer: sdp() });
  await flush();
  const wrong = new FakeChannel('hub-media-v1');
  created[0].ondatachannel({ channel: wrong });
  assert.equal(wrong.closed, true); await flush();
  assert.equal(s.find('object_swarm_fail').at(-1).args.reason, 'channel');
  const t = await setup();
  await t.handlers['object-swarm:connect'](connect(7));
  await flush();
  created[0].ontrack(); await flush();
  assert.equal(t.find('object_swarm_fail').at(-1).args.reason, 'media');
});

test('a binary frame is refused; a hello and a sync lead to a bundle that goes to Rust untouched', async () => {
  const s = await setup();
  await s.handlers['object-swarm:connect'](connect(8));
  await flush();
  const pc = created[0], ch = pc.channels[0];
  pc.remoteDescription = { type: 'answer', sdp: sdp() };
  const link = { pin: PRINT };
  await s.handlers['object-swarm:signal']({ conn: conn(8), kind: 'answer', sdp: sdp() });
  ch.onopen();
  ch.onmessage({ data: JSON.stringify({ t: 'hello', v: 1, swarm }) });
  await flush();
  assert.equal(s.find('object_swarm_ready').length, 1);
  s.handlers['object-swarm:request']({ conn: conn(8), rid: 7 });
  const sync = JSON.parse(ch.sent.at(-1));
  assert.equal(sync.t, 'sync');
  const doc = { type: 'hub.post.signed', post: 'x' };
  ch.onmessage({ data: JSON.stringify({ t: 'doc', rid: sync.rid, k: 'post', doc }) });
  ch.onmessage({ data: JSON.stringify({ t: 'end', rid: sync.rid, n: 1 }) });
  await flush();
  assert.deepEqual(s.find('object_swarm_bundle')[0].args, { conn: conn(8), rid: 7, posts: [doc], tombs: [] });
  void link;
  const b = await setup();
  await b.handlers['object-swarm:connect'](connect(9));
  await flush();
  created.at(-1).channels[0].onmessage({ data: new ArrayBuffer(8) }); await flush();
  assert.equal(b.find('object_swarm_fail').at(-1).args.reason, 'protocol');
});

test('links end after their lifetime and after being idle', async () => {
  assert.equal(LINK_LIFETIME, 5 * 60 * 1000);
  assert.equal(LINK_IDLE, 60 * 1000);
  const s = await setup();
  await s.handlers['object-swarm:connect'](connect(10));
  await flush();
  const lives = s.timers.filter((t) => t.live).map((t) => t.ms);
  assert.ok(lives.includes(LINK_LIFETIME) && lives.includes(LINK_IDLE));
  s.handlers['object-swarm:close']({ conn: conn(10) });
  assert.equal(s.bridge.links(), 0);
  assert.equal(created[0].closed, true);
});
