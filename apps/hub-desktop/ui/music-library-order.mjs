// 音楽ライブラリの種別（タブ）と並べ替え。DOM を持たない。
// 「最近聴いた順」は、この端末が既に持っている再生履歴（新しい順の作品IDの並び）だけから決める。どこにも送らない。
export const LIBRARY_TABS = Object.freeze([
  { id: 'tracks', label: '曲' },
  { id: 'artists', label: 'アーティスト' },
  { id: 'albums', label: 'アルバム' },
]);
export const LIBRARY_SORTS = Object.freeze([
  { id: 'recent', label: '最近聴いた順' },
  { id: 'added', label: '追加順' },
  { id: 'name', label: '名前順' },
]);
export const TAB_KEY = 'hub.desktop.musicLibraryTab';
export const SORT_KEY = 'hub.desktop.musicLibrarySort';

const oneOf = (list, id) => list.some(item => item.id === id);

export const defaultStorage = () => { try { return globalThis.localStorage ?? null; } catch { return null; } };

export function readChoice(storage, key, list) {
  try { const value = storage?.getItem(key); return oneOf(list, value) ? value : null; } catch { return null; }
}
export function writeChoice(storage, key, value) {
  try { storage?.setItem(key, value); } catch { /* 保存できなくても表示は続ける */ }
}

/** 新しい順の作品IDから、小さいほど新しい順位を引く表。 */
export function recencyRanks(recentIds) {
  const ranks = new Map();
  (Array.isArray(recentIds) ? recentIds : []).forEach(id => { if (typeof id === 'string' && !ranks.has(id)) ranks.set(id, ranks.size); });
  return ranks;
}

/** 履歴があれば最近聴いた順、なければ追加順。 */
export const defaultSort = hasHistory => (hasHistory ? 'recent' : 'added');

/** items は追加順。rank(item) は小さいほど新しい（無ければ Infinity）。同順位は追加順のまま。 */
export function sortItems(items, sort, { rank = () => Infinity, name = () => '' } = {}) {
  const base = items.map((item, index) => ({ item, index }));
  if (sort === 'recent') base.sort((a, b) => (rank(a.item) - rank(b.item)) || a.index - b.index || 0);
  else if (sort === 'name') base.sort((a, b) => String(name(a.item)).localeCompare(String(name(b.item)), 'ja') || a.index - b.index);
  return base.map(entry => entry.item);
}

/** 作品をアーティスト・アルバムでまとめる。追加順の最初の出現位置を保つ。 */
export function groupWorks(works, kind) {
  const groups = new Map();
  for (const work of works) {
    const artist = String(work.artist || '').trim();
    const album = String(work.album || '').trim();
    if (kind === 'albums' && !album) continue;
    if (kind === 'artists' && !artist) continue;
    const key = kind === 'albums' ? `${artist}\u0000${album}` : artist;
    let group = groups.get(key);
    if (!group) { group = { key, name: kind === 'albums' ? album : artist, sub: kind === 'albums' ? artist : '', works: [] }; groups.set(key, group); }
    group.works.push(work);
  }
  return [...groups.values()];
}

export const groupRank = (group, ranks) => Math.min(...group.works.map(work => ranks.get(work.id) ?? Infinity));
