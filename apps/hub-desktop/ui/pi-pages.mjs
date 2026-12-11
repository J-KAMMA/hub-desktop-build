// AI の3つの画面：目標・アイデア・ライブラリ（2026-11-13 所有者の依頼）。
//
// 目標      追っている目標の一覧。1行の現状と、開くと段取り・回・書いたファイル。
// アイデア  次にできること。AI が考えた提案ではなく、作業の状態から決まるものだけを並べる
//           （承認待ち・途中で止まった作業・止まった目標・失敗・検証の不合格）。
// ライブラリ 作業の中で AI が書いたファイルを、種類で分けて並べる。
//
// この部品は並べ方と表示だけを持つ。作業を開く・目標を済みにする操作は、呼び出し側が渡す関数で行う。

import { parseGoalSteps } from "./pi-goal.mjs";

export const GOAL_LOG_LIMIT = 50;
export const IDEA_LIMIT = 8;
export const LIBRARY_LIMIT = 200;

/** 目標の控え。進行中の1つ（pi-goal.mjs）とは別に、終わった目標も残す。id は最初の回の実行 ID。 */
export function createGoalLog(storage, key = "hub.ai.goals") {
  const valid = (item) => item && typeof item === "object" && typeof item.id === "string" && typeof item.text === "string" && Array.isArray(item.runIds);
  const read = () => {
    try {
      const value = JSON.parse(storage?.getItem(key) ?? "[]");
      return Array.isArray(value) ? value.filter(valid).slice(0, GOAL_LOG_LIMIT) : [];
    } catch { return []; }
  };
  let items = read();
  const save = () => { try { storage?.setItem(key, JSON.stringify(items)); } catch { /* 保存できなくても動く */ } };
  return {
    list: () => items.slice(),
    /** 進行中の目標を写す。中身が変わったときだけ true。 */
    sync(goal) {
      if (!goal || !Array.isArray(goal.runIds) || !goal.runIds.length) return false;
      const id = String(goal.runIds[0]);
      const next = { id, text: String(goal.text ?? ""), runIds: goal.runIds.map(String), status: String(goal.status ?? "active"), reason: String(goal.reason ?? "") };
      const old = items.find((item) => item.id === id);
      // 利用者が済みにした目標は、進行中の側が「止まった」と言っても済みのままにする。
      if (old?.status === "done" && next.status !== "active") next.status = "done";
      if (old && JSON.stringify(old) === JSON.stringify(next)) return false;
      items = [next, ...items.filter((item) => item.id !== id)].slice(0, GOAL_LOG_LIMIT);
      save(); return true;
    },
    setDone(id, done) {
      const old = items.find((item) => item.id === id);
      if (!old) return false;
      items = items.map((item) => (item.id === id ? { ...item, status: done ? "done" : "stopped", reason: done ? "" : "済みを取り消しました" } : item));
      save(); return true;
    },
    remove(id) {
      if (!items.some((item) => item.id === id)) return false;
      items = items.filter((item) => item.id !== id); save(); return true;
    },
  };
}

const runsOf = (goal, runs) => goal.runIds.map((id) => runs.find((run) => run.id === id)).filter(Boolean);

/** 目標の段取り。新しい回から順に、段取りを書いた返答を探す。 */
export function goalSteps(goal, runs) {
  const own = runsOf(goal, Array.isArray(runs) ? runs : []);
  for (let index = own.length - 1; index >= 0; index -= 1) {
    const steps = parseGoalSteps(own[index].finalOutput || own[index].partialOutput);
    if (steps.length) return steps;
  }
  return [];
}

/** 目標の1行の現状。 */
export function goalLine(goal, runs) {
  const steps = goalSteps(goal, runs);
  const progress = steps.length ? `${steps.filter((step) => step.done).length} / ${steps.length} 済み` : "";
  const state = goal.status === "done" ? "完了" : goal.status === "active" ? `${goal.runIds.length} 回目` : goal.reason || "止まりました";
  return [progress, state].filter(Boolean).join(" · ");
}

