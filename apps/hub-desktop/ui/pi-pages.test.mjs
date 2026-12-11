import assert from "node:assert/strict";
import { test } from "node:test";
import { GOAL_LOG_LIMIT, IDEA_LIMIT, createGoalLog, fileKind, goalLine, ideasOf, libraryOf, renderGoalsPage, renderIdeasPage, renderLibraryPage } from "./pi-pages.mjs";

const storage = () => { const data = new Map(); return { getItem: (k) => data.get(k) ?? null, setItem: (k, v) => data.set(k, v) }; };
const done = (id, extra = {}) => ({ id, prompt: `依頼 ${id}`, status: "done", workspace: "C:/w", startedAtMs: 1, toolCalls: [], pendingActions: [], ...extra });

test("the goal log keeps finished goals and mirrors the active one", () => {
  const box = storage(), log = createGoalLog(box);
  assert.equal(log.sync(null), false);
  assert.equal(log.sync({ text: "A", runIds: ["r1"], status: "active", reason: "" }), true);
  assert.equal(log.sync({ text: "A", runIds: ["r1"], status: "active", reason: "" }), false);
  assert.equal(log.sync({ text: "A", runIds: ["r1", "r2"], status: "stopped", reason: "確認が要ります" }), true);
  log.sync({ text: "B", runIds: ["r9"], status: "active", reason: "" });
  assert.deepEqual(log.list().map((goal) => [goal.id, goal.status, goal.runIds.length]), [["r9", "active", 1], ["r1", "stopped", 2]]);
  assert.deepEqual(createGoalLog(box).list(), log.list());
});

test("a goal the person marked done stays done, and can be taken back or removed", () => {
  const log = createGoalLog(storage());
  log.sync({ text: "A", runIds: ["r1"], status: "stopped", reason: "x" });
  assert.equal(log.setDone("r1", true), true);
  log.sync({ text: "A", runIds: ["r1"], status: "stopped", reason: "x" });
  assert.equal(log.list()[0].status, "done");
  log.setDone("r1", false);
  assert.equal(log.list()[0].status, "stopped");
  assert.equal(log.setDone("nope", true), false);
  assert.equal(log.remove("r1"), true);
  assert.deepEqual(log.list(), []);
});

test("the goal log is bounded and survives broken storage", () => {
  const log = createGoalLog({ getItem: () => "{broken", setItem: () => { throw new Error("full"); } });
  for (let i = 0; i < GOAL_LOG_LIMIT + 5; i++) log.sync({ text: `g${i}`, runIds: [`r${i}`], status: "done", reason: "" });
  assert.equal(log.list().length, GOAL_LOG_LIMIT);
  assert.deepEqual(createGoalLog(null).list(), []);
});

test("a goal line reports steps from the newest run that listed them, then the state", () => {
  const runs = [done("r1", { finalOutput: "- [x] a\n- [ ] b\n目標の状態: 続きあり" }), done("r2", { finalOutput: "- [x] a\n- [x] b\n- [ ] c" })];
  assert.equal(goalLine({ text: "g", runIds: ["r1", "r2"], status: "stopped", reason: "確認が要ります" }, runs), "2 / 3 済み · 確認が要ります");
  assert.equal(goalLine({ text: "g", runIds: ["r1"], status: "active", reason: "" }, runs), "1 / 2 済み · 1 回目");
  assert.equal(goalLine({ text: "g", runIds: ["zz"], status: "done", reason: "" }, runs), "完了");
});

test("the library lists only files the AI really wrote, once each, newest work first", () => {
  const runs = [
    done("old", { startedAtMs: 1, toolCalls: [{ name: "hub_write", ok: true, detail: "notes.md" }, { name: "hub_read", ok: true, detail: "secret.txt" }] }),
    done("new", { startedAtMs: 9, toolCalls: [{ name: "hub_edit", ok: true, detail: "src/a.ts" }, { name: "hub_edit", ok: true, detail: "src/a.ts" }, { name: "hub_write", ok: false, detail: "failed.md" }, { name: "hub_write", detail: "pending.md" }, { name: "hub_write", ok: true, detail: "notes.md" }] }),
  ];
  assert.deepEqual(libraryOf(runs).map((file) => `${file.runId}:${file.path}:${file.kind}`), ["new:notes.md:文書", "new:src/a.ts:コード"]);
  assert.deepEqual(libraryOf(null), []);
  assert.deepEqual(["a.PNG", "d.json", "x.rs", "LICENSE"].map(fileKind), ["画像", "データ", "コード", "その他"]);
});

