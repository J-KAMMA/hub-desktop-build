import { settingRow, settingHeader } from './settings-view.mjs';

// 音楽のP2P配布の設定（DESIGN 6.3）。受け取りと配布は別々の任意参加で、どちらも既定はオフ。
// 保存はRust側（media_p2p_settings_get / media_p2p_settings_set）。このモジュールは表示と同意だけを持つ。
// 有効にする前に、IPアドレスが見えることを平文で示し、明示の確認を取る。

// 法務確認待ち（DESIGN 11章）: 次の告知文は法務の確認が終わるまで暫定。確認後に利用規約と同じ文へ揃える。
export const MEDIA_P2P_NOTICE = {
  common: 'この機能を有効にすると、接続する相手の端末、中継サービスの運営者、およびMedia Tracker（相手を探す案内サービス）に、この端末のIPアドレスが見えます。',
  receive: '他の端末から受け取る: 配っている端末にこの端末のIPアドレスが見えます。「中継のみで接続する」をオンにすると相手には見えませんが、中継の運営者には見えます。',
  seed: 'この端末から配る: 再生したHubのオリジナル曲を、他の端末へ配ります。配っている間、相手とHubの中継サービスにこの端末のIPアドレスが見えます。作成者が公開をやめた曲は自動で配布をやめて削除します。アプリを閉じると配布も止まります。',
  posts: '投稿を端末どうしで受け渡す: 自分とフォロー中の人の公開投稿（署名つき）を、他の端末と受け渡します。門つき・下書き・非表示の投稿と画像などのデータは運びません。Hubに届かないときは、仲間の端末から集めて表示します（その旨を表示します）。受け渡している間、相手とHubの中継サービスにこの端末のIPアドレスが見えます。作者が取り消した投稿とブロック対象は消します。アプリを閉じると止まります。',
};

// 設定コマンドの呼び出しは、この2関数に集める（引数の形が変わった時はここだけ直す）。
// Rust 側の形（media_cache.rs の MediaP2pSettings、camelCase）と画面の形を、ここで相互に移す。
// 保存は Rust が欠けた項目を既定値で埋めるので、必ず今の設定全体に差分を重ねて送る。
const MIB = 1024 * 1024;
// 配布中の曲数と送った量は Rust の橋の実数（media_swarm_status）。取れなければ0。
const toView = (raw, usage, status) => ({
  receive: raw?.receiveFromPeers === true, seed: raw?.seed === true, posts: raw?.posts === true, relayOnly: raw?.relayOnly === true, anonymous: raw?.anonymous === true,
  quotaBytes: Number.isSafeInteger(raw?.cacheLimitMib) ? raw.cacheLimitMib * MIB : 0,
  usedBytes: Array.isArray(usage) && Number.isSafeInteger(usage[0]) ? usage[0] : 0,
  seedingTracks: Number.isSafeInteger(status?.seedingTracks) ? status.seedingTracks : 0,
  sentBytes: Number.isSafeInteger(status?.sentBytes) ? status.sentBytes : 0,
});
const readUsage = (invoke) => Promise.resolve(invoke('media_cache_usage')).catch(() => null);
const readStatus = (invoke) => Promise.resolve(invoke('media_swarm_status')).catch(() => null);
const ANON_STATES = ['off', 'connecting', 'anonymous', 'stopped'];
export const anonState = (raw) => (ANON_STATES.includes(raw?.state) ? raw.state : 'off');
const readAnon = (invoke) => Promise.resolve(invoke('anon_status')).catch(() => null);
const readSettings = async (invoke) => { const [raw, usage, status] = await Promise.all([invoke('media_p2p_settings_get'), readUsage(invoke), readStatus(invoke)]); return toView(raw, usage, status); };
const writeSettings = async (invoke, patch) => {
  const current = await invoke('media_p2p_settings_get');
  const next = { ...current };
  if (typeof patch?.receive === 'boolean') next.receiveFromPeers = patch.receive;
  if (typeof patch?.seed === 'boolean') next.seed = patch.seed;
  if (typeof patch?.posts === 'boolean') next.posts = patch.posts;
  if (typeof patch?.relayOnly === 'boolean') next.relayOnly = patch.relayOnly;
  if (typeof patch?.anonymous === 'boolean') next.anonymous = patch.anonymous;
  const [saved, usage] = await Promise.all([invoke('media_p2p_settings_set', { settings: next }), readUsage(invoke)]);
  return toView(saved, usage, await readStatus(invoke));
};

const bool = (value) => value === true;
const count = (value) => (Number.isSafeInteger(value) && value >= 0 ? value : 0);

const wrapControl = (document, icon, box) => {
  const wrap = document.createElement('span');
  wrap.className = 'anon-control';
  wrap.append(icon, box);
  return wrap;
};

