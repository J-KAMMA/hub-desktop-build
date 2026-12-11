// Hub の行き先は7つ（docs/hub-information-architecture/DESIGN.md 2.1、所有者決定 2026-12-05）。
// 動画と音楽は既定でピン留めされ、左の記号の列は 7 + 2 = 9。Web（apps/hub/lib/hub-destinations.ts）と同じ並び。
//
// この表は2つのことを決める。
//   1. どの画面（view）がどの行き先に属するか（記号の列の「いま」の印、左の列に出す「下に置くもの」）。
//   2. 旧い入口（「すべて」の一覧にあった行、列から外れた記号）が、どこから開けるか。
// 旧い「すべて」の一覧は無くなった。その行は DESTINATION_LINKS として、属する行き先の左の列へ分けて入った。
// 交換・ブラウザ・AI は左の記号の列にも置く（12/05 所有者「左列のブラウザとかAIとかDEXが消えてる」）。右列の同じ道具も残る。
// コミュニティは記号の列に置かない（12/05 所有者「左列にはコミュニティ必要ない」）。フィードの左の列の木から開き、その間はフィードの記号が「いま」になる。

import { dexEnabled } from "./features.mjs";

export const DESTINATIONS = [
  { id: "home", label: "ホーム", view: "feed" },
  { id: "explore", label: "探す", view: "search" },
  { id: "notifications", label: "通知", view: "notifications" },
  { id: "messages", label: "メッセージ", view: "messages" },
  { id: "community", label: "コミュニティ", view: "community" },
  { id: "market", label: "マーケット", view: "market" },
  { id: "me", label: "自分", view: "me" },
];

// 既定のピン。「探す」の種類タブへの近道で、行き先ではない。
export const DEFAULT_PINS = ["videos", "music"];

// 記号の列に並ぶ画面（data-view）。上の群（行き先6つ + ピン2つ）と下の群（自分・設定）。
// マーケット・ブラウザ・AI・交換は列の下にまとめる（12/05 所有者「マーケットブラウザAIDEXは下の方がいい」）。
export const RAIL_TOOL_VIEWS = ["browser", "ai", "swap"];
export const RAIL_MAIN_VIEWS = ["feed", "search", "notifications", "messages", ...DEFAULT_PINS, "market", ...RAIL_TOOL_VIEWS];
export const RAIL_BOTTOM_VIEWS = ["me", "settings"];

// 画面から行き先へ。値は DESTINATIONS の id、"settings"、ピンなら画面名そのもの、右列だけの道具は "rail"。
export const VIEW_DESTINATION = {
  feed: "home", home: "settings",
  search: "explore", articles: "explore", illust: "explore", books: "explore", ranking: "explore", code: "explore", hubpedia: "explore", services: "explore",
  notifications: "notifications",
  messages: "messages", contacts: "messages",
  community: "community", threads: "community", research: "community",
  market: "market", cart: "market", order: "market", games: "market",
  purchased: "me", bookmarks: "me", lists: "me", profile: "me", wallet: "me", me: "me",
  settings: "settings", node: "settings", compute: "settings",
  videos: "videos", music: "music",
  ai: "rail", browser: "rail", swap: "me",
};

// 記号の列の中で、その行き先を表すボタンの画面名。右列だけの道具（ai・browser）は列に無い。
export function railViewFor(view) {
  if (RAIL_TOOL_VIEWS.includes(view)) return view;
  const destination = VIEW_DESTINATION[view];
  if (!destination || destination === "rail") return null;
  if (destination === "videos" || destination === "music") return destination;
  if (destination === "settings") return "settings";
  if (destination === "community") return "feed";
  return DESTINATIONS.find((entry) => entry.id === destination)?.view ?? null;
}

export function destinationOf(view) {
  return VIEW_DESTINATION[view] ?? null;
}

// 旧い画面名の読み替え。深いリンクや履歴に残った古い名前でも開ける。
//   mail … メールは 2026-12-07 に廃止。メッセージへ。
//   services … 一覧は7つの行き先に分けて入ったので、探すへ（Web の /services → /search と同じ）。
export const LEGACY_VIEW_ALIAS = {
  mail: { view: "messages", title: "メッセージ" },
  services: { view: "search", title: "探す" },
};

export function resolveLegacyView(view) {
  return LEGACY_VIEW_ALIAS[view] ?? null;
}

// 左の列の「下に置くもの」。[名前, 開き先, 記号]。開き先は画面名、"web:/道"（既定のブラウザで Web 版を開く）、"rail:名前"（右列を開く）。
// 画面が決まっている行は、列の木（フィード・メッセージ・マーケット・設定・音楽・動画）を持つ画面の木とは別の段に出す。
// サイト（hub-sites）は、その枝がこの系統に入って Desktop の画面ができるまで置かない（SITES_AVAILABLE）。
export const SITES_AVAILABLE = false;

export const DESTINATION_LINKS = {
  home: [],
  explore: [
    ["記事", "articles", "article"], ["作品", "illust", "image"], ["本", "books", "book"],
    ["ランキング", "ranking", "stats"], ["コード", "code", "code"],
  ],
  notifications: [],
  messages: [],
  community: [["スレッド", "threads", "thread"], ["プロジェクトと研究", "research", "research"]],
  market: [
    ["ゲーム", "games", "game"], ["ストア", "web:/store", "market"], ["仕事", "web:/work", "list"], ["収益", "web:/earnings", "stats"],
    ["広告", "web:/advertising", "at"], ["トークン", "web:/token", "wallet"], ["意図の実行", "web:/intent", "sparkle"],
  ],
  me: [
    ["購入", "purchased", "market"], ["ブックマーク", "bookmarks", "bookmark"], ["リスト", "lists", "list"],
    ["プロフィールを見る", "profile", "contacts"], ["ウォレット", "rail:wallet", "wallet"], ["スワップ", "swap", "swap"],
  ],
  settings: [["概要", "home", "home"], ["Personal Node", "node", "device"], ["Compute", "compute", "device"]],
};

// DEX は開発専用（2026-12-12 所有者決定）。公開版（機能 dex なし）では交換への行を出さない。
const DEX_LINK_TARGETS = ["swap"];

export function linksFor(destination) {
  const links = DESTINATION_LINKS[destination] ?? [];
  return dexEnabled() ? links : links.filter(([, target]) => !DEX_LINK_TARGETS.includes(target));
}

// 旧い「すべて」の一覧にあった行（APP_GROUPS）と、旧い記号の列にあった行。どれも新しい場所から開ける。
export const OLD_ENTRIES = [
  // 旧い「すべて」の一覧
  "research", "games", "books", "code", "web:/store", "web:/work", "web:/earnings", "web:/advertising", "web:/token",
  "node", "compute", "home", "ranking", "services", "web:/intent",
  // 旧い記号の列
  "feed", "notifications", "messages", "videos", "music", "illust", "articles", "market", "swap", "browser", "ai", "profile", "settings",
  // 旧い一覧の木にだけ入口があった行
  "community", "threads", "search", "bookmarks", "lists", "purchased", "contacts",
];

// 旧い入口が今どこから開けるか。"rail" は右列、"alias" は読み替え、それ以外は行き先の id。
export function whereIs(entry) {
  if (entry.startsWith("web:")) {
    const owner = Object.entries(DESTINATION_LINKS).find(([, links]) => links.some(([, target]) => target === entry));
    return owner ? owner[0] : null;
  }
  if (LEGACY_VIEW_ALIAS[entry]) return "alias";
  const destination = VIEW_DESTINATION[entry];
  if (destination === "rail") return "rail";
  return destination ?? null;
}
