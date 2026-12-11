// 内側左列（#sidebar-context）の画面ごとの中身（2026-10-15、旦那様「内側左列の使い方が下手すぎる」と参考画面）。
// 動画は「上の段 → フォロー中 › → マイページ ›」、音楽・フィード・記事は「上の段 → マイページ ›」の骨組み（フォロー中は動画だけ）。カテゴリとタグは本文の上のチップ。
// 列はアイコンの列の行き先を繰り返さない（マイページだけは本人の画面を開く）。中身が無い画面では列ごと畳む。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fixture, settle, source, css, html, WITH_CONTENT, EMPTY } from "./sidebar-context.fixture.mjs";

test("each view's column holds its own navigation and never repeats a rail destination ", async () => {
  const f = fixture();
  for (const view of WITH_CONTENT) { f.show(view); await settle(); }
  for (const view of WITH_CONTENT) {
    f.show(view);
    assert.equal(f.shell.classList.contains("sidebar-collapsed"), false, `${view} keeps the column open`);
    assert.ok(f.items().length >= 1, `${view} has at least its home row`);
    for (const node of f.items()) {
      f.calls.length = 0;
      node.click();
      // マーケットの木（マーケット/自分）は、買い物の画面どうしの行き来でマーケットへ戻る（木の根が行き先）。
      assert.deepEqual(f.calls.filter(([kind, target]) => kind === "rail" && !(["market", "cart", "purchased", "order"].includes(view) && target === "market") && !(["threads", "community"].includes(view) && ["feed", "threads", "community"].includes(target) && node.classList.contains("sidebar-tree-root"))), [], `${view}: "${node.textContent}" does not jump to a rail destination`);
      f.show(view);
    }
  }
  f.dom.window.close();
});

test("profile keeps the column open and mirrors the body's sections as selected rows", async () => {
  const f = fixture();
  f.show("profile");
  await settle();
  f.show("profile");
  assert.equal(f.shell.classList.contains("sidebar-collapsed"), false, "profile has its own rows");
  const rows = f.items().slice(1); // 先頭は根「プロフィール」
  const labels = [...f.document.querySelectorAll("#sidebar-context .sidebar-item-label")].map((node) => node.textContent);
  assert.deepEqual(labels, ["プロフィール", "投稿", "メディア", "スレッド", "ブックマーク", "リスト", "チャンネルを管理", "クリエイターセンター", "記事の下書き", "記事のシリーズ", "記事の統計", "購入", "ウォレット", "スワップ"]);
  assert.equal(f.document.querySelector("#sidebar-context .sidebar-tree-sub").textContent, "自分", "non-clickable group label");
  assert.equal(f.document.querySelector("#profile-posts .profile-tabs, #profile-posts .profile-tab"), null, "no tab strip above the posts");
  assert.deepEqual([...f.document.querySelectorAll("#sidebar-context .sidebar-item-meta")].map((node) => node.textContent), ["1", "1"]);
  assert.ok(rows[0].classList.contains("on"));
  assert.equal(rows[0].getAttribute("aria-current"), "true");
  f.calls.length = 0;
  rows[1].click();
  assert.deepEqual(f.calls.filter(([kind]) => kind === "rail"), [], "a section row never jumps to a rail destination");
  const after = f.items().slice(1);
  assert.equal(after[1].classList.contains("on"), true, "the pressed section is selected");
  assert.equal(after[1].getAttribute("aria-current"), "true");
  assert.equal(after[0].classList.contains("on"), false);
  assert.equal(f.document.querySelector("#profile-posts .profile-panel").dataset.tab, "media", "the body follows the same tab");
  f.calls.length = 0;
  [...f.document.querySelectorAll("#sidebar-context .sidebar-context-item")].find((node) => node.textContent === "リスト").click();
  assert.deepEqual(f.calls.filter(([kind]) => kind === "mine"), [["mine", "lists"]], "a 自分 row opens its destination");
  f.dom.window.close();
});

