// 音楽のホーム：検索欄と、横に並ぶ3本の棚（最近再生 / おすすめ / 新着）。
// 各棚は1回だけ読み込む（music-shelves.mjs）。続きを読む操作も、無限送りも無い。並びは描き直しても変わらない。
// Hub のオリジナル曲は Hub の再生経路、外部の曲は YouTube の埋め込みだけ（2026-10-12）。購入の操作は置かない。
import { createArtwork } from './music-youtube.mjs';
import { peerArtworkWork } from './peer-music.mjs';
import { createShelfStore } from './music-shelves.mjs';
import { musicMenuButton } from './music-track-menu.mjs';

const RECENT_LIMIT = 20;

/** このセッションで再生した作品。永続化しない。 */
// 再生の記録はこの端末の中だけに残す（storage を渡したとき）。起動し直しても「最近再生」と「最近聴いた順」が続く。
export const MUSIC_HISTORY_KEY = 'hub.desktop.musicHistory';
const validEntry = entry => Boolean(entry) && ((entry.kind === 'work' && typeof entry.work?.id === 'string' && entry.work.id)
  || (entry.kind === 'track' && typeof entry.track?.id === 'string' && entry.track.id));

export function createMusicHistory(limit = RECENT_LIMIT, { storage = null, key = MUSIC_HISTORY_KEY } = {}) {
  const keyOf = entry => `${entry.kind}:${entry.kind === 'track' ? entry.track.id : entry.work.id}`;
  let entries = [];
  try {
    const saved = storage ? JSON.parse(storage.getItem(key) ?? '[]') : [];
    if (Array.isArray(saved)) entries = saved.filter(validEntry).slice(0, limit);
  } catch { entries = []; }
  const save = () => { try { storage?.setItem(key, JSON.stringify(entries)); } catch { /* 保存できなくても再生は続ける */ } };
  return {
    add(entry) {
      if (!validEntry(entry)) return;
      entries = [entry, ...entries.filter(item => keyOf(item) !== keyOf(entry))].slice(0, limit);
      save();
    },
    list: () => [...entries],
    clear() { entries = []; save(); },
  };
}

const HUB_WORK_ID = /^music:[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/iu;

/**
 * 棚を先頭から順に再生する計画。再生できない曲（埋め込みも Hub の音声も持たない作品、取り込めない他Hubの曲）は飛ばす。
 * Hub の公開曲は1本の待ち行列に並べる。start は最初に鳴らす曲、tracks は公開曲の待ち行列（200曲まで）。
 */
export function planShelfPlayback(entries, { canPlayWork = () => true, canPlayPeer = peer => Boolean(peer?.youtubeId || peer?.audioPath) } = {}) {
  let start = null;
  const tracks = [];
  for (const entry of Array.isArray(entries) ? entries : []) {
    let playable = null;
    if (entry?.kind === 'track' && entry.track?.id) { playable = entry; tracks.push(entry.track); }
    else if (entry?.kind === 'work' && entry.work?.id) {
      if (HUB_WORK_ID.test(String(entry.work.id))) { const hub = { ...entry.work, id: entry.work.id.slice(6) }; playable = { kind: 'track', track: hub }; tracks.push(hub); }
      else if (canPlayWork(entry.work)) playable = entry;
    } else if (entry?.kind === 'peer' && canPlayPeer(entry.peer)) playable = entry;
    if (playable && !start) start = playable;
  }
  return { start, tracks: tracks.slice(0, 200) };
}

const el = (document, tag, className, text) => {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
};

const SEARCH_ICON = 'M10.5 4a6.5 6.5 0 1 0 0 13 6.5 6.5 0 0 0 0-13ZM15.5 15.5 20 20';
function searchIcon(document) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('class', 'mh-search-icon');
  const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
  path.setAttribute('d', SEARCH_ICON);
  svg.append(path);
  return svg;
}

