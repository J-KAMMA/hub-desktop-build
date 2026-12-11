// 時間線の穴埋め：Hub が届かない・遅いとき、フォロー中の作者の公開投稿を仲間の端末から集めて出す（hub-object-v1。object_swarm.rs）。
// 集めた物は Rust が署名・公開・フォロー・ブロック・取り消しを全部確かめ直した物だけ（object_posts_peer_feed）。ここでは何も検査せず、
// 文字として出すだけ（HTML は使わない）。「仲間の端末から受け取った」ことを毎回カードに書く。設定がオフなら Rust は空を返し、どこにも触れない。
export const PEER_SLOW_MS = 4000;
const CID = /^b[a-z2-7]{60}$/;
const DID = /^did:key:zDn[1-9A-HJ-NP-Za-km-z]{40,60}$/;

const text = (v, max) => (typeof v === 'string' ? v.slice(0, max) : '');

// Rust の答えから、表示してよい形の物だけを取り出す。形の違う物は黙って捨てる。
export function normalizePeerItems(raw) {
  if (raw === null || typeof raw !== 'object' || raw.enabled !== true || !Array.isArray(raw.items)) return [];
  const out = [];
  for (const item of raw.items.slice(0, 100)) {
    if (item === null || typeof item !== 'object' || !CID.test(item.cid ?? '') || !DID.test(item.author ?? '')) continue;
    const issued = Date.parse(item.issuedAt);
    if (!Number.isFinite(issued)) continue;
    out.push({
      cid: item.cid, author: item.author, issuedAt: new Date(issued).toISOString(), title: text(item.title, 300), body: text(item.body, 16 * 1024),
      attachments: Array.isArray(item.attachments) ? item.attachments.slice(0, 8).filter((a) => typeof a?.type === 'string' && typeof a?.id === 'string').map((a) => ({ type: a.type, id: a.id })) : [],
      viaPeers: item.viaPeers === true,
    });
  }
  return out;
}

export function createPeerPosts({ invoke, document, formatTime = (iso) => iso }) {
  if (typeof invoke !== 'function' || !document) throw Error('peer_posts_host_invalid');
  // sync を true にすると、先に仲間の端末へ取りに行く（設定がオンのときだけ Rust が動く）。
  async function load({ sync = false } = {}) {
    try { return normalizePeerItems(await invoke('object_posts_peer_feed', { sync })); } catch { return []; }
  }
  function card(item) {
    const make = (tag, content, className) => { const n = document.createElement(tag); if (className) n.className = className; if (content !== undefined) n.textContent = content; return n; };
    const node = make('article', undefined, 'card peer-post');
    node.dataset.peerPost = item.cid;
    node.dataset.viaPeers = String(item.viaPeers);
    node.append(make('p', item.viaPeers ? '仲間の端末から受け取り（署名を確認済み）' : '署名を確認済みの投稿', 'meta peer-post-origin'));
    if (item.title) node.append(make('h3', item.title, 'peer-post-title'));
    node.append(make('p', item.body, 'peer-post-body'));
    node.append(make('p', `${item.author.slice(-8)} ・ ${formatTime(item.issuedAt)}`, 'meta'));
    return node;
  }
  return { load, card };
}

// 主の読み込み（Hub）が失敗した、または `slowMs` を過ぎても終わらないとき、`show(items, why)` を1回だけ呼ぶ。
// 主が先に終われば何もしない。`current()` が偽なら（画面が変わった）結果を捨てる。
export function fillWhenOriginFails({ primary, load, show, current = () => true, slowMs = PEER_SLOW_MS, timers = { set: (f, ms) => setTimeout(f, ms), clear: (t) => clearTimeout(t) } }) {
  let settled = false, filled = false;
  const fill = async (why) => {
    if (filled || (why === 'slow' && settled)) return;
    filled = true;
    const items = await load({ sync: true });
    if (current() && items.length) show(items, why);
  };
  const timer = timers.set(() => void fill('slow'), slowMs);
  return Promise.resolve(primary).then(
    (value) => { settled = true; timers.clear(timer); return value; },
    async (error) => { settled = true; timers.clear(timer); await fill('failed'); throw error; },
  );
}