test("videos, music, feed and articles are curved-line trees; no heading rows, no マイページ section (2026-11-02)", async () => {
  const f = fixture();
  const expected = {
    videos: { roots: ["ホーム", "ショート", "フォロー中"], rows: ["あとで見る", "再生リスト", "履歴", "自分の動画"], title: "動画を見る" },
    music: { roots: ["ホーム", "フォロー中", "アーティスト"], rows: ["新着", "人気", "お気に入り", "プレイリスト", "履歴", "スタジオ"], title: "音楽を聴く" },
    feed: { roots: ["フィード", "スレッド", "コミュニティ"], rows: [], title: "フィード" },
    articles: { roots: ["ホーム", "フォロー中"], rows: ["新着", "保存した記事", "下書き", "シリーズ", "マガジン", "統計"], title: "記事を読む" },
  };
  for (const [view, shape] of Object.entries(expected)) {
    f.show(view);
    await settle();
    f.show(view);
    assert.equal(f.document.querySelector(".sidebar .brand h1").textContent, shape.title);
    const roots = [...f.document.querySelectorAll("#sidebar-context .sidebar-tree-root")];
    assert.deepEqual(roots.map((node) => node.textContent), shape.roots, `${view} roots`);
    assert.ok(roots.every((node) => node.querySelector("svg.sidebar-icon")), `${view} roots carry an icon`);
    assert.deepEqual(f.headings(), [], `${view}: no heading rows (no フォロー中 ›)`);
    assert.equal(f.document.querySelectorAll("#sidebar-context .sidebar-divider").length, view === "articles" ? 1 : 0, `${view} dividers`);
    const hasChannels = view === "videos";
    assert.equal(f.document.querySelectorAll("#sidebar-context .sidebar-channel-row").length, hasChannels ? 30 : 0, `${view}: the first page of channels`);
    const rowLabels = [...f.document.querySelectorAll("#sidebar-context .sidebar-tree-children .sidebar-item-label, #sidebar-context .sidebar-tree-children .sidebar-tree-sub")].map((node) => node.textContent);
    for (const item of shape.rows) assert.ok(rowLabels.includes(item), `${view}: "${item}" stays reachable as a tree row`);
    assert.ok(!f.document.querySelector("#sidebar-context").textContent.includes("マイページ"), `${view}: no マイページ section`);
    assert.equal(f.document.querySelectorAll("#sidebar-context [data-sidebar-mypage]").length, 0, `${view}: no マイページ marks`);
    assert.equal(f.document.querySelectorAll("#sidebar-context .nav-group").length, 0, `${view}: no categories or tags in the column`);
    assert.ok(!f.labels().some((label) => /すべて表示|もっと見る/u.test(label)), `${view}: no "show all" row`);
  }
  f.dom.window.close();
});

test("channels page in with a keyset cursor and keep scrolling in the one column", async () => {
  const f = fixture();
  f.show("videos");
  await settle();
  f.show("videos");
  assert.equal(f.document.querySelectorAll("#sidebar-context .sidebar-more-sentinel").length, 1, "a sentinel waits at the end");
  await f.api.sidebarRemote.more("videos");
  f.show("videos");
  const rows = [...f.document.querySelectorAll("#sidebar-context .sidebar-channel-row")];
  assert.equal(rows.length, 34, "all of them, no cap");
  assert.equal(f.document.querySelectorAll("#sidebar-context .sidebar-more-sentinel").length, 0, "no sentinel after the last page");
  assert.equal(f.document.querySelectorAll("#sidebar-context [style*='overflow']").length, 0, "no nested scroll area");
  // 顔は Hub の "/" 始まりの画像だけ。外の URL は頭字に落とす。
  assert.equal(rows[0].querySelector("img")?.getAttribute("src"), "https://hub.invalid/api/avatars/p0.png");
  assert.equal(rows[1].querySelector("img"), null);
  assert.equal(rows[1].querySelector(".sidebar-avatar").textContent, "V");
  // フォロー中の人 = 動画のチャンネル。押すとその人のチャンネルページを開く（検索には変えない）。
  f.calls.length = 0;
  rows[2].click();
  assert.deepEqual(f.calls.filter(([kind]) => kind === "videoMode" || kind === "searchVideos" || kind === "videoChannel"), [["videoChannel", "h2"]]);
  for (const view of ["feed", "music", "articles"]) {
    f.show(view);
    await settle();
    f.show(view);
    assert.equal(f.document.querySelectorAll("#sidebar-context .sidebar-channel-row").length, 0, `${view}: no channel rows`);
  }
  f.dom.window.close();
});

