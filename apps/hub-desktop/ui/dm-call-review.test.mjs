// Adversarial review of the 1:1 call controller (commit ac51daa21). Boundaries the spec does not name.
// Every defect the review found is fixed and its test runs with the suite.
import test from "node:test";
import assert from "node:assert/strict";
import { RESET_AFTER_MS, candidateAllowed, createCallController, sdpMatchesFingerprint } from "./dm-call.mjs";

const FP = "AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89";
const OTHER_FP = FP.replace("AB:", "AC:");
const sdp = (fp = FP, extra = "") => `v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=fingerprint:sha-256 ${fp}\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\n${extra}`;
const flush = () => new Promise((resolve) => setImmediate(resolve));

class FakePeer {
  constructor(config) { this.config = config; this.added = []; this.connectionState = "new"; this.closed = false; this.localDescription = null; }
  addTrack() {}
  async createOffer() { return { type: "offer", sdp: sdp() }; }
  async createAnswer() { return { type: "answer", sdp: sdp() }; }
  async setLocalDescription(d) { this.localDescription = d; }
  async setRemoteDescription(d) { this.remote = d; }
  async addIceCandidate(c) { this.added.push(c); }
  async getStats() { return new Map(); }
  close() { this.closed = true; }
}
const fakeStream = () => {
  const tracks = [{ kind: "audio", enabled: true, stopped: false, stop() { this.stopped = true; } }];
  return { getTracks: () => tracks, getAudioTracks: () => tracks, getVideoTracks: () => [] };
};

/** One device. `deliver(peerKey, body)` carries what it signals. */
function device(name, { notice = true, deliver = () => {}, ids = [] } = {}) {
  const log = { sent: [], media: [], gum: 0, history: [] };
  const timers = new Map();
  let next = 0;
  let idIndex = 0;
  const invoke = async (command, args) => {
    if (command === "dm_call_notice") return notice;
    if (command === "dm_call_check") return { ok: true };
    if (command === "dm_call_media") { log.media.push(args.open); return null; }
    if (command === "dm_call_signal") { const body = JSON.parse(args.body); log.sent.push(body); deliver(args.peerKey, body); return { ok: true }; }
    if (command === "dm_call_log") { log.history.push(args); return null; }
    throw new Error(`unexpected ${command}`);
  };
  const controller = createCallController({
    invoke,
    createPeer: (config) => new FakePeer(config),
    getUserMedia: async () => { log.gum += 1; return fakeStream(); },
    setTimer: (fn, ms) => { const id = ++next; timers.set(id, { fn, ms }); return id; },
    clearTimer: (id) => timers.delete(id),
    newId: () => ids[idIndex++] ?? `${name}`.repeat(32).slice(0, 32),
  });
  return { controller, log, timers, key: name.repeat(43).slice(0, 43) };
}

const A_ID = "a".repeat(32);
const B_ID = "b".repeat(32);
const C_ID = "c".repeat(32);

test("review: glare (both sides call at once) leaves at least one call ringing", async () => {
  let a, b;
  const queue = [];
  a = device("a", { ids: [A_ID], deliver: (_peer, body) => queue.push(() => b.controller.onSignal({ peerKey: a.key, body: JSON.stringify(body) })) });
  b = device("b", { ids: [B_ID], deliver: (_peer, body) => queue.push(() => a.controller.onSignal({ peerKey: b.key, body: JSON.stringify(body) })) });
  await Promise.all([a.controller.start(b.key, "audio"), b.controller.start(a.key, "audio")]);
  while (queue.length) { await queue.shift()(); await flush(); }
  const states = [a.controller.state, b.controller.state];
  assert.ok(states.some((s) => s === "ringing" || s === "connecting"), `glare ended as ${states} with reasons ${a.controller.snapshot().reason}/${b.controller.snapshot().reason}`);
});

test("review: glare keeps the call with the lower id and drops the other quietly", async () => {
  let a, b;
  const queue = [];
  a = device("a", { ids: [A_ID], deliver: (_p, body) => queue.push(() => b.controller.onSignal({ peerKey: a.key, body: JSON.stringify(body) })) });
  b = device("b", { ids: [B_ID], deliver: (_p, body) => queue.push(() => a.controller.onSignal({ peerKey: b.key, body: JSON.stringify(body) })) });
  await Promise.all([a.controller.start(b.key, "audio"), b.controller.start(a.key, "audio")]);
  while (queue.length) { await queue.shift()(); await flush(); }
  assert.deepEqual([a.controller.state, a.controller.snapshot().callId, a.controller.snapshot().dir], ["ringing", A_ID, "out"]);
  assert.deepEqual([b.controller.state, b.controller.snapshot().callId, b.controller.snapshot().dir], ["ringing", A_ID, "in"]);
  assert.ok(![...a.log.sent, ...b.log.sent].some((m) => m.k === "end"), "nobody is told busy or ended");
  assert.deepEqual(b.log.history, [], "the dropped call leaves no history line");
  // and the surviving call goes on to connect
  assert.equal(await b.controller.accept(), true);
  await flush();
  assert.equal(b.controller.state, "connecting");
});

