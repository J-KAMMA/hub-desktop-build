// The work-engine choice (2026-11-20, docs/t3code-merge/CODEX-APP-SERVER.md; Claude Code added 2026-12-05).
// A new run is Hub's standard engine unless the backend (`pi_work_codex_engine`, `pi_work_claude_engine`)
// reports that the engine can run here. Both ask before every command and file change; there is no
// "allow everything" choice.

export const CODEX_NOTE = "コマンドの実行とファイルの変更は、1件ずつ確認します。作業フォルダの中だけで動きます。";
export const CLAUDE_NOTE = "コマンドの実行とファイルの変更は、1件ずつ確認します。";

const REASON_TEXT = {
  codex_version_too_old: "Codex の版が古いため使えません。更新してください。",
  codex_version_unreadable: "Codex の版を読み取れないため使えません。",
  codex_not_runnable: "Codex を起動できません。",
  codex_app_server_missing: "この Codex には app-server がありません。更新してください。",
  codex_windows_sandbox_unconfigured: "Codex の Windows サンドボックスが未設定のため使えません。"
};

const CLAUDE_REASON_TEXT = {
  claude_not_logged_in: "Claude Code にログインしていないため使えません。",
  claude_login_unknown: "Claude Code のログイン状態を確認できないため使えません。",
  claude_version_unreadable: "Claude Code の版を読み取れないため使えません。",
  claude_not_runnable: "Claude Code を起動できません。"
};

function choiceFrom(row, id, notInstalled, texts) {
  if (!row || row.id !== id || typeof row.available !== "boolean") return null;
  const reason = typeof row.reason === "string" ? row.reason : "";
  const version = typeof row.version === "string" && /^\d+\.\d+\.\d+$/.test(row.version) ? row.version : "";
  if (row.available) return { available: true, hidden: false, version, detail: "" };
  const detail = texts[reason] ?? (typeof row.detail === "string" ? row.detail.slice(0, 160) : "");
  return { available: false, hidden: reason === notInstalled || !detail, version: "", detail };
}

/// The backend row -> what the picker needs, or null for anything that is not a Codex row.
/// A Codex that is not installed is not offered at all (`hidden`).
export function codexChoice(row) {
  return choiceFrom(row, "codex", "codex_not_installed", REASON_TEXT);
}

/// The same for Claude Code. Not installed: hidden. Installed but unusable (not signed in, ...): shown disabled with the reason.
export function claudeChoice(row) {
  return choiceFrom(row, "claude", "claude_not_installed", CLAUDE_REASON_TEXT);
}

/// The one line under the picker for the engine that is selected.
export function engineNote(value, codex, claude) {
  if (value === "claude" && claude?.available) return CLAUDE_NOTE;
  if (value === "codex" && codex?.available) return CODEX_NOTE;
  if (codex?.available) return CODEX_NOTE;
  if (claude?.available) return CLAUDE_NOTE;
  return [codex, claude].find((choice) => choice && !choice.hidden)?.detail ?? "";
}

/// Fills the picker. The block stays hidden unless Codex or Claude Code is installed; an unusable one
/// is shown disabled with the reason, never selectable.
export function renderEnginePicker({ wrap, select, note }, codex, claude = null) {
  const doc = select.ownerDocument;
  const standard = doc.createElement("option");
  standard.value = ""; standard.textContent = "標準";
  const options = [standard];
  const add = (choice, value, label) => {
    if (!choice || choice.hidden) return;
    const option = doc.createElement("option");
    option.value = value;
    option.textContent = choice.version ? `${label} ${choice.version}` : label;
    option.disabled = !choice.available;
    options.push(option);
  };
  add(codex, "codex", "Codex");
  add(claude, "claude", "Claude Code");
  select.replaceChildren(...options);
  select.value = "";
  const shown = options.length > 1;
  if (wrap) wrap.hidden = !shown;
  if (note) {
    const update = () => { note.textContent = engineNote(select.value, codex, claude); };
    update();
    note.hidden = !shown;
    select.onchange = update;
  }
}
