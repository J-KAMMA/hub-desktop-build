// 中継の設定（この端末がグループの仲間のために暗号文を預かる量と日数）。状態と操作だけを持ち、描画は renderRelay。
// 命令：dm_relay_get -> { quotaBytes, ttlMs, usedBytes } / dm_relay_set { quotaBytes, ttlMs }。0 は「預からない」（既定）。
import { codeOf, el, svg } from "./dm-msg-common.mjs";

const MB = 1024 * 1024;
export const RELAY_QUOTAS = Object.freeze([0, 50 * MB, 200 * MB, 1024 * MB]);
const DAY = 24 * 60 * 60 * 1000;
export const RELAY_TTLS = Object.freeze([DAY, 7 * DAY, 30 * DAY]);
const QUOTA_LABEL = { 0: "オフ", [50 * MB]: "50 MB", [200 * MB]: "200 MB", [1024 * MB]: "1 GB" };
const TTL_LABEL = { [DAY]: "1日", [7 * DAY]: "7日", [30 * DAY]: "30日" };

const nearest = (list, value) => list.reduce((best, item) => (Math.abs(item - value) < Math.abs(best - value) ? item : best), list[0]);

export function createRelay({ invoke, onChange = () => {} }) {
  if (typeof invoke !== "function") throw new Error("dm_relay_invalid");
  let quotaBytes = 0, ttlMs = 7 * DAY, usedBytes = 0, error = null, destroyed = false;
  const snapshot = () => ({ quotaBytes, ttlMs, usedBytes, error });
  const emit = () => { if (!destroyed) onChange(snapshot()); };
  const apply = (result) => {
    quotaBytes = Math.max(0, Number(result?.quotaBytes) || 0);
    ttlMs = Number(result?.ttlMs) || ttlMs;
    if (result && "usedBytes" in result) usedBytes = Math.max(0, Number(result.usedBytes) || 0);
  };
  async function load() {
    try { apply(await invoke("dm_relay_get")); error = null; } catch (failure) { error = codeOf(failure) || "dm_unknown"; }
    emit();
    return !error;
  }
  async function set(nextQuota, nextTtl = ttlMs) {
    if (!Number.isFinite(nextQuota) || nextQuota < 0 || !Number.isFinite(nextTtl) || nextTtl <= 0) return false;
    try { apply(await invoke("dm_relay_set", { quotaBytes: Math.round(nextQuota), ttlMs: Math.round(nextTtl) })); error = null; }
    catch (failure) { error = codeOf(failure) || "dm_unknown"; emit(); return false; }
    if (quotaBytes === 0) usedBytes = 0;
    emit();
    return true;
  }
  return { load, set, snapshot, destroy: () => { destroyed = true; } };
}

export function renderRelay(document, snap, { onQuota, onTtl }) {
  const box = el(document, "div", "dm-relay");
  box.dataset.dmRelay = "";
  const quota = el(document, "div", "dm-relay-row"); quota.dataset.relay = "quota";
  quota.setAttribute("role", "radiogroup"); quota.setAttribute("aria-label", "預かる量");
  quota.append(svg(document, "inbox"));
  const q = nearest(RELAY_QUOTAS, snap.quotaBytes);
  for (const value of RELAY_QUOTAS) {
    const label = el(document, "label", "dm-history-item");
    const radio = el(document, "input"); radio.type = "radio"; radio.name = "dm-relay-quota"; radio.value = String(value); radio.checked = q === value;
    radio.onchange = () => onQuota(value);
    label.append(radio, el(document, "span", "", QUOTA_LABEL[value]));
    quota.append(label);
  }
  box.append(quota);
  if (snap.quotaBytes > 0) {
    const ttl = el(document, "div", "dm-relay-row"); ttl.dataset.relay = "ttl";
    ttl.setAttribute("role", "radiogroup"); ttl.setAttribute("aria-label", "預かる日数");
    ttl.append(svg(document, "clock"));
    const t = nearest(RELAY_TTLS, snap.ttlMs);
    for (const value of RELAY_TTLS) {
      const label = el(document, "label", "dm-history-item");
      const radio = el(document, "input"); radio.type = "radio"; radio.name = "dm-relay-ttl"; radio.value = String(value); radio.checked = t === value;
      radio.onchange = () => onTtl(value);
      label.append(radio, el(document, "span", "", TTL_LABEL[value]));
      ttl.append(label);
    }
    box.append(ttl);
    const used = el(document, "progress", "dm-relay-used"); used.max = snap.quotaBytes; used.value = Math.min(snap.usedBytes, snap.quotaBytes); used.setAttribute("aria-label", "使用量");
    box.append(used);
  }
  if (snap.error) { const note = el(document, "span", "dm-notice"); note.dataset.dmError = snap.error; note.setAttribute("role", "status"); note.append(svg(document, "alert")); box.append(note); }
  return box;
}
