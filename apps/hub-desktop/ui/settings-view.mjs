// 設定画面の節の切り替えと、実在するコマンドだけにつながる各節。
// 通知と受信（hub_client settings）とメディア共有は app.js 側の既存の部品を使い、ここは onSelect で知らせる。
import { createWebSearchSetting } from './web-search.mjs';
import { createRootKeyRotationControls } from './root-key-rotation.mjs';
const ACTOR_URL = /^https:\/\/[^\s/]+(?:\/[^\s]*)?$/;

export function validActorUrl(value) {
  return typeof value === 'string' && value.length <= 2048 && ACTOR_URL.test(value.trim()) && !/[\u0000-\u001f\u007f]/.test(value);
}

export function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes < 0) return '不明';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  if (bytes < 1024 ** 3) return `${(bytes / 1024 ** 2).toFixed(1)} MiB`;
  return `${(bytes / 1024 ** 3).toFixed(2)} GiB`;
}

function builder(document) {
  return (tag, text, className) => {
    const node = document.createElement(tag);
    if (text !== undefined) node.textContent = text;
    if (className) node.className = className;
    return node;
  };
}

/** 「やっていいですか」を同じ場所に出す二段階の確認。押すまで何も実行しない。 */
export function confirmInline(document, host, { message, yes, no = 'やめる', onYes }) {
  const make = builder(document);
  host.replaceChildren();
  const box = make('div', undefined, 'settings-confirm');
  box.setAttribute('role', 'alertdialog');
  box.append(make('p', message));
  const row = make('div', undefined, 'actions');
  const ok = make('button', yes, 'approve'); ok.type = 'button';
  const cancel = make('button', no, 'deny'); cancel.type = 'button';
  cancel.addEventListener('click', () => host.replaceChildren());
  ok.addEventListener('click', async () => {
    ok.disabled = true; cancel.disabled = true;
    try { await onYes(); } finally { host.replaceChildren(); }
  });
  row.append(ok, cancel);
  box.append(row);
  host.append(box);
  return box;
}

/** 昔の節の名前から今の節へ。他のコードが古い名前で開いても動くように残す。 */
export const SECTION_ALIASES = Object.freeze({ identity: 'advanced', about: 'advanced', other: 'advanced' });

/** いま本文に見えている節の名前。検索の結果を出している間は 'search'。 */
export function visibleSection(document) {
  return [...document.querySelectorAll('#view-settings [data-settings-panel]')].find((panel) => !panel.hidden)?.dataset.settingsPanel ?? null;
}

export function createSettingsNav({ document, onSelect = () => {} }) {
  const items = [...document.querySelectorAll('#view-settings .inner-nav-item')];
  const panels = () => [...document.querySelectorAll('#view-settings [data-settings-panel]')];
  let current = null;
  // 左の列（app.js）が強調を引き直せるよう、節が変わるたびに知らせる。開き方（列・検索・リンク・初期表示）を問わない。
  function announce() { document.dispatchEvent(new document.defaultView.CustomEvent('hub-settings-section', { detail: { section: visibleSection(document) } })); }
  function show(panelId) {
    for (const panel of panels()) panel.hidden = panel.dataset.settingsPanel !== panelId;
  }
  function select(section) {
    const panelId = SECTION_ALIASES[section] ?? section;
    const target = items.find((item) => item.dataset.settingsSec === panelId);
    if (!target) return false;
    current = panelId;
    for (const item of items) {
      const on = item === target;
      item.classList.toggle('on', on);
      if (on) item.setAttribute('aria-current', 'page'); else item.removeAttribute('aria-current');
    }
    show(panelId);
    onSelect(panelId);
    announce();
    if (panelId !== section) document.querySelector(`#view-settings [data-settings-anchor="${section}"]`)?.scrollIntoView?.({ block: 'start' });
    return true;
  }
  // 検索中は右に結果の一覧を出す。左の一覧の強調は外す。
  function enterSearch() {
    for (const item of items) { item.classList.remove('on'); item.removeAttribute('aria-current'); }
    show('search');
    announce();
  }
  function leaveSearch() { if (current) select(current); }
  for (const item of items) item.addEventListener('click', () => select(item.dataset.settingsSec));
  return { select, enterSearch, leaveSearch, get current() { return current; } };
}

