// 自分の一覧（me-library.mjs、docs/hub-information-architecture/DESIGN.md 3）。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { JSDOM } from "jsdom";
import { createMeLibrary, libraryRequest, ME_KINDS, ME_STATES, rowView } from "./me-library.mjs";

const settle = async () => { for (let i = 0; i < 6; i += 1) await new Promise(setImmediate); };
const row = (id, over = {}) => ({ id, kind: "post", title: `title ${id}`, state: "public", gated: false, adult: false, date: "2026-12-01T00:00:00.000Z", href: `/posts/${id}`, editHref: null, ...over });

function build(pages) {
  const dom = new JSDOM("<!doctype html><div id='host'></div>");
  const { document } = dom.window;
  const calls = [];
  const opened = [];
  const views = [];
  const queue = [...pages];
  const host = document.querySelector("#host");
  const lib = createMeLibrary({
    document, host,
    invoke: async (command, args) => { calls.push([command, args]); const next = queue.shift(); if (next instanceof Error) throw next; return next; },
    onOpen: (href, title) => opened.push([href, title]),
    onView: (view) => views.push(view),
  });
  return { document, host, lib, calls, opened, views };
}

test("the request is a fixed hub_detail name with only the filters that are set", () => {
  assert.deepEqual(libraryRequest("all", null, null), { name: "me_library", ids: [] });
  assert.deepEqual(libraryRequest("posts", "gated", null), { name: "me_library", ids: ["posts", "gated"] });
  assert.deepEqual(libraryRequest("all", null, "abc_-1"), { name: "me_library", ids: ["", "", "abc_-1"] });
});

test("the kinds are the design's list and purchases opens the existing purchase screen", async () => {
  assert.deepEqual(ME_KINDS.map((entry) => entry.label), ["すべて", "投稿", "記事", "画像", "ブックマーク", "リスト", "保存した検索", "購入", "下書き"]);
  assert.deepEqual(ME_STATES.map((entry) => entry.label), ["公開", "限定", "非公開", "下書き"]);
  const f = build([{ items: [row("a")], nextCursor: null }]);
  await f.lib.open();
  await settle();
  [...f.host.querySelectorAll(".me-kinds .me-chip")].find((chip) => chip.textContent === "購入").click();
  assert.deepEqual(f.views, ["purchased"]);
  assert.equal(f.calls.length, 1, "purchases never asks Hub for rows");
});

test("rows show title, state and date, open on press, and an empty list is an icon and one short word", async () => {
  const f = build([{ items: [row("a"), row("b", { kind: "article", state: "draft", editHref: "/articles/new?draft=b" })], nextCursor: null }, { items: [], nextCursor: null }]);
  await f.lib.open();
  await settle();
  const rows = [...f.host.querySelectorAll(".me-row")];
  assert.equal(rows.length, 2);
  assert.match(rows[0].textContent, /title a/);
  assert.match(rows[0].textContent, /公開/);
  rows[0].querySelector(".me-row-title").click();
  rows[1].querySelector(".me-row-edit").click();
  assert.deepEqual(f.opened, [["/posts/a", "title a"], ["/articles/new?draft=b", "title b"]]);
  await f.lib.open("posts", "gated");
  await settle();
  assert.equal(f.host.querySelectorAll(".me-row").length, 0);
  const empty = f.host.querySelector(".ds-state--empty");
  assert.ok(empty?.querySelector(".state-icon"));
  assert.equal(empty.querySelector(".state-title").textContent, "なし");
  assert.equal(empty.querySelector(".state-body"), null, "no explanatory copy");
});

test("gated and R-18 rows show the title only, with a mark, and an empty title falls back to the kind name", () => {
  const dom = new JSDOM("<!doctype html><div></div>");
  const gated = rowView(dom.window.document, row("g", { title: "", gated: true, state: "gated", adult: true }), {});
  assert.equal(gated.querySelector(".me-row-title").textContent, "投稿");
  assert.ok(gated.querySelector(".me-mark-gated"));
  assert.equal(gated.querySelector(".me-mark-adult").textContent, "18");
  assert.equal(gated.querySelector("img, video, audio"), null);
});

test("the next page is requested with the cursor and appended without repeats; a failure keeps what was read", async () => {
  const f = build([
    { items: [row("a"), row("b")], nextCursor: "cur_1" },
    { items: [row("b"), row("c")], nextCursor: null },
  ]);
  await f.lib.open("posts");
  await settle();
  f.host.querySelector(".me-more").click();
  await settle();
  assert.deepEqual(f.calls.map(([, args]) => args.ids), [["posts"], ["posts", "", "cur_1"]]);
  assert.deepEqual([...f.host.querySelectorAll(".me-row-title")].map((node) => node.textContent), ["title a", "title b", "title c"]);
  assert.equal(f.host.querySelector(".me-more"), null);
  const broken = build([new Error("boom")]);
  await broken.lib.open();
  await settle();
  assert.ok(broken.host.querySelector(".ds-state--error"));
});

test("the screen is wired into the view, and the lists see-all opens it", () => {
  const html = readFileSync(new URL("./index.html", import.meta.url), "utf8");
  assert.match(html, /id="view-me"[\s\S]*id="me-library"[\s\S]*id="me-links"/);
  const app = readFileSync(new URL("./app.js", import.meta.url), "utf8");
  assert.match(app, /if \(view === "me"\) \{ renderMeLinks\(\); mountMeLibrary\(\); \}/);
  assert.match(app, /"feed\.lists": \(\) => openMe\("lists"\)/);
  const css = readFileSync(new URL("./desktop-shell.css", import.meta.url), "utf8");
  const block = css.slice(css.indexOf("自分の一覧（第2段"), css.indexOf("自分（第1段の入口"));
  assert.ok(block.length > 100);
  assert.doesNotMatch(block, /#[0-9a-fA-F]{3,8}\b|\brgba?\(|\bhsla?\(|:\s*(?:white|black)\b/);
});
