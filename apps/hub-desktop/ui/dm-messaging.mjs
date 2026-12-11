// 端末どうしのメッセージ（グループ・端末の連携・ファイル・スタンプ・受信設定）をまとめて組む。DOM の置き場所は呼び出し側が決める。
// 状態は dm-groups / dm-devices / dm-files / dm-stickers / dm-receipts、描画は *-view。ここは配線だけ。
import { createGroupDm } from "./dm-groups.mjs";
import { createGroupView } from "./dm-groups-view.mjs";
import { createDeviceLink } from "./dm-devices.mjs";
import { createDeviceView } from "./dm-devices-view.mjs";
import { createFileDm } from "./dm-files.mjs";
import { createFileCards, attachButton } from "./dm-files-view.mjs";
import { createStickerDm } from "./dm-stickers.mjs";
import { createStickerPicker } from "./dm-stickers-view.mjs";
import { createReceipts, renderReceipts } from "./dm-receipts.mjs";

import { createRelay, renderRelay } from "./dm-relay.mjs";

export function createMessaging({ document, invoke, listen = null, contacts = () => [], activePeer = () => null, qrSvg = () => "", writeClipboard = null, relTime = () => "", nameOfPerson = () => "", onGroupActive = () => {} }) {
  // グループ
  const groupView = createGroupView(document, {
    onSelect: (gref) => void groups.select(gref), onBack: () => groups.close(), onCreate: (kind, name) => groups.create(kind, name),
    onSend: (text) => groups.send(text), onAttach: () => groups.sendFile(), extraButtons: () => [stickerPicker.toggleButton()], onInvite: (peerKey) => groups.invite(peerKey), onRemove: (peerKey) => groups.remove(peerKey), onLeave: () => groups.leave(),
    invitable: () => groups.invitable(), relTime, nameOfPerson,
  });
  const groups = createGroupDm({ invoke, listen, contacts, pickFile: () => invoke("dm_pick_file"), onChange: (snap) => { groupView.update(snap); onGroupActive(Boolean(snap.group), snap); } });
  // 端末の連携
  const deviceView = createDeviceView(document, {
    onStartOffer: (mailbox) => links.startOffer(mailbox), onBegin: (text) => links.begin(text), onConfirm: (code, options) => links.confirm(code, options), onAccept: (code) => links.accept(code),
    onCancel: () => links.cancel(), onDeny: () => links.deny(), onRemove: (key) => links.removeDevice(key), onDisableMailbox: () => links.disableMailbox(), qrSvg, writeClipboard,
  });
  const links = createDeviceLink({ invoke, listen, onChange: (snap) => deviceView.update(snap) });
  // ファイル
  const fileCards = createFileCards(document, { onSave: (id) => files.save(id), onDiscard: (id) => files.discard(id), nameOfPeer: nameOfPerson });
  const files = createFileDm({
    invoke, listen, onChange: (snap) => fileCards.update(snap),
    pickFile: () => invoke("dm_pick_file"), pickSave: (name) => invoke("dm_pick_save", { name }),
  });
  // スタンプ
  const stickerPicker = createStickerPicker(document, {
    onChoose: (id) => stickers.choose(id), onSend: (pack, sticker) => { if (groups.snapshot().group) return groups.sendSticker(pack, sticker); const peer = activePeer(); return peer ? stickers.send(peer, pack, sticker) : false; },
    onImport: (text) => stickers.importPack(text), onToggle: () => stickers.togglePicker(),
  });
  const stickers = createStickerDm({ invoke, onChange: (snap) => stickerPicker.update(snap) });
  // 受信設定
  const receiptsHost = document.createElement("div");
  const receipts = createReceipts({ invoke, onChange: (snap) => receiptsHost.replaceChildren(renderReceipts(document, snap, (key, value) => receipts.set(key, value))) });

  // 中継
  const relayHost = document.createElement("div");
  const relay = createRelay({ invoke, onChange: (snap) => relayHost.replaceChildren(renderRelay(document, snap, { onQuota: (value) => relay.set(value), onTtl: (value) => relay.set(relay.snapshot().quotaBytes, value) })) });

  async function attach() { await Promise.all([groups.attach(), links.attach(), files.attach()]); }
  async function load() { await Promise.all([groups.load(), links.load(), files.load(), stickers.load(), receipts.load(), relay.load()]); }
  function destroy() { groups.destroy(); links.destroy(); files.destroy(); stickers.destroy(); receipts.destroy(); relay.destroy(); }
  return {
    groups, links, files, stickers, receipts, relay,
    mounts: { groupList: groupView.listPane, groupThread: groupView.threadPane, devices: deviceView.root, files: fileCards.root, stickers: stickerPicker.root, receipts: receiptsHost, relay: relayHost },
    // 1:1 の書き込み欄に足す記号の釦
    composerButtons: () => [attachButton(document, () => { const peer = activePeer(); if (peer) void files.send(peer); }), stickerPicker.toggleButton()],
    attach, load, destroy,
  };
}