test("the フォロー中 root opens its page; music keeps its tree; signed-out videos skip channels", async () => {
  const f = fixture();
  f.show("videos");
  await settle();
  f.show("videos");
  f.calls.length = 0;
  [...f.document.querySelectorAll("#sidebar-context .sidebar-tree-root")].find((node) => node.textContent === "フォロー中").click();
  assert.deepEqual(f.calls.at(-1), ["videoMode", "subscriptions"]);
  f.show("music");
  assert.equal(f.document.querySelectorAll("#sidebar-context .sidebar-heading.is-link").length, 0, "music has no heading link");
  assert.deepEqual(f.labels(), ["ホーム", "新着", "人気", "フォロー中", "アーティスト", "お気に入り", "プレイリスト", "履歴", "スタジオ"], "music is a tree: ホーム (新着・人気) / フォロー中 / アーティスト / 自分 (お気に入り・プレイリスト・履歴・スタジオ); no upload row without an upload path");
  assert.deepEqual([...f.document.querySelectorAll("#sidebar-context .sidebar-tree-group-label")].map((node) => node.textContent), ["自分"]);
  assert.ok(!f.document.querySelector("#sidebar-context").textContent.includes("ライブラリ"), "no ライブラリ header");
  const press = (label) => { f.calls.length = 0; [...f.document.querySelectorAll("#sidebar-context .sidebar-nav-row")].find((node) => node.textContent === label).click(); return f.calls.at(-1); };
  assert.deepEqual(press("フォロー中"), ["musicMode", "subscriptions"]);
  assert.deepEqual(press("履歴"), ["musicMode", "history"]);
  assert.deepEqual(press("スタジオ"), ["webPath", "/music/studio"]);
  f.document.querySelector("#sidebar-context .sidebar-tree-group-label").click();
  f.calls.length = 0;
  [...f.document.querySelectorAll("#sidebar-context .sidebar-nav-row")].find((node) => node.textContent === "アーティスト").click();
  assert.deepEqual(f.calls.at(-1), ["detail", "music_artists"]);
  await settle();
  f.dom.window.close();
  const signedOut = fixture({ registered: false });
  signedOut.show("videos");
  assert.deepEqual(signedOut.headings(), []);
  assert.deepEqual([...signedOut.document.querySelectorAll("#sidebar-context .sidebar-tree-root")].map((node) => node.textContent), ["ホーム", "ショート"], "no フォロー中 root without an account");
  assert.equal(signedOut.document.querySelectorAll("#sidebar-context .sidebar-tree-group-label").length, 0, "no 自分 label or rows without an account");
  signedOut.show("music");
  assert.deepEqual(signedOut.labels(), ["ホーム", "新着", "人気", "アーティスト"], "signed-out music: ホーム and アーティスト (探す行は自分のものではない)");
  assert.equal(signedOut.calls.filter(([kind]) => kind === "invoke").length, 0, "no Hub read without an account");
  signedOut.dom.window.close();
});