export function normalizeMediaP2pSettings(raw) {
  const value = raw !== null && typeof raw === 'object' ? raw : {};
  return {
    receive: bool(value.receive),
    seed: bool(value.seed),
    posts: bool(value.posts),
    relayOnly: bool(value.relayOnly),
    anonymous: bool(value.anonymous),
    quotaBytes: count(value.quotaBytes),
    usedBytes: count(value.usedBytes),
    seedingTracks: count(value.seedingTracks),
    sentBytes: count(value.sentBytes),
  };
}

export function formatBytes(bytes) {
  const n = count(bytes);
  if (n < 1024) return `${n} B`;
  const units = ['KiB', 'MiB', 'GiB', 'TiB'];
  let size = n / 1024, unit = 0;
  while (size >= 1024 && unit < units.length - 1) { size /= 1024; unit++; }
  return `${size >= 10 ? Math.round(size) : Math.round(size * 10) / 10} ${units[unit]}`;
}

const LABELS = {
  receive: ['他の端末から受け取る', ''],
  seed: ['他の端末へ配る', ''],
  posts: ['投稿を端末どうしで受け渡す', '自分とフォロー中の人の公開投稿だけを、相手の端末と受け渡します。'],
  relayOnly: ['中継だけで接続する', '相手の端末にIPアドレスを見せません。中継サービスには見えます。'],
  anonymous: ['匿名モード', ''],
};
export const ANON_TITLES = { off: 'オフ', connecting: '接続中', anonymous: '匿名', stopped: '停止' };
const ANON_GLYPHS = { off: '○', connecting: '◌', anonymous: '●', stopped: '■' };
const KEYWORDS = 'P2P 配布 共有 シード 受け取り IPアドレス 中継 TURN 音楽 曲 投稿 タイムライン';

