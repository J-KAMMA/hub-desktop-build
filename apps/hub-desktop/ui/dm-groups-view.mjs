// グループとチャンネルの描画。記号と短い言葉だけ。説明の文は置かない。向きは論理プロパティだけで決める（RTL 対応）。
import { el, svg, iconButton, emptyMark, shortKey } from "./dm-msg-common.mjs";
import { GROUP_MAX_BODY, GROUP_NAME_MAX } from "./dm-groups.mjs";

export const GROUP_ERRORS = {
  bad_name: "名前を入れてください",
  not_admin: "管理者だけです",
  not_owner: "持ち主だけです",
  not_accepted: "承諾済みの相手だけです",
  link_not_primary: "メイン端末だけです",
  dm_disabled: "DMがオフです",
};
const kindIcon = (row) => (row.kind === "channel" ? "channel" : "group");

export function createGroupView(document, { onSelect, onBack, onCreate, onSend, onAttach = null, extraButtons = () => [], onInvite, onRemove, onLeave, invitable = () => [], relTime = () => "", nameOfPerson = () => "" }) {
  const root = el(document, "section", "dm-groups");
  root.dataset.dmGroups = "";
  const listPane = el(document, "div", "dm-groups-list");
  const threadPane = el(document, "div", "dm-groups-thread");
  threadPane.hidden = true;
  root.append(listPane, threadPane);
  let creating = null, panel = "chat", lastSnap = null, draft = "", draftFor = null;

  const personName = (key, me) => (me ? "" : nameOfPerson(key) || shortKey(key));

  function createForm() {
    const form = el(document, "form", "dm-group-create");
    const input = el(document, "input", "dm-group-name");
    input.type = "text"; input.maxLength = GROUP_NAME_MAX; input.setAttribute("aria-label", creating === "channel" ? "チャンネル名" : "グループ名");
    input.placeholder = creating === "channel" ? "チャンネル" : "グループ";
    const ok = iconButton(document, "check", "作る", null, "dm-group-create-ok");
    ok.type = "submit";
    const cancel = iconButton(document, "close", "やめる", () => { creating = null; paint(); });
    form.append(svg(document, kindIcon({ kind: creating })), input, ok, cancel);
    form.onsubmit = (event) => { event.preventDefault(); const kind = creating; creating = null; paint(); void onCreate(kind, input.value); };
    return form;
  }
  function errorNotice(code) {
    const box = el(document, "span", "dm-notice");
    box.dataset.dmError = code; box.setAttribute("role", "status");
    box.append(svg(document, "alert"), el(document, "span", "", GROUP_ERRORS[code] ?? "できませんでした"));
    return box;
  }
  function row(item, active) {
    const button = el(document, "button", "conversation dm-group-row" + (item.unread ? " unread" : "") + (active === item.gref ? " active" : ""));
    button.type = "button"; button.dataset.gref = item.gref; button.dataset.kind = item.kind;
    const head = el(document, "span", "conversation-head");
    const mark = el(document, "span", "dm-group-mark"); mark.append(svg(document, kindIcon(item)));
    const name = el(document, "strong", "", item.name); name.title = item.name;
    head.append(mark, name, el(document, "span", "meta when", item.lastAt && relTime ? relTime(new Date(Number(item.lastAt)).toISOString()) : ""));
    const preview = el(document, "span", "meta conversation-preview", item.lastText ?? "");
    const content = el(document, "span", "conversation-content"); content.append(head, preview);
    const count = el(document, "span", "meta dm-group-count", String(item.people ?? 0));
    count.prepend(svg(document, "group"));
    button.append(content, count);
    if (item.unread) button.append(el(document, "b", "nav-badge", item.unread > 99 ? "99+" : String(item.unread)));
    if (item.leaving) button.dataset.leaving = "";
    button.onclick = () => onSelect(item.gref);
    return button;
  }
  function paintList(snap) {
    const bar = el(document, "div", "dm-groups-bar");
    bar.append(
      iconButton(document, "group", "新しいグループ", () => { creating = creating === "group" ? null : "group"; paint(); }, "dm-new-group"),
      iconButton(document, "channel", "新しいチャンネル", () => { creating = creating === "channel" ? null : "channel"; paint(); }, "dm-new-channel"),
    );
    const nodes = [bar];
    if (snap.error) nodes.push(errorNotice(snap.error));
    if (creating) nodes.push(createForm());
    if (!snap.groups.length) nodes.push(emptyMark(document, "group"));
    for (const item of snap.groups) nodes.push(row(item, snap.active));
    listPane.replaceChildren(...nodes);
  }
  function messageNode(message) {
    const line = el(document, "div", "dm-group-msg" + (message.mine ? " is-own" : ""));
    line.dataset.messageId = message.id;
    if (!message.mine) line.append(el(document, "span", "meta dm-group-author", personName(message.person)));
    line.append(el(document, "span", "dm-group-body", message.body));
    if (message.pending) { const mark = el(document, "span", "dm-status"); mark.append(svg(document, "clock")); line.append(mark); }
    if (message.failed) { const mark = el(document, "span", "dm-status dm-status-failed"); mark.append(svg(document, "alert")); line.dataset.failed = ""; line.append(mark); }
    return line;
  }
  function memberRow(member, snap) {
    const line = el(document, "div", "dm-member");
    line.dataset.person = member.person;
    const name = el(document, "span", "dm-member-name", member.me ? "私" : personName(member.person));
    line.append(name);
    if (member.owner) { const mark = el(document, "span", "dm-member-mark"); mark.title = "持ち主"; mark.append(svg(document, "crown")); line.append(mark); }
    else if (member.admin) { const mark = el(document, "span", "dm-member-mark"); mark.title = "管理者"; mark.append(svg(document, "pen")); line.append(mark); }
    line.append(el(document, "span", "meta", String(member.devices ?? 1)));
    if (snap.canManage && !member.me && !member.owner) line.append(iconButton(document, "remove", "外す", () => onRemove(member.person), "dm-block dm-member-remove"));
    return line;
  }
  function paintThread(snap) {
    const group = snap.group;
    if (!group) { threadPane.hidden = true; threadPane.replaceChildren(); return; }
    threadPane.hidden = false;
    const head = el(document, "div", "dm-groups-head");
    const mark = el(document, "span", "dm-group-mark"); mark.append(svg(document, kindIcon(group)));
    const title = el(document, "strong", "", group.name);
    const members = iconButton(document, "group", "メンバー", () => { panel = panel === "members" ? "chat" : "members"; paint(); }, "dm-group-members-btn");
    members.setAttribute("aria-pressed", String(panel === "members"));
    members.append(el(document, "span", "meta", String(group.people ?? 0)));
    head.append(iconButton(document, "back", "戻る", onBack, "dm-group-back"), mark, title, members,
      iconButton(document, "leave", "抜ける", () => onLeave(), "dm-block dm-group-leave"));
    const body = el(document, "div", "dm-groups-body");
    if (panel === "members") {
      const list = el(document, "div", "dm-members");
      for (const member of snap.members) list.append(memberRow(member, snap));
      if (snap.canManage) {
        const invite = el(document, "div", "dm-invite");
        const choices = invitable();
        for (const contact of choices) {
          const button = iconButton(document, "invite", contact.displayName || contact.handle || shortKey(contact.peerKey), () => onInvite(contact.peerKey), "dm-invite-btn");
          button.dataset.peerKey = contact.peerKey;
          button.append(el(document, "span", "", contact.displayName || contact.handle || shortKey(contact.peerKey)));
          invite.append(button);
        }
        if (!choices.length) invite.append(emptyMark(document, "invite"));
        list.append(invite);
      }
      body.append(list);
    } else {
      const stream = el(document, "div", "dm-group-stream");
      if (!snap.thread.length) stream.append(emptyMark(document, kindIcon(group)));
      for (const message of snap.thread) stream.append(messageNode(message));
      body.append(stream);
    }
    const foot = el(document, "div", "dm-groups-foot");
    if (panel === "chat") {
      if (snap.canPost) {
        const form = el(document, "form", "dm-group-compose");
        const input = el(document, "textarea", "dm-group-input");
        input.rows = 1; input.maxLength = GROUP_MAX_BODY; input.setAttribute("aria-label", "メッセージ");
        input.value = draft; input.oninput = () => { draft = input.value; };
        const send = iconButton(document, "send", "送る", null, "dm-group-send");
        send.type = "submit";
        form.append(...(onAttach ? [iconButton(document, "attach", "ファイルを送る", () => onAttach(), "dm-file-attach dm-group-attach")] : []), ...extraButtons(), input, send);
        form.onsubmit = (event) => { event.preventDefault(); const text = input.value; if (!text.trim()) return; input.value = ""; draft = ""; void onSend(text); };
        foot.append(form);
      } else {
        // 配信チャンネルの購読者：書けない。鍵の記号だけ。
        const lock = el(document, "div", "dm-readonly"); lock.dataset.readonly = ""; lock.append(svg(document, "lock"));
        foot.append(lock);
      }
    }
    threadPane.replaceChildren(head, body, foot);
    const stream = threadPane.querySelector(".dm-group-stream");
    if (stream) stream.scrollTop = stream.scrollHeight;
  }
  function paint() {
    if (!lastSnap) return;
    paintList(lastSnap);
    paintThread(lastSnap);
    root.dataset.hasActive = lastSnap.group ? "true" : "false";
  }
  function update(snap) {
    if (!snap.group) panel = "chat";
    else if (lastSnap?.active !== snap.active) panel = "chat";
    // 書きかけは、同じグループを開いている間だけ残す。
    if (snap.active !== draftFor) { draft = ""; draftFor = snap.active; }
    lastSnap = snap;
    root.dataset.error = snap.error ?? "";
    paint();
  }
  return { root, listPane, threadPane, update, get panel() { return panel; } };
}
