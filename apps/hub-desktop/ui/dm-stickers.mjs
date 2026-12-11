// スタンプ：セットの取り込みと送る。状態と操作だけを持ち、DOM は持たない。
// 取り込みは「自分で作った／許諾がある」の欄が空なら命令を呼ばない（Rust 側も同じ決まりで断る）。LINE や Telegram の取り込みは作らない。
// 命令：dm_sticker_packs / dm_sticker_import { pack } / dm_sticker_delete { pack } / dm_sticker_send { peerKey, pack, sticker }。
import { codeOf } from "./dm-msg-common.mjs";

export const MAX_STICKERS_PER_PACK = 120;
export const MAX_LICENSE_TEXT = 200;
export const MAX_PACK_NAME = 40;
export const MAX_PACK_TEXT = 40 * 1024 * 1024;
export const STICKER_MIMES = ["image/png", "image/webp"];

// 取り込む前の確認。通れば { ok: true, pack }、通らなければ { ok: false, error }。署名の確認は Rust 側。
export function checkPackText(text) {
  const raw = String(text ?? "");
  if (!raw || raw.length > MAX_PACK_TEXT) return { ok: false, error: "pack_format" };
  let pack;
  try { pack = JSON.parse(raw); } catch { return { ok: false, error: "pack_format" }; }
  if (!pack || typeof pack !== "object" || typeof pack.id !== "string" || typeof pack.name !== "string" || !Array.isArray(pack.stickers)) return { ok: false, error: "pack_format" };
  if (!pack.name.trim() || pack.name.length > MAX_PACK_NAME) return { ok: false, error: "pack_format" };
  if (!pack.stickers.length || pack.stickers.length > MAX_STICKERS_PER_PACK) return { ok: false, error: "pack_format" };
  if (pack.stickers.some((s) => !s || !STICKER_MIMES.includes(s.mime))) return { ok: false, error: "pack_format" };
  const license = pack.license;
  if (!license || typeof license !== "object" || !["own", "licensed"].includes(license.kind)) return { ok: false, error: "license_required" };
  const holder = String(license.holder ?? "").trim();
  if (!holder || holder.length > MAX_LICENSE_TEXT) return { ok: false, error: "license_required" };
  if (license.kind === "licensed") {
    const scope = String(license.scope ?? "").trim();
    if (!scope || scope.length > MAX_LICENSE_TEXT) return { ok: false, error: "license_required" };
  }
  return { ok: true, pack: { id: pack.id, name: pack.name.trim(), license: { kind: license.kind, holder, scope: String(license.scope ?? "").trim() }, count: pack.stickers.length } };
}

export function createStickerDm({ invoke, onChange = () => {} }) {
  if (typeof invoke !== "function") throw new Error("dm_sticker_invalid");
  let packs = [], active = null, error = null, picker = false, destroyed = false;
  const snapshot = () => ({ packs: packs.map((p) => ({ ...p })), active: active ?? packs[0]?.id ?? null, error, picker });
  const emit = () => { if (!destroyed) onChange(snapshot()); };
  const fail = (failure) => { error = codeOf(failure) || "dm_unknown"; };

  async function load() {
    try {
      const list = await invoke("dm_sticker_packs");
      packs = (Array.isArray(list) ? list : []).filter((p) => p && typeof p.id === "string" && Array.isArray(p.stickers));
      if (active && !packs.some((p) => p.id === active)) active = null;
    } catch (failure) { fail(failure); }
    emit();
    return !error;
  }
  async function importPack(text) {
    const checked = checkPackText(text);
    if (!checked.ok) { error = checked.error; emit(); return false; }
    try { await invoke("dm_sticker_import", { pack: String(text) }); error = null; }
    catch (failure) { fail(failure); emit(); return false; }
    await load();
    active = checked.pack.id; emit();
    return true;
  }
  async function remove(packId) {
    if (!packs.some((p) => p.id === packId)) return false;
    try { await invoke("dm_sticker_delete", { pack: packId }); } catch (failure) { fail(failure); emit(); return false; }
    await load();
    return true;
  }
  async function send(peerKey, pack, sticker) {
    const found = packs.find((p) => p.id === pack);
    if (typeof peerKey !== "string" || !found || !found.stickers.some((s) => s.id === sticker)) return false;
    try { await invoke("dm_sticker_send", { peerKey, pack, sticker }); error = null; picker = false; }
    catch (failure) { fail(failure); emit(); return false; }
    emit();
    return true;
  }
  const choose = (packId) => { if (packs.some((p) => p.id === packId)) { active = packId; emit(); } };
  const togglePicker = (open = !picker) => { picker = open === true; emit(); };
  const destroy = () => { destroyed = true; };
  return { load, importPack, remove, send, choose, togglePicker, snapshot, destroy };
}