/**
 * 設定の1行。左にラベルと短い説明、右に操作。切り替え（チェックボックス）の行は全体を label にして、文字を押しても切り替わる。
 * data-setting は検索の対象の印。keywords は検索だけに使う言い換え。
 */
export function settingRow(document, { label, desc = '', control = null, keywords = '', stacked = false, danger = false, key = '' }) {
  const toggle = control?.tagName === 'INPUT' && control.type === 'checkbox';
  const row = document.createElement(toggle ? 'label' : 'div');
  row.className = `setting-row${stacked ? ' is-stacked' : ''}${danger ? ' is-danger' : ''}`;
  row.dataset.setting = key || label;
  if (keywords) row.dataset.keywords = keywords;
  const text = document.createElement('span');
  text.className = 'setting-text';
  const name = document.createElement('span'); name.className = 'setting-label'; name.textContent = label;
  text.append(name);
  if (desc) { const d = document.createElement('span'); d.className = 'setting-desc'; d.textContent = desc; text.append(d); }
  row.append(text);
  if (control) {
    if (control.parentNode !== row && !stacked) { const wrap = document.createElement('span'); wrap.className = 'setting-control'; wrap.append(control); row.append(wrap); }
    else row.append(control);
  }
  return row;
}

/** 節の中の群の見出し。検索で見つかる行も兼ねる（見出しと説明だけで、操作は持たない）。 */
export function settingHeader(document, { label, desc = '', keywords = '', key = '' }) {
  const head = document.createElement('div');
  head.className = 'setting-header';
  head.dataset.setting = key || label;
  if (keywords) head.dataset.keywords = keywords;
  const h = document.createElement('h3'); h.className = 'setting-label'; h.textContent = label;
  head.append(h);
  if (desc) { const d = document.createElement('p'); d.className = 'setting-desc'; d.textContent = desc; head.append(d); }
  return head;
}

const SVG_NS = 'http://www.w3.org/2000/svg';
const ICON_PATHS = Object.freeze({
  export: 'M12 4v11m0 0-4-4m4 4 4-4M5 20h14',
  import: 'M12 15V4m0 0L8 8m4-4 4 4M5 20h14',
  move: 'M4 12h15m0 0-5-5m5 5-5 5',
  key: 'M14.5 9.5a4 4 0 1 1-1.2 2.8L5 20.5V17h3v-3h3',
  broadcast: 'M12 12h.01M8.5 8.5a5 5 0 0 0 0 7M15.5 8.5a5 5 0 0 1 0 7M5.5 5.5a9 9 0 0 0 0 13M18.5 5.5a9 9 0 0 1 0 13',
});

/** 文字を持たない線の記号（currentColor）。ボタンの textContent を変えない。 */
function iconNode(document, name) {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24'); svg.setAttribute('width', '16'); svg.setAttribute('height', '16');
  svg.setAttribute('fill', 'none'); svg.setAttribute('stroke', 'currentColor'); svg.setAttribute('stroke-width', '2');
  svg.setAttribute('stroke-linecap', 'round'); svg.setAttribute('stroke-linejoin', 'round'); svg.setAttribute('aria-hidden', 'true');
  const path = document.createElementNS(SVG_NS, 'path');
  path.setAttribute('d', ICON_PATHS[name]);
  svg.append(path);
  return svg;
}

function iconButton(document, name, label, className = 'btn btn-secondary') {
  const button = document.createElement('button');
  button.type = 'button'; button.className = className;
  button.append(iconNode(document, name), label);
  return button;
}