test("review: the callee's first call shows the IP-address notice before accepting", async () => {
  const callee = device("b", { notice: false });
  await callee.controller.onSignal({ peerKey: "a".repeat(43), body: JSON.stringify({ k: "offer", c: A_ID, media: "audio", fp: FP, sdp: sdp() }) });
  assert.equal(callee.controller.state, "ringing");
  await callee.controller.accept();
  assert.equal(callee.log.gum, 0, "getUserMedia ran before the notice was acknowledged");
  assert.equal(callee.log.sent.filter((b) => b.k === "answer").length, 0, "an answer (and then candidates) left before the notice");
});

test("review: a new call arriving in the 5 s after a call ended rings instead of getting busy", async () => {
  const callee = device("b");
  const peer = "a".repeat(43);
  await callee.controller.onSignal({ peerKey: peer, body: JSON.stringify({ k: "offer", c: A_ID, media: "audio", fp: FP, sdp: sdp() }) });
  callee.controller.decline();
  // the caller tries again at once
  await callee.controller.onSignal({ peerKey: peer, body: JSON.stringify({ k: "offer", c: C_ID, media: "audio", fp: FP, sdp: sdp() }) });
  assert.equal(callee.controller.state, "ringing");
  assert.ok(!callee.log.sent.some((b) => b.c === C_ID && b.why === "busy"));
});

test("review: no ring or ICE timer survives any end path; destroy leaves nothing running", async () => {
  const peer = "a".repeat(43);
  const offer = (c) => ({ peerKey: peer, body: JSON.stringify({ k: "offer", c, media: "audio", fp: FP, sdp: sdp() }) });
  const pending = (d) => [...d.timers.values()].map((t) => t.ms).sort();
  // decline
  let d = device("b");
  await d.controller.onSignal(offer(A_ID));
  d.controller.decline();
  assert.deepEqual(pending(d), [RESET_AFTER_MS]);
  // accept then remote hangup
  d = device("b");
  await d.controller.onSignal(offer(A_ID));
  await d.controller.accept();
  await d.controller.onSignal({ peerKey: peer, body: JSON.stringify({ k: "end", c: A_ID, why: "hangup" }) });
  assert.deepEqual(pending(d), [RESET_AFTER_MS]);
  assert.deepEqual(d.log.media, [true, false], "microphone gate closed after the call");
  // destroy mid-ring
  d = device("b");
  await d.controller.onSignal(offer(A_ID));
  d.controller.destroy();
  assert.deepEqual(pending(d), []);
  // outgoing then remote busy
  d = device("a", { ids: [A_ID] });
  await d.controller.start(peer, "audio");
  await d.controller.onSignal({ peerKey: peer, body: JSON.stringify({ k: "end", c: A_ID, why: "busy" }) });
  assert.deepEqual(pending(d), [RESET_AFTER_MS]);
  assert.deepEqual(d.log.media, [true, false]);
});

test("review: second incoming call during a call gets busy and the call in progress is untouched", async () => {
  const d = device("b");
  const a = "a".repeat(43);
  const c = "c".repeat(43);
  await d.controller.onSignal({ peerKey: a, body: JSON.stringify({ k: "offer", c: A_ID, media: "audio", fp: FP, sdp: sdp() }) });
  await d.controller.accept();
  await d.controller.onSignal({ peerKey: c, body: JSON.stringify({ k: "offer", c: C_ID, media: "audio", fp: FP, sdp: sdp() }) });
  assert.equal(d.controller.snapshot().peerKey, a);
  assert.equal(d.controller.state, "connecting");
  assert.ok(d.log.sent.some((b) => b.c === C_ID && b.why === "busy"));
  // frames for the other call id or from the other peer do not end ours
  await d.controller.onSignal({ peerKey: c, body: JSON.stringify({ k: "end", c: A_ID, why: "hangup" }) });
  await d.controller.onSignal({ peerKey: a, body: JSON.stringify({ k: "end", c: C_ID, why: "hangup" }) });
  assert.equal(d.controller.state, "connecting");
});

test("review: candidate filter rejects IPv4-mapped IPv6 LAN addresses", () => {
  for (const address of ["::ffff:c0a8:104", "::ffff:a00:1", "64:ff9b::c0a8:104", "fec0::1"]) {
    assert.equal(candidateAllowed(`candidate:1 1 udp 1 ${address} 5000 typ host`), false, address);
  }
});

test("review: candidate filter boundaries that hold", () => {
  for (const bad of [
    "candidate:1 1 udp 1 ::ffff:192.168.1.4 5000 typ host", // dotted mapped form is not a v6 match in JS
    "candidate:1 1 udp 1 fe80::1%eth0 5000 typ host",
    "candidate:1 1 udp 1 100.127.255.255 5000 typ host",
    "candidate:1 1 udp 1 169.254.0.1 5000 typ host",
    "candidate:1 1 udp 1 8.8.8.8 5000 typ relay raddr 1.1.1.1 rport 1",
    "candidate:1 1 udp 1 x.local 5000 typ srflx",
    "candidate:1 1 udp 1 8.8.8.8 70000 typ host",
  ]) assert.equal(candidateAllowed(bad), false, bad);
  for (const ok of [
    "candidate:1 1 udp 1 100.128.0.1 5000 typ host",
    "candidate:1 1 udp 1 2001:4860::8888 5000 typ srflx raddr 0.0.0.0 rport 0",
    "candidate:1 1 udp 1 0d4c1e5a-1111-2222-3333-444455556666.local 5000 typ host",
  ]) assert.equal(candidateAllowed(ok), true, ok);
});

