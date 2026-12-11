import test from 'node:test';
import assert from 'node:assert/strict';
import { startMediaSwarmBridge, rtcConfiguration, LINK_LIFETIME, LINK_IDLE } from './media-swarm-bridge.mjs';
import { MEDIA_LABEL } from './media-swarm-transfer.mjs';

const PRINT = Array.from({ length: 32 }, (_, i) => i.toString(16).padStart(2, '0')).join(':').toUpperCase();
const OTHER = PRINT.replace(/^00/, 'ff');
const sdp = (extra = '', print = PRINT) => `v=0\r\na=fingerprint:sha-256 ${print}\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n${extra}`;
const conn = (n) => String(n).padStart(32, '0');
const swarm = 'a'.repeat(64), digest = 'b'.repeat(64);
const TURN = [{ urls: ['turn:t.example:3478'], username: 'u', credential: 'c' }];
const flush = async () => { for (let i = 0; i < 10; i++) await new Promise((r) => setImmediate(r)); };

class FakeChannel {
  constructor(label, options) { this.label = label; this.options = options; this.sent = []; this.closed = false; this.readyState = 'connecting'; }
  send(d) { this.sent.push(d); }
  close() { this.closed = true; }
}
const created = [];
class FakePC {
  constructor(config) {
    this.config = config; this.channels = []; this.transceivers = []; this.iceGatheringState = 'complete'; this.closed = false;
    this.localDescription = null; this.remoteDescription = null; this.remote = null; created.push(this);
  }
  createDataChannel(label, options) { const c = new FakeChannel(label, options); this.channels.push(c); return c; }
  async createOffer() { return { type: 'offer', sdp: this.offerSdp ?? sdp() }; }
  async createAnswer() { return { type: 'answer', sdp: this.answerSdp ?? sdp() }; }
  async setLocalDescription(d) { this.localDescription = d; }
  async setRemoteDescription(d) { this.remote = d; this.remoteDescription = { type: d.type, sdp: this.remoteSdpOverride ?? d.sdp }; }
  getTransceivers() { return this.transceivers; }
  addEventListener() {}
  removeEventListener() {}
  close() { this.closed = true; }
}

async function setup(options = {}) {
  created.length = 0;
  const calls = [], handlers = {}, timers = [];
  const invoke = async (name, args, opts) => {
    calls.push({ name, args, opts });
    if (options.invoke) return options.invoke(name, args, opts);
    if (name === 'media_swarm_attach') return { attached: true };
    return undefined;
  };
  const listen = async (name, handler) => { handlers[name] = handler; return () => { delete handlers[name]; }; };
  const fakeTimers = { set: (f, ms) => { timers.push({ f, ms, live: true }); return timers.length - 1; }, clear: (t) => { if (timers[t]) timers[t].live = false; } };
  const bridge = await startMediaSwarmBridge({ invoke, listen, RTCPeerConnection: FakePC, timers: fakeTimers });
  const find = (name) => calls.filter((c) => c.name === name);
  return { bridge, calls, handlers, timers, find };
}
const connect = (id, extra = {}) => ({ conn: conn(id), role: 'offer', swarm, revision: 3, digest, relayOnly: true, iceServers: TURN, ...extra });

test('the web build (no Tauri) does nothing and registers nothing', async () => {
  assert.equal(await startMediaSwarmBridge({}), null);
  assert.equal(await startMediaSwarmBridge({ invoke() {}, listen() {} }), null, 'no RTCPeerConnection');
  assert.equal(await startMediaSwarmBridge({ invoke() {}, RTCPeerConnection: FakePC }), null, 'no event bridge');
});

test('attaching tells Rust and listens for the four events', async () => {
  const s = await setup();
  assert.deepEqual(s.find('media_swarm_attach').length, 1);
  assert.deepEqual(Object.keys(s.handlers).sort(), ['media-swarm:close', 'media-swarm:connect', 'media-swarm:request', 'media-swarm:signal']);
});

test('relay-only (iceTransportPolicy relay) is the default and an explicit false is the only way out', () => {
  assert.equal(rtcConfiguration({ iceServers: TURN }).iceTransportPolicy, 'relay', 'no relayOnly field means relay');
  assert.equal(rtcConfiguration({ relayOnly: true, iceServers: TURN }).iceTransportPolicy, 'relay');
  assert.equal(rtcConfiguration({ relayOnly: 'no', iceServers: TURN }).iceTransportPolicy, 'relay');
  assert.equal(rtcConfiguration({ relayOnly: false, iceServers: [{ urls: 'stun:s.example:3478' }] }).iceTransportPolicy, 'all');
  assert.throws(() => rtcConfiguration({ relayOnly: true, iceServers: [{ urls: 'stun:s.example:3478' }] }), /relay_unavailable/);
  assert.throws(() => rtcConfiguration({ iceServers: [{ urls: 'turn:t.example', username: 'u' }] }));
  assert.throws(() => rtcConfiguration({ iceServers: [{ urls: 'https://evil.example/' }], relayOnly: false }));
});

