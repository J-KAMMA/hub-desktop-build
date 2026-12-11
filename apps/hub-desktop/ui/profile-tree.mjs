// プロフィールの内側左列の木（2026-11-19、旦那様の決定：WebとDesktopは同じUI。中身の種類は本文の上の札でなく左の列に並べる）。
// 行：投稿（常に）→ 返信・メディア・スレッド・コミュニティ・記事・動画・音楽・研究・マーケット・コード（中身がある種類だけ）。件数は分かる種類だけ右に。
// 本人のときだけ、押せない見出し「自分」の下にブックマーク・リストなど。モデルは純粋な関数で、描くのは app.js の行（row）。
export const PROFILE_TREE_ICONS = {
  posts: 'post', replies: 'reply', media: 'image', threads: 'thread', communities: 'community',
  articles: 'article', videos: 'video', music: 'tracks', research: 'research', market: 'market', code: 'code',
};
export const PROFILE_CONNECTIONS = [['following', 'フォロー中', 'contacts'], ['followers', 'フォロワー', 'community']];
// 自分の行。id は app.js が開き先に結び付ける（既存のDesktopの画面があるものはそこへ、無いものはWeb版を開く）。
export const PROFILE_MINE_ROWS = [
  { id: 'bookmarks', label: 'ブックマーク', icon: 'bookmark' },
  { id: 'lists', label: 'リスト', icon: 'list' },
  { id: 'channel', label: 'チャンネルを管理', icon: 'video' },
  { id: 'creator', label: 'クリエイターセンター', icon: 'sparkle' },
  { id: 'drafts', label: '記事の下書き', icon: 'draft' },
  { id: 'series', label: '記事のシリーズ', icon: 'playlist' },
  { id: 'stats', label: '記事の統計', icon: 'stats' },
];

/**
 * tabs: createProfileBody の tabs()（{key,label,count?}）。active: いま開いている種類。own: 本人のプロフィールか。
 * 件数が 0 と分かっている種類は隠す（投稿だけは常に出す）。
 */
export function profileTreeModel({ tabs = [], active = 'posts', own = false } = {}) {
  const kinds = tabs
    .filter((tab) => tab.key === 'posts' || !(Number(tab.count) === 0))
    .map((tab) => ({
      key: tab.key, label: tab.label, icon: PROFILE_TREE_ICONS[tab.key] ?? 'list',
      count: tab.key !== 'posts' && Number.isFinite(Number(tab.count)) && tab.count !== '' && tab.count != null ? Number(tab.count) : null,
      current: tab.key === active,
    }));
  return { kinds, connections: PROFILE_CONNECTIONS.map(([kind, label, icon]) => ({ kind, label, icon, current: kind === active })), mine: own ? { label: '自分', rows: PROFILE_MINE_ROWS } : null };
}