test("review: one mismatched fingerprint line among several is refused, including one with trailing space", () => {
  assert.equal(sdpMatchesFingerprint(sdp(FP, `a=fingerprint:sha-256 ${OTHER_FP} \r\n`), FP), false);
});

test("review: fingerprint case and multiple lines", () => {
  assert.equal(sdpMatchesFingerprint(sdp(FP.toLowerCase()), FP), true, "lowercase hex in SDP is the same value");
  assert.equal(sdpMatchesFingerprint(sdp(FP), FP.toLowerCase()), false, "the signalled fp must be upper case");
  assert.equal(sdpMatchesFingerprint(sdp(FP, `a=fingerprint:sha-256 ${OTHER_FP}\r\n`), FP), false);
  assert.equal(sdpMatchesFingerprint(sdp(FP, `a=fingerprint:sha-384 ${FP}\r\n`), FP), false);
  assert.equal(sdpMatchesFingerprint(sdp(FP, `a=fingerprint:SHA-256 ${FP}\r\n`), FP), true);
});

test("review: a call is hung up when the peer is blocked or anonymous mode starts", async () => {
  const peer = "a".repeat(43);
  const d = device("b");
  await d.controller.onSignal({ peerKey: peer, body: JSON.stringify({ k: "offer", c: A_ID, media: "audio", fp: FP, sdp: sdp() }) });
  await d.controller.accept();
  assert.equal(d.controller.abort("q".repeat(43)), false, "another peer's block does not end this call");
  assert.equal(d.controller.abort(peer), true);
  assert.equal(d.controller.state, "ended");
  assert.deepEqual(d.log.sent.at(-1), { k: "end", c: A_ID, why: "hangup" });
  assert.deepEqual(d.log.media, [true, false]);
  const e = device("a", { ids: [C_ID] });
  await e.controller.start(peer, "audio");
  assert.equal(e.controller.abort(), true, "anonymous mode: no peer given");
  assert.equal(e.controller.state, "ended");
});

test("review: a candidate that arrives before its offer waits up to 5 s", async () => {
  const peer = "a".repeat(43);
  const cand = { k: "cand", c: A_ID, cand: "candidate:1 1 udp 1 8.8.8.8 9 typ srflx", mid: "0", idx: 0 };
  let clock = 1000;
  const early = (delay) => {
    const timers = new Map();
    const added = [];
    const controller = createCallController({
      invoke: async (command) => (command === "dm_call_notice" ? true : command === "dm_call_check" ? { ok: true } : null),
      createPeer: () => { const p = new FakePeer({}); p.addIceCandidate = async (c) => { added.push(c); }; return p; },
      getUserMedia: async () => fakeStream(),
      setTimer: (fn, ms) => { timers.set(timers.size + 1, { fn, ms }); return timers.size; }, clearTimer: () => {},
      now: () => clock,
    });
    return { controller, added, delay };
  };
  let t = early();
  clock = 1000;
  await t.controller.onSignal({ peerKey: peer, body: JSON.stringify(cand) });
  clock = 3000;
  await t.controller.onSignal({ peerKey: peer, body: JSON.stringify({ k: "offer", c: A_ID, media: "audio", fp: FP, sdp: sdp() }) });
  await t.controller.accept();
  assert.equal(t.added.length, 1, "the early candidate was applied");
  t = early();
  clock = 1000;
  await t.controller.onSignal({ peerKey: peer, body: JSON.stringify(cand) });
  clock = 7000;
  await t.controller.onSignal({ peerKey: peer, body: JSON.stringify({ k: "offer", c: A_ID, media: "audio", fp: FP, sdp: sdp() }) });
  await t.controller.accept();
  assert.equal(t.added.length, 0, "a candidate older than 5 s is dropped");
});

test("review: IPv4-carrying IPv6 candidates are judged by their IPv4 address", () => {
  const c = (a) => `candidate:1 1 udp 1 ${a} 5000 typ host`;
  for (const bad of ["::ffff:192.168.1.4", "::ffff:c0a8:104", "2002:c0a8:104::1", "::192.168.1.4", "240.0.0.1", "198.18.0.1", "198.19.255.1", "192.0.0.9", "fec0::1", "64:ff9b:1::1"]) assert.equal(candidateAllowed(c(bad)), false, bad);
  for (const ok of ["::ffff:8.8.8.8", "64:ff9b::808:808", "2001:4860::8888", "198.20.0.1", "192.0.1.1"]) assert.equal(candidateAllowed(c(ok)), true, ok);
});
