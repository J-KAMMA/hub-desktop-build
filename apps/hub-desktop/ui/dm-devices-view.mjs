// 端末の連携・端末の一覧・留守番役の描画。記号と短い言葉だけ。QR は wallet-qr.mjs で端末の中だけで描く。
import { el, svg, iconButton, emptyMark, shortKey } from "./dm-msg-common.mjs";
import { HISTORY_CHOICES } from "./dm-devices.mjs";

export const LINK_ERRORS = {
  link_format: "読めません",
  link_code: "番号が違います",
  link_expired: "期限が切れました",
  link_replayed: "もう使われています",
  link_locked: "やり直してください",
  link_not_primary: "メイン端末だけです",
  link_already: "すでに連携済みです",
  link_device_limit: "端末は10台までです",
  tor_unavailable: "Torにつながっていません",
  dm_disabled: "DMがオフです",
};
const HISTORY_LABEL = { none: "なし", week: "1週", month: "1か月", all: "全部" };

export function createDeviceView(document, { onStartOffer, onBegin, onConfirm, onAccept, onCancel, onDeny, onRemove, onDisableMailbox, qrSvg = () => "", writeClipboard = null }) {
  const root = el(document, "section", "dm-devices");
  root.dataset.dmDevices = "";
  let history = "none", wantMailbox = false, lastSnap = null, mode = "", codeDraft = "", pasteDraft = "", draftStage = "";

  const errorNotice = (code) => {
    const box = el(document, "span", "dm-notice");
    box.dataset.dmError = code; box.setAttribute("role", "status");
    box.append(svg(document, "alert"), el(document, "span", "", LINK_ERRORS[code] ?? "できませんでした"));
    return box;
  };
  function codeEntry(label, submit, snap) {
    const form = el(document, "form", "dm-code-form");
    const input = el(document, "input", "dm-code-input");
    input.type = "text"; input.inputMode = "numeric"; input.maxLength = 6; input.autocomplete = "off"; input.pattern = "[0-9]{6}";
    input.setAttribute("aria-label", label); input.dir = "ltr";
    input.value = codeDraft;
    input.oninput = () => { input.value = input.value.replace(/\D/gu, "").slice(0, 6); codeDraft = input.value; ok.disabled = input.value.length !== 6 || snap.busy; };
    const ok = iconButton(document, "check", "確かめる", null, "dm-code-ok");
    ok.type = "submit"; ok.disabled = input.value.length !== 6 || snap.busy;
    form.append(svg(document, "keypad"), input, ok);
    form.onsubmit = (event) => { event.preventDefault(); if (input.value.length === 6) void submit(input.value); };
    return form;
  }
  const bigCode = (value) => { const node = el(document, "output", "dm-code-show", value); node.dir = "ltr"; node.dataset.code = value; return node; };
  function offerBlock(snap) {
    const box = el(document, "div", "dm-offer");
    const qr = qrSvg(snap.offer);
    if (qr) { const frame = el(document, "div", "dm-qr"); frame.innerHTML = qr; box.append(frame); }
    else { const none = el(document, "div", "dm-qr-none"); none.dataset.qr = "none"; none.append(svg(document, "qr")); box.append(none); }
    const text = el(document, "textarea", "dm-offer-text");
    text.readOnly = true; text.rows = 3; text.value = snap.offer; text.dir = "ltr"; text.setAttribute("aria-label", "申し出");
    const copy = iconButton(document, "paste", "写す", () => { text.select(); void writeClipboard?.(snap.offer); }, "dm-offer-copy");
    box.append(text, copy);
    return box;
  }
  function pasteBlock(snap) {
    const form = el(document, "form", "dm-paste-form");
    const text = el(document, "textarea", "dm-paste-text");
    text.rows = 3; text.dir = "ltr"; text.setAttribute("aria-label", "申し出を貼る");
    text.value = pasteDraft; text.oninput = () => { pasteDraft = text.value; };
    const ok = iconButton(document, "check", "読む", null, "dm-paste-ok"); ok.type = "submit"; ok.disabled = snap.busy;
    form.append(svg(document, "paste"), text, ok);
    form.onsubmit = (event) => { event.preventDefault(); void onBegin(text.value, { mailbox: wantMailbox }); };
    return form;
  }
  function historyPick() {
    const group = el(document, "div", "dm-history");
    group.setAttribute("role", "radiogroup"); group.setAttribute("aria-label", "履歴");
    group.prepend(svg(document, "clock"));
    for (const choice of HISTORY_CHOICES) {
      const label = el(document, "label", "dm-history-item");
      const radio = el(document, "input"); radio.type = "radio"; radio.name = "dm-history"; radio.value = choice; radio.checked = history === choice;
      radio.onchange = () => { history = choice; };
      label.append(radio, el(document, "span", "", HISTORY_LABEL[choice]));
      group.append(label);
    }
    return group;
  }
  function mailboxToggle(snap) {
    const row = el(document, "label", "dm-toggle-row dm-mailbox-toggle");
    row.title = "留守番役";
    const box = el(document, "input"); box.type = "checkbox";
    box.checked = Boolean(snap.mailbox) || snap.ownMailbox || wantMailbox;
    box.disabled = snap.linked && !snap.ownMailbox;
    box.onchange = () => {
      if (!box.checked) { wantMailbox = false; if (snap.mailbox || snap.ownMailbox) void onDisableMailbox(); else paint(); }
      else { wantMailbox = true; paint(); }
    };
    row.append(svg(document, "mailbox"), box);
    return row;
  }
  function deviceRow(device, snap) {
    const row = el(document, "div", "dm-device-row");
    row.dataset.deviceKey = device.deviceKey; if (device.mailbox) row.dataset.mailbox = "";
    row.append(svg(document, device.mailbox ? "mailbox" : "device"), el(document, "span", "dm-device-key", shortKey(device.deviceKey)));
    if (!snap.linked) row.append(iconButton(document, "trash", "外す", () => onRemove(device.deviceKey), "dm-block dm-device-remove"));
    return row;
  }
  function paint() {
    const snap = lastSnap; if (!snap) return;
    const nodes = [];
    const self = el(document, "div", "dm-device-row dm-device-self");
    self.append(svg(document, snap.ownMailbox ? "mailbox" : snap.linked ? "device" : "desktop"), el(document, "span", "meta", snap.linked ? "2" : "1"));
    nodes.push(self, mailboxToggle(snap));
    if (snap.error) nodes.push(errorNotice(snap.error));
    // 流れ
    const flow = el(document, "div", "dm-link-flow"); flow.dataset.stage = snap.stage;
    if (snap.stage === "idle" || snap.stage === "denied" || snap.stage === "done") {
      if (snap.stage === "done") { const done = el(document, "span", "dm-link-done"); done.append(svg(document, "check")); flow.append(done); }
      const actions = el(document, "div", "dm-link-actions");
      if (!snap.linked && !snap.ownMailbox) actions.append(iconButton(document, "link", "端末を追加", () => { mode = mode === "begin" ? "" : "begin"; paint(); }, "dm-link-add"));
      actions.append(iconButton(document, snap.stage === "denied" ? "alert" : "qr", "この端末を追加される側にする", () => onStartOffer(wantMailbox), "dm-link-new"));
      flow.append(actions);
      if (mode === "begin") flow.append(pasteBlock(snap));
    } else if (snap.stage === "offer") {
      flow.append(offerBlock(snap));
      const wait = el(document, "span", "dm-link-wait"); wait.append(svg(document, "clock")); flow.append(wait, iconButton(document, "close", "やめる", onCancel, "dm-link-cancel"));
    } else if (snap.stage === "begin") {
      const wait = el(document, "span", "dm-link-wait"); wait.append(svg(document, "clock")); flow.append(wait, iconButton(document, "close", "やめる", onCancel, "dm-link-cancel"));
    } else if (snap.stage === "code") {
      flow.append(bigCode(snap.code), codeEntry("メイン端末の番号", onAccept, snap), iconButton(document, "close", "断る", onDeny, "dm-block dm-link-deny"));
    } else if (snap.stage === "confirm") {
      flow.append(bigCode(snap.code), codeEntry("新しい端末の番号", (value) => onConfirm(value, { history, mailbox: wantMailbox }), snap), historyPick(), iconButton(document, "close", "やめる", onDeny, "dm-link-cancel"));
    }
    nodes.push(flow);
    const list = el(document, "div", "dm-device-list");
    if (!snap.devices.length) list.append(emptyMark(document, "device"));
    for (const device of snap.devices) list.append(deviceRow(device, snap));
    nodes.push(list);
    root.replaceChildren(...nodes);
  }
  function update(snap) {
    if (snap.stage !== "idle") mode = "";
    if (snap.stage !== draftStage) { codeDraft = ""; pasteDraft = ""; draftStage = snap.stage; }
    lastSnap = snap; root.dataset.stage = snap.stage; paint();
  }
  return { root, update, get wantMailbox() { return wantMailbox; } };
}
