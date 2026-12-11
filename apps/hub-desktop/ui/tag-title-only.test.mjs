import assert from "node:assert/strict";
import test from "node:test";
import { tagTitleOnlyCard, tagTitleOnlyRows } from "./tag-title-only.mjs";

test("a gated article opens, and carries only a title, a mark and its kind", () => {
  const card = tagTitleOnlyCard({ kind: "articles", id: "a1", title: "鍵つき", reason: "gated", href: "/articles/a1", body: "秘密", imageUrl: "x" });
  assert.deepEqual(card, { title: "鍵つき", badge: "ゲート", meta: ["記事"], open: { name: "article", ids: ["a1"] } });
});

test("an R-18 article is marked 18 and does not open from the list", () => {
  const card = tagTitleOnlyCard({ kind: "articles", id: "a2", title: "成人向け", reason: "adult" });
  assert.equal(card.badge, "18");
  assert.equal(card.open, null);
});

test("a gated video is listed by title and does not open from the list", () => {
  assert.equal(tagTitleOnlyCard({ kind: "videos", id: "v1", title: "動画", reason: "gated" }).open, null);
});

test("rows without a title, or an old response without titleOnly, give nothing", () => {
  assert.deepEqual(tagTitleOnlyRows({}), []);
  assert.equal(tagTitleOnlyRows({ titleOnly: [{ title: "" }, null, { title: "a", kind: "threads", id: "t" }] }).length, 1);
});
