// マーケットの一覧（2026-11-03）：検索・種別のチップ・並べ替え・正方形の札の格子（150px から、1280幅で5列。2026-11-04 所有者が密な一覧を選んだ）。
// 読み込みは app.js が渡す既存の読み（commerce_catalog / market_tickets）だけ。ここは読みを作らない。
// 続きは「さらに表示」を押したときだけ（先読みしない）。種別はカタログがサーバー側で受けないので、読んだ分から選ぶ。
import { CATEGORIES, SORTS, categoryLabel, inCategory, isCategory, isSort, matchesQuery, normalizeProduct, normalizeTicket, priceView, KIND_LABEL } from './market-model.mjs';
import { button, el, emptyState, media, skeletonTile } from './market-dom.mjs';
import { marketIcon } from './market-tree.mjs';
import { parseEntry } from './market-saved.mjs';

// 2026-11-04 所有者「全部のボタンをロゴ化」：種別・在庫・送料・並べ替えの字を記号にする。名前は aria-label と title に残す。
const iconChip = (document, label, name, className, onClick) => {
  const chip = button(document, '', `${className} is-icon`, onClick);
  chip.setAttribute('aria-label', label);
  chip.title = label;
  chip.append(marketIcon(document, name));
  return chip;
};

const SKELETON_COUNT = 8;
// 条件に合う物が0件でも続きがあるとき、自動で続きを読む回数（Commerce の仕様：最大3回）。
export const AUTO_CONTINUE_MAX = 3;
// 届け先の国の候補（制裁対象の国は入れない）。選んだ国は端末の中だけに覚える。
export const SHIP_TO_COUNTRIES = Object.freeze(['JP', 'US', 'GB', 'CA', 'AU', 'NZ', 'SG', 'HK', 'TW', 'KR', 'CN', 'TH', 'VN', 'PH', 'ID', 'MY', 'IN', 'AE', 'DE', 'FR', 'IT', 'ES', 'NL', 'BE', 'CH', 'AT', 'SE', 'NO', 'DK', 'FI', 'IE', 'PT', 'PL', 'BR', 'MX']);
const RECENT_SHOWN = 8;

// 種別をサーバーの kind へ。グッズは物理（受け取り店頭は「すべて」で出る）。ほかは読み込みなし（チケット・ゲームは別の読み）。
export const kindForCategory = category => (category === 'digital' ? 'digital' : category === 'goods' ? 'physical' : null);

/** `/` で検索欄へ移る条件：修飾キーなし、文字入力の欄にフォーカスが無いとき。 */
export function shouldFocusSearch(event, document) {
  if (event.key !== '/' || event.ctrlKey || event.metaKey || event.altKey || event.defaultPrevented) return false;
  const active = document.activeElement;
  if (!active || active === document.body) return true;
  const tag = String(active.tagName || '').toLowerCase();
  return !(tag === 'input' || tag === 'textarea' || tag === 'select' || active.isContentEditable === true || active.getAttribute?.('contenteditable') === 'true');
}

/** 札1枚：正方形の絵・題（2行）・価格（等幅数字）・販売者（淡色）。枠も面も無い。 */
export function renderTile(document, item, { onOpen, asset, showKind = false } = {}) {
  const tile = el(document, 'button', 'mk-tile');
  tile.type = 'button';
  tile.dataset.id = item.id;
  tile.dataset.kind = item.kind;
  if (item.origin) tile.dataset.origin = item.origin;
  tile.setAttribute('aria-label', `${item.title}の詳細を見る`);
  tile.append(media(document, { url: item.images[0], label: item.sellerName || item.title, alt: '', asset }));
  const body = el(document, 'span', 'mk-tile-body');
  body.append(el(document, 'span', 'mk-tile-title', item.title));
  const price = priceView(item);
  const priceLine = el(document, 'span', 'mk-tile-price');
  priceLine.append(el(document, 'span', 'mk-num', price.main));
  if (price.sub.startsWith('税込')) priceLine.append(el(document, 'span', 'mk-tile-tax', '税込'));
  body.append(priceLine);
  const seller = [showKind && item.kind !== 'goods' ? KIND_LABEL[item.kind] : '', item.sellerName].filter(Boolean).join(' · ');
  if (seller) body.append(el(document, 'span', 'mk-tile-seller', seller));
  if (item.origin) body.append(hubBadge(document, item.origin));
  tile.append(body);
  if (onOpen) tile.addEventListener('click', () => onOpen(item));
  return tile;
}

