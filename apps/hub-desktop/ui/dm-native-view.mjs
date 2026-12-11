// 端末どうしの DM の描画。記号と短い言葉だけ。説明の文は置かない。
const NS = "http://www.w3.org/2000/svg";
const PATHS = {
  lock: "M7 11V8a5 5 0 0 1 10 0v3M5 11h14v9H5z",
  tor: "M3 12a9 9 0 1 0 18 0 9 9 0 0 0-18 0M12 7v5l3 2M4 4l16 16",
  clock: "M12 7v5l3 2M3 12a9 9 0 1 0 18 0 9 9 0 0 0-18 0",
  check: "m5 12 4 4 10-10",
  checks: "m2 12 4 4 9-9M12 15l1 1 9-9",
  alert: "M12 8v5M12 16.5v.5M3 12a9 9 0 1 0 18 0 9 9 0 0 0-18 0",
  warn: "M12 4 2.5 20h19ZM12 10v4M12 17v.5",
  accept: "m5 12 4 4 10-10",
  block: "M5.6 5.6l12.8 12.8M3 12a9 9 0 1 0 18 0 9 9 0 0 0-18 0",
  inbox: "M4 13h4l1 3h6l1-3h4M4 13l2-8h12l2 8v6H4z",
  bubble: "M20 15a3 3 0 0 1-3 3H8l-4 3V6a3 3 0 0 1 3-3h10a3 3 0 0 1 3 3Z",
  phone: "M22 16.9v3a2 2 0 0 1-2.2 2 19.8 19.8 0 0 1-8.6-3.1 19.5 19.5 0 0 1-6-6A19.8 19.8 0 0 1 2.1 4.2 2 2 0 0 1 4.1 2h3a2 2 0 0 1 2 1.7c.1 1 .4 1.9.7 2.8a2 2 0 0 1-.5 2.1L8.1 9.9a16 16 0 0 0 6 6l1.3-1.3a2 2 0 0 1 2.1-.4c.9.3 1.8.6 2.8.7a2 2 0 0 1 1.7 2Z",
  hangup: "M10.7 13.3a16 16 0 0 0 3.4 2.6l1.3-1.3a2 2 0 0 1 2.1-.4c.9.3 1.8.6 2.8.7a2 2 0 0 1 1.7 2v3a2 2 0 0 1-2.2 2 19.8 19.8 0 0 1-8.6-3.1 19.4 19.4 0 0 1-3.3-2.7m-2.7-3.3A19.8 19.8 0 0 1 2.1 4.2 2 2 0 0 1 4.1 2h3a2 2 0 0 1 2 1.7c.1 1 .4 1.9.7 2.8a2 2 0 0 1-.5 2.1L8.1 9.9M22 2 2 22",
  camera: "M23 7l-7 5 7 5ZM3 5h11a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2Z",
  "camera-off": "M23 7l-7 5 7 5ZM16 16v1a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2h2m5.7 0H14a2 2 0 0 1 2 2v3.3M2 2l20 20",
  mic: "M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3ZM19 10v2a7 7 0 0 1-14 0v-2M12 19v4M8 23h8",
  "mic-off": "M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3ZM19 10v2a7 7 0 0 1-14 0v-2M12 19v4M8 23h8M2 2l20 20",
  eye: "M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8ZM12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6Z",
  close: "M6 6l12 12M18 6 6 18",
};
export function svg(document, name, className = "ic") {
  const node = document.createElementNS(NS, "svg");
  node.setAttribute("viewBox", "0 0 24 24"); node.setAttribute("class", className); node.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(NS, "path");
  path.setAttribute("d", PATHS[name] ?? PATHS.alert);
  node.append(path);
  return node;
}

const el = (document, tag, className, text) => {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
};

// dm_open の失敗は、鍵の記号つきの短い言葉で見せる。
export const OPEN_ERRORS = {
  no_card: { icon: "lock", text: "DMを受け付けていません" },
  not_allowed: { icon: "lock", text: "DMを送れる範囲ではありません" },
  tor_unavailable: { icon: "tor", text: "Torにつながっていません" },
  failed: { icon: "alert", text: "開けませんでした" },
};
export function openErrorView(document, code) {
  const info = OPEN_ERRORS[code] ?? OPEN_ERRORS.failed;
  const box = el(document, "span", "dm-notice");
  box.dataset.dmError = OPEN_ERRORS[code] ? code : "failed";
  box.setAttribute("role", "status");
  box.append(svg(document, info.icon), el(document, "span", "", info.text));
  return box;
}