test('the connection is built with relay policy and a data channel only', async () => {
  const s = await setup();
  await s.handlers['media-swarm:connect'](connect(1));
  await flush();
  const pc = created[0];
  assert.equal(pc.config.iceTransportPolicy, 'relay');
  assert.equal(pc.channels.length, 1);
  assert.equal(pc.channels[0].label, MEDIA_LABEL);
  assert.deepEqual(pc.channels[0].options, { ordered: true }, 'reliable and ordered: no maxRetransmits / maxPacketLifeTime');
  assert.equal(pc.channels[0].binaryType, 'arraybuffer');
  assert.equal(pc.getTransceivers().length, 0, 'no audio or video is ever added');
  const out = s.find('media_swarm_signal_out');
  assert.equal(out.length, 1);
  assert.equal(out[0].args.kind, 'offer');
  assert.equal(out[0].args.sdp, sdp());
});

test('relay-only without TURN never creates a connection', async () => {
  const s = await setup();
  await s.handlers['media-swarm:connect'](connect(2, { iceServers: [{ urls: 'stun:s.example:3478' }] }));
  await flush();
  assert.equal(created.length, 0);
  assert.equal(s.find('media_swarm_fail')[0].args.reason, 'config');
});

test('an SDP with a media section, a second fingerprint or too many characters is never sent and closes the link', async () => {
  const original = FakePC.prototype.createOffer;
  try {
    for (const bad of [sdp('m=audio 9 RTP/AVP 0\r\n'), sdp('m=video 9 RTP/AVP 96\r\n'), sdp(`a=fingerprint:sha-256 ${OTHER}\r\n`), sdp('x'.repeat(48000))]) {
      FakePC.prototype.createOffer = async function () { return { type: 'offer', sdp: bad }; };
      const s = await setup();
      await s.handlers['media-swarm:connect'](connect(5));
      await flush();
      assert.equal(s.find('media_swarm_signal_out').length, 0, 'nothing leaves');
      assert.equal(created[0].closed, true);
      assert.equal(s.find('media_swarm_fail')[0].args.reason, 'connect');
    }
  } finally { FakePC.prototype.createOffer = original; }
});

test('the DTLS fingerprint is pinned to the SDP that was signalled', async () => {
  const s = await setup();
  await s.handlers['media-swarm:connect'](connect(6));
  await flush();
  const pc = created[0];
  pc.remoteSdpOverride = sdp('', OTHER); // 信号で受けた SDP と別の指紋が実際に使われる
  await s.handlers['media-swarm:signal']({ conn: conn(6), kind: 'answer', sdp: sdp() });
  await flush();
  assert.equal(pc.closed, true, 'a mismatch closes the connection');
  assert.equal(s.find('media_swarm_fail').at(-1).args.reason, 'pin');
  // 一致していれば開いたまま、開いたときの照合も通る。
  const ok = await setup();
  await ok.handlers['media-swarm:connect'](connect(7));
  await flush();
  await ok.handlers['media-swarm:signal']({ conn: conn(7), kind: 'answer', sdp: sdp() });
  await flush();
  assert.equal(created[0].closed, false);
  assert.equal(ok.bridge.links(), 1);
  created[0].channels[0].onopen();
  assert.equal(created[0].channels[0].sent.length, 1, 'hello goes out');
  assert.equal(JSON.parse(created[0].channels[0].sent[0]).type, 'hello');
});

test('an answer for the wrong SDP (media section) is refused before it reaches the connection', async () => {
  const s = await setup();
  await s.handlers['media-swarm:connect'](connect(8));
  await flush();
  await s.handlers['media-swarm:signal']({ conn: conn(8), kind: 'answer', sdp: sdp('m=audio 9 RTP/AVP 0\r\n') });
  await flush();
  assert.equal(created[0].remote, null);
  assert.equal(created[0].closed, true);
});

test('the answering side pins the offer, answers, and only accepts the media channel once', async () => {
  const s = await setup();
  await s.handlers['media-swarm:connect'](connect(9, { role: 'answer', offer: sdp() }));
  await flush();
  const pc = created[0];
  assert.equal(pc.remote.type, 'offer');
  assert.equal(s.find('media_swarm_signal_out')[0].args.kind, 'answer');
  const wrong = new FakeChannel('hub-file-v1');
  pc.ondatachannel({ channel: wrong });
  assert.equal(wrong.closed, true, 'another label is refused');
  assert.equal(pc.closed, true);
});

test('a track or transceiver closes the link (data only)', async () => {
  const s = await setup();
  await s.handlers['media-swarm:connect'](connect(10));
  await flush();
  created[0].ontrack({});
  assert.equal(created[0].closed, true);
  const t = await setup(); // created は作り直される
  await t.handlers['media-swarm:connect'](connect(11));
  await flush();
  await t.handlers['media-swarm:signal']({ conn: conn(11), kind: 'answer', sdp: sdp() });
  created[0].transceivers.push({});
  created[0].channels[0].onopen();
  assert.equal(created[0].closed, true, 'a media transceiver is refused when the channel opens');
});

