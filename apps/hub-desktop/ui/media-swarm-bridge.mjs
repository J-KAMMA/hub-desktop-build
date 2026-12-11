// 端末どうしの音声の受け渡し: 窓の WebRTC と Rust の橋（docs/hub-distributed-media/DESIGN.md §5.1・§5.3）。
// 群れの Worker との通信は CSP が外向き fetch を許さないので全部 Rust（media_swarm_net.rs）。この層は
// Rust からのイベントを受け、RTCPeerConnection を作って `hub-media-v1` を開き、既存の MediaSwarmProtocol を回す。
// - 中継のみ（iceTransportPolicy 'relay'）が既定。`relayOnly === false` と明示されたときだけ 'all'。TURN が無ければ作らない。
// - SDP は 48,000 字以下・m=application だけ・sha-256 の指紋がちょうど1つ。信号で受けた SDP の指紋に固定し、接続後も照合する。
// - データチャネルだけ。音声・映像の送受信器（transceiver / track）が現れたら閉じる。文字列と ArrayBuffer 以外は受け取らない。
// - 受け取った断片は照合せず Rust へ生バイトで戻す（照合と保管は Rust）。合わなければ Rust が接続を閉じさせる。
// - 接続の寿命は15分、無通信は60秒。デスクトップのアプリ窓の外（Web 版）では何もしない。
import { MediaSwarmProtocol, MEDIA_LABEL, mediaFingerprint } from './media-swarm-transfer.mjs';

export const LINK_LIFETIME = 15 * 60 * 1000;
export const LINK_IDLE = 60 * 1000;
export const GATHER_TIMEOUT = 15000;
const CONN = /^[0-9a-f]{32}$/;
const REJECTIONS = ['busy', 'missing', 'revoked', 'rate'];

// 中継のみが既定。明示の false だけが直接接続を許す。中継のみで TURN が無ければ作らない（直接へ落とさない）。
export function rtcConfiguration(payload) {
  const relay = payload?.relayOnly !== false;
  const servers = Array.isArray(payload?.iceServers) ? payload.iceServers.slice(0, 8) : [];
  const iceServers = [];
  let turn = false;
  for (const server of servers) {
    const urls = Array.isArray(server?.urls) ? server.urls : [server?.urls];
    if (!urls.length || !urls.every((u) => typeof u === 'string' && /^(stuns?|turns?):[a-zA-Z0-9.-]+(:[0-9]{1,5})?(\?transport=(udp|tcp))?$/.test(u) && u.length <= 256)) throw Error('ice');
    const isTurn = urls.some((u) => u.startsWith('turn'));
    if (isTurn && (typeof server.username !== 'string' || typeof server.credential !== 'string' || !server.username || !server.credential)) throw Error('ice');
    turn ||= isTurn;
    iceServers.push(isTurn ? { urls, username: server.username, credential: server.credential } : { urls });
  }
  if (relay && !turn) throw Error('relay_unavailable');
  return { iceServers, iceTransportPolicy: relay ? 'relay' : 'all', bundlePolicy: 'max-bundle' };
}

export const gather = (pc, timers) => new Promise((resolve, reject) => {
  if (pc.iceGatheringState === 'complete') return resolve();
  const done = () => { if (pc.iceGatheringState === 'complete') { timers.clear(timer); pc.removeEventListener('icegatheringstatechange', done); resolve(); } };
  const timer = timers.set(() => { pc.removeEventListener('icegatheringstatechange', done); reject(Error('gather')); }, GATHER_TIMEOUT);
  pc.addEventListener('icegatheringstatechange', done);
});