export const STATUS_ICON = { pending: "clock", sent: "check", read: "checks", failed: "alert" };
export const STATUS_LABEL = { pending: "送信中", sent: "送信済み", read: "既読", failed: "失敗" };
export function statusMark(document, status) {
  const mark = el(document, "span", `dm-status dm-status-${status}`);
  mark.dataset.status = status;
  mark.title = STATUS_LABEL[status] ?? "";
  mark.setAttribute("aria-label", STATUS_LABEL[status] ?? "");
  mark.append(svg(document, STATUS_ICON[status] ?? "alert"));
  return mark;
}

const nameOf = (row) => row.displayName || row.handle || "（名無し）";
function avatar(document, row, paintAvatar) {
  const face = el(document, "span", "post-avatar");
  face.textContent = nameOf(row).trim().slice(0, 1).toUpperCase();
  if (typeof paintAvatar === "function") paintAvatar(face, nameOf(row));
  return face;
}
function conversationButton(document, row, { active, keyChanged, onSelect, paintAvatar, relTime }) {
  const card = el(document, "button", "conversation" + (row.unread ? " unread" : "") + (active === row.peerKey ? " active" : ""));
  card.type = "button";
  card.dataset.peerKey = row.peerKey;
  card.dataset.conversationId = row.peerKey;
  const head = el(document, "span", "conversation-head");
  const name = el(document, "strong", "", nameOf(row));
  name.title = name.textContent;
  head.append(name);
  if (keyChanged.has(row.peerKey)) {
    const warn = el(document, "span", "dm-key-warning");
    warn.title = "鍵が変わりました"; warn.setAttribute("aria-label", "鍵が変わりました");
    warn.append(svg(document, "warn"));
    head.append(warn);
  }
  head.append(el(document, "span", "meta when", row.lastAt && relTime ? relTime(row.lastAt) : ""));
  const preview = el(document, "span", "meta conversation-preview", row.lastText ?? "");
  const content = el(document, "span", "conversation-content");
  content.append(head, preview);
  card.append(avatar(document, row, paintAvatar), content);
  if (row.unread) card.append(el(document, "b", "nav-badge", row.unread > 99 ? "99+" : String(row.unread)));
  card.onclick = () => onSelect(row.peerKey);
  return card;
}
function iconButton(document, name, label, onClick, className = "") {
  const button = el(document, "button", `dm-icon-btn ${className}`.trim());
  button.type = "button"; button.title = label; button.setAttribute("aria-label", label);
  button.append(svg(document, name));
  button.onclick = onClick;
  return button;
}

// 左の一覧：会話、そのあとに「リクエスト」。空なら記号だけ。
export function renderConversationList(document, snap, handlers) {
  const nodes = [];
  const opts = { active: snap.active, keyChanged: snap.keyChanged, ...handlers };
  for (const row of snap.conversations) nodes.push(conversationButton(document, row, opts));
  if (snap.requests.length) {
    const section = el(document, "section", "dm-requests");
    section.dataset.dmRequests = "";
    const head = el(document, "h3", "dm-requests-head");
    head.append(svg(document, "inbox"), el(document, "span", "", "リクエスト"), el(document, "b", "nav-badge", String(snap.requests.length)));
    section.append(head);
    for (const row of snap.requests) {
      const line = el(document, "div", "dm-request-row");
      line.dataset.peerKey = row.peerKey;
      const open = conversationButton(document, row, opts);
      const actions = el(document, "span", "dm-request-actions");
      actions.append(
        iconButton(document, "accept", "受け入れる", () => handlers.onAccept(row.peerKey), "dm-accept"),
        iconButton(document, "block", "ブロック", () => handlers.onBlock(row.peerKey), "dm-block"),
      );
      line.append(open, actions);
      section.append(line);
    }
    nodes.push(section);
  }
  if (!nodes.length) {
    const empty = el(document, "p", "dm-empty");
    empty.append(svg(document, "bubble"));
    nodes.push(empty);
  }
  return nodes;
}

