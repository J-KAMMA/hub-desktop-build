import test from "node:test";
import assert from "node:assert/strict";
import { JSDOM } from "jsdom";
import { columnsFor, createIllustGallery, listRequest } from "./illust-gallery.mjs";

const card = (id, extra = {}) => ({ id, title: `題${id}`, rating: "all", origin: "original", aiGenerated: false, pageCount: 1, cover: { imageId: `c${id}`, thumbUrl: "/api/media/images/x", width: 10, height: 10 }, author: { handle: "a", displayName: "作者", avatarUrl: null }, likes: 0, createdAt: "2026-12-03T00:00:00Z", status: "published", ...extra });

test("columns follow the width breakpoints", () => {
  assert.deepEqual([375, 479, 480, 767, 768, 1199, 1200, 1920].map(columnsFor), [2, 2, 3, 3, 4, 4, 6, 6]);
});

test("listRequest builds fixed names and never asks for R-18 without availability", () => {
  assert.deepEqual(listRequest({ scope: "new", r18: true }), { name: "illust_list", ids: ["new", "1", "", "", "24"] });
  assert.deepEqual(listRequest({ scope: "new" }), { name: "illust_list", ids: ["new", "", "", "", "24"] });
  assert.deepEqual(listRequest({ scope: "following", r18: true, r18Available: true, hideAi: true, cursor: "c1", limit: 12 }), { name: "illust_list", ids: ["following", "1", "1", "c1", "12"] });
  assert.equal(listRequest({ scope: "tag", tag: "猫" }).name, "illust_tag");
  assert.equal(listRequest({ scope: "author", handle: "a" }).name, "illust_author");
});

const make = (pages) => {
  const { document } = new JSDOM("").window;
  const calls = [];
  const gallery = createIllustGallery(document, {
    invoke: async (name, args) => { calls.push([name, args]); return pages.shift(); },
    openWork: (id) => calls.push(["open", id]), loadImage: async () => null,
  });
  document.body.append(gallery.root);
  return { document, gallery, calls };
};

test("the R-18 switch is always shown; a restricted card is a title-only tile without an image", async () => {
  const { gallery, calls } = make([{ items: [card("a"), card("b", { rating: "r18", cover: null, restricted: "r18" }), card("c", { cover: null, restricted: "gate" })], nextCursor: null, r18Available: false }]);
  await gallery.load(true);
  assert.equal(gallery.root.querySelector(".illust-toggle-r18").hidden, false);
  assert.equal(gallery.grid.children.length, 3);
  const [, r18, gate] = [...gallery.grid.children];
  assert.equal(r18.querySelector("img"), null);
  assert.ok(r18.querySelector(".illust-r18"));
  assert.equal(r18.querySelector(".illust-title").textContent, "題b");
  assert.equal(r18.querySelector(".illust-author").textContent, "作者");
  assert.equal(gate.querySelector("img"), null);
  assert.ok(gate.querySelector(".illust-lock"));
  r18.click();
  assert.deepEqual(calls.at(-1), ["open", "b"]);
});

test("with availability the switch shows, a toggle reloads with r18=1, and cells carry badges", async () => {
  const { gallery, calls } = make([
    { items: [card("a", { pageCount: 3, aiGenerated: true })], nextCursor: "n1", r18Available: true },
    { items: [card("a"), card("b", { rating: "r18" })], nextCursor: null, r18Available: true },
  ]);
  await gallery.load(true);
  const toggle = gallery.root.querySelector(".illust-toggle-r18");
  assert.equal(toggle.hidden, false);
  assert.equal(gallery.root.querySelector(".illust-pages").textContent, "3");
  assert.ok(gallery.root.querySelector(".illust-ai"));
  assert.equal(gallery.root.querySelector(".illust-more").hidden, false);
  const box = toggle.querySelector("input"); box.checked = true; box.dispatchEvent(new gallery.root.ownerDocument.defaultView.Event("change"));
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(calls.at(-1)[1].ids[1], "1");
  assert.ok(gallery.root.querySelector(".illust-r18"));
});

test("tabs, tag view and open", async () => {
  const { gallery, calls } = make([{ items: [], nextCursor: null, r18Available: false }, { items: [card("t1")], nextCursor: null, r18Available: false }, { items: [], nextCursor: null, r18Available: false }]);
  await gallery.setScope("following");
  assert.equal(calls[0][1].name, "illust_list");
  assert.equal(gallery.root.querySelector(".illust-note").textContent, "フォロー中の作品はまだありません");
  await gallery.showTag("#猫");
  assert.deepEqual(calls[1][1], { name: "illust_tag", ids: ["猫", "", "", "", "24"] });
  assert.equal(gallery.root.querySelector(".illust-tabs").hidden, true);
  gallery.root.querySelector(".illust-cell").click();
  assert.deepEqual(calls.at(-1), ["open", "t1"]);
});
