// 保存した検索（アカウント保存、docs/hub-information-architecture/DESIGN.md 3.1・第3段）。
import { test } from "node:test";
import assert from "node:assert/strict";
import { JSDOM } from "jsdom";
import { createAccountSavedSearches, searchValueOf } from "./saved-searches-account.mjs";
import { createMeLibrary } from "./me-library.mjs";
import { clearDeviceSavedSearches, readDeviceSavedSearches } from "./saved-searches.mjs";

const settle = async () => { for (let i = 0; i < 8; i += 1) await new Promise(setImmediate); };
const SCOPE = { key: JSON.stringify(["https://hub.example", "p1"]), generation: 0 };
const value = (query, extra = {}) => ({ query, group: "all", filters: {}, order: "recommended", ...extra });
const memory = (seed = {}) => { const map = new Map(Object.entries(seed)); return { getItem: (k) => map.get(k) ?? null, setItem: (k, v) => map.set(k, v), removeItem: (k) => map.delete(k), map }; };
const uuid = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;

test("every call is a fixed hub_detail or hub_client_action name with a closed payload", async () => {
  const calls = [];
  const api = createAccountSavedSearches(async (command, args) => { calls.push([command, args]); return command === "hub_detail" ? { items: [{ id: "s1", name: "猫" }, null, { name: "x" }] } : { imported: 2, skipped: 1 }; });
  assert.deepEqual((await api.list()).map((item) => item.id), ["s1"]);
  assert.deepEqual(calls[0], ["hub_detail", { name: "me_saved_searches", ids: [] }]);
  assert.equal(await api.save("猫", value("猫", { filters: { language: "ja", region: "" } })), true);
  assert.deepEqual(calls[1], ["hub_client_action", { action: "saved_search_save", options: { name: "猫", value: value("猫", { filters: { language: "ja" } }) } }]);
  assert.equal(await api.unsave(value("猫")), true);
  assert.equal(calls[2][1].action, "saved_search_unsave");
  assert.equal(await api.rename("s1", "犬"), true);
  assert.deepEqual(calls[3][1], { action: "saved_search_rename", target: "s1", options: { name: "犬" } });
  assert.equal(await api.remove("s1"), true);
  assert.deepEqual(calls[4][1], { action: "saved_search_delete", target: "s1", options: {} });
  const result = await api.importDevice(Array.from({ length: 12 }, (_, i) => ({ name: `n${i}`, value: value(`q${i}`) })));
  assert.deepEqual(result, { imported: 2, skipped: 1 });
  assert.equal(calls[5][1].options.items.length, 10, "import is capped at ten");
});

test("a failed write answers false and never throws or logs the query", async () => {
  const logged = [];
  const original = console.error;
  console.error = (...args) => logged.push(args);
  try {
    const api = createAccountSavedSearches(async () => { throw new Error("secret words"); });
    assert.equal(await api.save("x", value("secret words")), false);
    assert.equal(await api.remove("s1"), false);
  } finally { console.error = original; }
  assert.deepEqual(logged, []);
});

test("an account item becomes the value the search screen applies", () => {
  assert.deepEqual(searchValueOf({ query: "猫", group: "posts", filters: { language: "ja" }, order: "kind" }), { query: "猫", group: "posts", filters: { language: "ja" }, order: "kind" });
  assert.deepEqual(searchValueOf({ id: "s" }), { query: "", group: "all", filters: {}, order: "recommended" });
});

test("device searches are read-only until imported, and clearing touches only that scope", () => {
  const key = "hub.desktop.search.saved.v1:" + SCOPE.key;
  const other = "hub.desktop.search.saved.v1:" + JSON.stringify(["https://other.example", "p2"]);
  const raw = JSON.stringify({ version: 1, items: [{ id: uuid(1), name: "猫", value: { query: "猫", group: "all", filters: {}, order: "recommended" } }] });
  const storage = memory({ [key]: raw, [other]: raw });
  const items = readDeviceSavedSearches(storage, SCOPE);
  assert.equal(items.length, 1);
  assert.equal(items[0].name, "猫");
  assert.equal(storage.map.get(key), raw, "reading never changes the device store");
  assert.deepEqual(readDeviceSavedSearches(storage, { key: "bad", generation: 0 }), []);
  assert.deepEqual(readDeviceSavedSearches(memory({ [key]: "{broken" }), SCOPE), []);
  clearDeviceSavedSearches(storage, SCOPE);
  assert.equal(storage.map.has(key), false);
  assert.equal(storage.map.has(other), true);
});

function build({ items = [], device = [] } = {}) {
  const dom = new JSDOM("<!doctype html><div id='host'></div>");
  const { document } = dom.window;
  const calls = [];
  const applied = [];
  let imported = 0;
  let list = [...items];
  const accountSearches = {
    list: async () => [...list],
    remove: async (id) => { calls.push(["remove", id]); list = list.filter((item) => item.id !== id); return true; },
    importDevice: async (pending) => { calls.push(["import", pending.length]); list = [...list, ...pending.map((entry, i) => ({ id: `new${i}`, name: entry.name }))]; return { imported: pending.length, skipped: 0 }; },
  };
  const host = document.querySelector("#host");
  const lib = createMeLibrary({
    document, host, invoke: async () => ({ items: [], nextCursor: null }), accountSearches,
    deviceSearches: async () => (imported ? [] : device),
    onDeviceImported: () => { imported += 1; },
    onApplySearch: (item) => applied.push(item.id),
  });
  return { document, host, lib, calls, applied };
}

test("the saved searches kind lists names only, opens by press and removes with the x", async () => {
  const f = build({ items: [{ id: "s1", name: "猫" }, { id: "s2", name: "犬" }] });
  await f.lib.open("searches");
  await settle();
  assert.deepEqual([...f.host.querySelectorAll(".me-row-title")].map((node) => node.textContent), ["猫", "犬"]);
  assert.equal(f.host.querySelector(".me-states").hidden, true, "no state chips for searches");
  assert.equal(f.host.querySelector(".me-row-meta"), null, "no explanatory line, no result preview");
  f.host.querySelector(".me-row-title").click();
  assert.deepEqual(f.applied, ["s1"]);
  f.host.querySelector(".me-row-remove").click();
  await settle();
  assert.deepEqual(f.calls, [["remove", "s1"]]);
  assert.deepEqual([...f.host.querySelectorAll(".me-row-title")].map((node) => node.textContent), ["犬"]);
});

test("an empty list is an icon and one short word", async () => {
  const f = build();
  await f.lib.open("searches");
  await settle();
  const empty = f.host.querySelector(".ds-state--empty");
  assert.equal(empty.querySelector(".state-title").textContent, "なし");
  assert.equal(empty.querySelector(".state-body"), null);
});

test("device searches show their count and import only when pressed, once", async () => {
  const device = [{ name: "猫", value: value("猫") }, { name: "犬", value: value("犬") }];
  const f = build({ device });
  await f.lib.open("searches");
  await settle();
  const button = f.host.querySelector(".me-import-button");
  assert.match(button.textContent, /2件/);
  assert.deepEqual(f.calls, [], "nothing is sent before the press");
  button.click();
  await settle();
  assert.deepEqual(f.calls, [["import", 2]]);
  assert.equal(f.host.querySelector(".me-import-button"), null, "the button is gone after the import");
  assert.equal(f.host.querySelectorAll(".me-row").length, 2);
});

test("other kinds never show the import button", async () => {
  const f = build({ device: [{ name: "猫", value: value("猫") }] });
  await f.lib.open("posts");
  await settle();
  assert.equal(f.host.querySelector(".me-import-button"), null);
});
