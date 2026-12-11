import assert from "node:assert/strict";
import { test } from "node:test";
import { ACTIVITY_LIMIT, MEMORY_MARK, MEMORY_MAX_NOTES, activityOf, createMemoryStore, renderPiRail, withMemory, withoutMemory } from "./pi-rail.mjs";

const storage = () => { const data = new Map(); return { getItem: (k) => data.get(k) ?? null, setItem: (k, v) => data.set(k, v), removeItem: (k) => data.delete(k) }; };

test("memory keeps only what the person wrote, trimmed, unique and bounded", () => {
  const box = storage(), memory = createMemoryStore(box);
  assert.equal(memory.add("  返事は  日本語で \n"), true);
  assert.equal(memory.add("返事は 日本語で"), false);
  assert.equal(memory.add("   "), false);
  assert.deepEqual(memory.list(), ["返事は 日本語で"]);
  for (let i = 0; i < MEMORY_MAX_NOTES + 5; i++) memory.add(`note ${i}`);
  assert.equal(memory.list().length, MEMORY_MAX_NOTES);
  assert.deepEqual(createMemoryStore(box).list(), memory.list());
});

test("memory can be rewritten and removed; emptying a note deletes it", () => {
  const memory = createMemoryStore(storage());
  memory.add("a"); memory.add("b"); memory.add("c");
  assert.equal(memory.update(1, "B"), true);
  assert.equal(memory.update(0, " "), true);
  assert.deepEqual(memory.list(), ["B", "c"]);
  assert.equal(memory.remove(5), false);
  assert.equal(memory.remove(0), true);
  assert.deepEqual(memory.list(), ["c"]);
});

test("a broken or missing storage never throws", () => {
  const broken = { getItem: () => "{not json", setItem: () => { throw new Error("full"); } };
  const memory = createMemoryStore(broken);
  assert.deepEqual(memory.list(), []);
  assert.equal(memory.add("x"), true);
  assert.deepEqual(createMemoryStore(null).list(), []);
});

test("memory is appended after the request and can be taken back off", () => {
  const sent = withMemory("テストを直して", ["返事は日本語で", "コミットはしない"]);
  assert.equal(sent, `テストを直して\n\n${MEMORY_MARK}\n- 返事は日本語で\n- コミットはしない`);
  assert.equal(withoutMemory(sent), "テストを直して");
  assert.equal(withMemory("テストを直して", []), "テストを直して");
  assert.equal(withMemory("  ", ["x"]), "  ");
  assert.equal(withMemory(sent, ["again"]), sent);
  assert.equal(withoutMemory("そのまま"), "そのまま");
});

test("activity lists the newest call first and marks unfinished calls by run state", () => {
  const calls = [{ name: "hub_read", ok: true, detail: "a.ts" }, { name: "hub_exec", ok: false }, { name: "hub_write" }];
  assert.deepEqual(activityOf(calls, false).map((row) => `${row.name}:${row.state}`), ["hub_write:running", "hub_exec:fail", "hub_read:ok"]);
  assert.equal(activityOf(calls, true)[0].state, "stopped");
  assert.equal(activityOf(Array.from({ length: ACTIVITY_LIMIT + 9 }, (_, i) => ({ name: `t${i}`, ok: true })), true).length, ACTIVITY_LIMIT);
  assert.deepEqual(activityOf(null, true), []);
});

function fakeDocument() {
  const make = (tag) => ({
    tag, className: "", textContent: "", children: [], attributes: {}, title: "",
    append(...nodes) { this.children.push(...nodes); },
    replaceChildren(...nodes) { this.children = nodes; },
    setAttribute(name, value) { this.attributes[name] = value; },
  });
  return { createElement: make };
}
const walk = (node, out = []) => { out.push(node); for (const child of node.children ?? []) walk(child, out); return out; };

test("the rail shows waiting approvals, activity and notes, and reports what was pressed", () => {
  const document = fakeDocument(), host = document.createElement("aside"), memory = createMemoryStore(storage());
  memory.add("返事は日本語で");
  const opened = []; let changed = 0;
  const draw = () => renderPiRail({ document, host, pending: [{ tool: "hub_write", summary: "a.ts を書き換える" }, { tool: "hub_exec", summary: "npm test" }], calls: [{ name: "hub_read", ok: true, detail: "a.ts" }], finished: false, memory, onOpenApproval: (index) => opened.push(index), onChange: () => { changed += 1; draw(); } });
  draw();
  const nodes = walk(host);
  assert.deepEqual(nodes.filter((n) => n.className === "piw-rail-title").map((n) => n.textContent), ["承認待ち", "動き", "覚え書き"]);
  assert.deepEqual(nodes.filter((n) => n.className === "piw-rail-count").map((n) => n.textContent), ["2", "1", "1"]);
  nodes.filter((n) => n.className === "piw-rail-row")[1].onclick();
  assert.deepEqual(opened, [1]);
  const form = nodes.find((n) => n.className === "piw-rail-add");
  form.children[0].value = "コミットはしない";
  form.onsubmit({ preventDefault() {} });
  assert.deepEqual(memory.list(), ["返事は日本語で", "コミットはしない"]);
  walk(host).find((n) => n.className === "piw-rail-remove").onclick();
  assert.deepEqual(memory.list(), ["コミットはしない"]);
  assert.equal(changed, 2);
});

test("an idle rail says so with one word per section instead of hiding them", () => {
  const document = fakeDocument(), host = document.createElement("aside");
  renderPiRail({ document, host, memory: createMemoryStore(storage()) });
  assert.deepEqual(walk(host).filter((n) => n.className === "piw-rail-empty").map((n) => n.textContent), ["なし", "なし"]);
});
