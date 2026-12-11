// 内側左列（#sidebar-context）のfixture。sidebar-context.test.mjs と desktop-views-layout.test.mjs が共有する。
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { JSDOM } from "jsdom";
import * as media from "./sidebar-media.mjs";
import { musicTreeModel, renderMusicTree } from "./music-tree.mjs";
import { videoTreeModel, renderVideoTree } from "./video-tree.mjs";
import { articleTreeModel, renderArticleTree } from "./article-tree.mjs";
import { marketTreeModel, renderMarketTree, apiTreeRoute } from "./market-tree.mjs";
import { destinationOf, linksFor, railViewFor, resolveLegacyView } from "./destinations.mjs";
import { setFeatures } from "./features.mjs";

// これらの試験は DEX 入りの版（機能 dex あり）の左の列を調べる。公開版の形は features.test.mjs が調べる。
setFeatures({ dex: true });
import { researchTreeModel, renderResearchTree } from "./research-tree.mjs";
import { createProfileBody } from "./profile-view.mjs";
import { profileTreeModel } from "./profile-tree.mjs";

const source = readFileSync(new URL("./app.js", import.meta.url), "utf8").split("\r\n").join("\n");
const css = readFileSync(new URL("./sidebar-context.css", import.meta.url), "utf8");
const html = readFileSync(new URL("./index.html", import.meta.url), "utf8");
const slice = (from, to) => {
  const start = source.indexOf(from), end = source.indexOf(to, start);
  assert.ok(start >= 0 && end > start, from);
  return source.slice(start, end);
};
const tables = slice("const readingDirectory = new Map(", "const sidebarContext = document.querySelector");
const column = slice("let sidebarCollapsedForEmpty = false;", "\nfunction showView(");
const tick = () => new Promise(setImmediate);
export const settle = async () => { for (let i = 0; i < 6; i++) await tick(); };

// Hub の /api/client/sidebar の代わり。1頁目に30件と続き、2頁目に残りを返す。
function hubSidebar(command, args) {
  if (command === "hub_client") return { lists: [{ id: "list-1", name: "友だち", profileIds: ["a", "b"] }] };
  if (command !== "hub_detail") throw new Error(command);
  const [kind, cursor] = args.ids;
  const people = Array.from({ length: 34 }, (_, index) => ({ type: "profile", id: `p${String(index).padStart(2, "0")}`, handle: `h${index}`, name: `${kind}の人 ${index}`, avatarUrl: index === 0 ? "/api/avatars/p0.png" : index === 1 ? "https://evil.example/a.png" : null }));
  if (args.name === "sidebar") return { kind, followedTags: ["UI", "音楽"], channels: people.slice(0, 30), nextCursor: "cDI5" };
  if (args.name === "sidebar_page") { assert.equal(cursor, "cDI5"); return { kind, channels: people.slice(30), nextCursor: null }; }
  throw new Error(args.name);
}

// 本文のプロフィールタブ（投稿・メディア・スレッド）を実際に生成する。
const PROFILE_DATA = {
  profile: { handle: "ada", displayName: "Ada" },
  isCurrentUser: true,
  posts: [
    { id: "p1", body: "one" },
    { id: "p2", body: "two", images: [{ url: "/i" }] },
  ],
  threads: [{ id: "t1", title: "スレッド", postCount: 2 }],
  communities: [],
};
const profileDeps = (document) => ({
  postCard: (post) => { const node = document.createElement("article"); node.className = "post"; node.textContent = post.body ?? post.id; return node; },
  emptyState: (_icon, title, body) => { const node = document.createElement("div"); node.className = "empty-state"; node.textContent = [title, body].filter(Boolean).join(" / "); return node; },
  personCard: (person) => { const node = document.createElement("article"); node.className = "person"; node.textContent = person.displayName; return node; },
});

