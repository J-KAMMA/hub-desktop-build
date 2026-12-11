import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  DESTINATIONS, DEFAULT_PINS, RAIL_MAIN_VIEWS, RAIL_BOTTOM_VIEWS, VIEW_DESTINATION, railViewFor,
  destinationOf, resolveLegacyView, DESTINATION_LINKS, linksFor, OLD_ENTRIES, whereIs, SITES_AVAILABLE,
} from "./destinations.mjs";
import { setFeatures } from "./features.mjs";

// 以下は DEX 入りの版の表。公開版（dex なし）で交換への行が消えることは features.test.mjs が調べる。
setFeatures({ dex: true });

const html = readFileSync(new URL("./index.html", import.meta.url), "utf8");
const app = readFileSync(new URL("./app.js", import.meta.url), "utf8");
const rail = html.match(/<nav class="icon-rail"[\s\S]*?<\/nav>/)?.[0] ?? "";

test("seven destinations and two pins make a rail of nine, plus 自分 and 設定 below", () => {
  assert.deepEqual(DESTINATIONS.map((d) => d.label), ["ホーム", "探す", "通知", "メッセージ", "コミュニティ", "マーケット", "自分"]);
  assert.deepEqual(DEFAULT_PINS, ["videos", "music"]);
  assert.equal(RAIL_MAIN_VIEWS.length + 1, 11); // 行き先5（コミュニティは除く）+ ピン2 + 交換・ブラウザ・AI + 自分（12/05 所有者）
  assert.ok(!RAIL_MAIN_VIEWS.includes("community"));
  assert.deepEqual(RAIL_BOTTOM_VIEWS, ["me", "settings"]);
});

test("the rail in index.html matches the table, has no overflow, and carries swap, browser and AI", () => {
  const views = [...rail.matchAll(/data-view="([a-z]+)"/g)].map((m) => m[1]);
  assert.deepEqual(views, [...RAIL_MAIN_VIEWS, ...RAIL_BOTTOM_VIEWS]);
  assert.doesNotMatch(html, /id="desktop-apps"|id="toolbar-apps"/);
  assert.doesNotMatch(rail, /data-view="wallet"/);
  for (const tool of ["swap", "browser", "ai"]) assert.match(rail, new RegExp(`data-view="${tool}"`));
});

test("every old entry (すべて list and old rail) is reachable from a new place", () => {
  assert.ok(OLD_ENTRIES.length >= 30);
  const lost = OLD_ENTRIES.filter((entry) => !whereIs(entry));
  assert.deepEqual(lost, []);
  for (const entry of OLD_ENTRIES.filter((e) => e.startsWith("web:"))) {
    assert.ok(Object.values(DESTINATION_LINKS).some((links) => links.some(([, target]) => target === entry)), entry);
  }
});

test("every left-column link opens a view that exists, a web path or a rail view", () => {
  const registry = new Set([...html.matchAll(/data-view="([a-z]+)"/g)].map((m) => m[1]));
  for (const links of Object.values(DESTINATION_LINKS)) {
    for (const [, target] of links) {
      if (target.startsWith("web:/") || target.startsWith("rail:")) continue;
      assert.ok(registry.has(target), `${target} is not a registered view`);
    }
  }
});

test("AI, browser and wallet stay in the right rail; the wide swap view opens from 自分", () => {
  assert.equal(destinationOf("ai"), "rail");
  assert.equal(destinationOf("browser"), "rail");
  assert.equal(railViewFor("ai"), "ai");
  // 広い交換の画面（12/03）は残す。左の記号の列と「自分」の列の両方から開く。
  assert.equal(resolveLegacyView("swap"), null);
  assert.ok(linksFor("me").some(([, target]) => target === "swap"));
  assert.equal(resolveLegacyView("services").view, "search");
  assert.equal(resolveLegacyView("feed"), null);
  assert.match(html, /data-rail-view="ai"/);
  assert.match(html, /data-rail-view="browser"/);
});

test("views map to the rail button that shows the current destination", () => {
  assert.equal(railViewFor("articles"), "search");
  assert.equal(railViewFor("threads"), "feed");
  assert.equal(railViewFor("bookmarks"), "me");
  assert.equal(railViewFor("videos"), "videos");
  assert.equal(railViewFor("node"), "settings");
  assert.equal(VIEW_DESTINATION.games, "market");
  assert.deepEqual(linksFor("notifications"), []);
});

test("サイト stays off until the hub-sites branch is merged, and the code has no /v2 path", () => {
  assert.equal(SITES_AVAILABLE, false);
  assert.doesNotMatch(readFileSync(new URL("./destinations.mjs", import.meta.url), "utf8"), /["'`]\/v2/);
  assert.match(app, /destinations\.mjs/);
});
