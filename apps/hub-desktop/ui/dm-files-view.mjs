// ファイルの描画：付ける（クリップ）・受け取りカード（保存・捨てる・警告記号）。説明の文は置かない。
import { el, svg, iconButton, emptyMark, shortKey } from "./dm-msg-common.mjs";
import { sizeLabel } from "./dm-files.mjs";

export function attachButton(document, onPick) {
  return iconButton(document, "attach", "ファイルを送る", onPick, "dm-file-attach");
}
export function createFileCards(document, { onSave, onDiscard, nameOfPeer = () => "" }) {
  const root = el(document, "section", "dm-files");
  root.dataset.dmFiles = "";
  function card(item) {
    const box = el(document, "div", "dm-file-card" + (item.risky ? " is-risky" : "") + (item.armed ? " is-armed" : ""));
    box.dataset.transfer = item.transfer;
    if (item.risky) box.dataset.risky = "";
    const mark = el(document, "span", "dm-file-mark"); mark.append(svg(document, item.risky ? "warn" : "file"));
    if (item.risky) { mark.title = "危険"; mark.setAttribute("role", "img"); mark.setAttribute("aria-label", "危険"); }
    const name = el(document, "strong", "dm-file-name", item.name); name.title = item.name; name.dir = "auto";
    const meta = el(document, "span", "meta", `${sizeLabel(item.size)} · ${nameOfPeer(item.peerKey) || shortKey(item.peerKey)}`);
    const text = el(document, "span", "dm-file-text"); text.append(name, meta);
    const save = iconButton(document, item.armed ? "warn" : "save", item.armed ? "それでも保存" : "保存", () => onSave(item.transfer), "dm-file-save" + (item.armed ? " dm-block" : ""));
    const drop = iconButton(document, "trash", "捨てる", () => onDiscard(item.transfer), "dm-file-discard");
    box.append(mark, text, save, drop);
    return box;
  }
  function update(snap) {
    const nodes = [];
    for (const item of snap.received) nodes.push(card(item));
    for (const item of snap.sending) {
      const line = el(document, "div", "dm-file-sending"); line.dataset.state = item.state;
      const icon = item.state === "sent" ? "checks" : item.state === "failed" ? "alert" : "clock";
      const mark = el(document, "span", "dm-status" + (item.state === "failed" ? " dm-status-failed" : "")); mark.append(svg(document, icon));
      line.append(svg(document, "file"), el(document, "span", "dm-file-name", item.name), mark);
      nodes.push(line);
    }
    if (!nodes.length) nodes.push(emptyMark(document, "file"));
    root.replaceChildren(...nodes);
  }
  return { root, update };
}
