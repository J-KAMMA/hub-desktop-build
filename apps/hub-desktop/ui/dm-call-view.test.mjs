import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { callFailureText, createCallUi, renderCallButtons, renderThread, CALL_FAILURES } from "./dm-native-view.mjs";

const { JSDOM } = createRequire(new URL("../../../package.json", import.meta.url))("jsdom");
const document = new JSDOM("<!doctype html><body></body>").window.document;
const read = (name) => readFileSync(new URL(name, import.meta.url), "utf8");

const ui = () => {
  const calls = [];
  const view = createCallUi(document, {
    onAccept: () => calls.push("accept"), onDecline: () => calls.push("decline"), onMute: () => calls.push("mute"), onCamera: () => calls.push("camera"),
    onHangup: () => calls.push("hangup"), onDismiss: () => calls.push("dismiss"), onNoticeContinue: () => calls.push("notice-ok"), onNoticeCancel: () => calls.push("notice-cancel"),
  });
  return { view, calls };
};

test("dm_call the thread header gets a phone and a camera button", () => {
  const seen = [];
  const box = renderCallButtons(document, { onVoice: () => seen.push("voice"), onVideo: () => seen.push("video") });
  const [voice, video] = box.querySelectorAll("button");
  assert.deepEqual([voice.title, video.title], ["音声通話", "ビデオ通話"]);
  assert.ok(voice.querySelector("svg") && video.querySelector("svg"), "icons, not words");
  assert.equal(voice.textContent, "");
  voice.click(); video.click();
  assert.deepEqual(seen, ["voice", "video"]);
});

test("dm_call history lines sit in the thread by time: direction, time, missed or ended", () => {
  const snap = {
    thread: [{ id: "a".repeat(32), mine: true, body: "one", ts: 1_000, status: "sent" }, { id: "b".repeat(32), mine: false, body: "two", ts: 3_000 }],
    calls: [{ id: "1".repeat(32), mine: false, ts: 2_000, outcome: "missed" }, { id: "2".repeat(32), mine: true, ts: 4_000, outcome: "ended" }, { id: "3".repeat(32), mine: true, ts: 500, outcome: "missed" }],
  };
  const nodes = renderThread(document, snap, { relTime: () => "いま" });
  const kinds = nodes.map((n) => (n.dataset.callId ? `call:${n.className.split(" ").at(-1)}` : n.dataset.messageId ? "message" : "date"));
  assert.deepEqual(kinds.filter((k) => k !== "date"), ["call:dm-call-out-missed", "message", "call:dm-call-in-missed", "message", "call:dm-call-out-ended"]);
  const texts = nodes.filter((n) => n.dataset.callId).map((n) => n.textContent);
  assert.deepEqual(texts, ["応答なしいま", "不在着信いま", "発信いま"]);
  // a thread without call lines renders as before
  assert.equal(renderThread(document, { thread: snap.thread }).filter((n) => n.dataset.callId).length, 0);
});

test("dm_call incoming toast has accept and decline, and only while ringing in", () => {
  const { view, calls } = ui();
  view.update({ state: "ringing", dir: "in", media: "video", peerKey: "p" }, { peerName: "さくら" });
  const { toast, panel, accept, decline } = view.elements;
  assert.equal(toast.hidden, false);
  assert.equal(panel.hidden, true);
  assert.equal(toast.querySelector(".dm-call-name").textContent, "さくら");
  accept.click(); decline.click();
  assert.deepEqual(calls, ["accept", "decline"]);
  view.update({ state: "connecting", dir: "in", media: "video", peerKey: "p" }, { peerName: "さくら" });
  assert.equal(toast.hidden, true);
  assert.equal(panel.hidden, false);
});