// 右のスレッド。吹き出しの横に送信の状態を記号で出す。
export function renderThread(document, snap, { relTime } = {}) {
  const nodes = [];
  const messages = snap.thread;
  // 通話の履歴は一行ずつ、時刻の順に会話へ差し込む。
  const calls = (Array.isArray(snap.calls) ? snap.calls : []).slice().sort((a, b) => Number(a.ts) - Number(b.ts));
  let nextCall = 0;
  const flushCalls = (until) => { while (nextCall < calls.length && Number(calls[nextCall].ts) <= until) nodes.push(renderCallLine(document, calls[nextCall++], { relTime })); };
  const dayOf = (message) => { const at = new Date(Number(message.ts)); return Number.isNaN(at.getTime()) ? "" : at.toDateString(); };
  messages.forEach((message, index) => {
    flushCalls(Number(message.ts));
    const prev = messages[index - 1], next = messages[index + 1], day = dayOf(message);
    if (!prev || dayOf(prev) !== day) {
      const text = day ? new Date(Number(message.ts)).toLocaleDateString("ja-JP", { year: "numeric", month: "long", day: "numeric", weekday: "short" }) : "";
      if (text) nodes.push(el(document, "p", "msg-date", text));
    }
    const row = el(document, "div", "bubble-row" + (message.mine ? " own" : ""));
    row.dataset.messageId = message.id;
    const bubble = el(document, "div", "bubble");
    bubble.textContent = message.body ?? "";
    const meta = el(document, "span", "meta when", relTime && message.ts ? relTime(new Date(Number(message.ts)).toISOString()) : "");
    bubble.append(meta);
    if (message.mine) bubble.append(statusMark(document, message.status ?? "pending"));
    const joinsPrev = prev && prev.mine === message.mine && dayOf(prev) === day;
    const joinsNext = next && next.mine === message.mine && dayOf(next) === day;
    row.classList.add(joinsPrev ? "grp-mid" : "grp-first");
    if (!joinsNext) row.classList.add("grp-last");
    row.append(bubble);
    nodes.push(row);
  });
  flushCalls(Infinity);
  return nodes;
}

// --- 通話（docs/hub-calls/DESIGN.md）。記号と短い言葉だけ。説明の文は置かない。 ---

// 履歴の一行：向き・時刻・不在か終了か。
export const CALL_LINE_LABEL = { "out-ended": "発信", "out-missed": "応答なし", "in-ended": "着信", "in-missed": "不在着信" };
export function renderCallLine(document, line, { relTime } = {}) {
  const key = `${line.mine ? "out" : "in"}-${line.outcome === "ended" ? "ended" : "missed"}`;
  const row = el(document, "p", `dm-call-line dm-call-${key}`);
  row.dataset.callId = line.id;
  row.append(svg(document, "phone"), el(document, "span", "", CALL_LINE_LABEL[key]), el(document, "span", "meta when", relTime && line.ts ? relTime(new Date(Number(line.ts)).toISOString()) : ""));
  return row;
}

// 会話の上の帯に置く、音声と映像の2つのボタン。
export function renderCallButtons(document, { onVoice, onVideo, disabled = false } = {}) {
  const box = el(document, "span", "dm-call-actions");
  box.dataset.dmCallActions = "";
  const voice = iconButton(document, "phone", "音声通話", () => onVoice?.(), "dm-call-voice");
  const video = iconButton(document, "camera", "ビデオ通話", () => onVideo?.(), "dm-call-video");
  voice.disabled = video.disabled = Boolean(disabled);
  box.append(voice, video);
  return box;
}