test("views with nothing of their own collapse the column, and it reopens on the next view with content", async () => {
  const f = fixture();
  f.show("feed");
  await settle();
  for (const view of EMPTY) {
    f.show("feed");
    assert.equal(f.shell.classList.contains("sidebar-collapsed"), false);
    f.show(view);
    assert.equal(f.shell.classList.contains("sidebar-collapsed"), true, `${view} collapses`);
    assert.equal(f.shell.classList.contains("sidebar-empty-view"), true);
    assert.deepEqual(f.labels(), [], `${view} shows no filler`);
  }
  f.show("music");
  assert.equal(f.shell.classList.contains("sidebar-collapsed"), false, "reopens for a view with content");
  // 利用者が自分で畳んだ列は、中身のある画面へ移っても畳んだまま。
  f.shell.classList.add("sidebar-collapsed");
  f.show("profile");
  f.show("feed");
  assert.equal(f.shell.classList.contains("sidebar-collapsed"), true, "a user's own collapse is kept");
  await settle();
  f.dom.window.close();
});

test("messages: the column is the 連絡先 tree, the DM list stays in the page, there is no switch", () => {
  const f = fixture();
  f.show("messages");
  assert.equal(f.document.querySelector(".messages-side").parentElement, f.document.querySelector(".messages-layout"));
  assert.equal(f.document.querySelector(".sidebar-switch"), null);
  assert.deepEqual([...f.document.querySelectorAll("#sidebar-context .sidebar-tree-root")].map((node) => node.textContent), ["連絡先"]);
  f.dom.window.close();
});

test("one inner-column toggle: the toolbar button; the brand-row buttons are gone", () => {
  assert.match(html, /id="toolbar-sidebar"/);
  assert.doesNotMatch(html, /desktop-sidebar-collapse|desktop-sidebar-expand/);
  assert.doesNotMatch(source, /desktop-sidebar-collapse|desktop-sidebar-expand/);
  const shortcuts = readFileSync(new URL("./shortcuts.mjs", import.meta.url), "utf8");
  assert.doesNotMatch(shortcuts, /desktop-sidebar-expand/);
});

test("the column and chips use tokens only, with a neutral focus ring and inverted selected chips", () => {
  assert.match(css, /#hub-shell:not\(\.sidebar-collapsed\) #view-market > \.segmented \{ display: none; \}/);
  assert.match(css, /\.sidebar-chip\[aria-pressed="true"\] \{ background: var\(--text\); color: var\(--bg\); \}/);
  assert.match(css, /\.sidebar-nav-row \{[^}]*min-height: 40px;[^}]*border-radius: var\(--radius-sm\);/);
  assert.doesNotMatch(css, /#[0-9a-fA-F]{3,8}\b|rgba?\(|hsla?\(|\bwhite\b(?!-)|\bblack\b|\bred\b/);
  for (const focus of css.match(/:focus-visible[^}]*\}/g) ?? []) assert.match(focus, /var\(--focus-ring\)/);
  assert.match(html, /<link rel="stylesheet" href="\.\/sidebar-context\.css">/);
});