test('only strings and ArrayBuffers are accepted on the channel', async () => {
  const s = await setup();
  await s.handlers['media-swarm:connect'](connect(12));
  await flush();
  await s.handlers['media-swarm:signal']({ conn: conn(12), kind: 'answer', sdp: sdp() });
  created[0].channels[0].onopen();
  created[0].channels[0].onmessage({ data: { blob: true } });
  assert.equal(created[0].closed, true);
});

test('a request runs the protocol and hands the piece to Rust as raw bytes with its ids', async () => {
  const s = await setup();
  await s.handlers['media-swarm:connect'](connect(13));
  await flush();
  await s.handlers['media-swarm:signal']({ conn: conn(13), kind: 'answer', sdp: sdp() });
  const ch = created[0].channels[0];
  ch.onopen();
  ch.onmessage({ data: JSON.stringify({ type: 'hello', v: 1, swarm, revision: 3, manifestSha256: digest }) });
  await flush();
  assert.equal(s.find('media_swarm_ready').length, 1, 'Rust is told when the peer said hello');
  s.handlers['media-swarm:request']({ conn: conn(13), rid: 41, index: 2 });
  const sent = JSON.parse(ch.sent.at(-1));
  assert.deepEqual([sent.type, sent.index], ['request', 2]);
  const data = new Uint8Array(1000).map((_, i) => i & 255);
  ch.onmessage({ data: JSON.stringify({ type: 'piece', req: sent.req, index: 2, size: data.length }) });
  ch.onmessage({ data: data.buffer.slice(0) });
  await flush();
  const put = s.find('media_swarm_piece');
  assert.equal(put.length, 1);
  assert.deepEqual([...put[0].args], [...data]);
  assert.deepEqual(put[0].opts, { headers: { 'x-conn': conn(13), 'x-rid': '41' } });
});

test('serving asks Rust for the piece and maps refusals to protocol reasons', async () => {
  const s = await setup({ invoke: async (name, args) => {
    if (name === 'media_swarm_attach') return {};
    if (name === 'media_swarm_serve') { if (args.index === 1) throw 'revoked'; if (args.index === 2) throw 'weird'; return new Uint8Array([9, 9, 9]).buffer; }
    return undefined;
  } });
  await s.handlers['media-swarm:connect'](connect(14, { role: 'answer', offer: sdp() }));
  await flush();
  const pc = created[0];
  const ch = new FakeChannel(MEDIA_LABEL);
  pc.ondatachannel({ channel: ch });
  ch.onopen();
  ch.onmessage({ data: JSON.stringify({ type: 'hello', v: 1, swarm, revision: 3, manifestSha256: digest }) });
  for (const index of [0, 1]) ch.onmessage({ data: JSON.stringify({ type: 'request', req: index, index }) });
  await flush();
  ch.onmessage({ data: JSON.stringify({ type: 'request', req: 2, index: 2 }) });
  await flush();
  const control = ch.sent.filter((d) => typeof d === 'string').map((d) => JSON.parse(d));
  assert.deepEqual(control.find((m) => m.type === 'piece'), { type: 'piece', req: 0, index: 0, size: 3 });
  assert.deepEqual(control.find((m) => m.type === 'reject' && m.req === 1), { type: 'reject', req: 1, reason: 'revoked' });
  assert.deepEqual(control.find((m) => m.type === 'reject' && m.req === 2), { type: 'reject', req: 2, reason: 'missing' });
});

test('a link lives at most 15 minutes and closes after 60 seconds without traffic', async () => {
  const s = await setup();
  await s.handlers['media-swarm:connect'](connect(15));
  await flush();
  assert.ok(s.timers.some((t) => t.ms === LINK_LIFETIME && t.live));
  assert.ok(s.timers.some((t) => t.ms === LINK_IDLE && t.live));
  s.timers.find((t) => t.ms === LINK_IDLE && t.live).f();
  await flush();
  assert.equal(created[0].closed, true);
  assert.equal(s.find('media_swarm_closed').length, 1, 'Rust is told');
});

test('Rust closing a link does not echo a close back, and stop() closes everything', async () => {
  const s = await setup();
  await s.handlers['media-swarm:connect'](connect(16));
  await s.handlers['media-swarm:connect'](connect(17));
  await flush();
  s.handlers['media-swarm:close']({ conn: conn(16) });
  assert.equal(created[0].closed, true);
  assert.equal(s.find('media_swarm_closed').length, 0);
  s.bridge.stop();
  assert.equal(created[1].closed, true);
  assert.equal(s.bridge.links(), 0);
});

test('app.js starts the bridge only inside the Tauri main window', async () => {
  const { readFileSync } = await import('node:fs');
  const app = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  assert.match(app, /startMediaSwarmBridge\(\{ invoke: /u);
  assert.match(app, /!startupTool && window\.__TAURI__\?\.core\?\.invoke && window\.__TAURI__\?\.event\?\.listen\) \{\s*void startMediaSwarmBridge/u);
});