/** Rust が返す短い語から、画面に出す短い文へ。知らない語は伏せて「失敗しました」。 */
const IDENTITY_MESSAGES = Object.freeze({
  desktop_not_connected: 'ハブにつながっていません。',
  hub_unavailable: 'ハブに届きません。',
  tor_unavailable: 'ハブに届きません。',
  portable_identity_unavailable: 'この端末の鍵がまだありません。',
  root_key_not_published: '先に根鍵を公開してください。',
  federation_not_enabled: '先に設定で連合を有効にしてください。',
  move_too_soon: '移転は30日あけてください。',
  target_does_not_acknowledge: '移転先で、このアカウントを別名に設定してください。',
  bundle_contains_forbidden_data: '束に持ち出せない項目があります。',
  bundle_proof_invalid: '束の署名が合いません。何も取り込んでいません。',
  post_proof_invalid: '束の署名が合いません。何も取り込んでいません。',
  bundle_malformed: '束の形が正しくありません。',
  bundle_too_large: '束が大きすぎます。',
  no_import_hints: '取り込んだ束がありません。',
  invalid_move: 'URLの形が正しくありません。',
});

export function identityMessage(error) {
  const code = String(error?.message ?? error ?? '');
  const known = Object.keys(IDENTITY_MESSAGES).find((key) => code.includes(key));
  return known ? IDENTITY_MESSAGES[known] : '失敗しました。';
}

/**
 * 身元の鍵と持ち運び。書き出し・取り込み・引っ越しの3つを、Rust の固定の命令へつなぐだけ。
 * 秘密鍵は窓へ来ない（公開鍵と、Rust が作った結果の短い要約だけが戻る）。
 */