test("dm_call panel: mute, camera, hang up, remote and local video follow the state", () => {
  const { view, calls } = ui();
  const remoteStream = { id: "r" }, localStream = { id: "l" };
  view.update({ state: "in-call", dir: "out", media: "video", muted: true, cameraOff: true, localStream, remoteStream }, { peerName: "A" });
  const e = view.elements;
  assert.equal(e.panel.hidden, false);
  assert.equal(e.panel.dataset.state, "in-call");
  assert.equal(e.remote.srcObject, remoteStream);
  assert.equal(e.local.srcObject, localStream);
  assert.equal(e.local.muted, true, "your own video never plays your own voice");
  assert.equal(e.mute.getAttribute("aria-pressed"), "true");
  assert.equal(e.camera.getAttribute("aria-pressed"), "true");
  assert.equal(e.camera.hidden, false);
  e.mute.click(); e.camera.click(); e.hangup.click();
  assert.deepEqual(calls, ["mute", "camera", "hangup"]);
  // a voice call shows no video stage and no camera button
  view.update({ state: "in-call", dir: "out", media: "audio", localStream, remoteStream }, { peerName: "A" });
  assert.equal(e.camera.hidden, true);
  assert.equal(e.panel.querySelector(".dm-call-stage").hidden, true);
  // the call is over: the panel and the media are released
  view.update({ state: "ended", media: "video" }, { peerName: "A" });
  assert.equal(e.panel.hidden, true);
  assert.equal(e.remote.srcObject, null);
  assert.equal(e.local.srcObject, null);
});

test("dm_call failure shows one short line and a close button", () => {
  const { view, calls } = ui();
  view.update({ state: "failed", dir: "out", media: "audio", reason: "ice_timeout" }, { peerName: "A" });
  const { panel, failure, hangup, mute } = view.elements;
  assert.equal(panel.hidden, false);
  assert.equal(failure.hidden, false);
  assert.equal(failure.textContent, "直接つながりませんでした");
  assert.equal(hangup.hidden, true);
  assert.equal(mute.hidden, true);
  failure.querySelector("button").click();
  assert.deepEqual(calls, ["dismiss"]);
  for (const reason of ["ice_timeout", "ice_failed", "signal", "media", "busy", "anonymous_mode", "blocked", "dm_disabled", "failed"]) {
    assert.ok(CALL_FAILURES[reason].length <= 16, `${reason} stays short`);
  }
  assert.equal(callFailureText("unheard-of"), CALL_FAILURES.failed);
});

test("dm_call first-call notice is one icon line with a VPN hint and two icon buttons", () => {
  const { view, calls } = ui();
  const { notice } = view.elements;
  assert.equal(notice.hidden, true);
  view.showNotice();
  assert.equal(notice.hidden, false);
  assert.ok(notice.textContent.includes("IPアドレス"));
  assert.ok(notice.querySelector(".dm-call-chip").textContent === "VPN");
  assert.ok(notice.querySelector("svg"));
  assert.ok(notice.textContent.length <= 20, "no explanatory paragraph");
  const [ok, cancel] = notice.querySelectorAll("button");
  ok.click(); cancel.click();
  assert.deepEqual(calls, ["notice-ok", "notice-cancel"]);
  view.hideNotice();
  assert.equal(notice.hidden, true);
});

test("dm_call the app wires the buttons, the events and the controller", () => {
  const app = read("./app.js");
  assert.ok(app.includes('import { createCallController } from "./dm-call.mjs"'));
  assert.ok(app.includes("dmView.renderCallButtons(document"));
  assert.ok(app.includes("dmView.createCallUi(document"));
  assert.ok(app.includes("createCallController({"));
  assert.ok(app.includes("new RTCPeerConnection(config)"));
  assert.ok(app.includes("nativeDm.refreshCalls(peerKey)"));
  const module = read("./dm-call.mjs");
  for (const command of ["dm_call_check", "dm_call_signal", "dm_call_media", "dm_call_notice", "dm_call_log"]) assert.ok(module.includes(`"${command}"`), command);
  for (const event of ["dm://call", "dm://call-link-failed"]) assert.ok(module.includes(event), event);
  assert.ok(read("./dm-native.mjs").includes('"dm_call_history"'));
  // direct only: a STUN server for the address, no TURN anywhere
  assert.ok(module.includes("stun:stun.cloudflare.com:3478"));
  assert.ok(!/turns?:/iu.test(module));
});

test("dm_call the call styles use semantic tokens only", () => {
  const css = read("./dm-native.css");
  const calls = css.slice(css.indexOf("/* 通話"));
  assert.ok(calls.length > 200);
  assert.ok(!/#[0-9a-fA-F]{3,8}\b/u.test(calls), "no hex colour");
  assert.ok(!/\b(?:rgb|rgba|hsl|hsla)\(/u.test(calls), "no functional colour");
  assert.ok(!/(?:^|[\s:])(?:white|black)\b/u.test(calls.replace(/\/\*.*?\*\//gu, "")), "no white or black");
});
