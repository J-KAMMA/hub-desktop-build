// 端末どうしのメッセージ画面（グループ・端末の連携・ファイル・スタンプ・受信設定）で共有する小物。記号と短い言葉だけ。
const NS = "http://www.w3.org/2000/svg";
export const ICONS = {
  group: "M16 20v-1a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v1M9 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8ZM22 20v-1a4 4 0 0 0-3-3.9M16 3.1a4 4 0 0 1 0 7.8",
  channel: "M3 11v2a1 1 0 0 0 1 1h3l6 4V6L7 10H4a1 1 0 0 0-1 1ZM17 9a4 4 0 0 1 0 6",
  plus: "M12 5v14M5 12h14",
  send: "M22 2 11 13M22 2l-7 20-4-9-9-4Z",
  back: "m15 18-6-6 6-6",
  leave: "M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4M16 17l5-5-5-5M21 12H9",
  remove: "M18 6 6 18M6 6l12 12",
  invite: "M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2M9 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8ZM19 8v6M22 11h-6",
  crown: "m3 8 4 4 5-7 5 7 4-4-2 11H5Z",
  lock: "M7 11V8a5 5 0 0 1 10 0v3M5 11h14v9H5z",
  device: "M7 2h10a1 1 0 0 1 1 1v18a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1ZM11 18h2",
  desktop: "M3 4h18v12H3zM8 20h8M12 16v4",
  link: "M10 13a5 5 0 0 0 7 0l3-3a5 5 0 0 0-7-7l-1 1M14 11a5 5 0 0 0-7 0l-3 3a5 5 0 0 0 7 7l1-1",
  qr: "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h3v3h-3zM20 14v.01M14 20h3M20 17v4",
  paste: "M9 3h6v3H9zM6 5H5a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2V7a2 2 0 0 0-2-2h-1",
  keypad: "M5 5h.01M12 5h.01M19 5h.01M5 12h.01M12 12h.01M19 12h.01M5 19h.01M12 19h.01M19 19h.01",
  mailbox: "M3 8a3 3 0 0 1 3-3h12a3 3 0 0 1 3 3v8a3 3 0 0 1-3 3H6a3 3 0 0 1-3-3ZM3 8l9 6 9-6",
  attach: "m21 11-8.5 8.5a5 5 0 0 1-7-7L14 4a3.5 3.5 0 0 1 5 5l-8.5 8.5a2 2 0 0 1-3-3L15 7",
  file: "M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8ZM14 3v5h5",
  save: "M12 3v12m0 0-4-4m4 4 4-4M5 21h14",
  trash: "M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3",
  warn: "M12 4 2.5 20h19ZM12 10v4M12 17v.5",
  alert: "M12 8v5M12 16.5v.5M3 12a9 9 0 1 0 18 0 9 9 0 0 0-18 0",
  check: "m5 12 4 4 10-10",
  checks: "m2 12 4 4 9-9M12 15l1 1 9-9",
  clock: "M12 7v5l3 2M3 12a9 9 0 1 0 18 0 9 9 0 0 0-18 0",
  smile: "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18ZM8 14a5 5 0 0 0 8 0M9 9.5v.01M15 9.5v.01",
  pen: "M12 20h9M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4Z",
  eye: "M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8ZM12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6Z",
  close: "M6 6l12 12M18 6 6 18",
  inbox: "M4 13h4l1 3h6l1-3h4M4 13l2-8h12l2 8v6H4z",
};

export function svg(document, name, className = "ic") {
  const node = document.createElementNS(NS, "svg");
  node.setAttribute("viewBox", "0 0 24 24"); node.setAttribute("class", className); node.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(NS, "path");
  path.setAttribute("d", ICONS[name] ?? ICONS.alert);
  node.append(path);
  return node;
}
export const el = (document, tag, className, text) => {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
};
export function iconButton(document, icon, label, onClick, className = "") {
  const button = el(document, "button", `dm-icon-btn ${className}`.trim());
  button.type = "button"; button.title = label; button.setAttribute("aria-label", label);
  button.append(svg(document, icon));
  if (onClick) button.onclick = onClick;
  return button;
}
// 記号 + 短い言葉（空の状態）
export function emptyMark(document, icon, word = "") {
  const box = el(document, "div", "dm-empty");
  box.dataset.dmEmpty = icon;
  box.append(svg(document, icon));
  if (word) box.append(el(document, "span", "", word));
  return box;
}
export const codeOf = (error) => {
  if (typeof error === "string") return error;
  if (error && typeof error === "object") return String(error.error ?? error.code ?? error.message ?? "");
  return "";
};
export const listenAll = async (listen, pairs) => {
  const offs = [];
  if (typeof listen !== "function") return offs;
  for (const [name, handler] of pairs) {
    const off = await listen(name, handler);
    if (typeof off === "function") offs.push(off);
  }
  return offs;
};
// 端末の中の識別子（gref・鍵）は 64 文字以内の URL 安全な文字だけ。画面と命令の外へ出さない。
export const SAFE_ID = /^[A-Za-z0-9_-]{8,100}$/u;
export const shortKey = (key) => (typeof key === "string" && key.length > 10 ? `${key.slice(0, 5)}…${key.slice(-4)}` : String(key ?? ""));