export function createIdentityPanel({ document, invoke }) {
  const make = builder(document);
  const element = make('div', undefined, 'settings-identity');
  const state = make('p', '読み込み中…', 'meta'); state.setAttribute('role', 'status');
  const did = make('input', undefined, 'settings-readonly'); did.readOnly = true; did.setAttribute('aria-label', '公開している根鍵（did:key）');
  const notice = make('p', '', 'meta'); notice.setAttribute('role', 'status');
  const confirmHost = make('div');
  let identity = null;
  let busy = false;

  const publishButton = iconButton(document, 'key', '根鍵を公開');
  const exportButton = iconButton(document, 'export', '書き出す');
  const importButton = iconButton(document, 'import', '取り込む');
  const refollow = document.createElement('input'); refollow.type = 'checkbox'; refollow.checked = true;
  const refollowLabel = make('label', undefined, 'settings-field'); refollowLabel.append(refollow, make('span', 'フォローし直す'));
  const target = make('input'); target.type = 'url'; target.placeholder = 'https://新しいハブ/users/名前'; target.maxLength = 2048; target.autocomplete = 'off';
  target.setAttribute('aria-label', '引っ越し先のURL');
  const moveButton = iconButton(document, 'move', '引っ越す');
  const selfMoveButton = iconButton(document, 'broadcast', '旧ハブなしで移転');

  function sync() {
    const hasKey = did.value !== '';
    publishButton.hidden = !(identity && !identity.published && identity.actorUrl);
    selfMoveButton.hidden = !(identity?.published && identity?.importHints?.oldActor);
    exportButton.disabled = busy || !hasKey || (identity !== null && !identity.published);
    publishButton.disabled = busy || !hasKey;
    importButton.disabled = busy;
    moveButton.disabled = busy || !hasKey;
    selfMoveButton.disabled = busy;
  }
  async function run(work) {
    if (busy) return;
    busy = true; sync(); notice.textContent = '';
    try { notice.textContent = (await work()) ?? ''; } catch (error) { notice.textContent = identityMessage(error); }
    busy = false;
    await refresh();
  }

  publishButton.addEventListener('click', () => {
    confirmInline(document, confirmHost, {
      message: `「${identity?.actorUrl ?? ''}」に、この端末の根鍵を公開します。`, yes: '公開する',
      onYes: () => run(async () => { await invoke('portability_publish_root_key'); return '公開しました。'; }),
    });
  });
  exportButton.addEventListener('click', () => run(async () => {
    const result = await invoke('portability_export');
    if (!result) return '';
    return `${result.posts}件を書き出しました${result.gatedSkipped > 0 ? `（鍵付き${result.gatedSkipped}件は除く）` : ''}。`;
  }));
  importButton.addEventListener('click', () => run(async () => {
    const result = await invoke('portability_import', { refollow: refollow.checked });
    if (!result) return '';
    return `${result.imported}件を取り込みました（重複${result.duplicates}件）。`;
  }));
  moveButton.addEventListener('click', () => {
    notice.textContent = '';
    if (!validActorUrl(target.value)) { notice.textContent = 'https:// で始まるURLを入れてください。'; return; }
    const destination = target.value.trim();
    confirmInline(document, confirmHost, {
      message: `「${identity?.actorUrl ?? 'このアカウント'}」から「${destination}」へ引っ越します。移転後30日は新しい投稿ができません。`, yes: '引っ越す',
      onYes: () => run(async () => {
        const result = await invoke('portability_move', { target: destination });
        return `引っ越しました（${result?.notified ?? 0}件へ通知）。`;
      }),
    });
  });
  selfMoveButton.addEventListener('click', () => {
    confirmInline(document, confirmHost, {
      message: `「${identity?.importHints?.oldActor ?? ''}」から「${identity?.actorUrl ?? ''}」への移転を、フォロワーのハブへ知らせます。`, yes: '知らせる',
      onYes: () => run(async () => { await invoke('portability_self_move'); return '知らせました。'; }),
    });
  });

  const actions = (...buttons) => { const row = make('div', undefined, 'actions'); row.append(...buttons); return row; };
  const moveLabel = make('label', undefined, 'settings-field'); moveLabel.append(make('span', '引っ越し先'), target);
  element.append(
    make('h4', '根鍵', 'settings-sub'), did, state, actions(publishButton),
    make('h4', '書き出し・取り込み', 'settings-sub'), actions(exportButton, importButton), refollowLabel,
    make('h4', '引っ越し', 'settings-sub'), moveLabel, actions(moveButton, selfMoveButton),
    confirmHost, notice,
  );
  let output = null;
  const showDocument = (document_) => {
    if (!output) { output = make('textarea', undefined, 'settings-readonly'); output.readOnly = true; output.rows = 6; output.setAttribute('aria-label', '署名した文書'); element.append(output); }
    output.value = typeof document_ === 'string' ? document_ : JSON.stringify(document_, null, 2);
  };
  const rotation = createRootKeyRotationControls({ document, invoke, confirmInline, confirmHost, show: showDocument, notice: (text) => { notice.textContent = text; } });
  element.insertBefore(rotation.element, confirmHost);

  async function refresh() {
    try {
      const value = await invoke('portable_identity_public');
      did.value = typeof value?.didKey === 'string' ? value.didKey : '';
      state.textContent = did.value ? '' : '公開鍵を取得できませんでした。';
    } catch (error) {
      did.value = '';
      state.textContent = 'この端末の鍵がまだありません。';
    }
    rotation.setEnabled(Boolean(did.value));
    identity = null;
    if (did.value) { try { identity = await invoke('portability_identity'); } catch { identity = null; } }
    sync();
  }
  return { element, refresh };
}

/** この端末のメディアキャッシュ（media_cache_usage / media_cache_clear）。 */
export function createCachePanel({ document, invoke }) {
  const make = builder(document);
  const element = make('div', undefined, 'card');
  const usage = make('p', '', 'meta'); usage.setAttribute('role', 'status');
  const confirmHost = make('div');
  const clear = make('button', 'キャッシュを消す', 'deny btn btn-ghost'); clear.type = 'button';
  element.append(settingHeader(document, { label: '保存した曲のデータ', desc: '消しても作品は失われません。', keywords: 'キャッシュ 容量 削除 消す' }),
    usage, make('div', undefined, 'actions'), confirmHost);
  element.querySelector('.actions').append(clear);
  async function refresh() {
    try {
      const value = await invoke('media_cache_usage');
      const bytes = Array.isArray(value) ? value[0] : NaN;
      const files = Array.isArray(value) ? value[1] : NaN;
      usage.textContent = Number.isFinite(bytes) ? `使用中: ${formatBytes(bytes)}（${Number.isFinite(files) ? files : '?'}件）` : '使用量を確認できません。';
    } catch { usage.textContent = '使用量を確認できません。'; }
  }
  clear.addEventListener('click', () => {
    confirmInline(document, confirmHost, {
      message: 'キャッシュを全部消します。元に戻せませんが、必要になった曲はまた取得されます。',
      yes: '消す',
      onYes: async () => { try { await invoke('media_cache_clear'); } catch { usage.textContent = '消せませんでした。'; return; } await refresh(); },
    });
  });
  return { element, refresh };
}