const hostOf = origin => { try { return new URL(origin).host; } catch { return String(origin); } };
/** 他のHubの商品の出どころ（ホスト名）。名前は翻訳しない。 */
export function hubBadge(document, origin) {
  const mark = el(document, 'span', 'mk-tile-hub');
  mark.setAttribute('translate', 'no');
  mark.append(marketIcon(document, 'globe'), el(document, 'span', 'mk-tile-hub-name', hostOf(origin)));
  return mark;
}

const WEEKDAY =['日', '月', '火', '水', '木', '金', '土'];

/**
 * チケットの行（Eventbrite の検索結果の配置）：左に日付の札（月・日・曜）、題、日時・会場、主催、右に最安の価格。
 * 日付が読めないときは札を空にし、行の形は崩さない。
 */
export function renderTicketRow(document, item, { onOpen, asset } = {}) {
  const row = el(document, 'button', 'mk-event');
  row.type = 'button';
  row.dataset.id = item.id;
  row.dataset.kind = item.kind;
  row.setAttribute('aria-label', `${item.title}の詳細を見る`);
  const date = new Date(item.startsAt);
  const valid = Boolean(item.startsAt) && !Number.isNaN(date.getTime());
  const day = el(document, 'span', 'mk-event-date');
  day.setAttribute('aria-hidden', 'true');
  if (valid) {
    day.append(el(document, 'span', 'mk-event-month', `${date.getMonth() + 1}月`), el(document, 'span', 'mk-event-day mk-num', String(date.getDate())), el(document, 'span', 'mk-event-week', WEEKDAY[date.getDay()]));
  }
  row.append(day);
  const body = el(document, 'span', 'mk-event-body');
  body.append(el(document, 'span', 'mk-event-title', item.title));
  const when = valid ? date.toLocaleString('ja-JP', { month: 'numeric', day: 'numeric', weekday: 'short', hour: '2-digit', minute: '2-digit' }) : '';
  const meta = [when, item.venueName].filter(Boolean).join(' · ');
  if (meta) body.append(el(document, 'span', 'mk-event-meta', meta));
  if (item.sellerName && item.sellerName !== item.venueName) body.append(el(document, 'span', 'mk-event-meta', item.sellerName));
  row.append(body);
  if (item.images[0]) row.append(media(document, { url: item.images[0], label: item.title, alt: '', asset, className: 'mk-media mk-event-thumb' }));
  row.append(el(document, 'span', 'mk-event-price mk-num', priceView(item).main));
  if (onOpen) row.addEventListener('click', () => onOpen(item));
  return row;
}

/**
 * deps：
 *  loadProducts({ query, sort, before }) -> Promise<{ items: 生の商品[], nextCursor }>   （既存の fetchShopCatalog を包む）
 *  loadTickets() -> Promise<生のイベント[]>                                            （既存の market_tickets）
 *  gamesHost / openGames() / setGamesQuery(q)                                           （既存の market-games.mjs の面）
 *  asset(img, url) / openItem(item) / friendlyError(error)
 */
