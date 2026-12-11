// 端末どうしの公開投稿の受け渡しの会話。データチャネル `hub-object-v1` の上の決まりだけを持つ（音楽は `hub-media-v1`、media-swarm-transfer.mjs）。
// 運ぶのは署名つきの公開投稿とその取り消しの JSON だけ（アプリのデータのみ）。画像・音声・動画のバイトは運ばない。
// 正しさは受け取った Rust が決める（署名・公開・フォロー・ブロック・取り消し。object_post.rs）。この層は枠と上限だけを守る：
//  - 文字列だけ。バイナリは受けない。1通は 65,536 字まで。1回の受け渡しは 1,200 通・4 MiB まで。
//  - 最初の1通は hello で、群れの識別子が自分の物と同じでなければ閉じる。
//  - 1つの接続で受け渡しは2回まで。3回目は rate。配る側は同時に1回だけ。
export const OBJECT_LABEL = 'hub-object-v1';
export const MESSAGE_MAX = 65536;
export const MAX_DOCS = 1200;
export const MAX_TOTAL = 12 * 1024 * 1024;
export const SYNCS_PER_LINK = 2;
export const SYNC_TIMEOUT = 20000;
const REASONS = ['missing', 'rate', 'busy'];
const isRecord = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);

export class ObjectSwarmProtocol {
  // channel: {send(text), close()}。serve() は {posts:[], tombs:[]} を返すか、'missing' | 'rate' | 'busy' を投げる。
  constructor({ channel, swarm, serve = async () => { throw 'missing'; }, timeout = SYNC_TIMEOUT }) {
    Object.assign(this, { channel, swarm, serveFn: serve, timeout });
    this.helloSeen = false; this.closed = false; this.pending = null; this.nextRid = 0; this.served = 0; this.serving = false;
    this.send({ t: 'hello', v: 1, swarm });
  }
  send(message) { this.channel.send(JSON.stringify(message)); }
  close(why = 'bye') {
    if (this.closed) return;
    this.closed = true;
    if (this.pending) { clearTimeout(this.pending.timer); this.pending.reject(Error(why)); this.pending = null; }
    try { this.channel.close(); } catch { /* 閉じる途中 */ }
  }
  bye() { this.close('bye'); }
  // 相手に一式を求める。同時に1回だけ。
  request() {
    if (this.closed) return Promise.reject(Error('closed'));
    if (!this.helloSeen || this.pending) return Promise.reject(Error('busy'));
    const rid = this.nextRid++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { this.pending = null; reject(Error('timeout')); }, this.timeout);
      this.pending = { rid, resolve, reject, timer, posts: [], tombs: [], total: 0 };
      this.send({ t: 'sync', rid });
    });
  }
  onMessage(data) {
    if (this.closed) return;
    try { this.handle(data); } catch { this.close('protocol'); }
  }
  handle(data) {
    if (typeof data !== 'string' || data.length > MESSAGE_MAX) throw Error();
    const m = JSON.parse(data);
    if (!isRecord(m)) throw Error();
    if (!this.helloSeen) {
      if (m.t !== 'hello' || m.v !== 1 || m.swarm !== this.swarm) throw Error();
      this.helloSeen = true; this.onReady?.(); return;
    }
    switch (m.t) {
      case 'sync': return void this.serve(m.rid);
      case 'doc': return this.receiveDoc(m);
      case 'end': return this.receiveEnd(m);
      case 'err': return this.receiveErr(m);
      default: throw Error();
    }
  }
  receiveDoc(m) {
    const p = this.pending;
    if (!p || m.rid !== p.rid || !isRecord(m.doc) || (m.k !== 'post' && m.k !== 'tomb')) throw Error();
    p.total += JSON.stringify(m.doc).length;
    if (p.posts.length + p.tombs.length >= MAX_DOCS || p.total > MAX_TOTAL) throw Error();
    (m.k === 'post' ? p.posts : p.tombs).push(m.doc);
  }
  receiveEnd(m) {
    const p = this.pending;
    if (!p || m.rid !== p.rid || m.n !== p.posts.length + p.tombs.length) throw Error();
    clearTimeout(p.timer); this.pending = null;
    p.resolve({ posts: p.posts, tombs: p.tombs });
  }
  receiveErr(m) {
    const p = this.pending;
    if (!p || m.rid !== p.rid) throw Error();
    clearTimeout(p.timer); this.pending = null;
    p.reject(Error(REASONS.includes(m.reason) ? m.reason : 'missing'));
  }
  async serve(rid) {
    if (!Number.isSafeInteger(rid) || rid < 0) throw Error();
    if (this.serving) return this.send({ t: 'err', rid, reason: 'busy' });
    if (this.served >= SYNCS_PER_LINK) return this.send({ t: 'err', rid, reason: 'rate' });
    this.served++; this.serving = true;
    try {
      const bundle = await this.serveFn();
      if (this.closed) return;
      const docs = [...(bundle?.posts ?? []).map((doc) => ['post', doc]), ...(bundle?.tombs ?? []).map((doc) => ['tomb', doc])];
      let n = 0;
      for (const [k, doc] of docs) {
        if (n >= MAX_DOCS) break;
        const text = JSON.stringify({ t: 'doc', rid, k, doc });
        if (text.length > MESSAGE_MAX) continue; // 大きすぎる1件は送らない（受け取り側も受けない）
        this.channel.send(text); n++;
      }
      this.send({ t: 'end', rid, n });
    } catch (error) {
      if (!this.closed) this.send({ t: 'err', rid, reason: REASONS.includes(String(error)) ? String(error) : 'missing' });
    } finally { this.serving = false; }
  }
}