/** ブラウザ: 広告・トラッカーの保護だけが、設定として実際に読み書きできる。 */
export function createBrowserPanel({ document, invoke, storage = null, onWebSearchChange = null }) {
  const make = builder(document);
  const element = make('div', undefined, 'card');
  const toggle = make('input'); toggle.type = 'checkbox'; toggle.disabled = true;
  toggle.setAttribute('role', 'switch');
  const label = settingRow(document, { label: '広告と追跡を止める', desc: '反映は読み込み直したあと。', control: toggle, keywords: '広告 トラッカー ブロック 追跡 プライバシー' });
  const state = make('p', '', 'meta'); state.setAttribute('role', 'status');
  element.append(settingHeader(document, { label: 'アプリ内ブラウザ' }), label, state);
  const webSearch = createWebSearchSetting({ document, storage, onChange: (id) => onWebSearchChange?.(id) });
  element.append(webSearch.element);
  const valid = (v) => v && typeof v.supported === 'boolean' && typeof v.enabled === 'boolean' && typeof v.ready === 'boolean';
  function paint(v) {
    toggle.checked = v.enabled;
    toggle.disabled = !(v.supported && v.ready);
    state.textContent = !v.supported ? 'この環境では利用できません。' : !v.ready ? '保護の準備ができていません。' : '';
  }
  async function refresh() {
    try { const v = await invoke('browser_protection_status', {}); if (!valid(v)) throw Error('invalid'); paint(v); }
    catch { toggle.disabled = true; state.textContent = '状態を確認できません。'; }
  }
  toggle.addEventListener('change', async () => {
    const wanted = toggle.checked; toggle.disabled = true;
    try {
      const v = await invoke('browser_set_protection', { enabled: wanted });
      if (!valid(v) || v.enabled !== wanted) throw Error('unknown');
      paint(v);
    } catch { state.textContent = '変更の結果を確認できません。状態を読み直します。'; await refresh(); }
  });
  return { element, refresh };
}

/** このアプリについて: バージョン・接続先・ライセンス。更新の仕組みはアプリに無いので載せない。 */
export function createAboutPanel({ document, invoke, getVersion }) {
  const make = builder(document);
  const element = make('div', undefined, 'card');
  const list = make('dl', undefined, 'settings-about');
  const rows = new Map();
  for (const [key, term] of [['version', 'バージョン'], ['mode', '版の種類'], ['hub', '接続先のHub'], ['license', 'ライセンス']]) {
    const dt = make('dt', term), dd = make('dd', '確認中…');
    rows.set(key, dd); list.append(dt, dd);
  }
  rows.get('license').textContent = 'AGPL-3.0（ハブ本体）';
  element.append(settingHeader(document, { label: 'このアプリについて', keywords: 'バージョン ライセンス 更新 ビルド' }), list,
    make('p', '自動更新はありません。入れ直して更新します。', 'meta'));
  async function refresh() {
    const set = (key, text) => { rows.get(key).textContent = text; };
    try { set('version', String(await getVersion())); } catch { set('version', '不明'); }
    try { set('mode', (await invoke('desktop_build_mode')) === 'development' ? '開発版' : 'ローカル'); } catch { set('mode', '不明'); }
    try { set('hub', new URL(await invoke('hub_origin')).host); } catch { set('hub', '不明'); }
  }
  return { element, refresh };
}