export function createMarketBrowse({ document, host, deps, debounceMs = 250 }) {
  const state = {
    category: 'all', query: '', sort: 'new',
    products: { status: 'idle', items: [], nextCursor: null, key: '', more: false, message: '', failures: [] },
    tickets: { status: 'idle', items: [], message: '' },
    token: 0, timer: null, inStock: false, freeShipping: false, savedOnly: false,
  };
  const lists = deps.lists ?? null;
  const resolved = new Map(); // id -> 正規化した札 / null（読めなかった物）
  const waiters = new Set();
  const settle = () => { if (!state.products.status.startsWith('loading') && !state.products.more && state.tickets.status !== 'loading') { for (const done of waiters) done(); waiters.clear(); } };

  const root = el(document, 'div', 'mk-browse');
  const bar = el(document, 'div', 'mk-bar');
  const searchLabel = el(document, 'label', 'mk-search');
  const search = document.createElement('input');
  search.type = 'search';
  search.maxLength = 100;
  search.placeholder = '商品・販売者を検索';
  search.setAttribute('aria-label', 'マーケットを検索');
  searchLabel.append(search);
  const sortLabel = el(document, 'label', 'mk-sort');
  const sortMark = el(document, 'span', 'mk-sort-label');
  sortMark.setAttribute('aria-hidden', 'true');
  sortMark.append(marketIcon(document, 'sort'));
  sortLabel.append(sortMark);
  const sort = document.createElement('select');
  sort.setAttribute('aria-label', '並べ替え');
  for (const { key, label } of SORTS) { const option = document.createElement('option'); option.value = key; option.textContent = label; sort.append(option); }
  sortLabel.append(sort);
  bar.append(searchLabel);

  const chips = el(document, 'div', 'mk-chips');
  chips.setAttribute('role', 'group');
  chips.setAttribute('aria-label', '種別');
  const chipButtons = new Map();
  // 種別（すべて・デジタル・グッズ…）は左の列の木にある。本文には重ねて置かない（選択の入口を1つにする）。
  // 在庫あり・送料無料：同じ見た目のチップ（押すと入れ替わるスイッチ）。カタログの読みへそのまま渡す。
  const toggles = el(document, 'span', 'mk-toggles');
  const toggleButtons = new Map();
  for (const [key, label, name] of [['inStock', '在庫あり', 'stock'], ['freeShipping', '送料無料', 'shipping']]) {
    const chip = iconChip(document, label, name, 'mk-chip mk-toggle', () => { state[key] = !state[key]; syncChrome(); ensureLoaded(); renderBody(); });
    chip.dataset.toggle = key;
    toggleButtons.set(key, chip);
    toggles.append(chip);
  }
  // 届け先の国：選ぶと、その国へ送る実物だけに絞る（デジタル・チケットは影響なし）。覚えるのは端末の中だけ。
  const shipLabel = el(document, 'label', 'mk-ship');
  const shipMark = el(document, 'span', 'mk-sort-label');
  shipMark.setAttribute('aria-hidden', 'true');
  shipMark.append(marketIcon(document, 'globe'));
  const shipSelect = document.createElement('select');
  shipSelect.setAttribute('aria-label', '届け先の国');
  const names = (() => { try { return new Intl.DisplayNames([document.documentElement?.lang || 'ja'], { type: 'region' }); } catch { return null; } })();
  for (const code of ['', ...SHIP_TO_COUNTRIES]) { const option = document.createElement('option'); option.value = code; option.textContent = code ? (names?.of(code) ?? code) : '届く国'; shipSelect.append(option); }
  shipLabel.append(shipMark, shipSelect);
  shipLabel.hidden = !deps.shipTo;
  toggles.append(shipLabel);
  // 保存（♡）の一覧：端末の中の id から商品を読み直して並べる。
  const savedToggle = iconChip(document, '保存した商品', 'heart', 'mk-chip mk-saved-toggle', () => { state.savedOnly = !state.savedOnly; syncChrome(); renderBody(); });
  savedToggle.dataset.toggle = 'saved';
  savedToggle.hidden = !lists;
  toggles.append(savedToggle);
  chips.append(toggles);
  // 件数と並べ替えは格子の真上の1行（Etsy の検索結果：左に件数、右に並べ替え）。
  const results = el(document, 'div', 'mk-results');
  const count = el(document, 'p', 'mk-count');
  count.setAttribute('aria-live', 'polite');
  results.append(count, sortLabel);
  const body = el(document, 'div', 'mk-body');
  const recentSlot = el(document, 'div', 'mk-recent-slot');
  root.append(bar, chips, recentSlot, results, body);
  host.replaceChildren(root);

  /** チケット行と同じ形の骨組み（日付の札・題・日時）。 */
  const skeletonEvent = () => {
    const row = el(document, 'div', 'mk-event mk-skeleton');
    row.setAttribute('aria-hidden', 'true');
    row.append(el(document, 'span', 'mk-event-date mk-skel'));
    const lines = el(document, 'span', 'mk-event-body');
    lines.append(el(document, 'span', 'mk-skel mk-skel-line'), el(document, 'span', 'mk-skel mk-skel-line is-short'));
    row.append(lines);
    return row;
  };

  const openItem = item => { lists?.pushRecent(item.id, item.origin, item.origin ? item.raw : null); deps.openItem(item); };
  const tileOptions = () => ({ onOpen: openItem, asset: deps.asset, showKind: state.category === 'all' });

  /** 札＋♡：札はボタンなので♡は兄弟に置く（ボタンの中にボタンを入れない）。 */
  function savableTile(item) {
    const tile = renderTile(document, item, tileOptions());
    if (!lists) return tile;
    const wrap = el(document, 'div', 'mk-tile-wrap');
    const heart = button(document, '', 'mk-heart is-icon', () => {
      const on = lists.toggleSaved(item.id, item.origin, item.origin ? item.raw : null);
      heart.setAttribute('aria-pressed', String(on));
      heart.setAttribute('aria-label', on ? '保存を外す' : '保存する');
      heart.title = heart.getAttribute('aria-label');
      if (state.savedOnly && !on) renderBody();
    });
    const on = lists.isSaved(item.id, item.origin);
    heart.setAttribute('aria-pressed', String(on));
    heart.setAttribute('aria-label', on ? '保存を外す' : '保存する');
    heart.title = heart.getAttribute('aria-label');
    heart.append(marketIcon(document, 'heart'));
    wrap.append(tile, heart);
    return wrap;
  }

  /** 一覧の1件（主なHubは商品ID、他のHubは origin|ID）から札を読む。主なHubは1回だけ読み直し（読めない・売り切れ・非公開は捨てる）、
   *  他のHubは端末に控えた検査済みの形から作る（読み直す道は無い）。 */
  async function resolveItems(entries) {
    const found = await Promise.all(entries.map(async entry => {
      const parsed = parseEntry(entry);
      if (!parsed) return null;
      if (parsed.origin) { const snap = lists?.snapshot?.(entry); return snap ? normalizeProduct(snap) : null; }
      if (!resolved.has(entry)) {
        try { resolved.set(entry, normalizeProduct(await deps.loadProductById?.(entry))); } catch { resolved.set(entry, null); }
      }
      return resolved.get(entry);
    }));
    return found.filter(Boolean);
  }
  const recentEntries = () => (lists?.recentEntries ?? lists?.recent)?.call(lists) ?? [];
  const savedEntries = () => (lists?.savedEntries ?? lists?.saved)?.call(lists) ?? [];

  const recentHost = el(document, 'section', 'mk-recent');
  recentHost.hidden = true;
  recentSlot.append(recentHost);
  async function refreshRecent() {
    const ids = lists && deps.loadProductById && state.category === 'all' && !state.query && !state.savedOnly ? recentEntries().slice(0, RECENT_SHOWN) : [];
    if (!ids.length) { recentHost.hidden = true; recentHost.replaceChildren(); return; }
    const items = await resolveItems(ids);
    if (state.category !== 'all' || state.query || state.savedOnly) return;
    if (!items.length) { recentHost.hidden = true; recentHost.replaceChildren(); return; }
    const head = el(document, 'p', 'mk-recent-head');
    head.setAttribute('aria-label', '最近見た商品');
    head.append(marketIcon(document, 'clock'));
    const row = el(document, 'div', 'mk-recent-row');
    row.append(...items.map(item => renderTile(document, item, { onOpen: openItem, asset: deps.asset })));
    recentHost.replaceChildren(head, row);
    recentHost.hidden = false;
  }

  let savedToken = 0;
  async function renderSaved() {
    const token = ++savedToken;
    const ids = savedEntries();
    count.textContent = '';
    if (!ids.length) { body.replaceChildren(emptyState(document, { title: '保存した商品はありません', iconNode: marketIcon(document, 'heart') })); return; }
    body.setAttribute('aria-busy', 'true');
    const items = await resolveItems(ids);
    if (token !== savedToken || !state.savedOnly) return;
    body.removeAttribute('aria-busy');
    if (!items.length) { body.replaceChildren(emptyState(document, { title: '保存した商品はありません', iconNode: marketIcon(document, 'heart') })); return; }
    const grid = el(document, 'div', 'mk-grid');
    grid.append(...items.map(savableTile));
    count.textContent = `${items.length.toLocaleString('ja-JP')}件`;
    body.replaceChildren(grid);
  }

  /** 読めなかったHubの小さな印（記号＋ホスト名）。押すと一覧を読み直す。ほかのHubの商品は出し続ける。 */
  function failureRow() {
    const failed = state.products.failures ?? [];
    if (!failed.length || state.category === 'ticket') return [];
    const row = el(document, 'div', 'mk-hub-fails');
    for (const origin of failed) {
      const retry = button(document, '', 'mk-hub-fail', () => api.reload());
      retry.setAttribute('translate', 'no');
      retry.setAttribute('aria-label', `${hostOf(origin)} を再取得`);
      retry.title = retry.getAttribute('aria-label');
      retry.dataset.origin = origin;
      retry.append(marketIcon(document, 'retry'), el(document, 'span', 'mk-hub-fail-name', hostOf(origin)));
      row.append(retry);
    }
    return [row];
  }

  function visibleItems() {
    if (state.category === 'ticket') return state.tickets.items.filter(item => matchesQuery(item, state.query));
    return state.products.items.filter(item => inCategory(item, state.category));
  }

  function syncChrome() {
    for (const [key, chip] of chipButtons) {
      const on = key === state.category;
      chip.classList.toggle('on', on);
      chip.setAttribute('aria-pressed', String(on));
    }
    for (const [key, chip] of toggleButtons) { chip.classList.toggle('on', state[key]); chip.setAttribute('aria-pressed', String(state[key])); }
    shipSelect.value = deps.shipTo?.get?.() ?? '';
    savedToggle.classList.toggle('on', state.savedOnly);
    savedToggle.setAttribute('aria-pressed', String(state.savedOnly));
    toggles.hidden = state.category === 'game' || state.category === 'ticket';
    const isGame = state.category === 'game';
    sortLabel.hidden = isGame || state.category === 'ticket';
    root.dataset.category = state.category;
    if (search.value !== state.query) search.value = state.query;
    sort.value = state.sort;
  }

  function renderBody() {
    syncChrome();
    if (state.category === 'game') body.dataset.games = '1'; else delete body.dataset.games;
    if (state.category === 'game') {
      count.textContent = '';
      body.replaceChildren(deps.gamesHost);
      return;
    }
    void refreshRecent();
    if (state.savedOnly && lists && state.category !== 'ticket') { void renderSaved(); return; }
    const source = state.category === 'ticket' ? state.tickets : state.products;
    const loading = source.status === 'loading' || source.status === 'idle' || (source.status === 'loading-first');
    if (loading) {
      count.textContent = '';
      const ticket = state.category === 'ticket';
      const grid = el(document, 'div', ticket ? 'mk-events' : 'mk-grid');
      grid.append(...Array.from({ length: ticket ? 4 : SKELETON_COUNT }, () => (ticket ? skeletonEvent() : skeletonTile(document))));
      body.replaceChildren(grid);
      body.setAttribute('aria-busy', 'true');
      return;
    }
    body.removeAttribute('aria-busy');
    if (source.status === 'error') {
      count.textContent = '';
      body.replaceChildren(emptyState(document, { title: source.message || '読み込めませんでした', iconNode: marketIcon(document, 'store'), actionLabel: 'もう一度', onAction: () => api.reload(), role: 'alert' }));
      return;
    }
    const items = visibleItems();
    const filter = state.category === 'ticket' ? null : deps.filter?.();
    const filterRow = () => { if (!filter) return []; const row = el(document, 'p', 'mk-note mk-filter', `${filter.label} `); row.append(button(document, '解除', 'mk-link', () => { filter.clear(); api.reload(); })); return [row]; };
    const more = state.category !== 'ticket' && state.products.nextCursor;
    if (!items.length) {
      count.textContent = '';
      if (more) {
        // 続きがあるうちは「無い」と言わない。自動で続きを読んでいる間は骨組み、上限を超えたら続きのボタンだけ。
        if (state.products.more) {
          const grid = el(document, 'div', 'mk-grid');
          grid.append(...Array.from({ length: SKELETON_COUNT }, () => skeletonTile(document)));
          body.replaceChildren(...filterRow(), grid);
          body.setAttribute('aria-busy', 'true');
          return;
        }
        body.replaceChildren(...filterRow(), emptyState(document, { title: '続きがあります', iconNode: marketIcon(document, 'store'), actionLabel: 'さらに表示', onAction: () => api.more() }));
        return;
      }
      const label = categoryLabel(state.category);
      body.replaceChildren(...filterRow(), emptyState(document, state.query
        ? { title: `「${state.query}」は見つかりません`, iconNode: marketIcon(document, 'store'), actionLabel: '検索を消す', onAction: () => api.setQuery('') }
        : { title: state.category === 'all' ? '商品はまだありません' : `${label}はまだありません`, iconNode: marketIcon(document, 'store') }));
      return;
    }
    count.textContent = `${items.length.toLocaleString('ja-JP')}件${more ? '以上' : ''}`;
    let grid;
    if (state.category === 'ticket') {
      grid = el(document, 'div', 'mk-events');
      grid.setAttribute('role', 'list');
      grid.append(...items.map(item => { const row = renderTicketRow(document, item, { onOpen: openItem, asset: deps.asset }); row.setAttribute('role', 'listitem'); return row; }));
    } else {
      grid = el(document, 'div', 'mk-grid');
      grid.append(...items.map(savableTile));
    }
    const nodes = [...filterRow(), ...failureRow(), grid];
    if (more) {
      const row = el(document, 'div', 'mk-more');
      const next = button(document, state.products.more ? '読み込んでいます' : 'さらに表示', 'mk-btn', () => api.more());
      next.disabled = state.products.more;
      row.append(next);
      nodes.push(row);
    }
    if (state.products.message && state.category !== 'ticket') nodes.push(el(document, 'p', 'mk-note', state.products.message));
    body.replaceChildren(...nodes);
  }

  const viewKey = () => JSON.stringify([state.query, state.sort, kindForCategory(state.category), deps.filter?.()?.key ?? '', state.inStock, state.freeShipping, deps.shipTo?.get?.() ?? '', deps.scope?.() ?? '']);

  async function loadProducts({ more = false } = {}) {
    const token = ++state.token;
    const key = viewKey();
    const products = state.products;
    if (more) { if (!products.nextCursor || products.more) return; products.more = true; products.message = ''; }
    else { products.status = 'loading'; products.more = false; products.items = []; products.nextCursor = null; products.key = key; products.message = ''; products.failures = []; }
    renderBody();
    try {
      let continued = 0;
      let appending = more;
      for (;;) {
        const result = await deps.loadProducts({ query: state.query, sort: state.sort, before: appending ? products.nextCursor : null, inStock: state.inStock, freeShipping: state.freeShipping, kind: kindForCategory(state.category), ...(deps.shipTo?.get?.() ? { shipTo: deps.shipTo.get() } : {}) });
        if (token !== state.token) return;
        const known = new Set(appending ? products.items.map(item => item.key) : []);
        const items = (result?.items ?? []).map(normalizeProduct).filter(item => item && !known.has(item.key) && known.add(item.key));
        products.failures = Array.isArray(result?.failures) ? result.failures.filter(origin => typeof origin === 'string' && origin) : [];
        products.items = appending ? [...products.items, ...items] : items;
        const hasMore = result?.hasMore ?? Boolean(result?.nextCursor);
        products.nextCursor = hasMore ? (result?.nextCursor ?? null) : null;
        products.status = 'ready';
        // 条件に合う物が0件でも続きがあるなら、「無い」と言わずに続きを読む（自動で最大3回）。
        if (!visibleItems().length && products.nextCursor && continued < AUTO_CONTINUE_MAX) {
          continued++; appending = true; products.more = true; renderBody();
          continue;
        }
        break;
      }
      products.more = false;
    } catch (error) {
      if (token !== state.token) return;
      products.more = false;
      if (more || products.status === 'ready') products.message = '続きを読み込めませんでした。もう一度お試しください。';
      else { products.status = 'error'; products.message = deps.friendlyError ? deps.friendlyError(error) : ''; }
    }
    renderBody();
    settle();
  }
  async function loadTickets() {
    const tickets = state.tickets;
    tickets.status = 'loading';
    renderBody();
    try {
      const events = await deps.loadTickets();
      tickets.items = (events ?? []).map(normalizeTicket).filter(Boolean);
      tickets.status = 'ready';
    } catch (error) {
      tickets.status = 'error';
      tickets.message = deps.friendlyError ? deps.friendlyError(error) : '';
    }
    renderBody();
    settle();
  }

  function ensureLoaded() {
    if (state.category === 'game') { deps.openGames?.(); return; }
    if (state.category === 'ticket') { if (state.tickets.status === 'idle' || state.tickets.status === 'error') void loadTickets(); return; }
    const key = viewKey();
    if (state.products.status === 'idle' || state.products.status === 'error' || state.products.key !== key) void loadProducts();
  }

  function applyQuery() {
    state.timer = null;
    if (state.category === 'game') deps.setGamesQuery?.(state.query);
    ensureLoaded();
    renderBody();
  }

  const api = {
    root,
    state: () => ({ category: state.category, query: state.query, sort: state.sort }),
    show(category = state.category) { state.category = isCategory(category) ? category : 'all'; renderBody(); ensureLoaded(); },
    setCategory(category) {
      if (!isCategory(category)) return;
      state.category = category;
      deps.onCategory?.(category);
      renderBody();
      ensureLoaded();
    },
    setQuery(query, { immediate = true } = {}) {
      state.query = String(query ?? '').trim();
      if (search.value !== state.query && immediate) search.value = state.query;
      if (state.timer) { clearTimeout(state.timer); state.timer = null; }
      if (immediate || !debounceMs) applyQuery(); else state.timer = setTimeout(applyQuery, debounceMs);
    },
    setSort(next) {
      if (!isSort(next)) return;
      state.sort = next;
      sort.value = next;
      if (state.category === 'all' || state.category === 'digital' || state.category === 'goods') ensureLoaded();
      renderBody();
    },
    more() { void loadProducts({ more: true }); },
    /** 同期で保存の一覧が変わったとき、保存の表示中なら描き直す。 */
    refreshSaved() { if (state.savedOnly) renderBody(); },
    focusSearch() { search.focus(); search.select?.(); },
    /** 保存した商品の一覧を出す／戻る（テスト・外からの切り替え用）。 */
    setSavedOnly(on) { state.savedOnly = on === true; renderBody(); },
    reload() {
      if (state.category === 'ticket') void loadTickets();
      else if (state.category !== 'game') void loadProducts();
    },
    /** 読み込みが終わるまで待つ（テスト用）。 */
    settled() { return (state.products.status.startsWith('loading') || state.products.more || state.tickets.status === 'loading') ? new Promise(resolve => waiters.add(resolve)) : Promise.resolve(); },
    /** 商品の一覧から同じ販売者の札を返す（読み込み済みの範囲だけ。新しい読みはしない）。 */
    loadedProducts: () => state.products.items,
  };

  document.addEventListener('keydown', event => {
    if (!root.isConnected || deps.active?.() === false || !shouldFocusSearch(event, document)) return;
    event.preventDefault();
    api.focusSearch();
  });
  search.addEventListener('input', () => api.setQuery(search.value, { immediate: false }));
  search.addEventListener('keydown', event => { if (event.key === 'Enter') { event.preventDefault(); api.setQuery(search.value); } });
  shipSelect.addEventListener('change', () => { deps.shipTo?.set?.(shipSelect.value); syncChrome(); ensureLoaded(); renderBody(); });
  sort.addEventListener('change', () => api.setSort(sort.value));
  syncChrome();
  return api;
}