test("the feed column is a tree of three roots with their children under the right root", async () => {
  const f = fixture();
  f.show("feed");
  await settle();
  f.show("feed");
  await settle();
  const trees = [...f.document.querySelectorAll("#sidebar-context > .sidebar-tree")];
  assert.equal(trees.length, 4, "three roots plus the 自分 group");
  assert.deepEqual(trees.slice(0, 3).map((tree) => tree.querySelector(".sidebar-tree-root").textContent), ["フィード", "スレッド", "コミュニティ"]);
  // 自分のまとまり（2026-11-20）：押せない小さな分類名の下に、アイコン付きの行。フィードの行の右に記号ボタンは無い。
  const mine = trees[3];
  const label = mine.querySelector(".sidebar-tree-group-label");
  assert.equal(label.textContent, "自分");
  assert.equal(label.tagName, "DIV", "the 自分 label is not interactive");
  assert.equal(label.onclick ?? null, null);
  assert.equal(mine.querySelector(".sidebar-tree-root"), null);
  assert.deepEqual([...mine.querySelectorAll(".sidebar-tree-children .sidebar-context-item")].map((node) => node.textContent.trim()), ["ブックマーク", "リスト", "表示元と接続先"]);
  for (const node of mine.querySelectorAll(".sidebar-tree-children .sidebar-context-item")) assert.ok(node.querySelector("svg"), `${node.textContent} has an icon`);
  assert.equal(f.document.querySelectorAll("#sidebar-context .sidebar-tree-tool, #sidebar-context .sidebar-tree-head").length, 0, "no icon buttons beside フィード");
  const kids = trees.map((tree) => [...tree.querySelectorAll(".sidebar-tree-children > *, .sidebar-tree-children .nav-communities > *")].filter((node) => !node.classList.contains("nav-communities")));
  const text = (nodes) => nodes.filter((node) => !node.classList.contains("nav-community-all")).map((node) => node.textContent.trim());
  assert.deepEqual(text(kids[0]), ["おすすめ", "フォロー中", "人気", "#UI", "#音楽"]);
  assert.deepEqual(text(kids[1]), [], "スレッド has no text children; finding is the root-row icon");
  assert.deepEqual(text(kids[2]), [], "コミュニティ is collapsed while another root is selected (2026-11-07)");
  assert.deepEqual([...trees[0].querySelectorAll(".sidebar-tree-sub, .sidebar-tree-note")].map((node) => node.textContent), [], "no sub-headings or empty notes (2026-11-04)");
  // 根は枝の外にあり、線の入れ物（.sidebar-tree-children）に入らない。
  for (const tree of trees) assert.equal(tree.querySelector(".sidebar-tree-children .sidebar-tree-root"), null);
  // 各根の最初と最後の枝に印が付く（最後は曲がり角だけ）。
  for (const tree of [trees[0]]) {
    assert.equal(tree.querySelectorAll(".is-tree-first").length, 1);
    assert.equal(tree.querySelectorAll(".is-tree-last").length, 1);
  }
  assert.equal(trees[0].querySelector(".is-tree-last").textContent, "#音楽");
  assert.equal(trees[0].querySelector(".is-tree-first").textContent, "おすすめ");
  // スレッドとコミュニティの根は、それぞれの一覧を開く（2026-11-04）。投稿の絞り込みには使わない。
  f.calls.length = 0;
  trees[1].querySelector(".sidebar-tree-root").click();
  trees[2].querySelector(".sidebar-tree-root").click();
  assert.deepEqual(f.calls.filter(([kind]) => kind === "social"), []);
  f.calls.length = 0;
  trees[0].querySelectorAll(".sidebar-tree-children .sidebar-context-item")[3].click();
  assert.deepEqual(f.calls.at(-1), ["detail", "tag", "UI"]);
  f.dom.window.close();
});

test("a root without data children shows no find row or search icon (2026-11-04)", async () => {
  const f = fixture({ registered: false });
  f.show("feed");
  const trees = [...f.document.querySelectorAll("#sidebar-context > .sidebar-tree")];
  assert.equal(trees.length, 4);
  assert.equal(trees[2].querySelector(".sidebar-tree-children").textContent, "");
  assert.equal(f.document.querySelectorAll("#sidebar-context .sidebar-tree-tool").length, 0);
  // サインインしていないときは 自分 の分類名もブックマーク・リストも出さない。表示元と接続先だけ残る。
  assert.equal(f.document.querySelector("#sidebar-context .sidebar-tree-group-label"), null);
  assert.deepEqual([...trees[3].querySelectorAll(".sidebar-context-item")].map((node) => node.textContent.trim()), ["表示元と接続先"]);
  f.dom.window.close();
});

test("the notifications column's heading is 通知, not the tree's 絞り込み group (2026-11-03)", async () => {
  const f = fixture();
  f.show("notifications");
  await settle();
  f.show("notifications");
  assert.equal(f.document.querySelector(".sidebar .brand h1").textContent, "通知");
  f.dom.window.close();
});

