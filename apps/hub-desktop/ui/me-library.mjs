// 自分（view-me）の一覧（docs/hub-information-architecture/DESIGN.md 3）。Web の /me と同じ API（GET /api/me/library）を、
// hub_detail の固定の名前 me_library から読む（Rust が種類・状態・cursor の形を検査して固定のパスを組む）。
// 行は記号・題名・状態・日付・編集。ゲートつきと R-18 は題名だけ（題名が無ければ種類の名前）。説明文は置かない。
// 購入は Commerce の注文なので Hub は行を持たず、既存の「購入」の画面（purchased）を開く。
import { createState } from './state-view.mjs';

export const ME_KINDS = [
  { key: 'all', label: 'すべて' },
  { key: 'posts', label: '投稿', icon: 'thread' },
  { key: 'articles', label: '記事', icon: 'article' },
  { key: 'images', label: '画像', icon: 'image' },
  { key: 'bookmarks', label: 'ブックマーク', icon: 'bookmark' },
  { key: 'lists', label: 'リスト', icon: 'list' },
  { key: 'searches', label: '保存した検索', icon: 'search' },
  { key: 'purchases', label: '購入', view: 'purchased' },
  { key: 'drafts', label: '下書き', icon: 'article' },
];
export const ME_STATES = [
  { key: 'public', label: '公開' },
  { key: 'gated', label: '限定' },
  { key: 'private', label: '非公開' },
  { key: 'draft', label: '下書き' },
];
const ROW_ICON = { post: 'thread', article: 'article', image: 'image', bookmark: 'bookmark', list: 'list', search: 'search' };
const ROW_KIND_LABEL = { post: '投稿', article: '記事', image: '画像', bookmark: 'ブックマーク', list: 'リスト', search: '保存した検索' };
const STATE_LABEL = Object.fromEntries(ME_STATES.map((entry) => [entry.key, entry.label]));
// 保存した検索（第3段）はアカウントに保存した条件の一覧で、読みは hub_detail の me_saved_searches（saved-searches-account.mjs）。
// 行は名前だけ（結果は持たない）。押すと検索画面でその条件を呼び出し、外すボタンで消す。端末にだけ残る保存は件数を見せて1回だけ取り込む。

