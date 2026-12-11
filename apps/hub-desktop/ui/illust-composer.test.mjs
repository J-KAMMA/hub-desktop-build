import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { JSDOM } from "jsdom";
import {
  buildIllustOptions, canPublish, createIllustComposer, fitWithin, ILLUST_LIMITS, ILLUST_RESERVED_TAGS, moveItem, newState, normalizeTag, parseTags, rebuildImageFile,
} from "./illust-composer.mjs";

const ready = (extra = {}) => ({ ...newState(), title: "題", pages: [{ imageId: "i1", alt: "a" }, { imageId: "i2", alt: "" }], rating: "all", origin: "original", ai: "no", ...extra });

test("the reserved tag list matches the server list", () => {
  const source = readFileSync(new URL("../../hub/lib/illust/types.ts", import.meta.url), "utf8");
  const list = [...source.match(/ILLUST_RESERVED_TAGS = \[([\s\S]*?)\] as const/)[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
  assert.deepEqual([...ILLUST_RESERVED_TAGS], list);
  const limits = source.match(/ILLUST_LIMITS = \{([\s\S]*?)\} as const/)[1];
  assert.match(limits, /maxPages: 50/); assert.match(limits, /maxTags: 10/); assert.match(limits, /tagLength: 30/);
});

test("tags: reserved words, width variants, length and characters are refused", () => {
  for (const bad of ["二次創作", "R-18", "r18", "Ｒ１８", "#AI生成", "AI 生成", "ai_art", "AI-イラスト", "R-18G"]) assert.equal(normalizeTag(bad).ok, false, bad);
  assert.equal(normalizeTag("a/b").ok, false);
  assert.equal(normalizeTag("あ".repeat(31)).ok, false);
  assert.equal(normalizeTag("あ".repeat(30)).ok, true);
  assert.deepEqual(normalizeTag("#猫"), { ok: true, tag: "猫" });
  const { tags, problems } = parseTags("猫 犬、#猫 R-18");
  assert.deepEqual(tags, ["猫", "犬"]);
  assert.equal(problems.length, 1);
  assert.equal(parseTags(Array.from({ length: 11 }, (_, i) => `t${i}`).join(" ")).problems.at(-1).reason, "many");
});

test("fitWithin keeps long side and area inside the limits and never enlarges", () => {
  assert.deepEqual(fitWithin(800, 600), { width: 800, height: 600 });
  for (const [w, h] of [[8000, 6000], [20000, 1000], [4096, 4096], [9000, 9000], [5000, 1]]) {
    const out = fitWithin(w, h);
    assert.ok(Math.max(out.width, out.height) <= 4096 && out.width * out.height <= ILLUST_LIMITS.rebuildPixels && out.width >= 1 && out.height >= 1, `${w}x${h}`);
    assert.ok(out.width * out.height <= ILLUST_LIMITS.maxPixels);
  }
  assert.equal(fitWithin(0, 5), null);
});

test("moveItem reorders and ignores out of range", () => {
  assert.deepEqual(moveItem([1, 2, 3], 0, 2), [2, 3, 1]);
  const same = [1, 2];
  assert.equal(moveItem(same, 0, 5), same);
});

test("publish needs title, 1-50 uploaded pages, all three choices, and the retouch mark for R-18", () => {
  assert.equal(canPublish(ready()), true);
  assert.equal(canPublish(ready({ title: " " })), false);
  assert.equal(canPublish(ready({ pages: [] })), false);
  assert.equal(canPublish(ready({ pages: [{ imageId: null }] })), false);
  assert.equal(canPublish(ready({ pages: Array.from({ length: 51 }, (_, i) => ({ imageId: `i${i}` })) })), false);
  for (const key of ["rating", "origin", "ai"]) assert.equal(canPublish(ready({ [key]: null })), false, key);
  assert.equal(canPublish(ready({ rating: "r18" })), false);
  assert.equal(canPublish(ready({ rating: "r18", ack: true })), false, "minor choice required");
  assert.equal(canPublish(ready({ rating: "r18", ack: true, minor: "no" })), true);
  assert.equal(canPublish(ready({ rating: "r18", ack: true, minor: "yes" })), true);
  assert.equal(canPublish(ready({ tagsText: "R-18" })), false);
  assert.equal(canPublish(ready({ caption: "あ".repeat(3001) })), false);
  assert.throws(() => buildIllustOptions(ready({ ai: null })));
});

test("buildIllustOptions: work columns, ordered pages, download none", () => {
  const o = buildIllustOptions(ready({ rating: "r18", ack: true, minor: "yes", ai: "yes", origin: "derivative", tagsText: "猫 犬", caption: "c", cover: 1 }));
  assert.deepEqual(o.work, { rating: "r18", origin: "derivative", aiGenerated: true, uncensoredAck: true, minorAppearance: true, coverOrdinal: 1, tags: ["猫", "犬"] });
  assert.equal("tags" in o, false, "tags live inside work");
  assert.equal(buildIllustOptions(ready({ rating: "r18", ack: true, minor: "no" })).work.minorAppearance, false);
  assert.deepEqual(o.attachments.map((a) => a.refId), ["i1", "i2"]);
  assert.ok(o.attachments.every((a) => a.type === "image" && a.downloadPolicy === "none"));
  assert.equal(o.place, "timeline");
  const plain = buildIllustOptions(ready());
  assert.equal(plain.work.uncensoredAck, undefined);
  assert.equal("minorAppearance" in plain.work, false);
  assert.equal("coverOrdinal" in plain.work, false);
});

test("rebuildImageFile re-encodes through a canvas and refuses wrong types and sizes", async () => {
  let drawn = null;
  const env = {
    createImageBitmap: async () => ({ width: 8000, height: 6000, close() {} }),
    createCanvas: (width, height) => ({ width, height, getContext: () => ({ drawImage: (...a) => { drawn = a; } }), toBlob: (cb, type, q) => cb({ size: 100, type, q }) }),
  };
  const out = await rebuildImageFile({ type: "image/png", size: 1000 }, env);
  assert.ok(out.width <= 4096 && out.width * out.height <= 9_000_000);
  assert.equal(out.blob.type, "image/webp");
  assert.equal(drawn[3], out.width);
  await assert.rejects(rebuildImageFile({ type: "image/gif", size: 1 }, env));
  await assert.rejects(rebuildImageFile({ type: "image/png", size: 21 * 1024 * 1024 }, env));
});

test("the composer enables publish only when ready and posts the work with one request id", async () => {
  const { document } = new JSDOM("").window;
  const calls = [];
  const composer = createIllustComposer(document, {
    icon: (n) => `<i>${n}</i>`, randomId: () => "req1",
    rebuildImage: async () => ({ blob: { size: 1 }, width: 10, height: 10 }),
    uploadImage: async () => `img${calls.length + 1}`,
    invoke: async (name, args) => { calls.push([name, args]); return { post: { id: "p1", status: "held" } }; },
    onPosted: (p) => calls.push(["posted", p]),
  });
  document.body.append(composer.root);
  const send = composer.root.querySelector(".illust-publish");
  assert.equal(send.disabled, true);
  await composer.addFiles([{ type: "image/png", size: 10 }, { type: "image/jpeg", size: 10 }]);
  assert.equal(composer.state.pages.length, 2);
  composer.root.querySelector(".illust-title-input").value = "題";
  composer.root.querySelector(".illust-title-input").dispatchEvent(new document.defaultView.Event("input"));
  assert.equal(send.disabled, true, "choices missing");
  for (const [key, value] of [["rating", "r18"], ["origin", "original"], ["ai", "no"]]) composer.root.querySelector(`[data-key="${key}"] [data-value="${value}"]`).click();
  assert.equal(composer.root.querySelector(".illust-ack").hidden, false);
  assert.equal(composer.root.querySelector('[data-key="minor"]').hidden, false);
  assert.equal(send.disabled, true, "retouch mark missing");
  const box = composer.root.querySelector(".illust-ack input"); box.checked = true; box.dispatchEvent(new document.defaultView.Event("change"));
  assert.equal(send.disabled, true, "minor choice missing");
  composer.root.querySelector('[data-key="minor"] [data-value="no"]').click();
  assert.equal(send.disabled, false);
  composer.root.dispatchEvent(new document.defaultView.Event("submit", { cancelable: true }));
  await new Promise((r) => setTimeout(r, 0));
  const create = calls.find(([n]) => n === "hub_client_action");
  assert.equal(create[1].action, "create_post_v2");
  assert.equal(create[1].requestId, "req1");
  assert.equal(create[1].options.work.uncensoredAck, true);
  assert.equal(create[1].options.work.minorAppearance, false);
  assert.ok(calls.some(([n, p]) => n === "posted" && p.status === "held"));
});

test("no raw colour values in the new modules", () => {
  for (const file of ["illust-composer.mjs", "illust-gallery.mjs", "illust-viewer.mjs", "illust.css"]) {
    const text = readFileSync(new URL(`./${file}`, import.meta.url), "utf8");
    assert.doesNotMatch(text, /#[0-9a-fA-F]{3,8}\b(?![\w-])/, file);
    assert.doesNotMatch(text, /\b(rgb|rgba|hsl|hsla)\(/, file);
    assert.doesNotMatch(text, /:\s*(white|black)\b/, file);
  }
});
