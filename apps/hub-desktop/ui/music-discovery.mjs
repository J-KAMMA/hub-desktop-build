// 音楽を探す：入力候補つきの検索、ジャンル・年代・国の札、棚（人気・日本の曲・K-POP・洋楽・新しい曲）、
// 札や「すべて見る」で開く曲の一覧、アーティストの頁（再生数順＋「ラジオ」）。
// 読むのは Rust の閉じた読み取り口（hub_resource music_discovery / music_suggest）だけ。外へは出ない。
// 再生は既存の経路（actions.playWork / playQueue）。購入の操作は置かない。
import { createArtwork } from './music-youtube.mjs';

export const RADIO_REQUEST_EVENT = 'hub:music-radio-request';
const DECADES = [1970, 1980, 1990, 2000, 2010, 2020];
const REGION_LABEL = { ja: '日本', ko: '韓国', en: '洋楽', other: '世界' };
const HIDDEN_CATEGORIES = new Set(['未分類', 'その他']);
const SUGGEST_DELAY_MS = 180;
const SUGGEST_MIN_CHARS = 2;

/** 1.2万・3.4億（日本語の短い数）。 */
export function compactCount(value) {
  const n = Number(value);
  if (!Number.isFinite(n) || n < 0) return '';
  if (n >= 1e8) return `${(n / 1e8).toFixed(n >= 1e9 ? 0 : 1).replace(/\.0$/, '')}億`;
  if (n >= 1e4) return `${(n / 1e4).toFixed(n >= 1e5 ? 0 : 1).replace(/\.0$/, '')}万`;
  return String(Math.trunc(n));
}

/** 曲の下の一行：アーティスト・ジャンル・年。年が不明（0）のときは年を出さない。 */
export function workMeta(work) {
  const year = Number(work?.year) >= 1000 ? String(work.year) : '';
  return [work?.artist, work?.genre && work.genre !== '音楽' ? work.genre : '', year].filter(Boolean).join('・');
}

/** 棚の指定文字列：popular / newest / region:ja / decade:1990 / category:ロック / artist:<key> */
export const shelfSpec = { category: category => `category:${category}`, decade: decade => `decade:${decade}`, region: region => `region:${region}`, artist: key => `artist:${key}` };

/** サーバーの返事を検めて、描ける形にそろえる（形の違うものは捨てる）。 */
export function readHome(data) {
  const shelves = (Array.isArray(data?.shelves) ? data.shelves : [])
    .filter(shelf => shelf && typeof shelf.id === 'string' && typeof shelf.spec === 'string' && typeof shelf.title === 'string')
    .map(shelf => ({ id: shelf.id, title: shelf.title, spec: shelf.spec, works: validWorks(shelf.works) }));
  const f = data?.facets ?? {};
  const list = (value, pick) => (Array.isArray(value) ? value.map(pick).filter(Boolean) : []);
  return {
    shelves,
    categories: list(f.categories, item => typeof item?.key === 'string' && Number.isFinite(item.count) && !HIDDEN_CATEGORIES.has(item.key) ? { key: item.key, count: item.count } : null).slice(0, 12),
    decades: list(f.decades, item => DECADES.includes(item?.decade) ? { decade: item.decade, count: Number(item.count) || 0 } : null),
    regions: list(f.regions, item => REGION_LABEL[item?.region] ? { region: item.region, count: Number(item.count) || 0 } : null),
  };
}

export function validWorks(value) {
  return (Array.isArray(value) ? value : []).filter(work => work && typeof work.id === 'string' && typeof work.title === 'string' && Array.isArray(work.services));
}

export function readSuggestions(data) {
  return {
    artists: (Array.isArray(data?.artists) ? data.artists : []).filter(item => typeof item?.key === 'string' && typeof item?.name === 'string').slice(0, 5),
    works: (Array.isArray(data?.works) ? data.works : []).filter(item => typeof item?.id === 'string' && typeof item?.title === 'string').slice(0, 5),
  };
}

