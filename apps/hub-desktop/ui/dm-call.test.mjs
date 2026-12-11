import test from "node:test";
import assert from "node:assert/strict";
import {
  ICE_TIMEOUT_MS, RING_TIMEOUT_MS, RESET_AFTER_MS, STUN_URL,
  candidateAllowed, createCallController, createCallMachine, fingerprintOf, newCallId, scrubSdp, sdpMatchesFingerprint, validCallId,
} from "./dm-call.mjs";

const FP = "AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89";
const OTHER_FP = FP.replace("AB:", "AC:");
const PEER = "p".repeat(43);
const sdp = (fp = FP, extra = "") => `v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=fingerprint:sha-256 ${fp}\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\n${extra}`;
const SRFLX = "candidate:1 1 udp 1677729535 8.8.8.8 46154 typ srflx raddr 0.0.0.0 rport 0";
const LAN = "candidate:2 1 udp 2113937151 192.168.1.4 5000 typ host";

class FakePeer {
  constructor(config) { this.config = config; this.tracks = []; this.remote = null; this.added = []; this.connectionState = "new"; this.closed = false; this.localDescription = null; }
  addTrack(track) { this.tracks.push(track); }
  async createOffer() { return { type: "offer", sdp: sdp(FP, `a=candidate:${SRFLX.slice(10)}\r\na=end-of-candidates\r\n`) }; }
  async createAnswer() { return { type: "answer", sdp: sdp(FP) }; }
  async setLocalDescription(description) { this.localDescription = description; }
  async setRemoteDescription(description) { this.remote = description; }
  async addIceCandidate(candidate) { this.added.push(candidate); }
  async getStats() { return new Map(); }
  close() { this.closed = true; }
  state(next) { this.connectionState = next; this.onconnectionstatechange?.(); }
}

function fakeStream(video) {
  const make = (kind) => ({ kind, enabled: true, stopped: false, stop() { this.stopped = true; } });
  const tracks = video ? [make("audio"), make("video")] : [make("audio")];
  return { tracks, getTracks: () => tracks, getAudioTracks: () => tracks.filter((t) => t.kind === "audio"), getVideoTracks: () => tracks.filter((t) => t.kind === "video") };
}

function setup({ notice = true, check = { ok: true }, media = null } = {}) {
  const log = { sent: [], media: [], history: [], commands: [] };
  const peers = [];
  const streams = [];
  const timers = new Map();
  let nextTimer = 0;
  const states = [];
  const noticeSeen = { value: notice };
  const invoke = async (command, args) => {
    log.commands.push(command);
    if (command === "dm_call_notice") { if (args.ack) noticeSeen.value = true; return noticeSeen.value; }
    if (command === "dm_call_check") return check;
    if (command === "dm_call_media") { log.media.push(args.open); return null; }
    if (command === "dm_call_signal") { log.sent.push(JSON.parse(args.body)); log.to = (log.to ?? []).concat(args.peerKey); return { ok: true }; }
    if (command === "dm_call_log") { log.history.push(args); return null; }
    throw new Error(`unexpected ${command}`);
  };
  const controller = createCallController({
    invoke,
    createPeer: (config) => { const peer = new FakePeer(config); peers.push(peer); return peer; },
    getUserMedia: async (constraints) => { if (media instanceof Error) throw media; const stream = fakeStream(constraints.video); streams.push({ constraints, stream }); return stream; },
    onChange: (snapshot) => states.push(snapshot.state),
    setTimer: (fn, ms) => { const id = ++nextTimer; timers.set(id, { fn, ms }); return id; },
    clearTimer: (id) => timers.delete(id),
    newId: () => "0123456789abcdef0123456789abcdef",
  });
  const fire = (ms) => { for (const [id, timer] of [...timers]) if (timer.ms === ms) { timers.delete(id); timer.fn(); } };
  const flush = () => new Promise((resolve) => setImmediate(resolve));
  const ids = () => states.filter((s, i) => states[i - 1] !== s);
  return { controller, log, peers, streams, timers, fire, flush, states, ids, noticeSeen };
}
const callId = "0123456789abcdef0123456789abcdef";
const incoming = (body) => ({ peerKey: PEER, body: JSON.stringify(body) });