export function fixture({ projects = [], width = 1280, registered = true } = {}) {
  const dom = new JSDOM(html, { url: "https://sidebar.invalid/" });
  const { document } = dom.window;
  dom.window.Element.prototype.scrollIntoView = function () {};
  const calls = [];
  const state = { currentView: "feed", detailTrail: [] };
  const matchMedia = (query) => ({ matches: [...query.matchAll(/(min|max)-width:\s*(\d+)px/g)].every(([, kind, limit]) => kind === "min" ? width >= Number(limit) : width <= Number(limit)) });
  const railViews = new Set([...document.querySelectorAll(".icon-rail [data-view]")].map((node) => node.dataset.view));
  // 列の項目がアイコンの列にある画面へ移ろうとしたら記録する（同じ行き先の重複）。
  for (const node of document.querySelectorAll("[data-view]")) node.addEventListener("click", () => { if (railViews.has(node.dataset.view)) calls.push(["rail", node.dataset.view]); });
  const profileBody = createProfileBody(document, PROFILE_DATA, profileDeps(document));
  document.querySelector("#profile-posts").replaceChildren(profileBody.root);
  const api = new Function("document", "matchMedia", "state", "calls", "projects", "media", "registered", "hubSidebar", "musicTreeModel", "renderMusicTree", "trees", "profileBody", "profileTreeModel", `
    const { sidebarIcon, channelAvatar, createSidebarRemote } = media;
    const { videoTreeModel, renderVideoTree, articleTreeModel, renderArticleTree, researchTreeModel, renderResearchTree, marketTreeModel, renderMarketTree, apiTreeRoute, destinationOf, linksFor, railViewFor, resolveLegacyView } = trees;
    let purchasedMode = "purchased";
    let profileColumnSource = { body: profileBody, own: true };
    const openProfileMine = (id) => calls.push(["mine", id]);
    const marketBrowse = null, marketView = { tree: null, sells: false };
    const hideVideoChannel = () => {}, renderVideoStudio = () => ({}), createNativeVideoApi = () => ({}), viewScroller = () => null;
    const appendSidebarMine = () => {}, communitySectionItems = () => [];
    const visibleSection = (doc) => [...doc.querySelectorAll("#view-settings [data-settings-panel]")].find((panel) => !panel.hidden)?.dataset.settingsPanel ?? null;
    const nativeSidebar = null, homeAccountEpoch = 1, appsOpen = false, nativeSidebarId = () => 0;
    const detailReturn = { view: "feed" }, detailBack = () => calls.push(["back"]);
    let sidebarCollapsedForRail = false;
    const socialMode = "mixed", socialFilter = "post", socialScope = "recommended", selectSocial = (...args) => calls.push(["social", ...args]);
    const researchWorkspace = { projects: () => projects };
    const shop = { cart: {}, orders: [{ id: "o1", title: "本の注文", status: "paid" }] }, orderStatusText = (status) => status === "paid" ? "支払い済み" : status;
    const videoWatchIndex = -1, videoCategory = "", videoMode = "home";
    const openVideoChannel = (handle) => calls.push(["videoChannel", handle]), setVideoMode = (mode) => calls.push(["videoMode", mode]), searchVideos = () => calls.push(["searchVideos"]);
    const musicTab = state.musicTab ?? "home", musicPlayer = { tracks: [{ artist: "作者A" }] };
    let musicSort = state.musicSort ?? null;
    const searchMusic = () => calls.push(["searchMusic"]);
    let musicSideMode = null;
    const openMusicSideMode = (mode) => calls.push(["musicMode", mode]), syncMusicSidePanel = () => {};
    const selectFeedTab = (key) => calls.push(["feedTab", key]), feedTabKey = () => "recommended";
    const feedTabEntries = () => state.feedTabEntries ?? [["recommended", "おすすめ"], ["following", "フォロー中"], ["popular", "人気"]].map(([key, label]) => ({ key, label, selected: false })), loadFeedTabLists = () => {};
    const openDetail = (name, ids) => calls.push(["detail", name, ...ids]);
    const openHubWebPath = (path) => calls.push(["webPath", path]);
    const THREAD_SORTS = [["recommended", "おすすめ"], ["mine", "参加中・追跡中"], ["popular", "人気"]], COMMUNITY_SORTS = [["recommended", "おすすめ"], ["popular", "人気"], ["joined", "参加中"]];
    const readingLabels = () => [], renderReadingCatalog = () => {}, loadCatalog = () => {};
    const renderVideoChips = () => {}, renderMusicChips = () => {}, renderFeedChips = () => {}, renderReadingChips = () => {}, videoSearchState = null;
    const dmSnap = state.dmSnap ?? null, activeConversationId = state.activeConversationId ?? null;
    const openConversation = (id) => calls.push(["openConversation", id]), navigateFrom = async (item) => { calls.push(["navigate", item.dataset.view]); };
    const relTime = () => "1時間前";
    const hubAsset = (img, url) => { img.src = "https://hub.invalid" + url; };
    const desktopAccount = { state: registered ? "registered" : "anonymous" };
    const communitiesHost = document.createElement("div"), navCommunities = { setCurrent() {}, refresh: async () => {
      if (!["feed", "community"].includes(state.currentView)) { communitiesHost.replaceChildren(); communitiesHost.hidden = true; return; }
      // 参加中のコミュニティ3件と「すべて見る」（nav-communities.mjs が描く行と同じ class）。
      communitiesHost.replaceChildren(...["設計", "音楽", "写真", "すべて見る"].map((name, index) => {
        const button = document.createElement("button");
        button.className = "nav-community sidebar-context-item" + (index === 3 ? " nav-community-all" : "");
        button.textContent = name;
        return button;
      }));
      communitiesHost.className = "nav-communities";
      communitiesHost.hidden = false;
    } };
    const invoke = async (command, args) => { calls.push(["invoke", command, args?.name, ...(args?.ids ?? [])]); return hubSidebar(command, args); };
    const sidebarContext = document.querySelector("#sidebar-context");
    const messagesSide = document.querySelector(".messages-side"), messagesLayout = document.querySelector(".messages-layout");
    ${tables.replace(/\bdetailTrail\b/g, "state.detailTrail")}
    ${column.replace(/\bcurrentView\b/g, "state.currentView").replace(/(?<!")\b(communitySort|threadSort)\b/g, "state.$1").replace(/\bdetailTrail\b/g, "state.detailTrail").replace(/\b(dmSnap|activeConversationId)\b/g, "state.$1")}
    return { renderSidebarContext, placeMessagesSide, sidebarRemote, musicSort: () => musicSort, readingDirectory };
  `)(document, matchMedia, state, calls, projects, media, registered, hubSidebar, musicTreeModel, renderMusicTree, { videoTreeModel, renderVideoTree, articleTreeModel, renderArticleTree, researchTreeModel, renderResearchTree, marketTreeModel, renderMarketTree, apiTreeRoute, destinationOf, linksFor, railViewFor, resolveLegacyView }, profileBody, profileTreeModel);
  const shell = document.querySelector(".app-shell");
  const show = (view) => { state.currentView = view; calls.length = 0; api.renderSidebarContext(view); };
  const items = () => [...document.querySelectorAll("#sidebar-context .sidebar-context-item, #sidebar-context .sidebar-switch > button")];
  const labels = () => items().map((node) => node.textContent);
  const headings = () => [...document.querySelectorAll("#sidebar-context .sidebar-heading")].map((node) => node.textContent);
  return { dom, document, shell, calls, state, api, show, items, labels, headings, railViews };
}

export const WITH_CONTENT = ["feed", "notifications", "messages", "videos", "music", "articles", "research", "market", "settings", "purchased", "lists", "bookmarks", "profile", "community", "threads", "hubpedia"];
// 行き先の左の列に下の行（DESTINATION_LINKS）を持たない画面だけが、何も無くて畳まれる。
export const EMPTY = ["contacts"];
export { source, css, html };