/** 棚を開くたびに変える：2〜4ページ目からランダムに1ページ。空・失敗なら最初のページに戻す（music-home.mjs の loadVariedRecommended と同じ考え方）。 */
export const SHELF_VARY_PAGES = 3;
export async function loadVariedShelf({ loadPage, spec, first, random = Math.random }) {
  const page = 1 + Math.floor(random() * SHELF_VARY_PAGES);
  try {
    const works = validWorks((await loadPage(spec, page))?.works);
    return works.length ? works : first;
  } catch { return first; }
}

const el = (document, tag, className, text) => {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
};
const button = (document, className, text, label) => {
  const node = el(document, 'button', className, text);
  node.type = 'button';
  if (label) node.setAttribute('aria-label', label);
  return node;
};

/**
 * loaders: home() -> { shelves, facets }, shelf(spec, page) -> { works, hasMore }, suggest(q) -> { artists, works }
 * actions: playWork(work), playQueue(entries), search(query)
 */
export function createMusicDiscovery({ document, hubAsset, loaders, actions, random = null, requestIdle = callback => setTimeout(callback, 0), win = document.defaultView }) {
  const root = el(document, 'section', 'md');
  root.setAttribute('aria-label', '音楽を探す');
  let disposed = false;
  let view = { kind: 'home' };
  let home = null;
  let firstPages = [];
  let loading = false;

  /* ---- 検索と入力候補 ---- */
  const form = el(document, 'form', 'md-search');
  form.setAttribute('role', 'search');
  const input = el(document, 'input');
  input.type = 'search';
  input.maxLength = 40;
  input.autocomplete = 'off';
  input.placeholder = '曲名・アーティスト';
  input.setAttribute('aria-label', '音楽を探す');
  input.setAttribute('role', 'combobox');
  input.setAttribute('aria-autocomplete', 'list');
  const list = el(document, 'ul', 'md-suggest');
  list.setAttribute('role', 'listbox');
  list.hidden = true;
  form.append(input, list);
  let timer = null;
  let ticket = 0;
  let active = -1;
  const closeSuggest = () => { list.hidden = true; list.replaceChildren(); active = -1; input.setAttribute('aria-expanded', 'false'); };
  const pick = item => { closeSuggest(); input.value = ''; item(); };
  function paintSuggest(data) {
    const rows = [
      ...data.artists.map(artist => ({ icon: '♪', label: artist.name, sub: '', run: () => openShelf(shelfSpec.artist(artist.key), artist.name, { artist }) })),
      ...data.works.map(work => ({ icon: '▶', label: work.title, sub: work.artist, run: () => actions.search(`${work.title}`) })),
    ];
    list.replaceChildren(...rows.map((row, index) => {
      const item = el(document, 'li');
      item.setAttribute('role', 'option');
      item.id = `md-suggest-${index}`;
      const open = button(document, 'md-suggest-item');
      open.tabIndex = -1;
      open.append(el(document, 'span', 'md-suggest-icon', row.icon), el(document, 'span', 'md-suggest-label', row.label), ...(row.sub ? [el(document, 'span', 'md-suggest-sub', row.sub)] : []));
      open.onmousedown = event => event.preventDefault();
      open.onclick = () => pick(row.run);
      item.append(open);
      return item;
    }));
    list.hidden = rows.length === 0;
    input.setAttribute('aria-expanded', String(rows.length > 0));
    list.rows = rows;
    active = -1;
  }
  input.addEventListener('input', () => {
    clearTimeout(timer);
    const text = input.value.normalize('NFKC').trim();
    if ([...text].length < SUGGEST_MIN_CHARS) { ticket++; closeSuggest(); return; }
    const mine = ++ticket;
    timer = setTimeout(async () => {
      try {
        const data = readSuggestions(await loaders.suggest(text));
        if (!disposed && mine === ticket) paintSuggest(data);
      } catch { /* 候補が出ないだけ。エラーにしない */ }
    }, SUGGEST_DELAY_MS);
  });
  input.addEventListener('keydown', event => {
    const rows = list.rows ?? [];
    if (event.key === 'ArrowDown' && rows.length) { event.preventDefault(); active = Math.min(rows.length - 1, active + 1); }
    else if (event.key === 'ArrowUp' && rows.length) { event.preventDefault(); active = Math.max(-1, active - 1); }
    else if (event.key === 'Escape') { closeSuggest(); return; }
    else return;
    [...list.children].forEach((child, index) => child.setAttribute('aria-selected', String(index === active)));
    input.setAttribute('aria-activedescendant', active >= 0 ? `md-suggest-${active}` : '');
  });
  form.onsubmit = event => {
    event.preventDefault();
    const rows = list.rows ?? [];
    if (active >= 0 && rows[active]) return pick(rows[active].run);
    const text = input.value.normalize('NFKC').trim();
    closeSuggest();
    if (text) actions.search(text);
  };
  input.addEventListener('blur', () => setTimeout(closeSuggest, 120));

  /* ---- 曲の行・札・棚 ---- */
  const rowFor = (work, group) => {
    const node = el(document, 'div', 'mh-song md-song');
    node.dataset.key = `work:${work.id}`;
    node.setAttribute('role', 'listitem');
    const open = button(document, 'mh-song-open', undefined, `${work.title}${work.artist ? `、${work.artist}` : ''}を再生`);
    const copy = el(document, 'span', 'mh-song-copy');
    const meta = [workMeta(work), Number(work.views) > 0 ? `${compactCount(work.views)}回` : ''].filter(Boolean).join('・');
    copy.append(el(document, 'strong', 'mh-song-title', work.title), el(document, 'span', 'mh-song-meta', meta));
    open.append(createArtwork(document, work, { hubAsset, className: 'mw-art mw-art-tile' }), copy);
    open.onclick = () => { if (actions.playQueue) actions.playQueue(group.map(item => ({ kind: 'work', work: item })).slice(group.indexOf(work))); else actions.playWork(work); };
    node.append(open);
    return node;
  };
  const chip = (label, run) => { const node = button(document, 'md-chip', label); node.onclick = run; return node; };
  const chipRow = (name, chips) => {
    if (!chips.length) return null;
    const row = el(document, 'div', 'md-chips');
    row.setAttribute('role', 'group');
    row.setAttribute('aria-label', name);
    row.append(...chips);
    return row;
  };

  function shelfSection(shelf) {
    const section = el(document, 'section', 'mh-shelf md-shelf');
    section.dataset.shelf = shelf.id;
    section.setAttribute('aria-label', shelf.title);
    const head = el(document, 'header', 'mh-shelf-head');
    head.append(el(document, 'h3', 'mh-shelf-title', shelf.title));
    const tools = el(document, 'div', 'mh-shelf-tools');
    const all = button(document, 'mh-play-all', 'すべて見る', `${shelf.title}をすべて見る`);
    all.onclick = () => openShelf(shelf.spec, shelf.title);
    tools.append(all);
    head.append(tools);
    const rows = el(document, 'div', 'mh-pager');
    rows.setAttribute('role', 'list');
    for (const work of shelf.works) rows.append(rowFor(work, shelf.works));
    section.append(head, rows);
    return section;
  }

  function paintHome() {
    const children = [form];
    if (home) {
      const chips = [
        chipRow('ジャンル', home.categories.map(item => chip(`${item.key} ${compactCount(item.count)}`, () => openShelf(shelfSpec.category(item.key), item.key)))),
        chipRow('年代', home.decades.map(item => chip(`${item.decade}年代 ${compactCount(item.count)}`, () => openShelf(shelfSpec.decade(item.decade), `${item.decade}年代`)))),
        chipRow('国', home.regions.map(item => chip(`${REGION_LABEL[item.region]} ${compactCount(item.count)}`, () => openShelf(shelfSpec.region(item.region), REGION_LABEL[item.region])))),
      ].filter(Boolean);
      children.push(...chips, ...home.shelves.filter(shelf => shelf.works.length).map(shelfSection));
    } else if (loading) children.push(el(document, 'p', 'mh-quiet-line', '読み込み中'));
    root.replaceChildren(...children);
  }

  /* ---- 札や「すべて見る」で開く一覧（アーティストの頁もこれ） ---- */
  const listView = { spec: '', title: '', works: [], page: 0, more: false, busy: false, artist: null };
  function paintList() {
    const back = button(document, 'md-back', '‹', '戻る');
    back.onclick = () => { view = { kind: 'home' }; paintHome(); };
    const head = el(document, 'header', 'md-list-head');
    head.append(back, el(document, 'h3', 'mh-shelf-title', listView.title));
    if (listView.works.length) {
      const radio = button(document, 'md-radio', 'ラジオ', `${listView.title}のラジオを始める`);
      radio.dataset.radioEntry = 'true';
      radio.onclick = () => startRadio();
      head.append(radio);
    }
    const rows = el(document, 'div', 'md-rows');
    rows.setAttribute('role', 'list');
    for (const work of listView.works) rows.append(rowFor(work, listView.works));
    const children = [head, rows];
    if (!listView.works.length && !listView.busy) children.push(el(document, 'p', 'mh-quiet-line', '曲がありません'));
    if (listView.more) { const more = button(document, 'md-more', listView.busy ? '…' : 'もっと見る'); more.disabled = listView.busy; more.onclick = () => void loadPage(); children.push(more); }
    root.replaceChildren(form, ...children);
  }
  async function loadPage() {
    if (listView.busy) return;
    listView.busy = true;
    paintList();
    try {
      const data = await loaders.shelf(listView.spec, listView.page);
      const works = validWorks(data?.works);
      const seen = new Set(listView.works.map(work => work.id));
      listView.works = [...listView.works, ...works.filter(work => !seen.has(work.id))];
      listView.more = Boolean(data?.hasMore) && works.length > 0;
      listView.page += 1;
    } catch { listView.more = false; }
    listView.busy = false;
    if (!disposed && view.kind === 'list') paintList();
  }
  function openShelf(spec, title, extra = {}) {
    Object.assign(listView, { spec, title, works: [], page: 0, more: false, busy: false, artist: extra.artist ?? null });
    view = { kind: 'list' };
    void loadPage();
  }

  /* 「ラジオ」の入口。受け取るのはラジオ側（hub:music-radio-request を preventDefault）。誰も受けなければ見えている曲を順に鳴らす。 */
  function startRadio() {
    const seed = listView.artist ? { kind: 'artist', key: listView.artist.key, name: listView.artist.name } : { kind: 'shelf', spec: listView.spec, title: listView.title };
    let taken = false;
    try {
      const EventCtor = win?.CustomEvent ?? globalThis.CustomEvent;
      const event = new EventCtor(RADIO_REQUEST_EVENT, { detail: seed, cancelable: true });
      win?.dispatchEvent(event);
      taken = event.defaultPrevented;
    } catch { taken = false; }
    if (!taken && listView.works.length) actions.playQueue?.(listView.works.map(work => ({ kind: 'work', work })));
    return taken;
  }

  async function refresh() {
    if (disposed || home || loading) return;
    loading = true;
    paintHome();
    try { home = readHome(await loaders.home()); firstPages = home.shelves.map(shelf => shelf.works); await vary(); } catch { home = null; }
    loading = false;
    if (!disposed && view.kind === 'home') paintHome();
  }
  // random を渡されたときだけ、各棚を最初のページ以外から読み直す。
  async function vary() {
    if (!random || !home) return;
    const shelves = home.shelves, firsts = firstPages;
    const next = await Promise.all(shelves.map((shelf, index) => firsts[index]?.length
      ? loadVariedShelf({ loadPage: loaders.shelf, spec: shelf.spec, first: firsts[index], random })
      : firsts[index] ?? []));
    if (home?.shelves === shelves) next.forEach((works, index) => { shelves[index].works = works; });
  }
  async function reroll() {
    if (disposed || !home || loading) return;
    await vary();
    if (!disposed && view.kind === 'home') paintHome();
  }
  paintHome();
  return {
    element: root,
    refresh,
    reroll,
    openShelf,
    startRadio,
    get view() { return view.kind; },
    destroy() { disposed = true; clearTimeout(timer); root.remove(); },
  };
}