test("dm_call state machine walks idle, ringing, connecting, in-call, ended and back", () => {
  const seen = [];
  const machine = createCallMachine({ onChange: (s) => seen.push(s.state) });
  assert.equal(machine.state, "idle");
  assert.equal(machine.send("connected"), false, "no jump from idle");
  assert.ok(machine.send("start-out", { dir: "out", peerKey: PEER, callId }));
  assert.ok(machine.send("answered"));
  assert.equal(machine.send("answered"), false, "answer twice is ignored");
  assert.ok(machine.send("connected"));
  assert.equal(machine.outcome(), "ended");
  assert.equal(machine.send("accept"), false);
  assert.ok(machine.send("end"));
  assert.equal(machine.send("connected"), false, "nothing leaves ended except a reset");
  assert.ok(machine.send("reset"));
  assert.deepEqual(seen, ["ringing", "connecting", "in-call", "ended", "idle"]);
  assert.equal(machine.snapshot().peerKey, null, "reset forgets the peer and the call");
});

test("dm_call state machine failure and missed paths", () => {
  const machine = createCallMachine();
  machine.send("ring-in", { dir: "in", peerKey: PEER, callId });
  assert.ok(machine.send("accept"));
  assert.ok(machine.send("timeout"));
  assert.deepEqual([machine.state, machine.snapshot().reason, machine.outcome()], ["failed", "ice_timeout", "missed"]);
  machine.send("reset");
  machine.send("start-out", { dir: "out", peerKey: PEER, callId });
  assert.ok(machine.send("timeout"), "nobody picks up");
  assert.deepEqual([machine.state, machine.outcome()], ["ended", "missed"]);
  machine.send("reset");
  assert.ok(machine.send("refuse", { reason: "anonymous_mode" }));
  assert.equal(machine.state, "failed");
  machine.send("reset");
  machine.send("start-out");
  assert.ok(machine.send("fail", { reason: "signal" }));
  assert.equal(machine.send("end"), false);
});

test("dm_call outgoing call goes ringing, connecting, in-call and ends with one history line", async () => {
  const t = setup();
  const result = await t.controller.start(PEER, "video");
  assert.deepEqual(result, { ok: true, callId });
  assert.equal(t.controller.state, "ringing");
  assert.deepEqual(t.streams[0].constraints, { audio: true, video: true });
  assert.deepEqual(t.peers[0].config.iceServers, [{ urls: STUN_URL }]);
  assert.equal(t.peers[0].config.iceServers.length, 1, "no TURN");
  // the offer carries the fingerprint and an SDP without candidates
  const offer = t.log.sent[0];
  assert.deepEqual([offer.k, offer.c, offer.media, offer.fp], ["offer", callId, "video", FP]);
  assert.ok(!offer.sdp.includes("a=candidate") && !offer.sdp.includes("end-of-candidates"));
  assert.ok(sdpMatchesFingerprint(offer.sdp, offer.fp));
  // candidates that arrive before the answer wait, then are applied
  await t.controller.onSignal(incoming({ k: "cand", c: callId, cand: SRFLX, mid: "0", idx: 0 }));
  assert.equal(t.peers[0].added.length, 0);
  await t.controller.onSignal(incoming({ k: "answer", c: callId, fp: FP, sdp: sdp() }));
  assert.equal(t.controller.state, "connecting");
  assert.equal(t.peers[0].remote.type, "answer");
  assert.deepEqual(t.peers[0].added.map((c) => c.candidate), [SRFLX]);
  t.peers[0].state("connected");
  await t.flush();
  assert.equal(t.controller.state, "in-call");
  assert.equal(t.timers.size, 0, "ICE timer cleared once connected");
  t.controller.hangup();
  assert.equal(t.controller.state, "ended");
  assert.deepEqual(t.log.sent.at(-1), { k: "end", c: callId, why: "hangup" });
  assert.ok(t.peers[0].closed && t.streams[0].stream.tracks.every((x) => x.stopped));
  assert.deepEqual(t.log.media, [true, false]);
  await t.flush();
  assert.deepEqual(t.log.history, [{ peerKey: PEER, callId, mine: true, outcome: "ended" }]);
  assert.deepEqual(t.ids(), ["ringing", "connecting", "in-call", "ended"]);
  t.fire(RESET_AFTER_MS);
  assert.equal(t.controller.state, "idle");
});

test("dm_call the first call waits for the one-time notice", async () => {
  const t = setup({ notice: false });
  assert.deepEqual(await t.controller.start(PEER, "audio"), { ok: false, error: "notice" });
  assert.equal(t.controller.state, "idle");
  assert.deepEqual(t.log.media, [], "no microphone before the notice");
  assert.equal(await t.controller.needsNotice(), true);
  assert.equal(await t.controller.acknowledgeNotice(), true);
  assert.equal(await t.controller.needsNotice(), false);
  assert.equal((await t.controller.start(PEER, "audio")).ok, true);
  assert.deepEqual(t.streams[0].constraints, { audio: true, video: false });
});