// 失敗は記号つきの短い言葉。
export const CALL_FAILURES = {
  ice_timeout: "直接つながりませんでした",
  ice_failed: "直接つながりませんでした",
  signal: "相手に届きませんでした",
  media: "マイクかカメラを使えません",
  fingerprint: "相手を確かめられませんでした",
  busy: "相手は話し中です",
  anonymous_mode: "匿名モード中は通話できません",
  not_accepted: "通話できない相手です",
  blocked: "通話できない相手です",
  unknown_peer: "通話できない相手です",
  dm_disabled: "DMがオフです",
  failed: "つながりませんでした",
};
export const callFailureText = (reason) => CALL_FAILURES[reason] ?? CALL_FAILURES.failed;
export const CALL_STATE_LABEL = { ringing: "呼び出し中", connecting: "接続中", "in-call": "通話中" };

function callButton(document, name, label, onClick, className = "") {
  const button = iconButton(document, name, label, onClick, `dm-call-btn ${className}`.trim());
  return button;
}

/**
 * 通話の画面。着信のトースト・小さな通話パネル・最初の通話の前のお知らせを1つの根に持つ。
 * 作りは一度だけで、update(snapshot, { peerName }) が表示と映像の差し替えを行う（映像の要素は作り直さない）。
 */
export function createCallUi(document, { onAccept, onDecline, onMute, onCamera, onHangup, onDismiss, onNoticeContinue, onNoticeCancel }) {
  const root = el(document, "div", "dm-call-layer");
  root.id = "dm-call-layer";

  const toast = el(document, "div", "dm-call-toast");
  toast.hidden = true; toast.setAttribute("role", "alert"); toast.dataset.dmCallToast = "";
  const toastIcon = el(document, "span", "dm-call-toast-icon");
  const toastName = el(document, "strong", "dm-call-name");
  const accept = callButton(document, "phone", "応答", () => onAccept?.(), "dm-call-accept");
  const decline = callButton(document, "hangup", "拒否", () => onDecline?.(), "dm-call-decline");
  toast.append(toastIcon, toastName, accept, decline);

  const panel = el(document, "section", "dm-call-panel");
  panel.hidden = true; panel.dataset.dmCallPanel = ""; panel.setAttribute("aria-label", "通話");
  const head = el(document, "p", "dm-call-head");
  const headName = el(document, "strong", "dm-call-name");
  const headState = el(document, "span", "meta dm-call-state");
  head.append(headName, headState);
  const stage = el(document, "div", "dm-call-stage");
  const remote = el(document, "video", "dm-call-remote");
  remote.autoplay = true; remote.playsInline = true;
  const local = el(document, "video", "dm-call-local");
  local.autoplay = true; local.playsInline = true; local.muted = true;
  stage.append(remote, local);
  const failure = el(document, "p", "dm-notice dm-call-failure");
  failure.hidden = true; failure.setAttribute("role", "status");
  const failureText = el(document, "span", "");
  failure.append(svg(document, "alert"), failureText, iconButton(document, "close", "閉じる", () => onDismiss?.(), "dm-call-dismiss"));
  const controls = el(document, "div", "dm-call-controls");
  const mute = callButton(document, "mic", "ミュート", () => onMute?.(), "dm-call-mute");
  const camera = callButton(document, "camera", "カメラ", () => onCamera?.(), "dm-call-camera");
  const hangup = callButton(document, "hangup", "切る", () => onHangup?.(), "dm-call-hangup");
  controls.append(mute, camera, hangup);
  panel.append(head, stage, failure, controls);

  const notice = el(document, "div", "dm-call-notice");
  notice.hidden = true; notice.setAttribute("role", "dialog"); notice.setAttribute("aria-label", "通話の前に"); notice.dataset.dmCallNotice = "";
  const noticeLine = el(document, "p", "dm-call-notice-line");
  noticeLine.append(svg(document, "eye"), el(document, "span", "", "相手にIPアドレスが見えます"), el(document, "span", "dm-call-chip", "VPN"));
  const noticeActions = el(document, "div", "dm-call-notice-actions");
  noticeActions.append(callButton(document, "phone", "通話する", () => onNoticeContinue?.(), "dm-call-notice-ok"), callButton(document, "close", "やめる", () => onNoticeCancel?.(), "dm-call-notice-cancel"));
  notice.append(noticeLine, noticeActions);

  root.append(toast, panel, notice);

  const setIcon = (button, name, label) => { button.replaceChildren(svg(document, name)); button.title = label; button.setAttribute("aria-label", label); };
  const setStream = (video, stream) => { if (video.srcObject !== stream) video.srcObject = stream ?? null; };

  function update(snap, { peerName = "" } = {}) {
    const state = snap?.state ?? "idle";
    const ringingIn = state === "ringing" && snap.dir === "in";
    toast.hidden = !ringingIn;
    if (ringingIn) {
      toastName.textContent = peerName;
      toastIcon.replaceChildren(svg(document, snap.media === "video" ? "camera" : "phone"));
    }
    const live = state === "ringing" && snap.dir === "out" || state === "connecting" || state === "in-call";
    const failed = state === "failed";
    panel.hidden = !(live || failed);
    panel.dataset.state = state;
    panel.dataset.media = snap?.media ?? "audio";
    if (!panel.hidden) {
      headName.textContent = peerName;
      headState.textContent = CALL_STATE_LABEL[state] ?? "";
      const video = snap.media === "video";
      stage.hidden = !video || failed;
      camera.hidden = !video || failed; mute.hidden = failed; hangup.hidden = failed;
      failure.hidden = !failed;
      if (failed) failureText.textContent = callFailureText(snap.reason);
      setIcon(mute, snap.muted ? "mic-off" : "mic", snap.muted ? "ミュートをやめる" : "ミュート");
      mute.setAttribute("aria-pressed", String(Boolean(snap.muted)));
      setIcon(camera, snap.cameraOff ? "camera-off" : "camera", snap.cameraOff ? "カメラをつける" : "カメラを切る");
      camera.setAttribute("aria-pressed", String(Boolean(snap.cameraOff)));
    }
    setStream(remote, live ? snap.remoteStream : null);
    setStream(local, live ? snap.localStream : null);
  }
  return {
    root, update,
    showNotice: () => { notice.hidden = false; },
    hideNotice: () => { notice.hidden = true; },
    elements: { toast, panel, notice, accept, decline, mute, camera, hangup, remote, local, failure },
  };
}