function durationLabel(value) {
  if (typeof value === 'string' && /^\d{1,3}:[0-5]\d$/.test(value.trim())) return value.trim();
  const seconds = Number(value);
  if (!Number.isFinite(seconds) || seconds <= 0) return '';
  const total = Math.round(seconds);
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, '0')}`;
}

function itemView(entry) {
  if (entry.kind === 'track') return { title: entry.track.title || '楽曲', artist: entry.track.artist || '', artworkSource: entry.track, key: `track:${entry.track.id}`, duration: durationLabel(entry.track.durationSeconds) };
  if (entry.kind === 'peer') return { title: entry.peer.title || '楽曲', artist: entry.peer.artist || '', artworkSource: peerArtworkWork(entry.peer), key: `peer:${entry.peer.key}`, host: entry.peer.host, duration: durationLabel(entry.peer.durationSeconds) };
  return { title: entry.work.title || '楽曲', artist: entry.work.artist || '', artworkSource: entry.work, key: `work:${entry.work.id}`, duration: durationLabel(entry.work.durationSeconds ?? entry.work.duration) };
}

// discovery（music-discovery.mjs）は任意。あれば棚の下に「探す」の節（入力候補・札・人気の棚）を足す。
export function createMusicHome({ document, host, hubAsset, history, loaders, actions, discovery = null, now = () => new Date() }) {
  const root = el(document, 'div', 'mh');
  host.append(root);
  const store = createShelfStore({ loaders });
  let disposed = false;

  const head = el(document, 'header', 'mh-head');
  const form = el(document, 'form', 'mh-search');
  form.setAttribute('role', 'search');
  form.hidden = true; // 検索は上の欄だけ（2026-11-04）。上の欄の語はこの送信口へ回る。
  const input = el(document, 'input');
  input.type = 'search';
  input.maxLength = 100;
  input.placeholder = '曲名・アーティストを検索';
  input.setAttribute('aria-label', '音楽を検索');
  const submit = el(document, 'button', 'mh-search-go');
  submit.type = 'submit';
  submit.setAttribute('aria-label', '検索');
  submit.append(searchIcon(document));
  form.append(input, submit);
  form.onsubmit = event => { event.preventDefault(); actions.search(input.value.trim()); };
  head.append(form);

  const open = (entry, siblings = null) => {
    // 棚の中から押した曲は、その棚の続きを順に流す（外部の曲も混ぜて）。
    if (entry.kind !== 'peer' && actions.playQueue && Array.isArray(siblings) && siblings.includes(entry)) actions.playQueue(siblings.slice(siblings.indexOf(entry)));
    else if (entry.kind === 'track') actions.playTrack(entry.track);
    else if (entry.kind === 'peer') actions.playPeer?.(entry.peer);
    else actions.playWork(entry.work);
  };
  const play = entry => {
    if (entry.kind === 'track') actions.playTrack(entry.track);
    else if (entry.kind === 'peer') actions.playPeer?.(entry.peer);
    else actions.playWork(entry.work);
  };
  const label = (view, suffix) => `${view.title}${view.artist ? `、${view.artist}` : ''}${suffix}`;

  const chevron = (direction) => {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('aria-hidden', 'true');
    svg.setAttribute('class', 'mh-chevron-icon');
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    path.setAttribute('d', direction < 0 ? 'M15 5 8 12l7 7' : 'm9 5 7 7-7 7');
    svg.append(path);
    return svg;
  };

  // 棚の頭：左に大きな見出し、右に「すべて再生」と前へ・次への丸いボタン。
  function shelfHead(spec, scroller) {
    const header = el(document, 'header', 'mh-shelf-head');
    header.append(el(document, 'h3', 'mh-shelf-title', spec.name));
    const tools = el(document, 'div', 'mh-shelf-tools');
    const first = planShelfPlayback(spec.entries, { canPlayWork: actions.canPlayWork }).start;
    if (first) {
      const all = el(document, 'button', 'mh-play-all', 'すべて再生');
      all.type = 'button';
      all.setAttribute('aria-label', `${spec.name}をすべて再生`);
      all.onclick = () => { if (actions.playQueue) actions.playQueue(spec.entries); else play(first); };
      tools.append(all);
    }
    const step = direction => {
      const button = el(document, 'button', 'mh-pager-btn');
      button.type = 'button';
      button.setAttribute('aria-label', direction < 0 ? '前へ' : '次へ');
      button.append(chevron(direction));
      // 右から左の言語では、scrollLeft の向きが逆（前へ = 右へ）。
      button.onclick = () => scroller.scrollBy({ left: direction * scroller.clientWidth * (document.documentElement.dir === 'rtl' ? -1 : 1), behavior: 'smooth' });
      return button;
    };
    tools.append(step(-1), step(1));
    header.append(tools);
    return header;
  }

  // 曲の一行：56px の絵、題、「アーティスト・アルバム」。押すと再生。
  function songRow(entry, siblings = null) {
    const view = itemView(entry);
    const source = entry.kind === 'track' ? entry.track : entry.kind === 'peer' ? entry.peer : entry.work;
    const album = typeof source?.album === 'string' ? source.album : (typeof source?.album?.title === 'string' ? source.album.title : '');
    const node = el(document, 'div', entry.kind === 'peer' ? 'mh-song mh-peer-card' : 'mh-song');
    node.dataset.key = view.key;
    node.setAttribute('role', 'listitem');
    const button = el(document, 'button', 'mh-song-open');
    button.type = 'button';
    button.setAttribute('aria-label', label(view, entry.kind === 'peer' ? `を${view.host}から再生` : 'を再生'));
    const copy = el(document, 'span', 'mh-song-copy');
    copy.append(el(document, 'strong', 'mh-song-title', view.title), el(document, 'span', 'mh-song-meta', [view.artist, album, view.host].filter(Boolean).join('・')));
    button.append(createArtwork(document, view.artworkSource, { hubAsset, className: 'mw-art mw-art-tile' }), copy);
    button.onclick = () => open(entry, siblings);
    node.append(button);
    if (entry.kind !== 'peer') node.append(musicMenuButton(document, entry.kind === 'track' ? { ...entry.track, id: `music:${entry.track.id}` } : entry.work, { className: 'mh-song-more' }));
    return node;
  }

  // 2026-11-05 所有者「列のだけでよくね」：棚は札ではなく行の列にする。
  function shelf(spec) {
    const section = el(document, 'section', 'mh-shelf');
    section.dataset.shelf = spec.id;
    section.setAttribute('aria-label', spec.name);
    const scroller = el(document, 'div', 'mh-pager');
    scroller.setAttribute('role', 'list');
    for (const entry of spec.entries) scroller.append(songRow(entry, spec.entries));
    section.append(shelfHead(spec, scroller), scroller);
    return section;
  }

  function loadingShelf() {
    const section = el(document, 'section', 'mh-shelf');
    section.setAttribute('aria-busy', 'true');
    const row = el(document, 'div', 'mh-row');
    for (let index = 0; index < 6; index++) row.append(el(document, 'span', 'ds-skeleton mh-skeleton-card'));
    section.append(row);
    return section;
  }

  function failedShelf() {
    const section = el(document, 'section', 'mh-shelf');
    section.dataset.shelf = 'failed';
    const state = el(document, 'div', 'mh-quiet');
    state.append(el(document, 'p', 'mh-quiet-line', '読み込めません'));
    const retry = el(document, 'button', 'btn btn-secondary state-action', '再試行');
    retry.type = 'button';
    retry.onclick = () => void reload();
    state.append(retry);
    section.append(state);
    return section;
  }

  // 空の棚は描かない。曲の棚は縦4段の列を横に送る。
  function paint() {
    if (disposed) return;
    const filled = store.shelves(history).filter(spec => spec.entries.length);
    let body;
    if (filled.length) body = filled.map(spec => shelf(spec));
    else if (store.state.loading || !store.state.loaded) body = [loadingShelf()];
    else if (store.state.error) body = [failedShelf()];
    else body = [el(document, 'p', 'mh-quiet-line', '曲がまだありません')];
    root.replaceChildren(head, ...body, ...(discovery ? [discovery.element] : []));
  }

  // 読み込み済みなら何もしない（各棚は1回だけ）。入る・戻るたびに呼ばれても読み直さない。
  function refresh() { if (disposed) return Promise.resolve(); void discovery?.refresh(); return store.ensure(paint).then(paint); }
  // 利用者が「更新」を押したときだけ読み直す。
  function reload() { return disposed ? Promise.resolve() : (paint(), store.reload(paint).then(paint)); }

  function reroll() { if (disposed) return Promise.resolve(); void discovery?.reroll?.(); return store.reroll(paint).then(paint); }

  paint();
  return {
    element: root,
    refresh,
    reroll,
    reload,
    repaint: paint,
    destroy() { disposed = true; root.remove(); },
  };
}

// ---- おすすめの棚を開くたびに変える（デスクトップ側だけ。サーバーの /api/music は先頭の1ページを固定の順で返す） ----
const PAGE = 50;
/** 小さな種つき乱数（mulberry32）。同じ種なら同じ列になる。 */
export function seededRandom(seed) {
  let a = Number(seed) >>> 0;
  return () => { a = (a + 0x6D2B79F5) >>> 0; let t = a; t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
}
export function seededShuffle(list, random) {
  const out = [...list];
  for (let i = out.length - 1; i > 0; i--) { const j = Math.floor(random() * (i + 1)); [out[i], out[j]] = [out[j], out[i]]; }
  return out;
}
const historyWorkId = entry => entry?.kind === 'track' ? (entry.track?.id ? `music:${entry.track.id}` : null) : (entry?.work?.id ?? null);
/**
 * 先頭ページ＋ランダムな位置の1〜2ページ＋（あれば）直近の再生を種にしたラジオの1回分を混ぜ、
 * 最近再生した曲と重複を除いて種つきで並べ替える。追加分の取得が失敗しても、あるものだけで返す。
 * 先頭ページが取れないときは例外（呼び出し側が従来どおり失敗として扱う）。
 */
export async function loadVariedRecommended({ fetchPage, fetchRadio = null, history = [], seed = 1 }) {
  const random = seededRandom(seed);
  const first = await fetchPage(0);
  const base = Array.isArray(first?.works) ? first.works : [];
  const total = Number(first?.total) || 0;
  const pages = Math.ceil(total / PAGE);
  const candidates = Array.from({ length: Math.max(0, pages - 1) }, (_, i) => (i + 1) * PAGE);
  const offsets = seededShuffle(candidates, random).slice(0, 1 + Math.floor(random() * 2));
  const seedId = historyWorkId(Array.isArray(history) ? history[0] : null);
  const jobs = [...offsets.map(offset => Promise.resolve().then(() => fetchPage(offset)).then(page => page?.works)),
    ...(fetchRadio && seedId ? [Promise.resolve().then(() => fetchRadio(seedId)).then(data => data?.works)] : [])];
  const extra = (await Promise.allSettled(jobs)).flatMap(result => result.status === 'fulfilled' && Array.isArray(result.value) ? result.value : []);
  const seen = new Set(), pool = [];
  for (const work of [...base, ...extra]) { if (work && typeof work.id === 'string' && !seen.has(work.id)) { seen.add(work.id); pool.push(work); } }
  const recent = new Set((Array.isArray(history) ? history : []).map(historyWorkId).filter(Boolean));
  const fresh = pool.filter(work => !recent.has(work.id));
  return seededShuffle(fresh.length ? fresh : pool, random);
}
