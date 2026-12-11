// マーケットの「最近見た物」と「保存（♡）」（2026-12-10、12-12 に他のHubの商品へ広げた）。端末の中だけ：localStorage に置き、通信しない。
// hub.market.recent / hub.market.saved、各30件まで、新しい順。主なHubの商品は商品IDだけ（従来の形のまま＝主なHubの物として読む）、
// 他のHubの商品は `<origin>|<商品ID>`（出どころ＋商品ID）。他のHubの商品は読み直せる道が無いので、白名簿を通した札の元の形を
// hub.market.remote に控える（両方の一覧から外れたら消す）。表示のときは信用せず、もう一度検査する。
import { cleanOrigin, validateRemoteItem } from './market-network.mjs';
export const RECENT_KEY = 'hub.market.recent';
export const SAVED_KEY = 'hub.market.saved';
export const REMOTE_KEY = 'hub.market.remote';
export const SHIP_TO_KEY = 'hub.market.shipTo';
export const LIST_MAX = 30;

const validId = id => typeof id === 'string' && /^[A-Za-z0-9_-]{1,80}$/.test(id);
/** 一覧の1件：主なHubは商品IDだけ、他のHubは `<origin>|<id>`。 */
export function entryKey(id, origin = '') { return origin ? `${origin}|${id}` : String(id); }
export function parseEntry(entry) {
  if (validId(entry)) return { origin: '', id: entry };
  if (typeof entry !== 'string') return null;
  const at = entry.lastIndexOf('|');
  if (at < 1) return null;
  const origin = entry.slice(0, at), id = entry.slice(at + 1);
  return origin === cleanOrigin(origin) && /^[A-Za-z0-9_-]{1,128}$/.test(id) ? { origin, id } : null;
}
const validEntry = entry => parseEntry(entry) !== null;

function read(storage, key) {
  try {
    const parsed = JSON.parse(storage.getItem(key) ?? '[]');
    return Array.isArray(parsed) ? [...new Set(parsed.filter(validEntry))].slice(0, LIST_MAX) : [];
  } catch { return []; }
}
function write(storage, key, ids) {
  try { storage.setItem(key, JSON.stringify(ids.slice(0, LIST_MAX))); } catch { /* 保存できなくても画面は動く */ }
}
function readSnapshots(storage) {
  try {
    const parsed = JSON.parse(storage.getItem(REMOTE_KEY) ?? '{}');
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : {};
  } catch { return {}; }
}

export function createMarketLists(storage, { onSavedChange } = {}) {
  const prune = () => {
    const keep = new Set([...read(storage, RECENT_KEY), ...read(storage, SAVED_KEY)]);
    const snaps = readSnapshots(storage);
    const next = Object.fromEntries(Object.entries(snaps).filter(([key]) => keep.has(key)));
    try { storage.setItem(REMOTE_KEY, JSON.stringify(next)); } catch { /* 同上 */ }
  };
  const remember = (origin, id, snapshot) => {
    if (!origin || !snapshot) return;
    const clean = validateRemoteItem(origin, snapshot);
    if (!clean || clean.id !== id) return;
    const snaps = readSnapshots(storage);
    snaps[entryKey(id, origin)] = clean;
    try { storage.setItem(REMOTE_KEY, JSON.stringify(snaps)); } catch { /* 同上 */ }
  };
  const api = {
    /** 主なHubの商品IDだけ（サーバー同期・従来の呼び出し用）。 */
    recent: () => read(storage, RECENT_KEY).filter(entry => !parseEntry(entry).origin),
    saved: () => read(storage, SAVED_KEY).filter(entry => !parseEntry(entry).origin),
    /** 主なHubと他のHubの両方（新しい順）。 */
    recentEntries: () => read(storage, RECENT_KEY),
    savedEntries: () => read(storage, SAVED_KEY),
    /** 他のHubの控え（検査済み）。無ければ null。 */
    snapshot(entry) {
      const parsed = parseEntry(entry);
      return parsed?.origin ? validateRemoteItem(parsed.origin, readSnapshots(storage)[entry]) : null;
    },
    isSaved: (id, origin = '') => read(storage, SAVED_KEY).includes(entryKey(id, origin)),
    pushRecent(id, origin = '', snapshot = null) {
      id = String(id);
      const key = entryKey(id, origin);
      if (!validEntry(key)) return;
      write(storage, RECENT_KEY, [key, ...read(storage, RECENT_KEY).filter(other => other !== key)]);
      remember(origin, id, snapshot);
      prune();
    },
    dropRecent(id, origin = '') { write(storage, RECENT_KEY, read(storage, RECENT_KEY).filter(other => other !== entryKey(id, origin))); prune(); },
    dropSaved(id, origin = '') { write(storage, SAVED_KEY, read(storage, SAVED_KEY).filter(other => other !== entryKey(id, origin))); prune(); },
    /** 保存の入れ替え。いま保存されているかを返す。サーバー同期へ知らせるのは主なHubの商品だけ。 */
    toggleSaved(id, origin = '', snapshot = null) {
      id = String(id);
      const key = entryKey(id, origin);
      if (!validEntry(key)) return false;
      const ids = read(storage, SAVED_KEY);
      const on = !ids.includes(key);
      write(storage, SAVED_KEY, on ? [key, ...ids] : ids.filter(other => other !== key));
      if (on) remember(origin, id, snapshot);
      prune();
      if (!origin) onSavedChange?.({ id, saved: on });
      return on;
    },
    /** 同期で受け取った id（主なHubの物）を端末の一覧へ足す（重複なし・順序は端末のものを先に）。他のHubの件は触らない。 */
    mergeSaved(remoteIds) {
      const local = read(storage, SAVED_KEY);
      const merged = [...new Set([...local, ...(Array.isArray(remoteIds) ? remoteIds.filter(validId) : [])])].slice(0, LIST_MAX);
      write(storage, SAVED_KEY, merged);
      prune();
      return merged.filter(entry => !parseEntry(entry).origin);
    },
  };
  return api;
}
/** 出品フォームの送り先の国：「JP, us」→ ['JP','US']。2字の英字以外が1つでもあれば error。最大60。 */
export function parseShipsTo(text) {
  const parts = String(text ?? '').split(/[\s,、，]+/).filter(Boolean).map(part => part.toUpperCase());
  if (parts.some(part => !/^[A-Z]{2}$/.test(part))) return { error: 'invalid' };
  const list = [...new Set(parts)];
  return list.length > 60 ? { error: 'too_many' } : { list };
}

