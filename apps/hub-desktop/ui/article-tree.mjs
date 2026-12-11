// 記事の内側左列の木（2026-11-02、旦那様の決定：列は木で、押しても列は変わらない）。
// 根：ホーム（枝：新着・フォロー中）と、サインイン中だけの行（保存した記事・下書き・シリーズ・マガジン・統計）。
// 「シリーズ」「マガジン」「統計」はDesktopに専用の画面が無く、Web版のHubを既定のブラウザで開く。行に web 印を付け、ツールチップで伝える。
// 枝は曲がり線でぶら下がる（フィードの木と同じ class：sidebar-tree / sidebar-tree-root / sidebar-tree-children / is-tree-first / is-tree-last）。
// 行を押すと onGo(route) を呼ぶだけで、列は作り直さない。選択中の行だけ select(route) で付け替える。
import { sidebarIcon } from './sidebar-media.mjs';

const WEB_HINT = 'Web版のHubをブラウザで開きます';

/** route の同一性。{page:'tag', id} は id まで見る。 */
export const sameRoute = (a, b) => Boolean(a && b) && a.page === b.page && (a.id ?? null) === (b.id ?? null);
export const routeKey = route => `${route.page}${route.id ? `:${route.id}` : ''}`;

/**
 * 木の定義。音楽・動画と同じ形（2026-11-20、Web と同じ）：ホーム（新着）/ フォロー中 / 押せない分類名「自分」
 * （保存した記事・下書き・シリーズ・マガジン・統計）。フォロー中と自分はサインイン中だけ。
 */
export function articleTreeModel({ signedIn = false } = {}) {
  return [
    { label: 'ホーム', icon: 'home', route: { page: 'home' }, children: [{ label: '新着', route: { page: 'new' } }] },
    ...(signedIn ? [
      { label: 'フォロー中', icon: 'community', route: { page: 'following' }, children: null },
      {
        group: '自分',
        children: [
          { label: '保存した記事', icon: 'bookmark', route: { page: 'saved' } },
          { label: '下書き', icon: 'draft', route: { page: 'drafts' } },
          { label: 'シリーズ', icon: 'playlist', route: { page: 'series' }, web: true },
          { label: 'マガジン', icon: 'article', route: { page: 'magazines' }, web: true },
          { label: '統計', icon: 'stats', route: { page: 'stats' }, web: true },
        ],
      },
    ] : []),
  ];
}

const stamp = article => {
  const value = Date.parse(article?.publishedAt ?? article?.createdAt ?? article?.updatedAt ?? '');
  return Number.isFinite(value) ? value : 0;
};

/**
 * 記事の並び。new は新しい順。following はフォロー中の人（handle の集合）か、フォロー中のタグが付いた記事だけを新しい順に。
 * それ以外（null）は取得した順のまま。
 */
export function arrangeArticles(items, { sort = null, followedHandles = [], followedTags = [] } = {}) {
  const list = Array.isArray(items) ? [...items] : [];
  if (sort !== 'new' && sort !== 'following') return list;
  const handles = new Set(followedHandles.map(handle => String(handle).replace(/^@/, '').toLowerCase()));
  const tagSet = new Set(followedTags.filter(tag => typeof tag === 'string' && tag).map(tag => tag.toLowerCase()));
  const byTag = item => (Array.isArray(item?.tags) ? item.tags : []).some(tag => typeof tag === 'string' && tagSet.has(tag.toLowerCase()));
  const byAuthor = item => item?.authorHandle && handles.has(String(item.authorHandle).replace(/^@/, '').toLowerCase());
  const kept = sort === 'following' ? list.filter(item => byAuthor(item) || byTag(item)) : list;
  return kept.map((item, index) => ({ item, index })).sort((a, b) => stamp(b.item) - stamp(a.item) || a.index - b.index).map(entry => entry.item);
}

/** 枝の最初と最後に印を付ける（線の上端と、最後の行の曲がり角）。app.js の markTreeEdges と同じ規則。 */
export function markEdges(kids) {
  const items = [...kids.querySelectorAll(':scope > .sidebar-context-item')];
  for (const node of kids.querySelectorAll(':scope > .is-tree-first, :scope > .is-tree-last')) node.classList.remove('is-tree-first', 'is-tree-last');
  items[0]?.classList.add('is-tree-first');
  items.at(-1)?.classList.add('is-tree-last');
}

/**
 * host に木を描く。返す select(route) は選択中の行を付け替えるだけ（列は作り直さない）。
 */
export function renderArticleTree({ document, host, model, route, onGo }) {
  const rows = [];
  const row = (parent, entry, className) => {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = `sidebar-context-item ${className}`.trim();
    button.dataset.route = routeKey(entry.route);
    const label = document.createElement('span');
    label.className = 'sidebar-item-label';
    label.textContent = entry.label;
    button.title = entry.web ? `${entry.label}（${WEB_HINT}）` : entry.label;
    if (entry.web) button.dataset.web = 'true';
    if (entry.icon) button.append(sidebarIcon(document, entry.icon));
    button.append(label);
    button.onclick = () => onGo(entry.route);
    rows.push({ button, route: entry.route });
    parent.append(button);
    return button;
  };
  const groups = [];
  for (const root of model) {
    const group = document.createElement('div');
    group.className = 'sidebar-tree';
    if (root.group) {
      // 押せない分類名。行は枝だけ（音楽の木と同じ）。
      const head = document.createElement('div');
      head.className = 'sidebar-tree-group-label';
      head.textContent = root.group;
      group.append(head);
    } else row(group, root, 'sidebar-nav-row sidebar-tree-root');
    if (root.children) {
      const kids = document.createElement('div');
      kids.className = 'sidebar-tree-children';
      kids.setAttribute('role', 'group');
      kids.setAttribute('aria-label', root.group ?? root.label);
      for (const child of root.children) {
        row(kids, child, child.icon ? 'sidebar-nav-row' : '');
        if (child.children?.length) {
          const nested = document.createElement('div');
          nested.className = 'sidebar-tree-children article-tree-nested';
          nested.setAttribute('role', 'group');
          nested.setAttribute('aria-label', child.label);
          for (const grand of child.children) row(nested, grand, 'article-tree-leaf');
          markEdges(nested);
          kids.append(nested);
        }
      }
      markEdges(kids);
      group.append(kids);
    }
    groups.push(group);
  }
  host.append(...groups);

  function select(next) {
    let marked = false;
    for (const item of [...rows].reverse()) {
      const on = !marked && sameRoute(item.route, next);
      if (on) marked = true;
      item.button.classList.toggle('on', on);
      if (on) item.button.setAttribute('aria-current', 'page'); else item.button.removeAttribute('aria-current');
    }
  }
  select(route);
  return { select, rows: () => rows.map(item => item.button) };
}
