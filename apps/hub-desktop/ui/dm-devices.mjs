// 自分の端末の連携と留守番役の設定。状態と操作だけを持ち、DOM は持たない。
// 命令：dm_link_offer / dm_link_code（6桁。イベント "code" の後に読む） / dm_link_accept / dm_link_begin（{code:null,pending:true}） / dm_link_confirm / dm_link_deny / dm_devices / dm_device_remove / dm_mailbox_*。
// イベント：dm://link { what: card | request | code | grant | denied | linked | added | removed }。
import { codeOf, listenAll } from "./dm-msg-common.mjs";

export const CODE_PATTERN = /^\d{6}$/u;
export const HISTORY_CHOICES = ["none", "week", "month", "all"];
const OFFER_PREFIX = "hub.dm.link.v1";
const MAX_OFFER = 2048;
const STAGES = ["idle", "offer", "code", "begin", "confirm", "done", "denied"];

export function createDeviceLink({ invoke, listen = null, onChange = () => {} }) {
  if (typeof invoke !== "function") throw new Error("dm_link_invalid");
  let stage = "idle", offer = "", code = "", asMailbox = false, linked = false, devices = [], mailboxRole = "none", error = null, busy = false, destroyed = false, offs = [];
  const snapshot = () => ({ stage, offer, code, asMailbox, linked, devices: [...devices], mailboxRole, error, busy, mailbox: devices.find((d) => d.mailbox) ?? null, ownMailbox: mailboxRole === "mailbox" });
  const emit = () => { if (!destroyed) onChange(snapshot()); };
  const fail = (failure) => { error = codeOf(failure) || "dm_unknown"; };
  const go = (next) => { if (STAGES.includes(next)) stage = next; };

  async function load() {
    try {
      const [list, status] = await Promise.all([invoke("dm_devices"), invoke("dm_status").catch(() => null)]);
      linked = list?.linked === true;
      devices = (Array.isArray(list?.devices) ? list.devices : []).filter((d) => d && typeof d.deviceKey === "string");
      mailboxRole = status?.mailboxRole === "mailbox" ? "mailbox" : "none";
    } catch (failure) { fail(failure); }
    emit();
    return !error;
  }

  // 新しい端末側：申し出（文字列と QR）を作る。
  async function startOffer(mailbox = false) {
    if (busy) return false;
    busy = true; error = null; asMailbox = mailbox === true; emit();
    try {
      const result = await invoke(asMailbox ? "dm_mailbox_enable" : "dm_link_offer", asMailbox ? {} : { asMailbox: false });
      if (typeof result?.offer !== "string" || !result.offer.startsWith(OFFER_PREFIX)) throw new Error("link_format");
      offer = result.offer; code = ""; go("offer");
    } catch (failure) { fail(failure); }
    busy = false; emit();
    return stage === "offer";
  }
  // 6桁を取る。新しい端末側は stage "code"、メイン端末側（begin 待ち）は "confirm" に進む。
  async function showCode({ quiet = false } = {}) {
    const next = stage === "begin" ? "confirm" : "code";
    try { const result = await invoke("dm_link_code"); code = String(result?.code ?? ""); if (CODE_PATTERN.test(code)) go(next); else { code = ""; if (!quiet) error = "link_code"; } }
    catch (failure) { if (!quiet) fail(failure); }
    emit();
    return stage === next;
  }
  // 新しい端末側：メイン端末に出た6桁を打つ。
  async function accept(entered) {
    const text = String(entered ?? "").trim();
    if (!CODE_PATTERN.test(text)) { error = "link_code"; emit(); return false; }
    busy = true; error = null; emit();
    try { await invoke("dm_link_accept", { code: text }); go("done"); offer = ""; code = ""; await load(); }
    catch (failure) { fail(failure); }
    busy = false; emit();
    return stage === "done";
  }
  // メイン端末側：貼られた申し出を読む。見せる6桁が返る。
  async function begin(pasted) {
    const text = String(pasted ?? "").trim();
    if (!text.startsWith(OFFER_PREFIX) || text.length > MAX_OFFER) { error = "link_format"; emit(); return false; }
    busy = true; error = null; emit();
    try {
      // 6桁はすぐには出ない。相手が答えると イベント dm://link { what: "code" } が来て、そこで dm_link_code で読む。
      const result = await invoke("dm_link_begin", { offer: text });
      const early = String(result?.code ?? "");
      if (CODE_PATTERN.test(early)) { code = early; go("confirm"); }
      else if (result?.pending === true) { code = ""; go("begin"); }
      else throw new Error("link_code");
    }
    catch (failure) { fail(failure); }
    busy = false; emit();
    return stage === "confirm" || stage === "begin";
  }
  // メイン端末側：新しい端末に出た6桁を打って確かめる。
  async function confirm(entered, { history = "none", mailbox = false } = {}) {
    const text = String(entered ?? "").trim();
    if (!CODE_PATTERN.test(text)) { error = "link_code"; emit(); return false; }
    busy = true; error = null; emit();
    try {
      await invoke("dm_link_confirm", { code: text, history: HISTORY_CHOICES.includes(history) ? history : "none", asMailbox: mailbox === true });
      go("done"); code = "";
    } catch (failure) { fail(failure); }
    busy = false;
    await load();
    return stage === "done";
  }
  async function deny() {
    try { await invoke("dm_link_deny"); } catch (failure) { fail(failure); }
    cancel();
  }
  function cancel() { stage = "idle"; offer = ""; code = ""; asMailbox = false; busy = false; emit(); }
  async function removeDevice(deviceKey) {
    if (!devices.some((d) => d.deviceKey === deviceKey)) return false;
    try { await invoke("dm_device_remove", { deviceKey }); error = null; } catch (failure) { fail(failure); emit(); return false; }
    await load();
    return true;
  }
  // 留守番役：メイン端末ならすぐ外せる。新しく置くのは「この PC を留守番役にする」＝ startOffer(true)。
  async function disableMailbox() {
    try { await invoke("dm_mailbox_disable"); error = null; } catch (failure) { fail(failure); }
    await load();
  }

  async function onLink(payload) {
    const what = payload?.what;
    if (typeof what !== "string") return;
    // 要求が届いた時点では6桁がまだ無いことがある。静かに試し、本当の通知は "code" で受ける。
    if (what === "request" && stage === "offer") { await showCode({ quiet: true }); return; }
    if (what === "code" && (stage === "offer" || stage === "begin" || stage === "code")) { await showCode(); return; }
    if (what === "denied") { go("denied"); offer = ""; code = ""; emit(); await load(); return; }
    if (what === "linked") { go("done"); offer = ""; code = ""; await load(); return; }
    await load();
  }
  async function attach() { offs.push(...await listenAll(listen, [["dm://link", onLink]])); }
  function destroy() { for (const off of offs) { try { off(); } catch { /* */ } } offs = []; destroyed = true; }
  return { load, startOffer, showCode, accept, begin, confirm, deny, cancel, removeDevice, disableMailbox, attach, destroy, snapshot, onLink };
}
