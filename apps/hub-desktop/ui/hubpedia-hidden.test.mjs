import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { researchTreeModel } from "./research-tree.mjs";
import { DESTINATION_LINKS } from "./destinations.mjs";

const read = (name) => readFileSync(new URL(`./${name}`, import.meta.url), "utf8");

/* Hubpedia is hidden from every Desktop entry point (2026-12-03, owner decision); detail views and opening by URL stay. */
test("no Desktop navigation entry opens Hubpedia", () => {
  const html = read("index.html");
  const nav = html.match(/<nav[^>]*id="primary-nav"[\s\S]*?<\/nav>/)?.[0];
  assert.ok(nav, "primary nav exists");
  assert.doesNotMatch(nav, /data-view="hubpedia"/);
  const rail = html.match(/<nav class="icon-rail"[\s\S]*?<\/nav>/)?.[0] ?? "";
  assert.doesNotMatch(rail, /data-view="hubpedia"/);

  const app = read("app.js");
  assert.doesNotMatch(JSON.stringify(DESTINATION_LINKS), /hubpedia/i);

  const roots = researchTreeModel({ projects: [] }).map((node) => node.route?.page);
  assert.ok(!roots.includes("hubpedia"));
});

test("the search type picker does not offer Hubpedia", () => {
  assert.doesNotMatch(read("hub-search-filter-panel.mjs").split("\n").find((line) => line.startsWith("const types")) ?? "", /hubpedia/);
});
