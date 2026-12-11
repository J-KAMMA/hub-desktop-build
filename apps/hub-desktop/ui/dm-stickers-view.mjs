// スタンプの選び盤と取り込み欄。画像は blob: の URL で出す（CSP が data: を許さない）。説明の文は置かない。
import { el, svg, iconButton, emptyMark } from "./dm-msg-common.mjs";

export const STICKER_ERRORS = {
  license_required: "許諾の欄を埋めてください",
  pack_format: "読めません",
  bad_signature: "署名が合いません",
};
export function stickerUrl(sticker, makeUrl) {
  if (!sticker || typeof makeUrl !== "function") return "";
  try {
    const b64 = String(sticker.data ?? "").replace(/-/gu, "+").replace(/_/gu, "/");
    const bytes = Uint8Array.from(atob(b64.padEnd(Math.ceil(b64.length / 4) * 4, "=")), (c) => c.charCodeAt(0));
    return makeUrl(new Blob([bytes], { type: sticker.mime }));
  } catch { return ""; }
}

export function createStickerPicker(document, { onChoose, onSend, onImport, onToggle, makeUrl = (blob) => URL.createObjectURL(blob) }) {
  const root = el(document, "section", "dm-stickers");
  root.dataset.dmStickers = "";
  root.hidden = true;
  let importing = false, lastSnap = null;

  function importForm() {
    const form = el(document, "form", "dm-sticker-import");
    const text = el(document, "textarea", "dm-sticker-text"); text.rows = 3; text.dir = "ltr"; text.setAttribute("aria-label", "スタンプのセット");
    const ok = iconButton(document, "check", "取り込む", null, "dm-sticker-import-ok"); ok.type = "submit";
    form.append(svg(document, "paste"), text, ok);
    form.onsubmit = (event) => { event.preventDefault(); void Promise.resolve(onImport(text.value)).then((done) => { if (done) { importing = false; paint(); } }); };
    return form;
  }
  function paint() {
    const snap = lastSnap; if (!snap) return;
    root.hidden = !snap.picker;
    if (!snap.picker) { root.replaceChildren(); return; }
    const nodes = [];
    const tabs = el(document, "div", "dm-sticker-tabs");
    for (const pack of snap.packs) {
      const tab = el(document, "button", "dm-sticker-tab" + (pack.id === snap.active ? " active" : ""), pack.name);
      tab.type = "button"; tab.dataset.pack = pack.id; tab.onclick = () => onChoose(pack.id);
      tabs.append(tab);
    }
    tabs.append(iconButton(document, "plus", "取り込む", () => { importing = !importing; paint(); }, "dm-sticker-add"));
    nodes.push(tabs);
    if (snap.error) {
      const box = el(document, "span", "dm-notice"); box.dataset.dmError = snap.error; box.setAttribute("role", "status");
      box.append(svg(document, "alert"), el(document, "span", "", STICKER_ERRORS[snap.error] ?? "できませんでした"));
      nodes.push(box);
    }
    if (importing) nodes.push(importForm());
    const pack = snap.packs.find((p) => p.id === snap.active);
    const grid = el(document, "div", "dm-sticker-grid");
    if (!pack) grid.append(emptyMark(document, "smile"));
    else for (const sticker of pack.stickers) {
      const button = el(document, "button", "dm-sticker"); button.type = "button"; button.dataset.sticker = sticker.id;
      const url = stickerUrl(sticker, makeUrl);
      if (url) { const img = document.createElement("img"); img.src = url; img.alt = ""; img.decoding = "async"; button.append(img); } else button.append(svg(document, "smile"));
      button.onclick = () => onSend(pack.id, sticker.id);
      grid.append(button);
    }
    nodes.push(grid);
    root.replaceChildren(...nodes);
  }
  function update(snap) { lastSnap = snap; paint(); }
  return { root, update, toggleButton: () => iconButton(document, "smile", "スタンプ", () => onToggle(), "dm-sticker-toggle") };
}