/**
 * 保存容量のメーター（hub_client storage）。合計の正本は Account で、読めないときは 0 と出さず「読み込めません」と出す。
 * プランの購入は Hub の設定の保存容量で行う（この画面は表示と、そこへの入口だけ）。
 */
/** 次の更新時刻（日本時間）。 */
export function formatRenewalDate(ms) {
  return new Intl.DateTimeFormat('ja-JP', { timeZone: 'Asia/Tokyo', year: 'numeric', month: 'long', day: 'numeric', hour: '2-digit', minute: '2-digit' }).format(ms);
}

export function createStoragePanel({ document, invoke, openExternal }) {
  const make = builder(document);
  const element = make('div', undefined, 'card');
  const state = make('p', '', 'meta'); state.setAttribute('role', 'status');
  const meter = make('div', undefined, 'storage-meter'); meter.setAttribute('role', 'progressbar');
  meter.setAttribute('aria-label', '共通ストレージ使用率'); meter.hidden = true;
  const fill = make('i'); meter.append(fill);
  const banner = make('p', '', 'meta'); banner.setAttribute('role', 'status'); banner.hidden = true;
  // 自動更新は方式と次の更新時刻の表示だけ。申込み・取り消しは Web の画面で行う（AUTOPAY.md §6.4）。
  const renewal = make('p', '', 'meta'); renewal.setAttribute('role', 'status'); renewal.hidden = true;
  const actions = make('div', undefined, 'actions');
  const open = make('button', '容量を増やす・自動更新の設定（Hubで開く）', 'btn btn-secondary'); open.type = 'button';
  actions.append(open);
  element.append(settingHeader(document, { label: '保存容量', keywords: '容量 ストレージ プラン 購入 上限 保存容量' }),
    state, meter, banner, renewal, actions);
  const count = (v) => (Number.isSafeInteger(v) && v >= 0 ? v : null);
  function fail() {
    meter.hidden = true; banner.hidden = true; renewal.hidden = true;
    state.textContent = '読み込めません';
  }
  async function refresh() {
    let value;
    try { value = await invoke('hub_client', { name: 'storage' }); } catch { fail(); return; }
    const limit = count(value?.limitBytes), used = count(value?.usedBytes);
    if (typeof value?.planCode !== 'string' || limit === null || used === null || limit <= 0) { fail(); return; }
    const ratio = used / limit;
    const percent = Math.min(100, Math.round(ratio * 100));
    const level = ratio >= 1 ? 'full' : ratio >= 0.8 ? 'near' : 'normal';
    const plan = value.planCode === 'free' ? '無料' : `プラン ${value.planCode}`;
    state.textContent = `${plan}: ${formatBytes(used)} / ${formatBytes(limit)}（${percent}%）`;
    meter.hidden = false; meter.dataset.level = level;
    meter.setAttribute('aria-valuemin', '0'); meter.setAttribute('aria-valuemax', '100'); meter.setAttribute('aria-valuenow', String(percent));
    fill.style.width = `${percent}%`;
    banner.hidden = level === 'normal';
    banner.dataset.level = level;
    renewal.hidden = true;
    if (value.renewal === 'auto') {
      const next = Date.parse(value.nextRenewalAt);
      renewal.textContent = Number.isFinite(next) ? `自動更新: 有効 ・ 次の更新 ${formatRenewalDate(next)}` : '自動更新: 有効';
      renewal.hidden = false;
    } else if (value.renewal === 'manual' && value.planCode !== 'free') {
      renewal.textContent = '自動更新: オフ（手動で更新）';
      renewal.hidden = false;
    }
    banner.textContent = level === 'full' ? '容量の上限に達しています。新しいアップロードは止まっています。ファイルは消えません。' : '容量が上限の80%に達しました。';
  }
  open.addEventListener('click', async () => {
    try { await openExternal(`${new URL(await invoke('hub_origin')).origin}/settings#v2-settings-storage`); } catch { state.textContent = 'Hubを開けませんでした。'; }
  });
  state.textContent = '確認中…';
  return { element, refresh };
}
