// 端末どうしのグループとチャンネル。状態と操作だけを持ち、DOM は持たない。
// 命令：dm_group_* / dm_channel_*。イベント：dm://group-message・dm://group-changed・dm://group-left（docs/hub-desktop-messaging/TELEGRAM_CLASS.md）。
import { codeOf, listenAll, SAFE_ID } from "./dm-msg-common.mjs";

export const GROUP_MAX_BODY = 4000;
export const GROUP_NAME_MAX = 40;
const newer = (a, b) => Number(b.lastAt ?? 0) - Number(a.lastAt ?? 0);
const validRow = (row) => row && typeof row.gref === "string" && SAFE_ID.test(row.gref);

export function createGroupDm({ invoke, listen = null, contacts = () => [], pickFile = null, onChange = () => {} }) {
  if (typeof invoke !== "function") throw new Error("dm_group_invalid");
  let groups = [], active = null, members = [], thread = [], error = null, loading = false, seq = 0, destroyed = false, offs = [];

  const current = () => groups.find((row) => row.gref === active) ?? null;
  const snapshot = () => ({
    groups: [...groups], active, members: [...members], thread: [...thread], error, loading,
    group: current(),
    // 配信チャンネルに書けるのは持ち主だけ。ほかのメンバーには書き込み欄を出さない。
    canPost: Boolean(current()) && (current().kind !== "channel" || current().owner === true) && !current()?.leaving,
    canManage: Boolean(current()?.admin) && !current()?.leaving,
    unread: groups.reduce((sum, row) => sum + (Number(row.unread) || 0), 0),
  });
  const emit = () => { if (!destroyed) onChange(snapshot()); };
  const fail = (failure) => { error = codeOf(failure) || "dm_unknown"; };

  async function load() {
    loading = true; error = null; emit();
    try {
      const list = await invoke("dm_group_list");
      groups = (Array.isArray(list) ? list : []).filter(validRow).sort(newer);
      if (active && !groups.some((row) => row.gref === active)) { active = null; members = []; thread = []; }
    } catch (failure) { fail(failure); }
    loading = false; emit();
    return !error;
  }
  async function loadThread(gref) {
    const ticket = ++seq;
    try {
      const [list, people] = await Promise.all([invoke("dm_group_thread", { gref, limit: 200 }), invoke("dm_group_members", { gref })]);
      if (ticket !== seq || active !== gref) return false;
      thread = (Array.isArray(list) ? list : []).slice().sort((a, b) => Number(a.ts) - Number(b.ts) || String(a.id).localeCompare(String(b.id)));
      members = Array.isArray(people) ? people : [];
    } catch (failure) { if (ticket === seq) { fail(failure); thread = []; members = []; } }
    emit();
    return true;
  }
  const clearUnread = (gref) => { for (const row of groups) if (row.gref === gref) row.unread = 0; };
  async function markRead(gref) {
    const row = groups.find((item) => item.gref === gref);
    if (!row || !(Number(row.unread) > 0)) return;
    try { await invoke("dm_group_mark_read", { gref }); clearUnread(gref); emit(); } catch { /* 次の取得で直る */ }
  }
  async function select(gref) {
    if (!groups.some((row) => row.gref === gref)) return false;
    active = gref; thread = []; members = []; error = null; emit();
    await loadThread(gref);
    await markRead(gref);
    return true;
  }
  function close() { active = null; thread = []; members = []; seq++; emit(); }

  // 作る。名前は 1〜40 文字。チャンネルは持ち主だけが書く。
  async function create(kind, name) {
    const text = String(name ?? "").trim();
    if (!["group", "channel"].includes(kind) || !text || text.length > GROUP_NAME_MAX || /[\u0000-\u001f\u007f]/u.test(text)) { error = "bad_name"; emit(); return null; }
    let result = null;
    try {
      result = kind === "channel" ? await invoke("dm_channel_create", { name: text }) : await invoke("dm_group_create", { kind: "group", name: text });
    } catch (failure) { fail(failure); emit(); return null; }
    await load();
    if (typeof result?.gref === "string") await select(result.gref);
    return result?.gref ?? null;
  }
  async function send(body) {
    const text = String(body ?? "").trim();
    const row = current();
    if (!row || !text || text.length > GROUP_MAX_BODY || !snapshot().canPost) return false;
    const gref = row.gref, local = { id: `local-${++seq}`, mine: true, person: "", ts: Date.now(), body: text, pending: true };
    thread = [...thread, local]; emit();
    try {
      await invoke(row.kind === "channel" ? "dm_channel_post" : "dm_group_send", { gref, text });
    } catch (failure) {
      thread = thread.map((item) => (item.id === local.id ? { ...item, pending: false, failed: true } : item));
      fail(failure); emit();
      return false;
    }
    if (active === gref) await loadThread(gref);
    void load();
    return true;
  }
  // ファイル：選ぶ窓は Rust 側（pickFile）。選ばなければ何も送らない。チャンネルは持ち主だけ（canPost）。
  async function sendFile() {
    const row = current();
    if (!row || !snapshot().canPost || typeof pickFile !== "function") return false;
    const gref = row.gref;
    let path = null;
    try { path = await pickFile(); } catch (failure) { fail(failure); emit(); return false; }
    if (typeof path !== "string" || !path) return false;
    try { await invoke("dm_group_file_send", { gref, path }); error = null; } catch (failure) { fail(failure); emit(); return false; }
    emit();
    return true;
  }
  async function sendSticker(pack, sticker) {
    const row = current();
    if (!row || !snapshot().canPost || typeof pack !== "string" || typeof sticker !== "string") return false;
    try { await invoke("dm_group_sticker_send", { gref: row.gref, pack, sticker }); error = null; } catch (failure) { fail(failure); emit(); return false; }
    emit();
    return true;
  }
  async function act(command, args, after) {
    try { await invoke(command, args); error = null; } catch (failure) { fail(failure); emit(); return false; }
    await load();
    if (after) await after();
    return true;
  }
  // 招待できるのは承諾済みの相手（1:1 の会話）だけ。すでに入っている人は除く。
  function invitable() {
    const inside = new Set(members.map((member) => member.person));
    return (contacts() ?? []).filter((row) => row && typeof row.peerKey === "string" && (row.state === "ok" || row.state === undefined) && !inside.has(row.peerKey));
  }
  const invite = (peerKey) => (active && snapshot().canManage && invitable().some((row) => row.peerKey === peerKey) ? act("dm_group_invite", { gref: active, peerKey }, () => loadThread(active)) : Promise.resolve(false));
  const remove = (peerKey) => (active && snapshot().canManage && members.some((member) => member.person === peerKey && !member.me) ? act("dm_group_remove", { gref: active, peerKey }, () => loadThread(active)) : Promise.resolve(false));
  async function leave() {
    if (!active) return false;
    const gref = active;
    const ok = await act("dm_group_leave", { gref });
    if (ok && active === gref) { active = null; thread = []; members = []; emit(); }
    return ok;
  }
  // この端末の写しを消す（ほかの人には知らせない）。
  async function forget(gref = active) {
    if (!gref) return false;
    const ok = await act("dm_group_forget", { gref });
    if (ok && active === gref) { active = null; thread = []; members = []; emit(); }
    return ok;
  }

  // イベント
  async function onMessage(payload) {
    const gref = payload?.gref;
    if (typeof gref !== "string") return;
    await load();
    if (active === gref) { await loadThread(gref); await markRead(gref); }
  }
  async function onChanged(payload) {
    const gref = payload?.gref;
    if (typeof gref !== "string") return;
    await load();
    if (active === gref) await loadThread(gref);
  }
  function onLeft(payload) {
    const gref = payload?.gref;
    if (typeof gref !== "string") return Promise.resolve();
    groups = groups.filter((row) => row.gref !== gref);
    if (active === gref) { active = null; thread = []; members = []; seq++; }
    emit();
    return load();
  }
  async function attach() {
    offs.push(...await listenAll(listen, [["dm://group-message", onMessage], ["dm://group-changed", onChanged], ["dm://group-left", onLeft]]));
  }
  function reset() { groups = []; active = null; members = []; thread = []; error = null; seq++; emit(); }
  function destroy() { for (const off of offs) { try { off(); } catch { /* */ } } offs = []; destroyed = true; }

  return { load, select, close, create, send, sendFile, sendSticker, invite, remove, leave, forget, invitable, attach, reset, destroy, snapshot, onMessage, onChanged, onLeft };
}
