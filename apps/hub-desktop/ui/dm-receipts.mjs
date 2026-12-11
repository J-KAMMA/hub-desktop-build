// 既読と入力中のスイッチ。端末ごとに 1 組。1:1 の既読は既定オン、グループと入力中は既定オフ。
// 命令：dm_receipts（引数なしで読む、{ set } で書く）。Rust の形は { one_to_one_read, group_read, typing }（未知の欄は断られる）。
import { codeOf, el, svg } from "./dm-msg-common.mjs";

export const RECEIPT_DEFAULTS = Object.freeze({ one_to_one_read: true, group_read: false, typing: false });
const KEYS = Object.keys(RECEIPT_DEFAULTS);
const normalize = (value) => Object.fromEntries(KEYS.map((key) => [key, typeof value?.[key] === "boolean" ? value[key] : RECEIPT_DEFAULTS[key]]));

export function createReceipts({ invoke, onChange = () => {} }) {
  if (typeof invoke !== "function") throw new Error("dm_receipts_invalid");
  let prefs = { ...RECEIPT_DEFAULTS }, error = null, destroyed = false;
  const snapshot = () => ({ ...prefs, error });
  const emit = () => { if (!destroyed) onChange(snapshot()); };
  async function load() {
    try { prefs = normalize(await invoke("dm_receipts")); error = null; } catch (failure) { error = codeOf(failure) || "dm_unknown"; prefs = { ...RECEIPT_DEFAULTS }; }
    emit();
    return !error;
  }
  async function set(key, value) {
    if (!KEYS.includes(key) || typeof value !== "boolean") return false;
    const next = { ...prefs, [key]: value };
    try { prefs = normalize(await invoke("dm_receipts", { set: next })); error = null; } catch (failure) { error = codeOf(failure) || "dm_unknown"; emit(); return false; }
    emit();
    return true;
  }
  return { load, set, snapshot, destroy: () => { destroyed = true; } };
}

const ROWS = [["one_to_one_read", "checks", "1:1 既読"], ["group_read", "group", "グループ 既読"], ["typing", "pen", "入力中"]];
export function renderReceipts(document, snap, onToggle) {
  const box = el(document, "div", "dm-receipts");
  box.dataset.dmReceipts = "";
  for (const [key, icon, label] of ROWS) {
    const row = el(document, "label", "dm-toggle-row"); row.dataset.receipt = key; row.title = label;
    const input = el(document, "input"); input.type = "checkbox"; input.checked = snap[key] === true; input.setAttribute("aria-label", label);
    input.onchange = () => onToggle(key, input.checked);
    row.append(svg(document, icon), el(document, "span", "", label), input);
    box.append(row);
  }
  return box;
}
