// 端末ウォレットの書き出しと取り込み。仕様: docs/hub-desktop-wallet/IMPORT-EXPORT-2026-12-12.md。
// 秘密を作る・開く・保存するのはすべて Rust（wallet_transfer.rs）。ここは表示と入力だけ:
// - 表示: Rust が OS の本人確認と撮影の除外を済ませた答えを、専用の要素に出すだけ。閉じる・60秒・窓を離れたら中身を消して要素ごと外し、
//   wallet_export_hide を呼ぶ。写すのは押したときだけで、Rust がクリップボードを持つ（履歴に載せず、60秒で消す）。
// - 入力: 値を読んだらすぐ欄を空にして、Rust へ1回だけ渡す。storage・ログ・Hub には何も置かない。

export const SHOW_MS = 60_000;
export const WARNING = "この情報があれば誰でも資金を動かせます";

const ICONS = {
  shield: '<path d="M12 3 5 6v6c0 4 3 7.5 7 9 4-1.5 7-5 7-9V6z"/>',
  download: '<path d="M12 4v11"/><path d="m7 10 5 5 5-5"/><path d="M5 20h14"/>',
  upload: '<path d="M12 15V4"/><path d="m7 9 5-5 5 5"/><path d="M5 20h14"/>',
  words: '<path d="M5 6h14M5 12h14M5 18h9"/>',
  key: '<circle cx="8" cy="12" r="4"/><path d="M12 12h9M18 12v3M21 12v2"/>',
  file: '<path d="M7 3h7l5 5v13H7z"/><path d="M14 3v5h5"/>',
  archive: '<rect x="4" y="4" width="16" height="5" rx="1"/><path d="M5 9v11h14V9M10 13h4"/>',
  copy: '<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>',
  close: '<path d="M6 6l12 12M18 6 6 18"/>',
  warn: '<path d="M12 4 3 20h18z"/><path d="M12 10v4"/><path d="M12 17.5v.5"/>',
  done: '<path d="m5 12 5 5 9-10"/>',
  lock: '<rect x="5" y="10" width="14" height="10" rx="2"/><path d="M8 10V7a4 4 0 0 1 8 0v3"/>',
};

const ERROR_TEXT = {
  os_auth_unavailable: "Windows Hello が必要です。",
  os_auth_declined: "本人確認が取れませんでした。",
  wallet_password_wrong: "パスワードが違います。",
  wallet_password_locked: "しばらく待ってからもう一度。",
  wallet_password_short: "8文字以上にしてください。",
  wallet_file_invalid: "このファイルは読めません。",
  wallet_key_invalid: "鍵が正しくありません。",
  wallet_seed_invalid: "語が正しくありません。",
  wallet_import_expired: "時間切れです。もう一度。",
  wallet_import_verify_failed: "保存後の確かめが合いません。",
  wallet_capture_guard_failed: "画面の撮影を止められないため表示しません。",
  wallet_clipboard_failed: "写せませんでした。",
  wallet_nothing_to_export: "書き出すものがありません。",
  credential_store_unavailable: "端末の保管庫を開けません。",
};

const REVEAL_KINDS = [
  ["seed", "words", "語", (s) => s.seed.exists],
  ["evm_key", "key", "EVMの鍵", (s) => s.evm.exists],
  ["sol_key", "key", "SOLの鍵", (s) => s.seed.exists],
];
const FILE_KINDS = [
  ["keystore", "file", "鍵ファイル", (s) => s.evm.exists],
  ["backup", "archive", "バックアップ", (s) => s.evm.exists || s.seed.exists],
];
const IMPORT_KINDS = [
  ["seed", "words", "語"],
  ["evm_key", "key", "EVMの鍵"],
  ["keystore", "file", "鍵ファイル"],
  ["backup", "archive", "バックアップ"],
];
const CHAINS = [["evm", "EVM"], ["sol", "SOL"], ["btc", "BTC"]];

/** 表示用に語を並べる（12語・24語）。それ以外の形は1行のまま。 */
export function splitWords(secret) {
  const words = String(secret ?? "").trim().split(/\s+/).filter(Boolean);
  return words.length === 12 || words.length === 24 ? words : null;
}

/** 保存の決め方: 置き換えになるか、本人の明示（replace）が要るか。 */
export function commitChoice(preview, replaceEvm) {
  const replaces = preview?.replaces ?? {};
  const keepEvm = Boolean(preview?.evmFromSeed) && !replaceEvm;
  const evm = keepEvm ? Boolean(replaces.evmIfKept) : Boolean(replaces.evm);
  return { keepEvm, replace: evm || Boolean(replaces.seed) };
}

