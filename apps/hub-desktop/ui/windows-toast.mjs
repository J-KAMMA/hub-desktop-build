// Windows toast を出すかどうかの判断（2026-12-05）。出す中身は Rust（windows_toast.rs）が作る：
// ここから渡すのは種類と件数だけで、名前・本文・idは持ち込まない。
// 件数が「増えた」ときだけ、窓が前面にないとき、種類ごとに30秒に1回まで。
// 起動時とアカウント切替の最初の値は基準で、通知しない。Focus Assist / 通知オフは Windows に任せる。

export const TOAST_STORAGE_KEY = "hub.desktop.windowsToast";
export const TOAST_MERGE_MS = 30_000;
export const TOAST_POLL_MS = 60_000;
export const TOAST_KINDS = Object.freeze(["notifications", "messages"]);

export function readToastEnabled(storage) {
  try { return storage?.getItem(TOAST_STORAGE_KEY) !== "0"; } catch { return true; }
}
export function writeToastEnabled(storage, enabled) {
  try { storage?.setItem(TOAST_STORAGE_KEY, enabled ? "1" : "0"); } catch { /* 保存できなくても、この回の設定は画面が持つ */ }
}

function cleanCount(value) {
  return Number.isFinite(value) && value >= 0 ? Math.floor(value) : null;
}

export function createToastGate({ now = Date.now, isEnabled = () => true, isWindowActive = () => true, show }) {
  const state = Object.fromEntries(TOAST_KINDS.map((kind) => [kind, { last: null, shownAt: -Infinity }]));
  return {
    // 戻り値：toast を渡したか。
    observe(kind, rawCount) {
      const entry = state[kind];
      const count = cleanCount(rawCount);
      if (!entry || count === null) return false;
      if (entry.last === null) { entry.last = count; return false; }   // 基準
      if (count <= entry.last) { entry.last = count; return false; }
      if (!isEnabled() || isWindowActive()) { entry.last = count; return false; }
      // 30秒以内は黙る。基準を進めないので、次の確認で最新の合計がまとめて出る。
      if (now() - entry.shownAt < TOAST_MERGE_MS) return false;
      entry.last = count;
      entry.shownAt = now();
      Promise.resolve().then(() => show(kind, count)).catch(() => {});
      return true;
    },
    // 起動直後・アカウント切替・設定を入れ直したとき。次の値を基準にする。
    reset() { for (const kind of TOAST_KINDS) state[kind].last = null; },
  };
}

// 1回の確認。接続前・読み込み失敗・途中でアカウントが替わった場合は何も観測しない。
export async function pollToastCounts({ gate, load, isCurrent = () => true }) {
  let summary;
  try { summary = await load(); } catch { return false; }
  if (!isCurrent() || !summary || typeof summary !== "object") return false;
  gate.observe("notifications", summary.unreadNotifications ?? 0);
  gate.observe("messages", summary.unreadMessages ?? 0);
  return true;
}

// toast の押下で届く種類だけを通す（ほかの値は無視）。
export function toastTargetView(payload) {
  return TOAST_KINDS.includes(payload) ? payload : null;
}