test("dm_call incoming call rings, is accepted, connects and ends from the other side", async () => {
  const t = setup();
  await t.controller.onSignal(incoming({ k: "offer", c: callId, media: "audio", fp: FP, sdp: sdp() }));
  assert.equal(t.controller.state, "ringing");
  assert.equal(t.controller.snapshot().dir, "in");
  assert.deepEqual(t.log.media, [], "the microphone stays off while ringing");
  await t.controller.onSignal(incoming({ k: "cand", c: callId, cand: SRFLX }));
  assert.equal(await t.controller.accept(), true);
  assert.equal(t.controller.state, "connecting");
  assert.equal(t.peers[0].remote.type, "offer");
  assert.equal(t.peers[0].added.length, 1, "the early candidate is applied after the offer");
  const answer = t.log.sent.at(-1);
  assert.deepEqual([answer.k, answer.c, answer.fp], ["answer", callId, FP]);
  assert.ok(!answer.sdp.includes("a=candidate"));
  t.peers[0].state("connected");
  await t.flush();
  assert.equal(t.controller.state, "in-call");
  await t.controller.onSignal(incoming({ k: "end", c: callId, why: "hangup" }));
  assert.equal(t.controller.state, "ended");
  await t.flush();
  assert.deepEqual(t.log.history, [{ peerKey: PEER, callId, mine: false, outcome: "ended" }]);
  assert.ok(!t.log.sent.some((m) => m.k === "end"), "a remote hang-up is not answered");
});

test("dm_call declining or ignoring an incoming call logs it as missed", async () => {
  const t = setup();
  await t.controller.onSignal(incoming({ k: "offer", c: callId, media: "video", fp: FP, sdp: sdp() }));
  assert.equal(t.controller.decline(), true);
  assert.deepEqual(t.log.sent.at(-1), { k: "end", c: callId, why: "decline" });
  await t.flush();
  assert.deepEqual(t.log.history, [{ peerKey: PEER, callId, mine: false, outcome: "missed" }]);
  assert.deepEqual(t.log.media, [false], "nothing was ever opened for a declined call");
  t.fire(RESET_AFTER_MS);
  await t.controller.onSignal(incoming({ k: "offer", c: callId, media: "audio", fp: FP, sdp: sdp() }));
  t.fire(RING_TIMEOUT_MS);
  assert.equal(t.controller.state, "ended");
  assert.deepEqual(t.log.sent.at(-1), { k: "end", c: callId, why: "decline" });
});

test("dm_call an offer whose fingerprint differs from the signalled one never rings", async () => {
  const t = setup();
  await t.controller.onSignal(incoming({ k: "offer", c: callId, media: "audio", fp: OTHER_FP, sdp: sdp() }));
  assert.equal(t.controller.state, "idle");
  await t.controller.onSignal(incoming({ k: "offer", c: callId, media: "audio", fp: FP, sdp: sdp().replace("sha-256", "sha-1") }));
  assert.equal(t.controller.state, "idle");
  await t.controller.onSignal(incoming({ k: "offer", c: "short", media: "audio", fp: FP, sdp: sdp() }));
  await t.controller.onSignal(incoming({ k: "offer", c: callId, media: "screen", fp: FP, sdp: sdp() }));
  assert.equal(t.controller.state, "idle");
  assert.deepEqual(t.log.sent, []);
});

test("dm_call an answer whose fingerprint differs is ignored and the call keeps ringing", async () => {
  const t = setup();
  await t.controller.start(PEER, "audio");
  await t.controller.onSignal(incoming({ k: "answer", c: callId, fp: OTHER_FP, sdp: sdp(FP) }));
  assert.equal(t.controller.state, "ringing");
  await t.controller.onSignal(incoming({ k: "answer", c: callId, fp: OTHER_FP, sdp: sdp(OTHER_FP) .replace(OTHER_FP, FP) }));
  assert.equal(t.controller.state, "ringing");
  assert.equal(t.peers[0].remote, null);
  // a different call id or peer is not ours either
  await t.controller.onSignal(incoming({ k: "answer", c: "f".repeat(32), fp: FP, sdp: sdp() }));
  await t.controller.onSignal({ peerKey: "q".repeat(43), body: JSON.stringify({ k: "answer", c: callId, fp: FP, sdp: sdp() }) });
  assert.equal(t.controller.state, "ringing");
});