test("feed kinds are sidebar rows: selected row is current, lists follow 人気, arrows pick the next kind (2026-11-06)", async () => {
  const f = fixture();
  f.state.feedTabEntries = [["recommended", "おすすめ"], ["following", "フォロー中"], ["popular", "人気"], ["list:l1", "友人"]]
    .map(([key, label]) => ({ key, label, selected: key === "following" }));
  f.show("feed");
  await settle();
  const rows = () => [...f.document.querySelectorAll("#sidebar-context .sidebar-tree-children [data-feed-tab]")];
  assert.deepEqual(rows().map((node) => node.textContent), ["おすすめ", "フォロー中", "人気", "友人"]);
  assert.deepEqual(rows().map((node) => node.getAttribute("aria-current")), [null, "true", null, null]);
  assert.equal(f.document.querySelector("#sidebar-context .sidebar-tree-root").classList.contains("on"), false, "root pill yields to the selected kind");
  f.calls.length = 0;
  rows()[2].dispatchEvent(new f.dom.window.KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
  rows()[3].dispatchEvent(new f.dom.window.KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
  rows()[0].dispatchEvent(new f.dom.window.KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true }));
  rows()[1].dispatchEvent(new f.dom.window.KeyboardEvent("keydown", { key: "End", bubbles: true }));
  assert.deepEqual(f.calls.filter(([kind]) => kind === "feedTab"), [["feedTab", "list:l1"], ["feedTab", "recommended"], ["feedTab", "list:l1"], ["feedTab", "list:l1"]]);
  f.dom.window.close();
});

test("the left column has three roots; the open root shows its sort rows like the feed, then the communities; no category rows (owner 2026-11-14)", async () => {
  const f = fixture();
  f.state.communitySort = "joined";
  f.state.threadSort = "popular";
  const marked = () => [...f.document.querySelectorAll("#sidebar-context .sidebar-context-item")].filter((node) => node.classList.contains("on") || node.hasAttribute("aria-current")).map((node) => node.textContent.trim());
  for (const view of ["community", "threads"]) {
    f.show(view);
    await settle();
    f.show(view);
    await settle();
    const trees = [...f.document.querySelectorAll("#sidebar-context > .sidebar-tree")];
    assert.deepEqual(trees.slice(0, 3).map((tree) => tree.querySelector(".sidebar-tree-root").textContent), ["フィード", "スレッド", "コミュニティ"]);
    assert.equal(f.document.querySelectorAll("#sidebar-context [data-reading-category]").length, 0, `${view}: no category rows`);
    assert.deepEqual([...f.document.querySelectorAll("#sidebar-context [data-sort-row]")].map((node) => node.textContent.trim()), view === "community" ? ["おすすめ", "人気", "参加中"] : ["おすすめ", "参加中・追跡中", "人気"], `${view}: only the open root shows its sort rows`);
    assert.deepEqual(marked(), [view === "community" ? "参加中" : "人気"], `${view}: the chosen sort is the one current row`);
  }
  f.show("community");
  await settle();
  const tree = [...f.document.querySelectorAll("#sidebar-context > .sidebar-tree")][2];
  assert.equal([...tree.querySelector(".sidebar-tree-children").children].findIndex((node) => node.classList.contains("nav-communities")), 3, "the community list comes right after the three sort rows");
  f.dom.window.close();
});

test("with a community or a thread open, the tree still has no sort rows", async () => {
  const f = fixture();
  f.state.communitySort = "joined";
  for (const trail of [[{ name: "community", ids: ["c1"] }], [{ name: "post", ids: ["p1"], communityId: "c1" }], [{ name: "thread", ids: ["t1"], title: "話題" }]]) {
    f.state.detailTrail = trail;
    f.show("detail");
    await settle();
    assert.equal(f.document.querySelectorAll("#sidebar-context [data-community-sort], #sidebar-context [data-thread-sort]").length, 0, trail[0].name);
  }
  const open = [...f.document.querySelectorAll("#sidebar-context .sidebar-detail-current")].map((node) => node.textContent.trim());
  assert.deepEqual(open, ["話題"], "the open thread is the row under スレッド");
  f.dom.window.close();
});