const WRITE_TOOLS = new Set(["hub_write", "hub_edit"]);
const KINDS = [
  ["文書", /\.(md|mdx|txt|rtf|pdf|docx?|html?)$/i],
  ["画像", /\.(png|jpe?g|gif|webp|svg|avif|bmp|ico)$/i],
  ["データ", /\.(json|jsonc|csv|tsv|ya?ml|toml|xml|sql)$/i],
  ["コード", /\.(m?[jt]sx?|cjs|py|rs|go|java|kt|swift|c|h|cpp|cs|rb|php|sh|ps1|css|scss|vue|svelte)$/i],
];
export const fileKind = (path) => (KINDS.find(([, pattern]) => pattern.test(String(path))) ?? ["その他"])[0];
const baseName = (path) => String(path).split(/[\\/]/).filter(Boolean).at(-1) ?? String(path);

/** AI が書いたファイル。同じ作業フォルダの同じ道は1つにまとめ、新しい作業を先に置く。 */
export function libraryOf(runs) {
  const seen = new Set(), out = [];
  const ordered = (Array.isArray(runs) ? runs : []).slice().sort((a, b) => (b.startedAtMs ?? 0) - (a.startedAtMs ?? 0));
  for (const run of ordered) {
    const calls = Array.isArray(run?.toolCalls) ? run.toolCalls : [];
    for (let index = calls.length - 1; index >= 0; index -= 1) {
      const call = calls[index];
      if (!WRITE_TOOLS.has(call?.name) || call.ok !== true || typeof call.detail !== "string" || !call.detail.trim()) continue;
      const path = call.detail.trim(), key = `${run.workspace ?? ""}\n${path}`;
      if (seen.has(key)) continue;
      seen.add(key);
      out.push({ path, name: baseName(path), kind: fileKind(path), runId: run.id, workspace: String(run.workspace ?? "") });
      if (out.length >= LIBRARY_LIMIT) return out;
    }
  }
  return out;
}

const head = (text) => String(text ?? "").split(/\r?\n/u)[0].trim().slice(0, 80);

/** 次にできること。作業の状態から決まるものだけ。重い順に並べ、同じ作業は1回だけ出す。 */
export function ideasOf({ runs = [], goals = [], interruptedIds = [], promptOf = (run) => run.prompt } = {}) {
  const list = Array.isArray(runs) ? runs : [], out = [], used = new Set();
  const push = (run, title) => { if (!run || used.has(run.id)) return; used.add(run.id); out.push({ key: `${run.id}:${title}`, title, note: head(promptOf(run)), runId: run.id }); };
  for (const run of list) { const count = Array.isArray(run.pendingActions) ? run.pendingActions.length : 0; if (count) push(run, `承認待ちが ${count} 件あります`); }
  const interrupted = new Set(interruptedIds);
  for (const run of list) if (interrupted.has(run.id)) push(run, "途中で止まった作業があります");
  for (const goal of goals) if (goal.status === "stopped") push(list.find((run) => run.id === goal.runIds.at(-1)), `目標が止まっています：${goal.reason || "理由は記録されていません"}`);
  for (const run of list) if (run.status === "done" && run.verification?.status === "failed") push(run, "指定の検証に合格していません");
  for (const run of list) if (run.status === "failed") push(run, "失敗した作業があります");
  return out.slice(0, IDEA_LIMIT);
}

function el(document, tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}
function button(document, className, text, onclick) {
  const node = el(document, "button", className, text);
  node.type = "button"; node.onclick = onclick;
  return node;
}
function empty(document, text) {
  const box = el(document, "div", "piw-page-empty");
  box.append(el(document, "span", "piw-page-empty-mark", "—"), el(document, "strong", "", text));
  return box;
}