test("dm_call someone calling during a call hears busy and the call goes on", async () => {
  const t = setup();
  await t.controller.start(PEER, "audio");
  const other = "e".repeat(32);
  await t.controller.onSignal({ peerKey: "q".repeat(43), body: JSON.stringify({ k: "offer", c: other, media: "audio", fp: FP, sdp: sdp() }) });
  assert.deepEqual(t.log.sent.at(-1), { k: "end", c: other, why: "busy" });
  assert.equal(t.log.to.at(-1), "q".repeat(43), "busy goes to the caller, not the peer of the call in progress");
  assert.equal(t.controller.state, "ringing");
  assert.equal(t.controller.snapshot().callId, callId);
});

test("dm_call a call that cannot connect directly fails after 20 seconds", async () => {
  const t = setup();
  await t.controller.start(PEER, "audio");
  await t.controller.onSignal(incoming({ k: "answer", c: callId, fp: FP, sdp: sdp() }));
  assert.equal(t.controller.state, "connecting");
  t.fire(ICE_TIMEOUT_MS);
  assert.equal(t.controller.state, "failed");
  assert.equal(t.controller.snapshot().reason, "ice_timeout");
  assert.deepEqual(t.log.sent.at(-1), { k: "end", c: callId, why: "failed" });
  assert.ok(t.peers[0].closed);
  await t.flush();
  assert.deepEqual(t.log.history, [{ peerKey: PEER, callId, mine: true, outcome: "missed" }]);
});

test("dm_call ICE failure ends in the failed state with a reason", async () => {
  const t = setup();
  await t.controller.start(PEER, "audio");
  await t.controller.onSignal(incoming({ k: "answer", c: callId, fp: FP, sdp: sdp() }));
  t.peers[0].state("failed");
  assert.equal(t.controller.state, "failed");
  assert.equal(t.controller.snapshot().reason, "ice_failed");
  // the other side reporting the same failure
  const u = setup();
  await u.controller.start(PEER, "audio");
  await u.controller.onSignal(incoming({ k: "answer", c: callId, fp: FP, sdp: sdp() }));
  await u.controller.onSignal(incoming({ k: "end", c: callId, why: "failed" }));
  assert.equal(u.controller.snapshot().reason, "ice_failed");
});

test("dm_call nobody answering ends the call as missed after 45 seconds", async () => {
  const t = setup();
  await t.controller.start(PEER, "audio");
  t.fire(RING_TIMEOUT_MS);
  assert.equal(t.controller.state, "ended");
  assert.deepEqual(t.log.sent.at(-1), { k: "end", c: callId, why: "cancel" });
  await t.flush();
  assert.equal(t.log.history[0].outcome, "missed");
});

test("dm_call a refused call (anonymous mode, not accepted) fails without opening the microphone", async () => {
  for (const reason of ["anonymous_mode", "not_accepted", "blocked", "dm_disabled"]) {
    const t = setup({ check: { ok: false, reason } });
    const result = await t.controller.start(PEER, "audio");
    assert.deepEqual(result, { ok: false, error: reason });
    assert.equal(t.controller.state, "failed");
    assert.equal(t.controller.snapshot().reason, reason);
    assert.deepEqual(t.log.media, []);
    assert.deepEqual(t.log.sent, []);
    assert.deepEqual(t.log.history, []);
  }
});

test("dm_call a refused microphone fails the call and closes the media window", async () => {
  const t = setup({ media: new Error("NotAllowedError") });
  const result = await t.controller.start(PEER, "audio");
  assert.equal(result.ok, false);
  assert.equal(t.controller.state, "failed");
  assert.equal(t.controller.snapshot().reason, "media");
  assert.deepEqual(t.log.media, [true, false]);
  const u = setup({ media: new Error("NotAllowedError") });
  await u.controller.onSignal(incoming({ k: "offer", c: callId, media: "audio", fp: FP, sdp: sdp() }));
  assert.equal(await u.controller.accept(), false);
  assert.equal(u.controller.snapshot().reason, "media");
  assert.deepEqual(u.log.sent.at(-1), { k: "end", c: callId, why: "decline" });
});