/** 買い手の届け先の国（ISO 3166-1 alpha-2）。端末の中だけ。 */
export function readShipTo(storage) {
  try { const value = String(storage.getItem(SHIP_TO_KEY) ?? '').toUpperCase(); return /^[A-Z]{2}$/.test(value) ? value : ''; } catch { return ''; }
}
export function writeShipTo(storage, country) {
  const value = String(country ?? '').toUpperCase();
  try { if (/^[A-Z]{2}$/.test(value)) storage.setItem(SHIP_TO_KEY, value); else storage.removeItem(SHIP_TO_KEY); } catch { /* 同上 */ }
  return /^[A-Z]{2}$/.test(value) ? value : '';
}

/**
 * 保存（♡）の端末をまたぐ同期（2026-12-10）。サインイン（登録済みの端末）のときだけ、Hub の /api/client/market/saved を使う。
 * 経路は固定の読み（market_saved）と固定の動作（market_saved_put / _delete / _merge）で、本文は Rust が組む。
 * サインインしていないときは端末内だけ。サインインしたら端末内の分を1回合流させ、結果を端末内の一覧へ戻す（何度でも同じ）。
 * 最近見た物は端末内だけで、ここには出てこない。
 */
export function createSavedSync({ invoke, lists, signedIn }) {
  const idsOf = body => (Array.isArray(body?.items) ? body.items.map(item => item?.productId).filter(id => typeof id === 'string') : []);
  return {
    /** サインイン時／起動時に呼ぶ。失敗しても端末内の一覧はそのまま。 */
    async pull() {
      if (!signedIn()) return false;
      try {
        const local = lists.saved();
        // 先に端末内の分を送って合流（サーバーが重複を畳む）。送る分が無ければ読むだけ。
        const body = local.length
          ? await invoke('hub_action', { action: 'market_saved_merge', options: { ids: local } })
          : await invoke('hub_resource', { resource: 'market_saved', query: '' });
        const remote = idsOf(body);
        // 返った一覧が端末内の分を含まないときも、端末内の分は消さない（次の動作で送る）。
        lists.mergeSaved(remote);
        return true;
      } catch { return false; }
    },
    /** ♡の切り替え（onSavedChange に渡す）。サインイン中だけ送る。失敗は次の pull で合う。 */
    async push({ id, saved }) {
      if (!signedIn()) return false;
      try { await invoke('hub_action', { action: saved ? 'market_saved_put' : 'market_saved_delete', target: id }); return true; } catch { return false; }
    },
  };
}
