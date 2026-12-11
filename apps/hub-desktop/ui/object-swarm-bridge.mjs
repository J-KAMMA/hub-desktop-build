// 端末どうしの公開投稿の受け渡し：窓の WebRTC と Rust の橋（object_swarm.rs）。音楽の橋（media-swarm-bridge.mjs）と同じ作りで、
// データチャネルは `hub-object-v1`。群れの Worker との通信は CSP が外向き fetch を許さないので全部 Rust。この層は Rust からのイベントを受け、
// RTCPeerConnection を作って `hub-object-v1` を開き、ObjectSwarmProtocol を回す。
// - 中継のみ（iceTransportPolicy 'relay'）が既定。`relayOnly === false` と明示されたときだけ 'all'。TURN が無ければ作らない。
// - SDP は 48,000 字以下・m=application だけ・sha-256 の指紋がちょうど1つ。信号で受けた SDP の指紋に固定し、接続後も照合する。
// - データチャネルだけ。音声・映像の送受信器（transceiver / track）が現れたら閉じる。文字列以外は受け取らない。
// - 受け取った一式は検査せず Rust へ戻す（検査と保管は Rust）。接続の寿命は5分、無通信は60秒。
// - デスクトップのアプリ窓の外（Web 版）では何もしない。
import { ObjectSwarmProtocol, OBJECT_LABEL } from './object-swarm-transfer.mjs';
import { mediaFingerprint } from './media-swarm-transfer.mjs';
import { gather, rtcConfiguration } from './media-swarm-bridge.mjs';

export const LINK_LIFETIME = 5 * 60 * 1000;
export const LINK_IDLE = 60 * 1000;
const CONN = /^[0-9a-f]{32}$/;
const REJECTIONS = ['busy', 'missing', 'rate'];

export async function startObjectSwarmBridge({ invoke, listen, RTCPeerConnection, timers = { set: (f, ms) => setTimeout(f, ms), clear: (t) => clearTimeout(t) } } = {}) {
  if (typeof invoke !== 'function' || typeof listen !== 'function' || typeof RTCPeerConnection !== 'function') return null;
  const links = new Map();
  const send = (name, args) => Promise.resolve().then(() => invoke(name, args)).catch(() => {});

  function close(conn, notify = true) {
    const link = links.get(conn);
    if (!link) return;
    links.delete(conn);
    timers.clear(link.life); timers.clear(link.idle);
    try { link.proto?.bye(); } catch { /* 閉じる途中 */ }
    try { link.channel?.close(); } catch { /* 閉じる途中 */ }
    try { link.pc.close(); } catch { /* 閉じる途中 */ }
    if (notify) void send('object_swarm_closed', { conn });
  }
  const touch = (link) => { timers.clear(link.idle); link.idle = timers.set(() => close(link.conn), LINK_IDLE); };
  const fail = (conn, reason, rid) => { void send('object_swarm_fail', { conn, rid: rid ?? null, reason }); close(conn, false); };
  const pinned = (link) => {
    const remote = link.pc.remoteDescription?.sdp;
    return typeof remote === 'string' && mediaFingerprint(remote) === link.pin;
  };

  function attach(link, channel) {
    link.channel = channel;
    channel.onopen = () => {
      try {
        if (channel.label !== OBJECT_LABEL || !link.pin || !pinned(link)) throw Error('pin');
        if (link.pc.getTransceivers().length !== 0) throw Error('media');
        link.proto = new ObjectSwarmProtocol({
          channel: { send: (data) => channel.send(data), close: () => channel.close() },
          swarm: link.swarm,
          serve: () => Promise.resolve(invoke('object_swarm_serve', { conn: link.conn })).catch((error) => { throw REJECTIONS.includes(String(error)) ? String(error) : 'missing'; }),
        });
        link.proto.onReady = () => { void Promise.resolve(invoke('object_swarm_ready', { conn: link.conn })).catch(() => close(link.conn)); };
        for (const early of link.early.splice(0)) link.proto.onMessage(early);
      } catch { fail(link.conn, 'channel'); }
    };
    channel.onmessage = (event) => {
      const data = event.data;
      if (typeof data !== 'string') return fail(link.conn, 'protocol');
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
    try { pc = new RTCPeerConnection(rtcConfiguration(p)); } catch { return void send('object_swarm_fail', { conn, rid: null, reason: 'config' }); }
    const link = { conn, pc, role: p.role, swarm: p.swarm, pin: null, channel: null, proto: null, early: [] };
    links.set(conn, link);
    link.life = timers.set(() => close(conn), LINK_LIFETIME);
    touch(link);
    pc.ontrack = () => fail(conn, 'media');
    pc.onconnectionstatechange = () => { if (['failed', 'closed'].includes(pc.connectionState)) close(conn); };
    try {
      if (p.role === 'offer') {
        attach(link, pc.createDataChannel(OBJECT_LABEL, { ordered: true }));
        await pc.setLocalDescription(await pc.createOffer());
        await gather(pc, timers);
        const sdp = pc.localDescription.sdp;
        mediaFingerprint(sdp);
        await invoke('object_swarm_signal_out', { conn, kind: 'offer', sdp });
      } else if (p.role === 'answer') {
        pc.ondatachannel = (event) => {
          if (link.channel || event.channel.label !== OBJECT_LABEL) { try { event.channel.close(); } catch { /* 閉じる途中 */ } return fail(conn, 'channel'); }
          attach(link, event.channel);
        };
        link.pin = mediaFingerprint(p.offer);
        await pc.setRemoteDescription({ type: 'offer', sdp: p.offer });
        if (!pinned(link)) throw Error('pin');
        await pc.setLocalDescription(await pc.createAnswer());
        await gather(pc, timers);
        const sdp = pc.localDescription.sdp;
        mediaFingerprint(sdp);
        await invoke('object_swarm_signal_out', { conn, kind: 'answer', sdp });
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
    if (!link?.proto || !Number.isSafeInteger(p.rid)) return;
    touch(link);
    link.proto.request()
      .then((bundle) => invoke('object_swarm_bundle', { conn: link.conn, rid: p.rid, posts: bundle.posts, tombs: bundle.tombs }))
      .catch((error) => void send('object_swarm_fail', { conn: link.conn, rid: p.rid, reason: String(error?.message ?? 'failed') }));
  }

  const unlisten = await Promise.all([
    listen('object-swarm:connect', (payload) => void onConnect(payload)),
    listen('object-swarm:signal', (payload) => void onSignal(payload)),
    listen('object-swarm:request', (payload) => onRequest(payload)),
    listen('object-swarm:close', (payload) => close(payload?.conn, false)),
  ]);
  const status = await invoke('object_swarm_attach');
  return {
    status,
    links: () => links.size,
    stop() { for (const conn of [...links.keys()]) close(conn); for (const off of unlisten) { try { off?.(); } catch { /* 解除済み */ } } },
  };
}
