// 端末どうしの DM（Tor の onion）。状態と操作だけを持ち、DOM は持たない。
// 命令とイベントは docs/hub-dm-p2p/DESIGN.md §7。サーバー経由の会話 API は呼ばない。
const MAX_BODY = 4000;
const KNOWN_OPEN_ERRORS = ["no_card", "not_allowed", "tor_unavailable"];
export const DM_VISIBILITIES = ["mutuals", "followers", "everyone"];

const codeOf = (error) => {
  if (typeof error === "string") return error;
  if (error && typeof error === "object") return String(error.error ?? error.code ?? error.message ?? "");
  return "";
};
const openError = (value) => {
  const code = codeOf(value);
  return KNOWN_OPEN_ERRORS.find((known) => code.includes(known)) ?? "failed";
};
const rows = (value) => (Array.isArray(value) ? value.filter((row) => row && typeof row.peerKey === "string") : []);
const newer = (a, b) => String(b.lastAt ?? "").localeCompare(String(a.lastAt ?? ""));

export function createNativeDm({ invoke, listen = null, onChange = () => {}, now = () => new Date().toISOString() }) {
  if (typeof invoke !== "function") throw new Error("dm_native_invalid");
  let conversations = [], requests = [], blocked = [], thread = [], calls = [], active = null, status = null;
  const keyChanged = new Set();
  let error = null, loading = false, seq = 0, destroyed = false, unlisten = [];

  const snapshot = () => ({
    conversations: [...conversations], requests: [...requests], blocked: [...blocked], thread: [...thread], calls: [...calls], active,
    status, keyChanged: new Set(keyChanged), error, loading,
    unread: [...conversations, ...requests].reduce((sum, row) => sum + (Number(row.unread) || 0), 0),
  });
  const emit = () => { if (!destroyed) onChange(snapshot()); };

  async function loadStatus() {
    try { status = await invoke("dm_status"); } catch { status = null; }
    emit();
    return status;
  }
  async function load() {
    loading = true; error = null; emit();
    try {
      const all = rows(await invoke("dm_conversations"));
      conversations = all.filter((row) => row.state === "ok" || row.state === undefined).sort(newer);
      requests = all.filter((row) => row.state === "request").sort(newer);
      blocked = all.filter((row) => row.state === "blocked");
      if (active && ![...conversations, ...requests].some((row) => row.peerKey === active)) { active = null; thread = []; calls = []; }
    } catch (failure) { error = codeOf(failure) || "dm_unknown"; }
    loading = false; emit();
    return !error;
  }
  async function loadThread(peerKey) {
    const ticket = ++seq;
    try {
      const list = await invoke("dm_thread", { peerKey, limit: 200 });
      if (ticket !== seq || active !== peerKey) return false;
      thread = (Array.isArray(list) ? list : []).slice().sort((a, b) => Number(a.ts) - Number(b.ts) || String(a.id).localeCompare(String(b.id)));
    } catch (failure) { if (ticket === seq) { error = codeOf(failure) || "dm_unknown"; thread = []; } }
    await loadCalls(peerKey, ticket);
    emit();
    return true;
  }
  // 通話の履歴（端末の中の一行ずつ）。読めなくても会話は出す。
  async function loadCalls(peerKey, ticket = seq) {
    try {
      const list = await invoke("dm_call_history", { peerKey });
      if (ticket === seq && active === peerKey) calls = (Array.isArray(list) ? list : []).filter((row) => row && typeof row.id === "string");
    } catch { if (ticket === seq && active === peerKey) calls = []; }
  }
  async function refreshCalls(peerKey) {
    if (active !== peerKey) return;
    await loadCalls(peerKey);
    emit();
  }
  const clearUnread = (peerKey) => {
    for (const row of [...conversations, ...requests]) if (row.peerKey === peerKey) row.unread = 0;
  };
  async function select(peerKey) {
    const row = [...conversations, ...requests].find((item) => item.peerKey === peerKey);
    if (!row) return false;
    active = peerKey; thread = []; calls = []; error = null; emit();
    await loadThread(peerKey);
    // リクエストは受け入れるまで既読にしない（相手に既読を返さない）。
    if (row.state !== "request" && Number(row.unread) > 0) {
      try { await invoke("dm_mark_read", { peerKey }); clearUnread(peerKey); emit(); } catch { /* 次の取得で直る */ }
    }
    return true;
  }
  function close() { active = null; thread = []; calls = []; seq++; emit(); }

  async function send(body) {
    const text = String(body ?? "").trim();
    if (!active || !text || text.length > MAX_BODY) return false;
    const peerKey = active, local = { id: `local-${++seq}`, mine: true, body: text, ts: Date.parse(now()) || Date.now(), status: "pending" };
    thread = [...thread, local]; emit();
    try {
      const result = await invoke("dm_send", { peerKey, body: text });
      const index = thread.findIndex((item) => item.id === local.id);
      if (index >= 0 && result?.id) {
        // 状態イベントが先に着いていたら、そちらの（進んだ）状態を戻さない。
        const early = thread.find((item) => item.id === result.id);
        if (early) thread = thread.filter((item) => item.id !== local.id);
        else thread[index] = { ...local, id: result.id, status: result.status ?? "pending" };
      }
    } catch (failure) {
      const index = thread.findIndex((item) => item.id === local.id);
      if (index >= 0) thread[index] = { ...local, status: "failed" };
      error = codeOf(failure) || "dm_unknown";
    }
    emit();
    void load();
    return true;
  }

  async function accept(peerKey) {
    try { await invoke("dm_accept", { peerKey }); } catch (failure) { error = codeOf(failure) || "dm_unknown"; }
    await load();
    if (active === peerKey) await select(peerKey);
  }
  async function block(peerKey) {
    try { await invoke("dm_block", { peerKey }); } catch (failure) { error = codeOf(failure) || "dm_unknown"; }
    if (active === peerKey) { active = null; thread = []; calls = []; }
    await load();
  }

  // プロフィールから始める。カードを Hub から取り、鍵を固定するのは Rust 側。
  async function openWith(profileId) {
    let result;
    try { result = await invoke("dm_open", { profileId }); } catch (failure) { return { ok: false, error: openError(failure) }; }
    if (result?.error) return { ok: false, error: openError(result.error) };
    if (typeof result?.peerKey !== "string") return { ok: false, error: "failed" };
    await load();
    if (![...conversations, ...requests].some((row) => row.peerKey === result.peerKey)) {
      conversations = [{ peerKey: result.peerKey, profileId, lastText: "", lastAt: now(), unread: 0, state: "ok" }, ...conversations];
    }
    await select(result.peerKey);
    return { ok: true, peerKey: result.peerKey };
  }

  // 設定
  async function enable(visibility = "mutuals") {
    try { await invoke("dm_enable", { visibility }); } catch (failure) { error = codeOf(failure) || "dm_unknown"; }
    return loadStatus();
  }
  async function disable() {
    try { await invoke("dm_disable"); } catch (failure) { error = codeOf(failure) || "dm_unknown"; }
    return loadStatus();
  }
  async function setVisibility(visibility) {
    if (!DM_VISIBILITIES.includes(visibility)) return null;
    try { await invoke("dm_set_visibility", { visibility }); } catch (failure) { error = codeOf(failure) || "dm_unknown"; }
    return loadStatus();
  }

  // イベント
  function onMessage(payload) {
    const peerKey = payload?.peerKey;
    if (typeof peerKey !== "string") return Promise.resolve();
    const reading = active === peerKey;
    return load().then(async () => {
      if (!reading || active !== peerKey) return;
      await loadThread(peerKey);
      const row = conversations.find((item) => item.peerKey === peerKey);
      if (row && Number(row.unread) > 0) { try { await invoke("dm_mark_read", { peerKey }); clearUnread(peerKey); emit(); } catch { /* */ } }
    });
  }
  function onStatus(payload) {
    if (!payload || typeof payload.id !== "string") return;
    const index = thread.findIndex((item) => item.id === payload.id);
    if (index < 0 || !["pending", "sent", "read", "failed"].includes(payload.status)) return;
    thread[index] = { ...thread[index], status: payload.status };
    emit();
  }
  function onKeyChanged(payload) {
    if (typeof payload?.peerKey !== "string") return;
    keyChanged.add(payload.peerKey); emit();
  }
  async function attach() {
    if (typeof listen !== "function") return;
    for (const [name, handler] of [["dm://message", onMessage], ["dm://status", onStatus], ["dm://key-changed", onKeyChanged]]) {
      const off = await listen(name, handler);
      if (typeof off === "function") unlisten.push(off);
    }
  }
  function reset() { conversations = []; requests = []; blocked = []; thread = []; calls = []; active = null; status = null; keyChanged.clear(); error = null; seq++; emit(); }
  function destroy() { for (const off of unlisten) { try { off(); } catch { /* */ } } unlisten = []; destroyed = true; }

  return { load, loadStatus, select, close, send, accept, block, openWith, enable, disable, setVisibility, attach, reset, destroy, snapshot, refreshCalls,
    onMessage, onStatus, onKeyChanged, MAX_BODY };
}
