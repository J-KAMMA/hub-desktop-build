// 1対1の通話（docs/hub-calls/DESIGN.md）。DOM は持たない。状態機械と、WebRTC を動かす制御だけ。
// 呼び出し・応答・接続候補・終了は、端末どうしの DM の通路（dm_call_signal）だけで運ぶ。サーバーも Media Tracker も使わない。
// 直接つなぐだけ（TURN なし）。公開の STUN は自分のアドレスを知るためだけに使う。履歴は端末の中に一行だけ（dm_call_log）。
export const STUN_URL = "stun:stun.cloudflare.com:3478";
export const ICE_TIMEOUT_MS = 20_000;
export const RING_TIMEOUT_MS = 45_000;
export const RESET_AFTER_MS = 5_000;
const MAX_QUEUED_CANDIDATES = 32;
export const EARLY_CANDIDATE_MS = 5_000;

const HEX32 = /^[0-9a-f]{32}$/u;
const FINGERPRINT = /^[0-9A-F]{2}(?::[0-9A-F]{2}){31}$/u;

// ---------------------------------------------------------------------------
// 純粋な部品（Rust の dm_call.rs と同じ規則。どちらも同じ表で試す）
// ---------------------------------------------------------------------------
export function newCallId(cryptoApi = globalThis.crypto) {
  const bytes = new Uint8Array(16);
  cryptoApi.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

export const validCallId = (value) => typeof value === "string" && HEX32.test(value);

export function fingerprintsOf(sdp) {
  const found = [];
  for (const line of String(sdp ?? "").split(/\r?\n/u)) {
    const match = /^a=fingerprint:(\S+) (\S+)\s*$/u.exec(line);
    if (match) found.push({ hash: match[1].toLowerCase(), value: match[2].toUpperCase() });
  }
  return found;
}

/** SDP の指紋は sha-256 だけで、全部が署名つきの通信で届いた fp と同じであること。 */
export function sdpMatchesFingerprint(sdp, fp) {
  if (typeof fp !== "string" || !FINGERPRINT.test(fp)) return false;
  const found = fingerprintsOf(sdp);
  return found.length > 0 && found.every((item) => item.hash === "sha-256" && item.value === fp);
}

export function fingerprintOf(sdp) {
  const found = fingerprintsOf(sdp);
  return found.length && found.every((item) => item.hash === "sha-256" && item.value === found[0].value) ? found[0].value : null;
}

/** 接続候補は SDP に入れない。1つずつ、通すものだけを別に送る。 */
export function scrubSdp(sdp) {
  return String(sdp ?? "").split(/\r?\n/u).filter((line) => !line.startsWith("a=candidate:") && !line.startsWith("a=end-of-candidates")).join("\r\n");
}

function publicV4(text) {
  const parts = text.split(".");
  if (parts.length !== 4 || parts.some((p) => !/^\d{1,3}$/u.test(p) || Number(p) > 255)) return null;
  const [a, b, c] = parts.map(Number);
  if (a === 0 || a === 10 || a === 127 || a >= 224) return false; // 224/4 multicast と 240/4 予約
  if (a === 100 && b >= 64 && b < 128) return false;
  if (a === 169 && b === 254) return false;
  if (a === 172 && b >= 16 && b < 32) return false;
  if (a === 192 && b === 168) return false;
  if (a === 198 && (b === 18 || b === 19)) return false;
  if (a === 192 && b === 0 && c === 0) return false;
  return true;
}
// IPv6 を 8 個の 16 ビットに開く（末尾の a.b.c.d も扱う）。読めなければ null。
function parseV6(text) {
  if (!/^[0-9a-f:.]+$/iu.test(text) || !text.includes(":")) return null;
  let head = text, tail = [];
  const dotted = /(\d+\.\d+\.\d+\.\d+)$/u.exec(text);
  if (dotted) {
    const v4 = dotted[1].split(".").map(Number);
    if (v4.some((n) => n > 255)) return null;
    tail = [(v4[0] << 8) | v4[1], (v4[2] << 8) | v4[3]];
    head = text.slice(0, text.length - dotted[1].length);
    if (!head.endsWith(":")) return null;
    head = head.endsWith("::") ? head : head.slice(0, -1);
  }
  const halves = head.split("::");
  if (halves.length > 2) return null;
  const toNums = (part) => (part === "" ? [] : part.split(":").map((h) => (/^[0-9a-f]{1,4}$/iu.test(h) ? parseInt(h, 16) : NaN)));
  const left = toNums(halves[0]), right = halves.length === 2 ? toNums(halves[1]) : [];
  const groups = halves.length === 2 ? [...left, ...Array(8 - left.length - right.length - tail.length).fill(0), ...right, ...tail] : [...left, ...tail];
  if (groups.length !== 8 || groups.some((n) => !Number.isInteger(n) || n < 0 || n > 0xffff)) return null;
  return groups;
}
const v4Of = (hi, lo) => `${hi >> 8}.${hi & 255}.${lo >> 8}.${lo & 255}`;
function publicV6(text) {
  const g = parseV6(text);
  if (!g) return null;
  // IPv4 を運ぶ形は、その IPv4 で判定する：mapped、互換、NAT64（64:ff9b::/96）、6to4。NAT64 の局所用は断る。
  if (g.slice(0, 5).every((n) => n === 0) && g[5] === 0xffff) return publicV4(v4Of(g[6], g[7]));
  if (g.slice(0, 6).every((n) => n === 0) && !(g[6] === 0 && g[7] <= 1)) return publicV4(v4Of(g[6], g[7]));
  if (g[0] === 0x64 && g[1] === 0xff9b) return g.slice(2, 6).every((n) => n === 0) && publicV4(v4Of(g[6], g[7]));
  if (g[0] === 0x2002) return publicV4(v4Of(g[1], g[2]));
  if (g.every((n) => n === 0) || (g.slice(0, 7).every((n) => n === 0) && g[7] === 1)) return false;
  if ((g[0] & 0xfe00) === 0xfc00 || (g[0] & 0xffc0) === 0xfe80 || (g[0] & 0xffc0) === 0xfec0 || (g[0] & 0xff00) === 0xff00) return false;
  return true;
}

/** 端末の外へ出してよい候補。UDP の host / srflx で、公開されたアドレスか mDNS 名のものだけ（LAN のアドレスは出さない）。 */
export function candidateAllowed(candidate) {
  if (typeof candidate !== "string" || !candidate || candidate.length > 512 || /[\r\n\0]/u.test(candidate)) return false;
  const parts = candidate.split(" ");
  if (parts.length < 8 || !/^candidate:[A-Za-z0-9+/]*$/u.test(parts[0])) return false;
  if (parts[2] !== "udp" || parts[6] !== "typ" || !["host", "srflx"].includes(parts[7])) return false;
  if (!/^\d+$/u.test(parts[1]) || !/^\d+$/u.test(parts[3]) || !/^\d+$/u.test(parts[5]) || Number(parts[5]) > 65535) return false;
  const address = parts[4];
  const v4 = publicV4(address);
  if (v4 !== null) return v4;
  const v6 = publicV6(address);
  if (v6 !== null) return v6;
  return parts[7] === "host" && address.length <= 64 && /^[A-Za-z0-9.-]+\.local$/u.test(address);
}

// ---------------------------------------------------------------------------
// 状態機械：idle → ringing → connecting → in-call → ended / failed
// ---------------------------------------------------------------------------
const TABLE = {
  idle: { "start-out": "ringing", "ring-in": "ringing", refuse: "failed" },
  ringing: { answered: "connecting", accept: "connecting", end: "ended", timeout: "ended", fail: "failed" },
  connecting: { connected: "in-call", end: "ended", fail: "failed", timeout: "failed" },
  "in-call": { end: "ended", fail: "failed" },
  ended: { reset: "idle" },
  failed: { reset: "idle" },
};

export function createCallMachine({ onChange = () => {} } = {}) {
  let current = { state: "idle", dir: null, media: "audio", peerKey: null, callId: null, reason: null, connected: false };
  const snapshot = () => ({ ...current });
  function send(event, patch = {}) {
    const next = TABLE[current.state]?.[event];
    if (!next) return false;
    current = { ...current, ...patch, state: next };
    if (event === "connected") current.connected = true;
    if (event === "timeout" && next === "failed" && !current.reason) current.reason = "ice_timeout";
    if (next === "idle") current = { state: "idle", dir: null, media: "audio", peerKey: null, callId: null, reason: null, connected: false };
    onChange(snapshot());
    return true;
  }
  /** 履歴に残す一行の結果。つながったことがあれば ended、なければ missed。 */
  const outcome = () => (current.connected ? "ended" : "missed");
  return { send, snapshot, outcome, get state() { return current.state; } };
}

// ---------------------------------------------------------------------------
// 制御
// ---------------------------------------------------------------------------
const codeOf = (error) => (typeof error === "string" ? error : String(error?.code ?? error?.message ?? error?.error ?? ""));

/**
 * invoke: Tauri の命令。createPeer(config): RTCPeerConnection 相当。getUserMedia(constraints): MediaStream 相当。
 * onChange(snapshot): 画面の描き直し。onLogged(peerKey): 履歴を書いたあとの再読み込み。
 */
export function createCallController({
  invoke, createPeer, getUserMedia, onChange = () => {}, onLogged = () => {},
  setTimer = (fn, ms) => setTimeout(fn, ms), clearTimer = (id) => clearTimeout(id), newId = newCallId, now = () => Date.now(),
}) {
  if (typeof invoke !== "function" || typeof createPeer !== "function" || typeof getUserMedia !== "function") throw new Error("dm_call_invalid");
  let machine, session = null, destroyed = false, resetTimer = null;
  let localStream = null, remoteStream = null, muted = false, cameraOff = false;
  // 申し出より先に届いた接続候補は、5 秒だけ置いておく。
  let early = [];

  const view = () => ({ ...machine.snapshot(), muted, cameraOff, localStream, remoteStream });
  const emit = () => { if (!destroyed) onChange(view()); };
  machine = createCallMachine({ onChange: emit });

  const clearTimers = () => { if (session) { for (const key of ["ring", "ice"]) { if (session[key]) clearTimer(session[key]); session[key] = null; } } };
  async function signal(body) {
    if (!session) return false;
    try { await invoke("dm_call_signal", { peerKey: session.peerKey, body: JSON.stringify(body) }); return true; } catch { return false; }
  }
  const sendEnd = (why) => (session?.signalled || session?.dir === "in") ? signal({ k: "end", c: session.callId, why }) : Promise.resolve(false);

  function release() {
    clearTimers();
    if (session?.pc) { try { session.pc.close(); } catch { /* */ } }
    for (const stream of [localStream]) for (const track of stream?.getTracks?.() ?? []) { try { track.stop(); } catch { /* */ } }
    localStream = null; remoteStream = null; muted = false; cameraOff = false;
    void Promise.resolve(invoke("dm_call_media", { open: false })).catch(() => {});
  }
  function scheduleReset() {
    if (resetTimer) clearTimer(resetTimer);
    resetTimer = setTimer(() => { resetTimer = null; dismiss(); }, RESET_AFTER_MS);
  }
  function log() {
    const kept = session;
    if (!kept?.peerKey || !kept.callId) return;
    void Promise.resolve(invoke("dm_call_log", { peerKey: kept.peerKey, callId: kept.callId, mine: kept.dir === "out", outcome: machine.outcome() }))
      .then(() => onLogged(kept.peerKey)).catch(() => {});
  }
  function finish(event, patch = {}) {
    if (!session) return false;
    const ok = machine.send(event, patch);
    if (!ok) return false;
    release(); log(); scheduleReset();
    session.closed = true;
    return true;
  }
  const fail = (reason, why = "failed") => { void sendEnd(why); return finish("fail", { reason }); };

  // 行き違いで負けた自分の呼び出し：何も送らず、履歴にも残さず、静かに片付ける。
  function abandon() {
    if (!session) return;
    session.closed = true;
    release();
    machine.send("end");
    dismiss();
  }

  /** 相手をブロックした・匿名モードになった：通話中なら切る（相手が分かっているときはその相手だけ）。 */
  function abort(peerKey) {
    if (!session || session.closed || (peerKey && session.peerKey !== peerKey)) return false;
    return hangup();
  }

  function dismiss() {
    if (resetTimer) { clearTimer(resetTimer); resetTimer = null; }
    machine.send("reset");
    session = null;
    emit();
  }

  function startIceTimer(mine) {
    session.ice = setTimer(() => {
      if (session !== mine || machine.state !== "connecting") return;
      void sendEnd("failed");
      finish("timeout", { reason: "ice_timeout" });
    }, ICE_TIMEOUT_MS);
  }
  function startRingTimer(mine, why) {
    session.ring = setTimer(() => {
      if (session !== mine || machine.state !== "ringing") return;
      void sendEnd(why);
      finish("timeout");
    }, RING_TIMEOUT_MS);
  }

  async function verifyRemoteCertificate(pc, fp) {
    // ブラウザの DTLS が SDP の指紋で相手を確かめる。その指紋は署名つきの通信で届いたものと同じと確かめてあるので、
    // ここでは実際に使われた証明書の指紋が fp と同じかをもう一度見る（見えないときは、ブラウザの検証に任せる）。
    try {
      const stats = await pc.getStats();
      const byId = new Map(); stats.forEach((report) => byId.set(report.id, report));
      for (const report of byId.values()) {
        if (report.type !== "transport" || !report.remoteCertificateId) continue;
        const cert = byId.get(report.remoteCertificateId);
        if (cert?.fingerprint) return String(cert.fingerprint).toUpperCase() === fp;
      }
    } catch { /* */ }
    return true;
  }

  function wirePeer(mine) {
    const pc = createPeer({ iceServers: [{ urls: STUN_URL }], iceTransportPolicy: "all", bundlePolicy: "max-bundle" });
    mine.pc = pc;
    pc.onicecandidate = (event) => {
      const cand = event?.candidate;
      if (!cand || session !== mine || mine.closed) return;
      const text = cand.candidate;
      if (!candidateAllowed(text)) return;
      void signal({ k: "cand", c: mine.callId, cand: text, ...(cand.sdpMid ? { mid: cand.sdpMid } : {}), ...(Number.isInteger(cand.sdpMLineIndex) ? { idx: cand.sdpMLineIndex } : {}) });
    };
    pc.ontrack = (event) => {
      if (session !== mine) return;
      remoteStream = event.streams?.[0] ?? remoteStream;
      emit();
    };
    pc.onconnectionstatechange = () => {
      if (session !== mine || mine.closed) return;
      if (pc.connectionState === "connected" && machine.state === "connecting") {
        void verifyRemoteCertificate(pc, mine.fp).then((same) => {
          if (session !== mine || mine.closed) return;
          if (!same) { fail("fingerprint"); return; }
          if (mine.ice) { clearTimer(mine.ice); mine.ice = null; }
          machine.send("connected");
        });
      } else if (pc.connectionState === "failed") {
        fail("ice_failed");
      }
    };
    return pc;
  }

  async function openMedia(media) {
    await invoke("dm_call_media", { open: true });
    localStream = await getUserMedia({ audio: true, video: media === "video" });
    muted = false; cameraOff = false;
  }
  function addTracks(pc) { for (const track of localStream.getTracks()) pc.addTrack(track, localStream); }

  async function drainQueue(mine) {
    const queued = mine.queue.splice(0);
    for (const item of queued) { try { await mine.pc.addIceCandidate(item); } catch { /* 古い候補は捨てる */ } }
  }

  // --- 操作 ---------------------------------------------------------------

  async function needsNotice() {
    try { return (await invoke("dm_call_notice", { ack: false })) !== true; } catch { return true; }
  }
  async function acknowledgeNotice() {
    try { await invoke("dm_call_notice", { ack: true }); return true; } catch { return false; }
  }

  async function start(peerKey, media = "audio") {
    if (session?.closed) dismiss();
    if (destroyed || machine.state !== "idle" || session) return { ok: false, error: "busy" };
    if (!["audio", "video"].includes(media)) return { ok: false, error: "media" };
    if (await needsNotice()) return { ok: false, error: "notice" };
    if (machine.state !== "idle" || session) return { ok: false, error: "busy" };
    const mine = { peerKey, dir: "out", media, callId: newId(), pc: null, queue: [], remoteSet: false, signalled: false, closed: false, fp: null, ring: null, ice: null };
    session = mine;
    let check;
    try { check = await invoke("dm_call_check", { peerKey }); } catch (failure) { check = { ok: false, reason: codeOf(failure) || "failed" }; }
    if (session !== mine) return { ok: false, error: "cancelled" };
    if (!check?.ok) {
      mine.closed = true;
      machine.send("refuse", { dir: "out", media, peerKey, callId: mine.callId, reason: String(check?.reason ?? "failed") });
      scheduleReset();
      return { ok: false, error: check?.reason ?? "failed" };
    }
    machine.send("start-out", { dir: "out", media, peerKey, callId: mine.callId, reason: null });
    try {
      await openMedia(media);
      if (session !== mine || mine.closed) { release(); return { ok: false, error: "cancelled" }; }
      const pc = wirePeer(mine);
      addTracks(pc);
      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      if (session !== mine || mine.closed) return { ok: false, error: "cancelled" };
      const sdp = scrubSdp(pc.localDescription?.sdp ?? offer.sdp);
      const fp = fingerprintOf(sdp);
      if (!fp) throw new Error("fingerprint");
      mine.signalled = true;
      const sent = await signal({ k: "offer", c: mine.callId, media, fp, sdp });
      if (!sent) { fail("signal"); return { ok: false, error: "signal" }; }
      startRingTimer(mine, "cancel");
      emit();
      return { ok: true, callId: mine.callId };
    } catch (failure) {
      if (session === mine && !mine.closed) fail(codeOf(failure).includes("fingerprint") ? "fingerprint" : "media", "cancel");
      return { ok: false, error: "media" };
    }
  }

  async function accept() {
    const mine = session;
    if (!mine || mine.dir !== "in" || machine.state !== "ringing" || mine.accepting) return false;
    // 初めての通話は、受ける側にも IP アドレスのお知らせを先に見せる。
    if (await needsNotice()) return "notice";
    if (session !== mine || mine.closed || machine.state !== "ringing") return false;
    mine.accepting = true;
    try {
      await openMedia(mine.media);
      if (session !== mine || mine.closed) { release(); return false; }
      const pc = wirePeer(mine);
      addTracks(pc);
      await pc.setRemoteDescription({ type: "offer", sdp: mine.offerSdp });
      mine.remoteSet = true;
      const answer = await pc.createAnswer();
      await pc.setLocalDescription(answer);
      if (session !== mine || mine.closed) return false;
      const sdp = scrubSdp(pc.localDescription?.sdp ?? answer.sdp);
      const fp = fingerprintOf(sdp);
      if (!fp) throw new Error("fingerprint");
      mine.signalled = true;
      if (mine.ring) { clearTimer(mine.ring); mine.ring = null; }
      machine.send("accept");
      startIceTimer(mine);
      if (!(await signal({ k: "answer", c: mine.callId, fp, sdp }))) { fail("signal"); return false; }
      await drainQueue(mine);
      return true;
    } catch (failure) {
      if (session === mine && !mine.closed) {
        const media = !localStream;
        if (machine.state === "ringing") { void sendEnd("decline"); finish("fail", { reason: media ? "media" : "failed" }); } else fail(media ? "media" : "failed");
      }
      return false;
    }
  }

  function decline() {
    if (!session || session.dir !== "in" || machine.state !== "ringing") return false;
    void sendEnd("decline");
    return finish("end");
  }
  function hangup() {
    if (!session) return false;
    const state = machine.state;
    if (state === "ringing") return session.dir === "in" ? decline() : (void sendEnd("cancel"), finish("end"));
    if (state === "connecting" || state === "in-call") { void sendEnd("hangup"); return finish("end"); }
    return false;
  }

  function toggleMute() {
    if (!localStream) return muted;
    muted = !muted;
    for (const track of localStream.getAudioTracks?.() ?? localStream.getTracks().filter((t) => t.kind === "audio")) track.enabled = !muted;
    emit();
    return muted;
  }
  function toggleCamera() {
    if (!localStream || machine.snapshot().media !== "video") return cameraOff;
    cameraOff = !cameraOff;
    for (const track of localStream.getVideoTracks?.() ?? localStream.getTracks().filter((t) => t.kind === "video")) track.enabled = !cameraOff;
    emit();
    return cameraOff;
  }

  // --- 受信 ---------------------------------------------------------------

  async function onSignal(payload) {
    if (destroyed) return;
    const peerKey = payload?.peerKey;
    let body;
    try { body = typeof payload?.body === "string" ? JSON.parse(payload.body) : null; } catch { return; }
    if (typeof peerKey !== "string" || !body || typeof body !== "object" || !validCallId(body.c)) return;

    if (body.k === "offer") {
      // 終わった通話の名残（リセット待ち）は、新しい呼び出しの邪魔をしない。
      if (session?.closed) dismiss();
      if (session && !session.closed && machine.state === "ringing" && session.dir === "out" && session.peerKey === peerKey && !session.accepting) {
        // 行き違い：同じ相手と同時に掛け合った。小さい通話 ID のほうを残し、もう一方は何も言わずに捨てる。
        if (body.c >= session.callId) return;
        abandon();
      }
      if ((session && !session.closed) || machine.state !== "idle") {
        // 通話中・呼び出し中の人へは話し中を返す（同じ相手の再送は無視）。
        if (!(session && session.callId === body.c)) {
          try { await invoke("dm_call_signal", { peerKey, body: JSON.stringify({ k: "end", c: body.c, why: "busy" }) }); } catch { /* */ }
        }
        return;
      }
      if (!["audio", "video"].includes(body.media) || !sdpMatchesFingerprint(body.sdp, body.fp)) return;
      const mine = { peerKey, dir: "in", media: body.media, callId: body.c, pc: null, queue: [], remoteSet: false, signalled: false, closed: false, fp: body.fp, offerSdp: body.sdp, ring: null, ice: null };
      session = mine;
      const cutoff = now() - EARLY_CANDIDATE_MS;
      mine.queue.push(...early.filter((e) => e.peerKey === peerKey && e.c === body.c && e.at >= cutoff).map((e) => e.item).slice(0, MAX_QUEUED_CANDIDATES));
      early = [];
      machine.send("ring-in", { dir: "in", media: body.media, peerKey, callId: body.c, reason: null });
      startRingTimer(mine, "decline");
      return;
    }

    const mine = session;
    if (!mine || mine.closed || mine.peerKey !== peerKey || mine.callId !== body.c) {
      // 申し出より先に着いた候補は、短い間だけ置いておく。
      if (body.k === "cand" && typeof body.cand === "string" && candidateAllowed(body.cand)) {
        const at = now();
        early = early.filter((e) => e.at >= at - EARLY_CANDIDATE_MS);
        if (early.length < MAX_QUEUED_CANDIDATES) early.push({ peerKey, c: body.c, at, item: { candidate: body.cand, sdpMid: typeof body.mid === "string" ? body.mid : null, sdpMLineIndex: Number.isInteger(body.idx) ? body.idx : null } });
      }
      return;
    }

    if (body.k === "answer") {
      if (mine.dir !== "out" || machine.state !== "ringing" || !sdpMatchesFingerprint(body.sdp, body.fp)) return;
      mine.fp = body.fp;
      try {
        await mine.pc.setRemoteDescription({ type: "answer", sdp: body.sdp });
        if (session !== mine || mine.closed) return;
        mine.remoteSet = true;
        if (mine.ring) { clearTimer(mine.ring); mine.ring = null; }
        machine.send("answered");
        startIceTimer(mine);
        await drainQueue(mine);
      } catch { fail("failed"); }
    } else if (body.k === "cand") {
      if (typeof body.cand !== "string" || !candidateAllowed(body.cand)) return;
      const item = { candidate: body.cand, sdpMid: typeof body.mid === "string" ? body.mid : null, sdpMLineIndex: Number.isInteger(body.idx) ? body.idx : null };
      if (mine.pc && mine.remoteSet) { try { await mine.pc.addIceCandidate(item); } catch { /* */ } }
      else if (mine.queue.length < MAX_QUEUED_CANDIDATES) mine.queue.push(item);
    } else if (body.k === "end") {
      if (body.why === "busy" && mine.dir === "out") finish("fail", { reason: "busy" });
      else if (body.why === "failed" && machine.state !== "ringing") finish("fail", { reason: "ice_failed" });
      else finish("end");
    }
  }

  /** 信号の通路（Tor）が張れなかった。呼び出し中か接続中のときだけ失敗にする。 */
  function onLinkFailed(payload) {
    if (!session || session.peerKey !== payload?.peerKey) return;
    if (machine.state === "ringing" && session.dir === "out") finish("fail", { reason: "signal" });
    else if (machine.state === "connecting") finish("fail", { reason: "signal" });
  }

  async function attach(listen) {
    if (typeof listen !== "function") return;
    const offs = [];
    for (const [name, handler] of [["dm://call", onSignal], ["dm://call-link-failed", onLinkFailed], ["dm://call-abort", (payload) => abort(payload?.peerKey)]]) {
      const off = await listen(name, handler);
      if (typeof off === "function") offs.push(off);
    }
    return () => { for (const off of offs) { try { off(); } catch { /* */ } } };
  }
  function destroy() {
    destroyed = true;
    if (session && !session.closed) { try { void sendEnd("hangup"); } catch { /* */ } release(); }
    if (resetTimer) clearTimer(resetTimer);
  }

  return { start, accept, decline, hangup, abort, toggleMute, toggleCamera, onSignal, onLinkFailed, attach, destroy, dismiss, needsNotice, acknowledgeNotice, snapshot: view, get state() { return machine.state; } };
}