export function createMediaP2pSettings({ document, invoke, isCurrent = () => true, listen }) {
  if (!document || typeof invoke !== 'function' || typeof isCurrent !== 'function') throw Error('media_p2p_host_invalid');
  const make = (tag, text, className = '') => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  };
  const element = make('div', undefined, 'card media-p2p-settings');
  element.append(settingHeader(document, { label: '曲を端末どうしで受け渡す（任意）', keywords: KEYWORDS, key: 'media-p2p' }));
  const status = make('p', '', 'meta');
  status.setAttribute('role', 'status');
  status.setAttribute('aria-live', 'polite');

  const boxes = {};
  const rows = make('div', undefined, 'settings-rows');
  const anonIcon = make('span', ANON_GLYPHS.off, 'anon-state');
  anonIcon.dataset.state = 'off';
  anonIcon.title = ANON_TITLES.off;
  anonIcon.setAttribute('role', 'img');
  anonIcon.setAttribute('aria-label', ANON_TITLES.off);
  for (const key of ['receive', 'seed', 'posts', 'relayOnly', 'anonymous']) {
    const box = make('input');
    box.type = 'checkbox';
    box.dataset.mediaP2p = key;
    boxes[key] = box;
    rows.append(settingRow(document, { label: LABELS[key][0], desc: LABELS[key][1], control: key === 'anonymous' ? wrapControl(document, anonIcon, box) : box, keywords: KEYWORDS, key: 'media-p2p-' + key }));
  }

  const notice = make('section', undefined, 'media-p2p-notice');
  notice.hidden = true;
  notice.setAttribute('role', 'alertdialog');
  notice.setAttribute('aria-label', 'IPアドレスの公開に関する確認');
  const noticeText = make('div', undefined, 'meta');
  const confirm = make('button', '理解して有効にする', 'btn btn-secondary');
  confirm.type = 'button';
  confirm.dataset.mediaP2pAction = 'confirm';
  const cancel = make('button', 'キャンセル', 'head-action btn btn-secondary');
  cancel.type = 'button';
  cancel.dataset.mediaP2pAction = 'cancel';
  const noticeActions = make('div', undefined, 'actions');
  noticeActions.append(confirm, cancel);
  notice.append(noticeText, noticeActions);

  const quota = make('div', undefined, 'media-p2p-quota');
  const quotaText = make('p', '', 'meta');
  const quotaBar = make('progress');
  quotaBar.max = 100;
  quotaBar.value = 0;
  quotaBar.setAttribute('aria-label', 'キャッシュの使用量');
  const activity = make('p', '', 'meta');
  quota.append(quotaText, quotaBar, activity);

  element.append(rows, notice, quota, status);

  let anon = 'off';
  const paintAnon = () => {
    anonIcon.dataset.state = anon;
    anonIcon.textContent = ANON_GLYPHS[anon];
    anonIcon.title = ANON_TITLES[anon];
    anonIcon.setAttribute('aria-label', ANON_TITLES[anon]);
  };
  let pollTimer = null;
  const pollAnon = () => {
    if (pollTimer !== null || destroyed || !state.anonymous) return;
    pollTimer = setTimeout(async () => {
      pollTimer = null;
      if (!current() || !state.anonymous) return;
      anon = anonState(await readAnon(invoke));
      paintAnon();
      if (anon === 'connecting') pollAnon();
    }, 1500);
  };
  let state = normalizeMediaP2pSettings(null);
  let available = false, busy = false, pending = null, destroyed = false, turn = 0;
  const current = () => {
    try { return !destroyed && isCurrent() === true; } catch { return false; }
  };

  function paint() {
    for (const key of Object.keys(boxes)) {
      boxes[key].checked = state[key];
      boxes[key].disabled = !available || busy || pending !== null;
    }
    // 匿名の間は中継だけの切替も配布も使えない（配布は段階2）。
    if (state.anonymous) { boxes.relayOnly.disabled = true; boxes.seed.disabled = true; }
    if (!state.anonymous) anon = 'off';
    paintAnon();
    notice.hidden = pending === null;
    quotaText.textContent = state.quotaBytes
      ? `保存した曲のデータ: ${formatBytes(state.usedBytes)} / ${formatBytes(state.quotaBytes)}`
      : '保存した曲のデータ: 使用量を取得できません';
    quotaBar.value = state.quotaBytes ? Math.min(100, Math.round((state.usedBytes / state.quotaBytes) * 100)) : 0;
    activity.textContent = `配布中の曲: ${state.seedingTracks}曲 / 送った量: ${formatBytes(state.sentBytes)}（この端末の中だけで数え、どこにも送りません）`;
    element.setAttribute('aria-busy', String(busy));
  }

  async function apply(patch) {
    const mine = ++turn;
    busy = true;
    paint();
    try {
      const saved = await writeSettings(invoke, patch);
      if (!current() || mine !== turn) return false;
      state = normalizeMediaP2pSettings(saved && typeof saved === 'object' ? { ...state, ...saved } : { ...state, ...patch });
      status.textContent = '保存しました。';
      anon = state.anonymous ? anonState(await readAnon(invoke)) : 'off';
      if (anon === 'connecting') pollAnon();
      return true;
    } catch {
      if (current() && mine === turn) status.textContent = '設定を保存できませんでした。変更は反映されていません。';
      return false;
    } finally {
      if (mine === turn) { busy = false; if (current()) paint(); }
    }
  }

  async function refresh() {
    const mine = ++turn;
    busy = true;
    paint();
    try {
      const raw = await readSettings(invoke);
      if (!current() || mine !== turn) return;
      state = normalizeMediaP2pSettings(raw);
      anon = state.anonymous ? anonState(await readAnon(invoke)) : 'off';
      available = true;
      if (anon === 'connecting') pollAnon();
      status.textContent = '';
    } catch {
      if (!current() || mine !== turn) return;
      available = false;
      state = normalizeMediaP2pSettings(null);
      status.textContent = 'この版では設定を読み込めません。P2Pは使われません。';
    } finally {
      if (mine === turn) { busy = false; if (current()) paint(); }
    }
  }

  for (const key of Object.keys(boxes)) {
    boxes[key].addEventListener('change', () => {
      if (!available || busy || pending !== null || !current()) { paint(); return; }
      const wantOn = boxes[key].checked;
      // 受け取り・配布をオンにする時だけ、同意の確認を挟む。オフにする・中継のみは確認なしで即時。
      if (wantOn && (key === 'receive' || key === 'seed' || key === 'posts')) {
        pending = key;
        noticeText.replaceChildren(make('p', MEDIA_P2P_NOTICE.common), make('p', MEDIA_P2P_NOTICE[key]));
        boxes[key].checked = false;
        paint();
        return;
      }
      void apply({ [key]: wantOn });
    });
  }
  confirm.addEventListener('click', () => {
    if (pending === null || busy || !current()) return;
    const key = pending;
    pending = null;
    void apply({ [key]: true });
  });
  cancel.addEventListener('click', () => {
    if (pending === null) return;
    pending = null;
    status.textContent = '';
    paint();
  });

  let unlisten = null;
  if (typeof listen === 'function') {
    Promise.resolve(listen('anon_status', (event) => {
      if (!current()) return;
      anon = state.anonymous ? anonState(event?.payload ?? event) : 'off';
      paintAnon();
    })).then((off) => { if (destroyed && typeof off === 'function') off(); else unlisten = off; }).catch(() => {});
  }

  paint();
  return {
    element,
    refresh,
    destroy() { destroyed = true; turn++; if (pollTimer !== null) clearTimeout(pollTimer); if (typeof unlisten === 'function') unlisten(); element.remove(); },
  };
}
