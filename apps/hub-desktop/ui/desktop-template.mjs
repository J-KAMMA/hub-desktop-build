// 画面の型（docs/hub-ui-reference/DESIGN-SYSTEM.md §1、§5）。.app-shell の data-template に入れる。
// 列の幅は desktop-layouts.css が型ごとに一か所で決める（stream 600 · wide 980 · reading 680 · split と settings は 980）。
// ブラウザは本文の幅を持たない専用の型（窓いっぱい）。

export const TEMPLATES = Object.freeze(["stream", "wide", "reading", "split", "settings", "browser"]);

const BY_VIEW = Object.freeze({
  home: "stream", feed: "stream", search: "stream", notifications: "stream", profile: "stream",
  threads: "stream", hubpedia: "stream", contacts: "stream", bookmarks: "stream", lists: "stream",
  // 研究の一覧は、検索・表示元・作成が1段に並ぶ道具の行を持つ。600 では折れて窮屈なので、記事と同じ広い型にする（2026-11-12）。
  articles: "wide", code: "wide", research: "wide", community: "stream",
  videos: "wide", music: "wide", market: "wide", purchased: "wide", games: "wide", books: "wide",
  ranking: "wide", services: "wide", compute: "wide", node: "wide", ai: "wide",
  messages: "split",
  settings: "settings", wallet: "settings", cart: "settings", order: "settings",
  browser: "browser",
});

const BY_DETAIL = Object.freeze({
  article: "reading", hubpedia_article: "reading", book: "reading", book_chapter: "reading",
  ranking_item: "stream", service_item: "stream",
  research_project: "wide",
  video: "wide", music_artist: "wide", music_album: "wide", listing: "wide", commerce_product: "wide",
});

export function templateFor(view, detailName = "") {
  if (view === "detail") return BY_DETAIL[detailName] ?? "stream";
  return BY_VIEW[view] ?? "stream";
}