// 窓がアプリ（Tauri）の主窓でなければ null（Web 版は何も足さない）。
export async function startMediaSwarmBridge({ invoke, listen, RTCPeerConnection, timers = { set: (f, ms) => setTimeout(f, ms), clear: (t) => clearTimeout(t) } } = {}) {
  if (typeof invoke !== 'function' || typeof listen !== 'function' || typeof RTCPeerConnection !== 'function') return null;
  const links = new Map();
  const send = (name, args) => Promise.resolve().then(() => invoke(name, args)).catch(() => {});

  // 接続を片付ける。Rust から閉じるよう言われたとき以外は、Rust へ閉じたことを知らせる。
  function close(conn, notify = true) {
    const link = links.get(conn);
    if (!link) return;
    links.delete(conn);
    timers.clear(link.life); timers.clear(link.idle);
    try { link.proto?.bye(); } catch { /* 閉じる途中 */ }
    try { link.channel?.close(); } catch { /* 閉じる途中 */ }
    try { link.pc.close(); } catch { /* 閉じる途中 */ }
    if (notify) void send('media_swarm_closed', { conn });
  }
  const touch = (link) => { timers.clear(link.idle); link.idle = timers.set(() => close(link.conn), LINK_IDLE); };
  const fail = (conn, reason, rid) => { void send('media_swarm_fail', { conn, rid: rid ?? null, reason }); close(conn, false); };

  const pinned = (link) => {
    const remote = link.pc.remoteDescription?.sdp;
    return typeof remote === 'string' && mediaFingerprint(remote) === link.pin;
  };

  function attach(link, channel) {
    link.channel = channel;
    channel.binaryType = 'arraybuffer';
    channel.onopen = () => {
      try {
        if (channel.label !== MEDIA_LABEL || !link.pin || !pinned(link)) throw Error('pin');
        if (link.pc.getTransceivers().length !== 0) throw Error('media');
        link.proto = new MediaSwarmProtocol({
          channel: { send: (data) => channel.send(data), close: () => channel.close() },
          swarm: link.swarm, revision: link.revision, digest: link.digest,
          serve: (index) => Promise.resolve(invoke('media_swarm_serve', { conn: link.conn, index }))
            .then((bytes) => new Uint8Array(bytes))
            .catch((error) => ({ reject: REJECTIONS.includes(String(error)) ? String(error) : 'missing' })),
        });
        link.proto.onReady = () => { void Promise.resolve(invoke('media_swarm_ready', { conn: link.conn })).catch(() => close(link.conn)); };
        for (const early of link.early.splice(0)) link.proto.onMessage(early);
      } catch { fail(link.conn, 'channel'); }
    };
    channel.onmessage = (event) => {
      const data = event.data;
      if (typeof data !== 'string' && !(data instanceof ArrayBuffer)) return fail(link.conn, 'protocol');
      touch(link);
      if (link.proto) link.proto.onMessage(data); else if (link.early.length < 8) link.early.push(data);
    };
    channel.onclose = () => close(link.conn);
    channel.onerror = () => close(link.conn);
  }

  async function onConnect(p) {
    const conn = p?.conn;
    if (typeof conn !== 'string' || !CONN.test(conn) || links.has(conn)) return;
    let pc;
    try { pc = new RTCPeerConnection(rtcConfiguration(p)); } catch { return void send('media_swarm_fail', { conn, rid: null, reason: 'config' }); }
    const link = { conn, pc, role: p.role, swarm: p.swarm, revision: p.revision, digest: p.digest, pin: null, channel: null, proto: null, early: [] };
    links.set(conn, link);
    link.life = timers.set(() => close(conn), LINK_LIFETIME);
    touch(link);
    pc.ontrack = () => fail(conn, 'media');
    pc.onconnectionstatechange = () => { if (['failed', 'closed'].includes(pc.connectionState)) close(conn); };
    try {
      if (p.role === 'offer') {
        attach(link, pc.createDataChannel(MEDIA_LABEL, { ordered: true }));
        await pc.setLocalDescription(await pc.createOffer());
        await gather(pc, timers);
        const sdp = pc.localDescription.sdp;
        mediaFingerprint(sdp);
        await invoke('media_swarm_signal_out', { conn, kind: 'offer', sdp });
      } else if (p.role === 'answer') {
        pc.ondatachannel = (event) => {
          if (link.channel || event.channel.label !== MEDIA_LABEL) { try { event.channel.close(); } catch { /* 閉じる途中 */ } return fail(conn, 'channel'); }
          attach(link, event.channel);
        };
        link.pin = mediaFingerprint(p.offer);
        await pc.setRemoteDescription({ type: 'offer', sdp: p.offer });
        if (!pinned(link)) throw Error('pin');
        await pc.setLocalDescription(await pc.createAnswer());
        await gather(pc, timers);
        const sdp = pc.localDescription.sdp;
        mediaFingerprint(sdp);
        await invoke('media_swarm_signal_out', { conn, kind: 'answer', sdp });
      } else throw Error('role');
    } catch { fail(conn, 'connect'); }
  }

  async function onSignal(p) {
    const link = links.get(p?.conn);
    if (!link || link.role !== 'offer' || link.pin || p.kind !== 'answer') return;
    try {
      link.pin = mediaFingerprint(p.sdp);
      await link.pc.setRemoteDescription({ type: 'answer', sdp: p.sdp });
      if (!pinned(link)) throw Error('pin');
    } catch { fail(link.conn, 'pin'); }
  }

  function onRequest(p) {
    const link = links.get(p?.conn);
    if (!link?.proto || !Number.isSafeInteger(p.rid) || !Number.isSafeInteger(p.index)) return;
    touch(link);
    link.proto.request(p.index)
      .then((piece) => invoke('media_swarm_piece', piece, { headers: { 'x-conn': link.conn, 'x-rid': String(p.rid) } }))
      .catch((error) => void send('media_swarm_fail', { conn: link.conn, rid: p.rid, reason: String(error?.message ?? 'failed') }));
  }

  const unlisten = await Promise.all([
    listen('media-swarm:connect', (payload) => void onConnect(payload)),
    listen('media-swarm:signal', (payload) => void onSignal(payload)),
    listen('media-swarm:request', (payload) => onRequest(payload)),
    listen('media-swarm:close', (payload) => close(payload?.conn, false)),
  ]);
  // 橋がつながったことを Rust へ知らせてから、群れに入れる（それまでは Rust は群れの Worker に触れない）。
  const status = await invoke('media_swarm_attach');
  return {
    status,
    links: () => links.size,
    stop() { for (const conn of [...links.keys()]) close(conn); for (const off of unlisten) { try { off?.(); } catch { /* 解除済み */ } } },
  };
}