/** 目標の画面。openId の目標は中身（段取り・回・書いたファイル）を開いて見せる。 */
export function renderGoalsPage({ document, host, goals = [], runs = [], openId = null, promptOf = (run) => run.prompt, onToggle, onDone, onRemove, onOpenRun }) {
  const title = el(document, "h2", "piw-page-title", "目標");
  if (!goals.length) { host.replaceChildren(title, empty(document, "目標はまだありません")); return; }
  const list = el(document, "ul", "piw-page-list");
  for (const goal of goals) {
    const item = el(document, "li", `piw-page-goal is-${goal.status}`);
    const row = el(document, "div", "piw-page-row");
    const check = el(document, "input");
    check.type = "checkbox"; check.checked = goal.status === "done"; check.disabled = goal.status === "active";
    check.setAttribute("aria-label", `${head(goal.text)} を済みにする`);
    check.onchange = () => onDone?.(goal.id, check.checked);
    const main = button(document, "piw-page-main", undefined, () => onToggle?.(goal.id));
    main.setAttribute("aria-expanded", String(openId === goal.id));
    main.append(el(document, "strong", "", head(goal.text)), el(document, "span", "piw-page-note", goalLine(goal, runs)));
    row.append(check, main);
    item.append(row);
    if (openId === goal.id) {
      const body = el(document, "div", "piw-page-body");
      body.append(el(document, "p", "piw-page-text", goal.text));
      const steps = goalSteps(goal, runs);
      if (steps.length) {
        const stepList = el(document, "ul", "piw-page-steps");
        for (const step of steps) stepList.append(el(document, "li", step.done ? "is-done" : "", `${step.done ? "✓" : "○"} ${step.text}`));
        body.append(stepList);
      }
      const own = runsOf(goal, runs);
      if (own.length) {
        const runList = el(document, "ul", "piw-page-sub");
        own.forEach((run, index) => { const li = el(document, "li"); li.append(button(document, "piw-page-link", `${index + 1} 回目`, () => onOpenRun?.(run.id))); runList.append(li); });
        body.append(el(document, "h3", "piw-page-subtitle", "回"), runList);
      }
      const files = libraryOf(own);
      if (files.length) {
        const fileList = el(document, "ul", "piw-page-sub");
        for (const file of files) { const li = el(document, "li"); const link = button(document, "piw-page-link", file.name, () => onOpenRun?.(file.runId)); link.title = file.path; li.append(link); fileList.append(li); }
        body.append(el(document, "h3", "piw-page-subtitle", "書いたファイル"), fileList);
      }
      if (goal.status !== "active") body.append(button(document, "piw-page-remove", "一覧から外す", () => onRemove?.(goal.id)));
      item.append(body);
    }
    list.append(item);
  }
  host.replaceChildren(title, list);
}

export function renderIdeasPage({ document, host, ideas = [], onOpenRun }) {
  const title = el(document, "h2", "piw-page-title", "アイデア");
  if (!ideas.length) { host.replaceChildren(title, empty(document, "いまはありません")); return; }
  const list = el(document, "ul", "piw-page-list");
  for (const idea of ideas) {
    const item = el(document, "li");
    const main = button(document, "piw-page-main", undefined, () => onOpenRun?.(idea.runId));
    main.append(el(document, "strong", "", idea.title), el(document, "span", "piw-page-note", idea.note));
    item.append(main);
    list.append(item);
  }
  host.replaceChildren(title, list);
}

export function renderLibraryPage({ document, host, files = [], kind = "すべて", onKind, onOpenRun }) {
  const title = el(document, "h2", "piw-page-title", "ライブラリ");
  if (!files.length) { host.replaceChildren(title, empty(document, "まだファイルはありません")); return; }
  const kinds = ["すべて", ...new Set(files.map((file) => file.kind))];
  const tabs = el(document, "div", "piw-page-tabs");
  tabs.setAttribute("role", "tablist");
  for (const name of kinds) {
    const tab = button(document, "piw-page-tab", name, () => onKind?.(name));
    tab.setAttribute("role", "tab"); tab.setAttribute("aria-selected", String(name === kind));
    tabs.append(tab);
  }
  const list = el(document, "ul", "piw-page-list");
  for (const file of files.filter((entry) => kind === "すべて" || entry.kind === kind)) {
    const item = el(document, "li");
    const main = button(document, "piw-page-main", undefined, () => onOpenRun?.(file.runId));
    main.title = file.path;
    main.append(el(document, "strong", "", file.name), el(document, "span", "piw-page-note", [file.kind, file.path].join(" · ")));
    item.append(main);
    list.append(item);
  }
  host.replaceChildren(title, tabs, list);
}