test("ideas come only from the state of the work, heaviest first, one per run", () => {
  const runs = [
    done("fail", { status: "failed" }),
    done("wait", { status: "running", pendingActions: [{}, {}] }),
    done("cut"),
    done("goal"),
    done("verify", { verification: { status: "failed" } }),
    done("fine"),
  ];
  const ideas = ideasOf({ runs, goals: [{ id: "goal", text: "g", runIds: ["goal"], status: "stopped", reason: "確認が要ります" }, { id: "x", text: "g", runIds: ["fine"], status: "done", reason: "" }], interruptedIds: ["cut", "wait"] });
  assert.deepEqual(ideas.map((idea) => `${idea.runId}:${idea.title}`), ["wait:承認待ちが 2 件あります", "cut:途中で止まった作業があります", "goal:目標が止まっています：確認が要ります", "verify:指定の検証に合格していません", "fail:失敗した作業があります"]);
  assert.equal(ideas[0].note, "依頼 wait");
  assert.deepEqual(ideasOf(), []);
  assert.equal(ideasOf({ runs: Array.from({ length: 30 }, (_, i) => done(`f${i}`, { status: "failed" })) }).length, IDEA_LIMIT);
});

function fakeDocument() {
  const make = (tag) => ({ tag, className: "", textContent: "", children: [], attributes: {}, title: "", append(...nodes) { this.children.push(...nodes); }, replaceChildren(...nodes) { this.children = nodes; }, setAttribute(name, value) { this.attributes[name] = value; } });
  return { createElement: make };
}
const walk = (node, out = []) => { out.push(node); for (const child of node.children ?? []) walk(child, out); return out; };
const texts = (host, className) => walk(host).filter((node) => node.className === className).map((node) => node.textContent);

test("the goals page lists goals and opens one to its steps, rounds and files", () => {
  const document = fakeDocument(), host = document.createElement("section"), calls = [];
  const runs = [done("r1", { finalOutput: "- [x] 調べる\n- [ ] 直す", toolCalls: [{ name: "hub_write", ok: true, detail: "docs/plan.md" }] })];
  const goals = [{ id: "r1", text: "テストを全部通す\n細かい説明", runIds: ["r1"], status: "stopped", reason: "確認が要ります" }, { id: "r2", text: "動いている目標", runIds: ["r2"], status: "active", reason: "" }];
  const draw = (openId) => renderGoalsPage({ document, host, goals, runs, openId, onToggle: (id) => calls.push(["toggle", id]), onDone: (id, value) => calls.push(["done", id, value]), onRemove: (id) => calls.push(["remove", id]), onOpenRun: (id) => calls.push(["open", id]) });
  draw(null);
  assert.deepEqual(texts(host, "piw-page-note"), ["1 / 2 済み · 確認が要ります", "1 回目"]);
  assert.equal(walk(host).filter((node) => node.className === "piw-page-body").length, 0);
  const checks = walk(host).filter((node) => node.tag === "input");
  assert.deepEqual(checks.map((node) => node.disabled), [false, true]);
  checks[0].checked = true; checks[0].onchange();
  walk(host).find((node) => node.className === "piw-page-main").onclick();
  draw("r1");
  assert.deepEqual(walk(host).filter((node) => node.className === "piw-page-steps")[0].children.map((node) => node.textContent), ["✓ 調べる", "○ 直す"]);
  const links = walk(host).filter((node) => node.className === "piw-page-link");
  assert.deepEqual(links.map((node) => node.textContent), ["1 回目", "plan.md"]);
  links[1].onclick();
  walk(host).find((node) => node.className === "piw-page-remove").onclick();
  assert.deepEqual(calls, [["done", "r1", true], ["toggle", "r1"], ["open", "r1"], ["remove", "r1"]]);
});

test("empty pages say so in a few words", () => {
  const document = fakeDocument(), host = document.createElement("section");
  renderGoalsPage({ document, host });
  assert.deepEqual(walk(host).filter((node) => node.tag === "strong").map((node) => node.textContent), ["目標はまだありません"]);
  renderIdeasPage({ document, host });
  assert.deepEqual(walk(host).filter((node) => node.tag === "strong").map((node) => node.textContent), ["いまはありません"]);
  renderLibraryPage({ document, host });
  assert.deepEqual(walk(host).filter((node) => node.tag === "strong").map((node) => node.textContent), ["まだファイルはありません"]);
});

test("ideas and library rows open the work they came from; library filters by kind", () => {
  const document = fakeDocument(), host = document.createElement("section"), opened = [], kinds = [];
  renderIdeasPage({ document, host, ideas: [{ key: "k", title: "承認待ちが 1 件あります", note: "依頼", runId: "r7" }], onOpenRun: (id) => opened.push(id) });
  walk(host).find((node) => node.className === "piw-page-main").onclick();
  const files = [{ path: "a.md", name: "a.md", kind: "文書", runId: "r1" }, { path: "b.ts", name: "b.ts", kind: "コード", runId: "r2" }];
  renderLibraryPage({ document, host, files, kind: "コード", onKind: (name) => kinds.push(name), onOpenRun: (id) => opened.push(id) });
  assert.deepEqual(texts(host, "piw-page-tab"), ["すべて", "文書", "コード"]);
  const rows = walk(host).filter((node) => node.className === "piw-page-main");
  assert.equal(rows.length, 1);
  rows[0].onclick();
  walk(host).filter((node) => node.className === "piw-page-tab")[1].onclick();
  assert.deepEqual(opened, ["r7", "r2"]);
  assert.deepEqual(kinds, ["文書"]);
});
