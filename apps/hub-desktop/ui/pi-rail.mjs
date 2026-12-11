// AI の作業の右の列（2026-11-13 所有者の依頼）。
//
// 1つの作業について、いま人の返事を待っている操作・AI がした操作の記録・AI に毎回渡す覚え書きを並べる。
// この部品は表示と覚え書きの保存だけを行う。承認そのものは入力欄の上の承認の席（pi-approval.mjs）が受ける。
//
// 覚え書きの線：
//   - 利用者が書いた行だけを持つ。AI が勝手に足すことはない。
//   - 依頼文の後ろに、区切りの行を付けて足す。送った文は作業の記録にそのまま残るので、何が渡ったかは見える。
//   - 続きの回（再開）には足さない。最初の回の文がすでに会話に入っている。

/** 依頼文のうち、利用者の文と、覚え書きとを分ける行。 */
export const MEMORY_MARK = "――― 覚えておくこと ―――";
export const MEMORY_MAX_NOTES = 20;
export const MEMORY_MAX_LENGTH = 200;
/** 記録に並べる操作の上限。古いものから省く。 */
export const ACTIVITY_LIMIT = 40;

const clean = (text) => String(text ?? "").replace(/\s+/g, " ").trim().slice(0, MEMORY_MAX_LENGTH);

/** 覚え書きの保存。storage が使えなくても、開いているあいだは動く。 */
export function createMemoryStore(storage, key = "hub.ai.memory") {
  const read = () => {
    try {
      const value = JSON.parse(storage?.getItem(key) ?? "[]");
      return Array.isArray(value) ? value.map(clean).filter(Boolean).slice(0, MEMORY_MAX_NOTES) : [];
    } catch { return []; }
  };
  let notes = read();
  const save = () => { try { storage?.setItem(key, JSON.stringify(notes)); } catch { /* 保存できなくても動く */ } };
  return {
    list: () => notes.slice(),
    /** 足せたら true。空・重複・上限では足さない。 */
    add(text) {
      const note = clean(text);
      if (!note || notes.includes(note) || notes.length >= MEMORY_MAX_NOTES) return false;
      notes = [...notes, note]; save(); return true;
    },
    /** 書き換える。空にしたら消す。 */
    update(index, text) {
      if (!Number.isInteger(index) || index < 0 || index >= notes.length) return false;
      const note = clean(text);
      notes = note ? notes.map((old, i) => (i === index ? note : old)) : notes.filter((_, i) => i !== index);
      save(); return true;
    },
    remove(index) {
      if (!Number.isInteger(index) || index < 0 || index >= notes.length) return false;
      notes = notes.filter((_, i) => i !== index); save(); return true;
    },
  };
}

/** 依頼文の後ろに覚え書きを足す。覚え書きが無ければ文はそのまま。 */
export function withMemory(prompt, notes) {
  const lines = (Array.isArray(notes) ? notes : []).map(clean).filter(Boolean);
  const text = String(prompt ?? "");
  if (!lines.length || !text.trim() || text.includes(MEMORY_MARK)) return text;
  return `${text.trimEnd()}\n\n${MEMORY_MARK}\n${lines.map((line) => `- ${line}`).join("\n")}`;
}

/** 依頼文から、利用者が書いた部分だけを取り出す。 */
export function withoutMemory(prompt) {
  const text = String(prompt ?? "");
  const at = text.indexOf(MEMORY_MARK);
  return at < 0 ? text : text.slice(0, at).trimEnd();
}

/** 操作の記録を、新しいものが上になるように並べる。 */
export function activityOf(calls, finished) {
  const list = Array.isArray(calls) ? calls : [];
  return list.slice(-ACTIVITY_LIMIT).reverse().map((call) => ({
    state: call?.ok === true ? "ok" : call?.ok === false ? "fail" : finished ? "stopped" : "running",
    name: String(call?.name ?? "tool"),
    detail: String(call?.detail ?? ""),
  }));
}

const GLYPH = { ok: "✓", fail: "✗", stopped: "■", running: "…" };

function el(document, tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function section(document, title, count) {
  const box = el(document, "section", "piw-rail-section");
  const head = el(document, "h3", "piw-rail-title", title);
  if (count) head.append(el(document, "span", "piw-rail-count", String(count)));
  box.append(head);
  return box;
}

/**
 * 右の列を描く。pending は承認待ちの操作、calls は AI がした操作、memory は createMemoryStore の戻り値。
 * onOpenApproval(index) は承認の席をその操作に合わせる。onChange は覚え書きが変わったあとに呼ぶ。
 */
export function renderPiRail({ document, host, pending = [], calls = [], finished = false, memory, onOpenApproval, onChange }) {
  const waiting = section(document, "承認待ち", pending.length);
  if (pending.length) {
    const list = el(document, "ul", "piw-rail-list");
    pending.forEach((action, index) => {
      const row = el(document, "li");
      const button = el(document, "button", "piw-rail-row", String(action?.summary ?? "操作の承認待ち"));
      button.type = "button";
      button.title = `ツール: ${action?.tool ?? "tool"}`;
      button.onclick = () => onOpenApproval?.(index);
      row.append(button);
      list.append(row);
    });
    waiting.append(list);
  } else waiting.append(el(document, "p", "piw-rail-empty", "なし"));

  const activity = section(document, "動き", calls.length);
  const rows = activityOf(calls, finished);
  if (rows.length) {
    const list = el(document, "ul", "piw-rail-list");
    for (const item of rows) {
      const row = el(document, "li", "piw-rail-act");
      row.append(el(document, "span", `piw-trace-glyph ${item.state}`, GLYPH[item.state]), el(document, "code", "", item.name), el(document, "span", "piw-rail-detail", item.detail));
      row.title = item.detail;
      list.append(row);
    }
    activity.append(list);
  } else activity.append(el(document, "p", "piw-rail-empty", "なし"));

  const notes = memory?.list() ?? [];
  const remembered = section(document, "覚え書き", notes.length);
  remembered.title = "新しい作業を頼むとき、依頼文の後ろに足して AI に渡します";
  const list = el(document, "ul", "piw-rail-list");
  notes.forEach((note, index) => {
    const row = el(document, "li", "piw-rail-note");
    const input = el(document, "input");
    input.type = "text"; input.value = note; input.maxLength = MEMORY_MAX_LENGTH;
    input.setAttribute("aria-label", `覚え書き ${index + 1}`);
    input.onchange = () => { memory.update(index, input.value); onChange?.(); };
    const remove = el(document, "button", "piw-rail-remove", "×");
    remove.type = "button";
    remove.setAttribute("aria-label", `覚え書き ${index + 1} を消す`);
    remove.title = "消す";
    remove.onclick = () => { memory.remove(index); onChange?.(); };
    row.append(input, remove);
    list.append(row);
  });
  remembered.append(list);
  if (notes.length < MEMORY_MAX_NOTES) {
    const form = el(document, "form", "piw-rail-add");
    const input = el(document, "input");
    input.type = "text"; input.maxLength = MEMORY_MAX_LENGTH; input.placeholder = "足す";
    input.setAttribute("aria-label", "覚え書きを足す");
    form.append(input);
    form.onsubmit = (event) => { event.preventDefault?.(); if (memory?.add(input.value)) onChange?.(); };
    remembered.append(form);
  }
  host.replaceChildren(waiting, activity, remembered);
}
