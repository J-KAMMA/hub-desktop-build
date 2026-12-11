import test from "node:test";
import assert from "node:assert/strict";
import { JSDOM } from "jsdom";
import { clampIndex, createIllustViewer, halfAction, preloadTargets, swipeAction } from "./illust-viewer.mjs";

test("preload the next two pages inside the range", () => {
  assert.deepEqual(preloadTargets(0, 5), [1, 2]);
  assert.deepEqual(preloadTargets(3, 5), [4]);
  assert.deepEqual(preloadTargets(4, 5), []);
  assert.deepEqual(preloadTargets(0, 1), []);
});

test("halves, swipes and clamping", () => {
  assert.equal(halfAction(10, 100), "prev");
  assert.equal(halfAction(60, 100), "next");
  assert.equal(swipeAction(-80, 5), "next");
  assert.equal(swipeAction(80, 5), "prev");
  assert.equal(swipeAction(-20, 0), null);
  assert.equal(swipeAction(-60, 90), null);
  assert.equal(clampIndex(-1, 3), 0);
  assert.equal(clampIndex(9, 3), 2);
});

const post = (extra = {}) => ({ id: "p1", kind: "illust", status: "published", title: "題", body: "説明", author: { handle: "a", displayName: "作者" }, counts: { likes: 1, saves: 0 }, viewer: { liked: false, saved: false },
  work: { rating: "all", origin: "derivative", aiGenerated: true, pageCount: 3, coverOrdinal: 0, tags: ["猫"], pages: [1, 2, 3].map((n) => ({ imageId: `i${n}`, width: 10, height: 10, alt: "", thumbUrl: "", fullUrl: "" })) }, ...extra });

const make = (data, extraDeps = {}) => {
  const { document } = new JSDOM("").window;
  const calls = [], loads = [];
  const viewer = createIllustViewer(document, {
    icon: (n) => `<i>${n}</i>`,
    invoke: async (name, args) => { calls.push([name, args]); return name === "hub_detail" && args.name === "post" ? data : name === "hub_detail" ? { items: [] } : {}; },
    loadImage: async (id, variant) => { loads.push([id, variant]); return null; },
    ...extraDeps,
    onTag: (t) => calls.push(["tag", t]), onAuthor: (h) => calls.push(["author", h]),
  });
  document.body.append(viewer.root);
  return { document, viewer, calls, loads };
};

test("opens scrolling by default, then single-page mode with arrows and preload", async () => {
  const { viewer, loads, document } = make(post());
  await viewer.open("p1");
  assert.equal(viewer.root.querySelectorAll(".illust-page").length, 3);
  assert.equal(viewer.root.dataset.mode, "scroll");
  viewer.root.querySelector(".illust-viewer-mode").click();
  assert.equal(viewer.root.dataset.mode, "single");
  assert.equal(viewer.root.querySelectorAll(".illust-page").length, 1);
  assert.ok(loads.some(([id]) => id === "i2") && loads.some(([id]) => id === "i3"));
  viewer.root.dispatchEvent(new document.defaultView.KeyboardEvent("keydown", { key: "ArrowRight" }));
  assert.equal(viewer.state.index, 1);
  viewer.root.querySelector(".illust-half-prev").click();
  assert.equal(viewer.state.index, 0);
  viewer.go(-1);
  assert.equal(viewer.state.index, 0);
});

test("labels, tag and author links, and like through react_post", async () => {
  const { viewer, calls } = make(post());
  await viewer.open("p1");
  const root = viewer.root;
  assert.ok(root.querySelector(".illust-ai") && root.querySelector(".illust-derivative"));
  root.querySelector(".illust-tag").click();
  root.querySelector(".illust-author-link").click();
  assert.deepEqual(calls.filter(([n]) => n === "tag" || n === "author"), [["tag", "猫"], ["author", "a"]]);
  root.querySelector(".illust-like").click();
  await new Promise((r) => setTimeout(r, 0));
  const react = calls.find(([n]) => n === "hub_client_action");
  assert.deepEqual(react[1], { action: "react_post", target: "p1", options: { action: "like", on: true } });
  assert.equal(root.querySelector(".illust-like").textContent, "いいね 2");
});

test("a restricted work shows only title, author and a notice: no images, no buttons", async () => {
  for (const [signedIn, text] of [[false, "ログインして年齢を確認すると見られます"], [true, "設定で年齢を確認すると見られます"]]) {
    const { viewer, loads } = make({ post: { id: "p9", kind: "illust", restricted: "r18", title: "題", author: { handle: "a", displayName: "作者" }, work: { rating: "r18", pages: [] } } }, { signedIn: () => signedIn });
    await viewer.open("p9");
    const root = viewer.root;
    assert.equal(root.querySelectorAll(".illust-page, img").length, 0);
    assert.equal(root.querySelector(".illust-like"), null);
    assert.equal(root.querySelector(".illust-save"), null);
    assert.equal(root.querySelector(".illust-info-title").textContent, "題");
    assert.equal(root.querySelector(".illust-author-name").textContent, "作者");
    assert.equal(root.querySelector(".illust-restricted-note").textContent, text);
    assert.equal(loads.length, 0);
  }
});

test("a non-illust or missing post shows an error and no pages", async () => {
  const { viewer } = make({ id: "x", kind: "post" });
  await viewer.open("x");
  assert.equal(viewer.root.querySelectorAll(".illust-page").length, 0);
  assert.ok(viewer.root.querySelector(".illust-note"));
});