export function threadTitle(snap) {
  const row = [...snap.conversations, ...snap.requests].find((item) => item.peerKey === snap.active);
  return row ? nameOf(row) : "";
}

// 設定：1つの切り替えと3つの範囲。状態の点は Tor の準備だけを示す。
export const VISIBILITY_LABELS = { mutuals: "相互フォロー", followers: "フォロワー", everyone: "全員" };
export function renderDmSettings(document, status, { onToggle, onVisibility }) {
  const box = el(document, "div", "dm-settings");
  const enabled = Boolean(status?.enabled);
  const row = el(document, "label", "dm-toggle-row");
  const dot = el(document, "span", "dm-dot " + (!enabled ? "off" : status?.torReady ? "ready" : "connecting"));
  dot.dataset.state = !enabled ? "off" : status?.torReady ? "ready" : "connecting";
  dot.title = !enabled ? "オフ" : status?.torReady ? "Tor 接続済み" : "Tor に接続中";
  dot.setAttribute("role", "img"); dot.setAttribute("aria-label", dot.title);
  const toggle = el(document, "input");
  toggle.type = "checkbox"; toggle.id = "dm-enable"; toggle.checked = enabled;
  toggle.onchange = () => onToggle(toggle.checked);
  toggle.setAttribute("aria-label", "DMを受け付ける");
  row.append(dot, toggle);
  box.append(row);
  const group = el(document, "div", "dm-visibility");
  group.setAttribute("role", "radiogroup"); group.setAttribute("aria-label", "受け付ける範囲");
  for (const value of ["mutuals", "followers", "everyone"]) {
    const item = el(document, "label", "dm-visibility-item");
    const radio = el(document, "input");
    radio.type = "radio"; radio.name = "dm-visibility"; radio.value = value;
    radio.checked = (status?.visibility ?? "mutuals") === value; radio.disabled = !enabled;
    radio.onchange = () => { if (radio.checked) onVisibility(value); };
    item.append(radio, el(document, "span", "", VISIBILITY_LABELS[value]));
    group.append(item);
  }
  box.append(group);
  return box;
}