test("dm_call no LAN address leaves the device and none is accepted", async () => {
  const t = setup();
  await t.controller.start(PEER, "audio");
  const pc = t.peers[0];
  pc.onicecandidate({ candidate: { candidate: LAN, sdpMid: "0", sdpMLineIndex: 0 } });
  pc.onicecandidate({ candidate: { candidate: SRFLX, sdpMid: "0", sdpMLineIndex: 0 } });
  pc.onicecandidate({ candidate: null });
  await t.flush();
  const sent = t.log.sent.filter((m) => m.k === "cand");
  assert.deepEqual(sent.map((m) => m.cand), [SRFLX]);
  assert.deepEqual([sent[0].mid, sent[0].idx], ["0", 0]);
  await t.controller.onSignal(incoming({ k: "answer", c: callId, fp: FP, sdp: sdp() }));
  await t.controller.onSignal(incoming({ k: "cand", c: callId, cand: LAN }));
  assert.equal(pc.added.length, 0);
});

test("dm_call a failed signalling link ends a call that is still being set up", async () => {
  const t = setup();
  await t.controller.start(PEER, "audio");
  t.controller.onLinkFailed({ peerKey: "q".repeat(43) });
  assert.equal(t.controller.state, "ringing");
  t.controller.onLinkFailed({ peerKey: PEER });
  assert.equal(t.controller.state, "failed");
  assert.equal(t.controller.snapshot().reason, "signal");
});

test("dm_call mute and camera switches only touch the local tracks", async () => {
  const t = setup();
  await t.controller.start(PEER, "video");
  const [audio, video] = t.streams[0].stream.tracks;
  assert.equal(t.controller.toggleMute(), true);
  assert.deepEqual([audio.enabled, video.enabled], [false, true]);
  assert.equal(t.controller.toggleCamera(), true);
  assert.deepEqual([audio.enabled, video.enabled], [false, false]);
  t.controller.toggleMute(); t.controller.toggleCamera();
  assert.deepEqual([audio.enabled, video.enabled], [true, true]);
  const a = setup();
  await a.controller.start(PEER, "audio");
  assert.equal(a.controller.toggleCamera(), false, "a voice call has no camera to switch");
});

test("dm_call pure helpers agree with the Rust rules", () => {
  assert.ok(validCallId(newCallId()) && !validCallId("abc") && !validCallId("G".repeat(32)));
  assert.equal(fingerprintOf(sdp()), FP);
  assert.equal(fingerprintOf(sdp(FP) + `a=fingerprint:sha-256 ${OTHER_FP}\r\n`), null);
  assert.ok(sdpMatchesFingerprint(sdp(FP.toLowerCase()), FP) === true);
  assert.ok(!sdpMatchesFingerprint(sdp(), OTHER_FP) && !sdpMatchesFingerprint("v=0\r\n", FP) && !sdpMatchesFingerprint(sdp(), "nope"));
  assert.ok(!scrubSdp(sdp(FP, "a=candidate:1\r\na=end-of-candidates\r\n")).includes("candidate"));
  for (const ok of [SRFLX, "candidate:1 1 udp 2113937151 93.184.216.34 5000 typ host generation 0", "candidate:2 1 udp 2113937151 2001:db8::1 5000 typ host",
    "candidate:3 1 udp 2113937151 5a3c1f9e-aaaa-bbbb-cccc-0123456789ab.local 5000 typ host"]) assert.ok(candidateAllowed(ok), ok);
  for (const bad of [LAN, "candidate:1 1 udp 1 10.0.0.2 5000 typ host", "candidate:1 1 udp 1 172.16.0.9 5000 typ host", "candidate:1 1 udp 1 100.64.1.1 5000 typ host",
    "candidate:1 1 udp 1 169.254.1.1 5000 typ host", "candidate:1 1 udp 1 127.0.0.1 5000 typ host", "candidate:1 1 udp 1 fe80::1 5000 typ host",
    "candidate:1 1 udp 1 fd00::1 5000 typ host", "candidate:1 1 udp 1 ::1 5000 typ host", "candidate:1 1 tcp 1 8.8.8.8 9 typ host tcptype passive",
    "candidate:1 1 udp 1 8.8.8.8 9 typ relay raddr 1.1.1.1 rport 9", "candidate:1 1 udp 1 8.8.8.8 9 typ prflx", "candidate:1 1 udp 1 evil.example.com 9 typ host",
    "candidate:1 1 udp 1 x.local 9 typ srflx", "a=candidate:1 1 udp 1 8.8.8.8 9 typ host", "candidate:1 1 udp 1 8.8.8.8 notaport typ host", "", null]) assert.ok(!candidateAllowed(bad), String(bad));
});