test("music and articles keep their sorts as rows under ホーム (2026-11-19): choosing one marks it current and drives the list", async () => {
  const f = fixture();
  f.show("music");
  const current = () => [...f.document.querySelectorAll("#sidebar-context [aria-current]")].map((node) => node.textContent);
  assert.deepEqual(f.labels().slice(0, 3), ["ホーム", "新着", "人気"]);
  assert.deepEqual(current(), ["ホーム"], "the default view is ホーム");
  [...f.document.querySelectorAll("#sidebar-context .sidebar-context-item")].find((node) => node.textContent === "人気").click();
  assert.equal(f.api.musicSort(), "popular");
  assert.ok(f.calls.some(([kind]) => kind === "searchMusic"), "the public list is loaded without a search term");
  f.show("music");
  assert.deepEqual(current(), ["人気"], "ホーム is no longer current");
  [...f.document.querySelectorAll("#sidebar-context .sidebar-context-item")].find((node) => node.textContent === "新着").click();
  f.show("music");
  assert.deepEqual(current(), ["新着"]);
  await settle();
  f.dom.window.close();

  const articles = fixture();
  articles.show("articles");
  await settle();
  articles.show("articles");
  assert.deepEqual(articles.labels(), ["ホーム", "新着", "フォロー中", "保存した記事", "下書き", "シリーズ", "マガジン", "統計", "作品", "本", "ランキング", "コード"]);
  const directory = articles.api.readingDirectory.get("articles");
  [...articles.document.querySelectorAll("#sidebar-context .sidebar-context-item")].find((node) => node.textContent === "フォロー中").click();
  assert.equal(directory.sort, "following");
  articles.show("articles");
  assert.deepEqual([...articles.document.querySelectorAll("#sidebar-context [aria-current]")].map((node) => node.textContent), ["フォロー中"]);
  [...articles.document.querySelectorAll("#sidebar-context .sidebar-context-item")].find((node) => node.textContent === "ホーム").click();
  assert.equal(directory.sort, null, "ホーム returns to the default view");
  await settle();
  articles.dom.window.close();

  const signedOut = fixture({ registered: false });
  signedOut.show("articles");
  assert.deepEqual(signedOut.labels(), ["ホーム", "新着", "作品", "本", "ランキング", "コード"], "フォロー中 and the personal rows only when signed in");
  signedOut.dom.window.close();
});

test("music and articles have no sort tabs, chips or explanation above the list", () => {
  const music = html.slice(html.indexOf('id="view-music"'), html.indexOf('</section>', html.indexOf('id="view-music"')));
  const articles = html.slice(html.indexOf('id="view-articles"'), html.indexOf('</section>', html.indexOf('id="view-articles"')));
  for (const [name, part] of [["music", music], ["articles", articles]]) {
    assert.doesNotMatch(part, /おすすめの仕組み|<select|data-sort|sort-tabs/u, name);
  }
  assert.doesNotMatch(articles, /role="tab"/u, "articles has no tabs");
  assert.doesNotMatch(source, /おすすめの仕組み/u);
  assert.doesNotMatch(source, /renderArticleSorts|renderMusicSorts/u);
});

test("research column: プロジェクト only (Hubpedia row hidden 2026-12-03), the current view's row is marked", async () => {
  const f = fixture({ projects: [{ id: "rp_a", title: "海洋" }] });
  for (const [view, current] of [["research", "プロジェクト"]]) {
    f.show(view);
    await settle();
    f.show(view);
    const roots = [...f.document.querySelectorAll("#sidebar-context .sidebar-tree-root .sidebar-item-label")].map((node) => node.textContent);
    assert.deepEqual(roots, ["プロジェクト"], `${view} shows its row`);
    assert.deepEqual(f.labels(), ["プロジェクト", "海洋"], `${view} rows (no 探す row)`);
    const on = [...f.document.querySelectorAll("#sidebar-context .sidebar-tree-root.on .sidebar-item-label")].map((node) => node.textContent);
    assert.deepEqual(on, [current], `${view} marks ${current}`);
    assert.equal(f.shell.classList.contains("sidebar-collapsed"), false, `${view} keeps the column open`);
  }
  f.dom.window.close();
});