function el(doc, tag, className, text) {
  const node = doc.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

/** hub_detail に渡す { name, ids }。空の絞りは省く（Rust 側が形を検査する）。 */
export function libraryRequest(kind, state, cursor) {
  const ids = [kind === 'all' ? '' : kind, state ?? '', cursor ?? ''];
  while (ids.length && ids[ids.length - 1] === '') ids.pop();
  return { name: 'me_library', ids };
}

function formatDate(value) {
  const time = Date.parse(value);
  return Number.isFinite(time) ? new Date(time).toLocaleDateString('ja-JP') : '';
}

/** 1行。title が空（ゲートつき・R-18 の抜粋なし）のときは種類の名前を出す。 */
export function rowView(doc, row, { iconSvg, onOpen } = {}) {
  const item = el(doc, 'li', 'me-row');
  item.dataset.state = row.state;
  const icon = el(doc, 'span', 'me-row-icon');
  icon.setAttribute('aria-hidden', 'true');
  if (typeof iconSvg === 'function') icon.innerHTML = iconSvg(ROW_ICON[row.kind] ?? 'article');
  const open = el(doc, 'button', 'me-row-title', row.title || ROW_KIND_LABEL[row.kind] || '');
  open.type = 'button';
  open.onclick = () => onOpen?.(row.href, row.title);
  const meta = el(doc, 'p', 'me-row-meta');
  if (row.gated) meta.append(el(doc, 'span', 'me-mark me-mark-gated', '限定'));
  if (row.adult) meta.append(el(doc, 'span', 'me-mark me-mark-adult', '18'));
  meta.append(el(doc, 'span', 'me-row-state', STATE_LABEL[row.state] ?? ''));
  const when = formatDate(row.date);
  if (when) meta.append(el(doc, 'time', 'me-row-date', when));
  const text = el(doc, 'div', 'me-row-text');
  text.append(open, meta);
  item.append(icon, text);
  if (row.editHref) {
    const edit = el(doc, 'button', 'me-row-edit', '編集');
    edit.type = 'button';
    edit.onclick = () => onOpen?.(row.editHref, row.title);
    item.append(edit);
  }
  return item;
}

/** 保存した検索の1行。名前だけ（結果は持たない）。押すと条件を呼び出し、×で外す。 */
export function searchRowView(doc, item, { iconSvg, onApply, onRemove } = {}) {
  const row = el(doc, 'li', 'me-row');
  row.dataset.state = 'private';
  const icon = el(doc, 'span', 'me-row-icon');
  icon.setAttribute('aria-hidden', 'true');
  if (typeof iconSvg === 'function') icon.innerHTML = iconSvg('search');
  const open = el(doc, 'button', 'me-row-title', item.name || ROW_KIND_LABEL.search);
  open.type = 'button';
  open.onclick = () => onApply?.(item);
  const text = el(doc, 'div', 'me-row-text');
  text.append(open);
  const remove = el(doc, 'button', 'me-row-edit me-row-remove');
  remove.type = 'button';
  remove.setAttribute('aria-label', '削除');
  if (typeof iconSvg === 'function') remove.innerHTML = iconSvg('x');
  else remove.textContent = '×';
  remove.onclick = () => onRemove?.(item);
  row.append(icon, text, remove);
  return row;
}

/**
 * 一覧の本体。host に、種類の列・状態の列・行・続きを描く。
 * deps: { document, host, invoke, iconSvg?, onOpen(href, title), onView(view), describeError? }
 */
export function createMeLibrary(deps) {
  const { document: doc, host, invoke } = deps;
  let kind = 'all';
  let state = null;
  let generation = 0;
  let rows = [];
  let cursor = null;
  let status = 'idle';

  const nav = el(doc, 'div', 'me-library-nav');
  const kindsNode = el(doc, 'div', 'me-kinds');
  kindsNode.setAttribute('role', 'tablist');
  const statesNode = el(doc, 'div', 'me-states');
  statesNode.setAttribute('role', 'group');
  const importNode = el(doc, 'div', 'me-import');
  const body = el(doc, 'div', 'me-library-body');
  nav.append(kindsNode, statesNode, importNode);
  host.replaceChildren(nav, body);

  function chip(label, selected, onClick, extra) {
    const button = el(doc, 'button', `me-chip${selected ? ' on' : ''}`, label);
    button.type = 'button';
    if (extra) button.setAttribute('role', extra);
    button.setAttribute(extra === 'tab' ? 'aria-selected' : 'aria-pressed', String(selected));
    button.onclick = onClick;
    return button;
  }

  function paintNav() {
    kindsNode.replaceChildren(...ME_KINDS.map((entry) => chip(entry.label, entry.key === kind, () => {
      if (entry.view) { deps.onView?.(entry.view); return; }
      select(entry.key, null);
    }, 'tab')));
    const showStates = !['bookmarks', 'lists', 'searches'].includes(kind);
    statesNode.hidden = !showStates;
    statesNode.replaceChildren(...(showStates ? ME_STATES.map((entry) => chip(entry.label, entry.key === state, () => select(kind, state === entry.key ? null : entry.key))) : []));
  }

  function paintBody() {
    if (status === 'loading' && !rows.length) { body.replaceChildren(createState(doc, { kind: 'loading', rows: 4 })); return; }
    if (status === 'error' && !rows.length) {
      body.replaceChildren(createState(doc, { kind: 'error', iconSvg: deps.iconSvg, action: { label: '再読み込み', onClick: () => void load(true) } }));
      return;
    }
    if (!rows.length) { body.replaceChildren(createState(doc, { kind: 'empty', icon: 'inbox', title: 'なし', iconSvg: deps.iconSvg })); return; }
    const list = el(doc, 'ul', 'me-rows');
    list.append(...rows.map((row) => kind === 'searches'
      ? searchRowView(doc, row, { iconSvg: deps.iconSvg, onApply: deps.onApplySearch, onRemove: removeSearch })
      : rowView(doc, row, { iconSvg: deps.iconSvg, onOpen: deps.onOpen })));
    body.replaceChildren(list);
    if (cursor || status === 'error') {
      const more = el(doc, 'button', 'btn btn-ghost me-more', status === 'loading' ? '読み込んでいます…' : status === 'error' ? 'もう一度' : 'もっと見る');
      more.type = 'button';
      more.disabled = status === 'loading';
      more.onclick = () => void load(false);
      body.append(more);
    }
  }

  // この端末にだけ残る保存があれば、件数つきの1つのボタンで取り込める（押すまで何も送らない）。
  let importGeneration = 0;
  async function paintImport() {
    const mine = ++importGeneration;
    importNode.replaceChildren();
    if (kind !== 'searches' || !deps.deviceSearches) return;
    let pending = [];
    try { pending = (await deps.deviceSearches()) ?? []; } catch { pending = []; }
    if (mine !== importGeneration || kind !== 'searches' || !pending.length) return;
    const button = el(doc, 'button', 'me-chip me-import-button');
    button.type = 'button';
    const mark = el(doc, 'span', 'me-row-icon');
    mark.setAttribute('aria-hidden', 'true');
    if (typeof deps.iconSvg === 'function') mark.innerHTML = deps.iconSvg('plus');
    button.append(mark, el(doc, 'span', 'me-import-count', `この端末の${pending.length}件を取り込む`));
    button.onclick = async () => {
      button.disabled = true;
      try {
        await deps.accountSearches.importDevice(pending);
        deps.onDeviceImported?.();
        await load(true);
      } catch {
        status = 'error';
        paintBody();
      }
      void paintImport();
    };
    importNode.replaceChildren(button);
  }

  async function removeSearch(item) {
    if (await deps.accountSearches.remove(item.id)) rows = rows.filter((row) => row.id !== item.id);
    else status = 'error';
    paintBody();
  }

  async function loadSearches() {
    const mine = ++generation;
    rows = []; cursor = null; status = 'loading';
    paintBody();
    try {
      const items = await deps.accountSearches.list();
      if (mine !== generation) return;
      rows = items;
      status = 'ready';
    } catch {
      if (mine !== generation) return;
      status = 'error';
    }
    paintBody();
  }

  async function load(reset) {
    if (kind === 'searches') { await loadSearches(); return; }
    if (reset) { rows = []; cursor = null; }
    else if (!cursor && status !== 'error') return;
    const mine = ++generation;
    status = 'loading';
    paintBody();
    try {
      const page = await invoke('hub_detail', libraryRequest(kind, state, reset ? null : cursor));
      if (mine !== generation) return;
      const seen = new Set(rows.map((row) => row.id));
      rows = rows.concat((Array.isArray(page?.items) ? page.items : []).filter((row) => row && typeof row.id === 'string' && !seen.has(row.id)));
      cursor = typeof page?.nextCursor === 'string' ? page.nextCursor : null;
      status = 'ready';
    } catch {
      if (mine !== generation) return;
      status = 'error';
    }
    paintBody();
  }

  function select(nextKind, nextState) {
    kind = nextKind;
    state = nextState;
    paintNav();
    void paintImport();
    return load(true);
  }

  return {
    /** 開いたとき（または種類を指定して開くとき）。 */
    open(nextKind = kind, nextState = state) { return select(ME_KINDS.some((entry) => entry.key === nextKind && !entry.view) ? nextKind : 'all', nextState); },
    state: () => ({ kind, state, count: rows.length, hasMore: Boolean(cursor), status }),
  };
}
