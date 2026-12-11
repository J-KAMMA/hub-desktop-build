// 端末どうしのファイル。送る・受け取る・保存する。状態と操作だけを持ち、DOM は持たない。
// 命令：dm_file_send / dm_file_received / dm_file_save / dm_file_discard。イベント：dm://file { peerKey, transfer, state }。
// 受け取ったファイルは、本人が保存先を選ぶまで何も書かれない。開くと危ない型は記号で知らせ、保存は2回の操作にする。
import { codeOf, listenAll } from "./dm-msg-common.mjs";

// src-tauri/src/dm_files.rs の DANGEROUS_EXTENSIONS と同じ。画面の警告だけに使い、判断の本体は Rust 側。
export const RISKY_EXTENSIONS = new Set([
  "exe", "com", "scr", "pif", "msi", "msp", "mst", "dll", "sys", "cpl", "msc", "gadget", "application", "appx", "msix", "appinstaller", "apk", "app", "dmg", "pkg", "deb", "rpm", "jar", "bin", "run",
  "bat", "cmd", "ps1", "psm1", "psd1", "vbs", "vbe", "js", "jse", "mjs", "wsf", "wsh", "ws", "hta", "reg", "inf", "lnk", "url", "scf", "chm", "sh", "py", "pyw", "rb", "pl", "php",
  "docm", "dotm", "xlsm", "xltm", "xlam", "pptm", "potm", "ppam", "ppsm", "sldm", "xll", "wll", "one", "iqy", "slk",
  "zip", "rar", "7z", "gz", "tgz", "bz2", "xz", "tar", "cab", "z", "lzh", "ace", "iso", "img", "vhd", "vhdx", "wim",
]);
// 表示名から、向きを変える制御文字（拡張子を隠すのに使われる）を除く。
export const cleanName = (name) => String(name ?? "").replace(/[\u0000-\u001f\u007f‎‏‪-‮⁦-⁩]/gu, "").slice(0, 200);
export function isRiskyName(name) {
  const lower = String(name ?? "").toLowerCase();
  return lower.split(".").slice(1).some((part) => RISKY_EXTENSIONS.has(part.trim())) || cleanName(name) !== String(name ?? "");
}
export function sizeLabel(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n < 0) return "";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(n < 10240 ? 1 : 0)} KB`;
  if (n < 1024 ** 3) return `${(n / 1024 / 1024).toFixed(n < 10 * 1024 * 1024 ? 1 : 0)} MB`;
  return `${(n / 1024 ** 3).toFixed(1)} GB`;
}

export function createFileDm({ invoke, listen = null, pickFile = null, pickSave = null, onChange = () => {} }) {
  if (typeof invoke !== "function") throw new Error("dm_file_invalid");
  let received = [], sending = [], armed = new Set(), error = null, destroyed = false, offs = [];
  const snapshot = () => ({ received: received.map((r) => ({ ...r, risky: isRiskyName(r.name), armed: armed.has(r.transfer) })), sending: sending.map((s) => ({ ...s })), error });
  const emit = () => { if (!destroyed) onChange(snapshot()); };
  const fail = (failure) => { error = codeOf(failure) || "dm_unknown"; };

  async function load() {
    try {
      const result = await invoke("dm_file_received");
      received = (Array.isArray(result?.files) ? result.files : []).filter((f) => f && typeof f.transfer === "string").map((f) => ({ transfer: f.transfer, peerKey: String(f.peerKey ?? ""), name: cleanName(f.name), size: Number(f.size) || 0 }));
      armed = new Set([...armed].filter((id) => received.some((r) => r.transfer === id)));
    } catch (failure) { fail(failure); }
    emit();
    return !error;
  }
  // 送る：ファイルを選ぶ窓は Rust 側（pickFile）。選ばなかったら何も送らない。
  async function send(peerKey) {
    if (typeof peerKey !== "string" || typeof pickFile !== "function") return false;
    let path = null;
    try { path = await pickFile(); } catch (failure) { fail(failure); emit(); return false; }
    if (typeof path !== "string" || !path) return false;
    try {
      const result = await invoke("dm_file_send", { peerKey, path });
      const name = cleanName(path.split(/[\\/]/u).pop());
      sending = [{ transfer: String(result?.transfer ?? ""), peerKey, name, state: "sending" }, ...sending].slice(0, 20);
      error = null;
    } catch (failure) { fail(failure); emit(); return false; }
    emit();
    return true;
  }
  // 保存：危ない型は 1 回目で「待ち」にし、2 回目で保存先を選ぶ。保存先を選ばなければ何も書かない。上書きはしない。
  async function save(transfer) {
    const item = received.find((r) => r.transfer === transfer);
    if (!item || typeof pickSave !== "function") return "none";
    if (isRiskyName(item.name) && !armed.has(transfer)) { armed.add(transfer); emit(); return "armed"; }
    let dest = null;
    try { dest = await pickSave(item.name); } catch (failure) { fail(failure); emit(); return "failed"; }
    if (typeof dest !== "string" || !dest) return "cancelled";
    try { await invoke("dm_file_save", { transfer, dest, overwrite: false }); armed.delete(transfer); error = null; }
    catch (failure) { fail(failure); emit(); return "failed"; }
    await load();
    return "saved";
  }
  async function discard(transfer) {
    if (!received.some((r) => r.transfer === transfer)) return false;
    try { await invoke("dm_file_discard", { transfer }); } catch (failure) { fail(failure); }
    armed.delete(transfer);
    await load();
    return true;
  }
  async function onFile(payload) {
    const state = payload?.state;
    if (typeof state !== "string") return;
    if (state === "ready") { await load(); return; }
    if (state === "sent" || state === "send_failed") {
      sending = sending.map((s) => (s.transfer === payload.transfer ? { ...s, state: state === "sent" ? "sent" : "failed" } : s));
      emit();
    }
  }
  async function attach() { offs.push(...await listenAll(listen, [["dm://file", onFile]])); }
  function destroy() { for (const off of offs) { try { off(); } catch { /* */ } } offs = []; destroyed = true; }
  return { load, send, save, discard, attach, destroy, snapshot, onFile };
}