export function createWalletBackupCard({ document, invoke, describeError = (error) => String(error?.message ?? error), onImported = () => {}, setTimer = setTimeout, clearTimer = clearTimeout }) {
  const view = document.defaultView;
  const make = (tag, className, text = "") => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text) node.textContent = text;
    return node;
  };
  const icon = (name) => {
    const node = make("span", "wallet-icon");
    node.setAttribute("aria-hidden", "true");
    node.innerHTML = `<svg class="ic" viewBox="0 0 24 24">${ICONS[name] ?? ""}</svg>`;
    return node;
  };
  const iconButton = (name, label) => {
    const button = make("button", "wallet-icon-button");
    button.type = "button";
    button.title = label;
    button.setAttribute("aria-label", label);
    button.append(icon(name));
    return button;
  };
  const textButton = (name, label, className = "head-action") => {
    const button = make("button", className);
    button.type = "button";
    if (name) button.append(icon(name));
    button.append(make("span", "", label));
    return button;
  };
  const mark = (name, label, className) => {
    const node = make("span", className);
    node.title = label;
    node.setAttribute("role", "img");
    node.setAttribute("aria-label", label);
    node.append(icon(name));
    return node;
  };
  /** 秘密を打つ欄。自動入力・綴りの確認・大文字化・翻訳をさせない。 */
  const secretField = (tag, { type = "password", placeholder = "", autocomplete = "off" } = {}) => {
    const field = document.createElement(tag);
    if (tag === "input") field.type = type;
    field.autocomplete = autocomplete;
    field.spellcheck = false;
    field.setAttribute("autocapitalize", "off");
    field.setAttribute("autocorrect", "off");
    field.setAttribute("translate", "no");
    field.dataset.i18nSkip = "true";
    field.dataset.walletSecretInput = "true";
    if (placeholder) field.placeholder = placeholder;
    return field;
  };
  const errorText = (error) => {
    const code = String(error?.message ?? error ?? "");
    if (code === "cancelled") return "";
    for (const [key, text] of Object.entries(ERROR_TEXT)) if (code.includes(key)) return text;
    return describeError(error);
  };

  const element = make("section", "wallet-bk");
  element.dataset.walletBackup = "true";
  const head = make("div", "wallet-bk-head");
  const marks = make("span", "wallet-bk-marks");
  const exportButton = textButton("download", "書き出す");
  const importButton = textButton("upload", "取り込む");
  head.append(icon("shield"), make("strong", "wallet-bk-title", "バックアップ"), marks, exportButton, importButton);
  const panel = make("div", "wallet-bk-panel");
  panel.hidden = true;
  const note = make("p", "wallet-note wallet-bk-note");
  note.setAttribute("role", "status");
  element.append(head, panel, note);

  let status = null;
  let shown = null; // { output, timer, blur }
  let staged = null; // 取り込みの確かめ中の id
  const say = (text) => { note.textContent = text; };

  // ---- 表示中の秘密を消す（閉じる・60秒・窓を離れた・パネルを変えた）

  function hideSecret() {
    if (!shown) return;
    const { output, timer, blur } = shown;
    shown = null;
    clearTimer(timer);
    view?.removeEventListener("blur", blur);
    output.replaceChildren();
    output.textContent = "";
    output.remove();
    invoke("wallet_export_hide").catch(() => {});
  }

  function clearInputs() {
    for (const field of panel.querySelectorAll("[data-wallet-secret-input]")) field.value = "";
  }

  function closePanel() {
    hideSecret();
    clearInputs();
    if (staged !== null) { staged = null; invoke("wallet_import_cancel").catch(() => {}); }
    panel.hidden = true;
    panel.replaceChildren();
  }

  function openPanel(...children) {
    hideSecret();
    clearInputs();
    panel.replaceChildren(...children);
    panel.hidden = false;
  }

  function bar(name, title) {
    const row = make("div", "wallet-bk-bar");
    const close = iconButton("close", "閉じる");
    close.onclick = () => { closePanel(); say(""); };
    row.append(icon(name), make("strong", "", title), close);
    return row;
  }

  // ---- 書き出し

  function renderExport() {
    if (!status) return;
    const choices = make("div", "wallet-bk-choices");
    for (const [kind, name, label, available] of REVEAL_KINDS) {
      if (!available(status)) continue;
      const button = textButton(name, label);
      button.dataset.walletReveal = kind;
      button.onclick = () => void reveal(kind, label);
      choices.append(button);
    }
    for (const [kind, name, label, available] of FILE_KINDS) {
      if (!available(status)) continue;
      const button = textButton(name, label);
      button.dataset.walletExportFile = kind;
      button.onclick = () => renderExportFile(kind, name, label);
      choices.append(button);
    }
    openPanel(bar("download", "書き出す"), choices);
  }

  async function reveal(kind, label) {
    say("");
    let result;
    try { result = await invoke("wallet_export_reveal", { kind }); } catch (error) { say(errorText(error)); return; }
    const secret = typeof result?.secret === "string" ? result.secret : "";
    if (!secret) { invoke("wallet_export_hide").catch(() => {}); return; }
    const output = make("output", "wallet-bk-secret");
    output.setAttribute("translate", "no");
    output.dataset.i18nSkip = "true";
    output.dataset.walletSecret = kind;
    const words = kind === "seed" ? splitWords(secret) : null;
    if (words) {
      const list = make("ol", "wallet-bk-words");
      for (const word of words) list.append(make("li", "", word));
      output.append(list);
    } else {
      output.textContent = secret;
    }
    const warning = make("p", "wallet-bk-warning");
    warning.setAttribute("role", "alert");
    warning.append(icon("warn"), make("span", "", WARNING));
    const actions = make("div", "wallet-bk-actions");
    const copy = textButton("copy", "写す");
    copy.onclick = async () => { try { await invoke("wallet_export_copy"); say(""); copy.dataset.copied = "true"; } catch (error) { say(errorText(error)); } };
    actions.append(copy);
    if (result?.passphrase === true) actions.append(mark("lock", "パスフレーズあり", "wallet-bk-mark"));
    openPanel(bar(kind === "seed" ? "words" : "key", label), warning, output, actions);
    const blur = () => { hideSecret(); renderExport(); };
    const seconds = Number.isSafeInteger(result?.seconds) && result.seconds > 0 ? Math.min(result.seconds * 1000, SHOW_MS) : SHOW_MS;
    shown = { output, blur, timer: setTimer(() => { hideSecret(); renderExport(); }, seconds) };
    shown.timer?.unref?.();
    view?.addEventListener("blur", blur);
  }

  function renderExportFile(kind, name, label) {
    const password = secretField("input", { placeholder: "パスワード", autocomplete: "new-password" });
    const again = secretField("input", { placeholder: "もう一度", autocomplete: "new-password" });
    password.name = "walletExportPassword";
    again.name = "walletExportPasswordAgain";
    const save = textButton("download", "保存", "approve");
    save.onclick = async () => {
      const first = password.value, second = again.value;
      password.value = ""; again.value = "";
      if (first !== second) { say("合いません。"); return; }
      save.disabled = true;
      try {
        await invoke("wallet_export_file", { kind, password: first });
        say("保存しました。");
        await refresh();
        closePanel();
      } catch (error) { say(errorText(error)); }
      save.disabled = false;
    };
    openPanel(bar(name, label), password, again, save);
    password.focus();
  }

  // ---- 取り込み

  function renderImport(kind = "seed") {
    const tabs = make("div", "wallet-bk-choices");
    tabs.setAttribute("role", "radiogroup");
    for (const [key, name, label] of IMPORT_KINDS) {
      const tab = textButton(name, label, "wallet-bk-tab");
      tab.setAttribute("role", "radio");
      tab.setAttribute("aria-checked", String(key === kind));
      tab.dataset.walletImportKind = key;
      tab.onclick = () => renderImport(key);
      tabs.append(tab);
    }
    const form = make("div", "wallet-bk-form");
    const go = textButton(kind === "keystore" || kind === "backup" ? "file" : "done", kind === "keystore" || kind === "backup" ? "ファイルを選ぶ" : "確かめる", "approve");
    if (kind === "seed") {
      const area = secretField("textarea");
      area.rows = 3;
      area.name = "walletImportWords";
      const passphrase = secretField("input", { placeholder: "パスフレーズ（任意）" });
      passphrase.name = "walletImportPassphrase";
      form.append(area, passphrase);
      go.onclick = () => {
        const secret = area.value, pass = passphrase.value;
        area.value = ""; passphrase.value = "";
        void previewWith(go, "wallet_import_preview", { kind, secret, passphrase: pass || null });
      };
    } else if (kind === "evm_key") {
      const key = secretField("input");
      key.name = "walletImportKey";
      form.append(key);
      go.onclick = () => { const secret = key.value; key.value = ""; void previewWith(go, "wallet_import_preview", { kind, secret, passphrase: null }); };
    } else {
      const password = secretField("input", { placeholder: "パスワード", autocomplete: "current-password" });
      password.name = "walletImportPassword";
      form.append(password);
      go.onclick = () => { const value = password.value; password.value = ""; void previewWith(go, "wallet_import_file_preview", { kind, password: value }); };
    }
    form.append(go);
    openPanel(bar("upload", "取り込む"), tabs, form);
    form.querySelector("textarea, input")?.focus();
  }

  async function previewWith(button, command, args) {
    say("");
    button.disabled = true;
    try {
      const preview = await invoke(command, args);
      renderPreview(preview);
    } catch (error) { say(errorText(error)); button.disabled = false; }
  }

  function backedMark(part, current) {
    return current?.backedUp ? mark("done", `${part}: 控えあり`, "wallet-bk-mark wallet-bk-ok") : mark("warn", `${part}: 控えなし`, "wallet-bk-mark wallet-bk-warn");
  }

  function renderPreview(preview) {
    staged = Number.isSafeInteger(preview?.id) ? preview.id : null;
    if (staged === null) { say(errorText("wallet_file_invalid")); return; }
    const list = make("dl", "wallet-bk-addresses");
    for (const [key, label] of CHAINS) {
      const address = preview.addresses?.[key];
      if (typeof address !== "string") continue;
      const value = make("dd", "", address);
      value.setAttribute("translate", "no");
      if (preview.currentAddresses?.[key] === address) value.append(mark("done", "いまと同じ", "wallet-bk-mark wallet-bk-ok"));
      list.append(make("dt", "", label), value);
    }
    const replaces = preview.replaces ?? {};
    const current = preview.current ?? {};
    const parts = make("div", "wallet-bk-replace");
    let toggle = null;
    if (replaces.seed) parts.append(backedMark("語", current.seed));
    if (replaces.evm) {
      parts.append(backedMark("EVM", current.evm));
      if (preview.evmFromSeed) {
        const label = make("label", "wallet-bk-toggle");
        toggle = document.createElement("input");
        toggle.type = "checkbox";
        toggle.name = "walletImportReplaceEvm";
        label.append(toggle, make("span", "", "EVMも置き換える"));
        parts.append(label);
      }
    }
    const save = textButton("done", "保存", "approve");
    const update = () => {
      const { replace } = commitChoice(preview, toggle?.checked === true);
      save.replaceChildren(icon(replace ? "warn" : "done"), make("span", "", replace ? "置き換える" : "保存"));
    };
    if (toggle) toggle.onchange = update;
    update();
    save.onclick = async () => {
      const { replace, keepEvm } = commitChoice(preview, toggle?.checked === true);
      save.disabled = true;
      try {
        await invoke("wallet_import_commit", { id: staged, replace, keepEvm });
        staged = null;
        closePanel();
        say("保存しました。");
        await refresh();
        onImported();
      } catch (error) { say(errorText(error)); save.disabled = false; }
    };
    const cancel = iconButton("close", "やめる");
    cancel.onclick = () => { closePanel(); say(""); };
    const actions = make("div", "wallet-bk-actions");
    actions.append(save, cancel);
    openPanel(bar("upload", "取り込む"), list, ...(parts.childNodes.length ? [parts] : []), actions);
  }

  // ---- 状態

  function renderMarks() {
    marks.replaceChildren();
    if (!status) return;
    const missing = (status.evm?.exists && !status.evm.backedUp) || (status.seed?.exists && !status.seed.backedUp);
    if (missing) marks.append(mark("warn", "控えなし", "wallet-bk-mark wallet-bk-warn"));
    if (status.osAuth === false) marks.append(mark("lock", "Windows Hello が必要です。", "wallet-bk-mark wallet-bk-warn"));
    exportButton.disabled = !(status.evm?.exists || status.seed?.exists);
  }

  async function refresh() {
    try { status = await invoke("wallet_transfer_status"); } catch (error) { say(errorText(error)); return; }
    renderMarks();
  }

  exportButton.onclick = () => { if (panel.hidden || !panel.querySelector("[data-wallet-reveal], [data-wallet-export-file]")) renderExport(); else closePanel(); };
  importButton.onclick = () => { if (panel.hidden || !panel.querySelector("[data-wallet-import-kind]")) renderImport(); else closePanel(); };
  void refresh();
  return { element, refresh, hideSecret, close: closePanel };
}
