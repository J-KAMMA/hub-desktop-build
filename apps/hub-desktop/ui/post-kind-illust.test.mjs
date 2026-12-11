import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import { derivePostKind as d, isIllustWork, KIND_BADGE, POST_KINDS } from "./post-kind.mjs";

// 作品（illust）：work 欄 + 画像 1〜50 枚 + audio/video/external_video/file なし。
// 順番は paper → video → music → illust → article → post。kind.ts が illust を持つなら同じ表で突き合わせる。
const img = (n) => Array.from({ length: n }, () => ({ type: "image" }));
const work = { rating: "all", origin: "original", aiGenerated: false };
const cases = [
  [{ work, title: "題", attachments: img(1) }, "illust"],
  [{ work, title: "題", body: "本文", attachments: img(50) }, "illust"],
  [{ work, title: "題", body: "本文", attachments: img(51) }, "article"],
  [{ work, attachments: [] }, "post"],
  [{ title: "題", body: "本文", attachments: img(3) }, "article"],
  [{ attachments: img(3) }, "post"],
  [{ work, attachments: [...img(2), { type: "audio" }] }, "music"],
  [{ work, attachments: [...img(2), { type: "video" }] }, "video"],
  [{ work, attachments: [...img(2), { type: "external_video" }] }, "video"],
  [{ work, title: "題", body: "本文", attachments: [...img(2), { type: "file" }] }, "article"],
  [{ work, title: "題", attachments: [...img(2), { type: "poll" }, { type: "link" }] }, "illust"],
  [{ work, isReply: true, attachments: img(2) }, "post"],
  [{ work, title: "題", licence: "cc-by-4.0", attachments: [...img(1), { type: "reference" }] }, "paper"],
  [{ work: null, title: "題", attachments: img(2) }, "post"],
  [{ work: [], title: "題", attachments: img(2) }, "post"],
];

test("illust derivation table", () => {
  for (const [input, expected] of cases) assert.equal(d(input), expected, JSON.stringify(input));
  assert.equal(isIllustWork(work, img(1)), true);
  assert.ok(POST_KINDS.includes("illust"));
  assert.ok(KIND_BADGE.illust.icon && KIND_BADGE.illust.label);
});

test("agrees with kind.ts when it already knows illust", async () => {
  const root = new URL("../../hub/lib/posts/", import.meta.url);
  const tsSource = readFileSync(new URL("kind.ts", root), "utf8");
  if (!tsSource.includes('"illust"')) return;
  const licenceSource = readFileSync(new URL("../../hub/lib/content-license.ts", import.meta.url), "utf8");
  const ids = [...licenceSource.match(/CONTENT_LICENSE_IDS = \[([\s\S]*?)\] as const/)[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
  const distribution = readFileSync(new URL("types.ts", root), "utf8").match(/HUB_DISTRIBUTION_ONLY_LICENCE = "([^"]+)"/)[1];
  const body = stripTypeScriptTypes(tsSource).replace(/^import[^\n]*\n/gm, "");
  const ts = await import(`data:text/javascript;base64,${Buffer.from(`const CONTENT_LICENSE_IDS=${JSON.stringify(ids)};const HUB_DISTRIBUTION_ONLY_LICENCE=${JSON.stringify(distribution)};\n${body}`).toString("base64")}`);
  for (const [input, expected] of cases) {
    const shaped = { ...input, work: input.work && !Array.isArray(input.work) ? input.work : undefined };
    assert.equal(ts.derivePostKind(shaped), expected, JSON.stringify(input));
  }
});
