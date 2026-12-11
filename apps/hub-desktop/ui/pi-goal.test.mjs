import assert from "node:assert/strict";
import { test } from "node:test";
import {
  GOAL_INSTRUCTION_MARK, GOAL_MAX_ROUNDS, buildGoalPrompt, createGoalStore, goalTextOf, isGoalPrompt,
  nextGoalAction, parseGoalSteps, parseGoalVerdict,
} from "./pi-goal.mjs";

const done = (finalOutput, extra = {}) => ({ status: "done", finalOutput, ...extra });

test("the goal comes first in the prompt, and only the goal is shown back", () => {
  const prompt = buildGoalPrompt("  READMEを直す\n誤字も  ");
  assert.ok(prompt.startsWith("READMEを直す\n誤字も\n\n" + GOAL_INSTRUCTION_MARK));
  assert.equal(goalTextOf(prompt), "READMEを直す\n誤字も");
  assert.equal(isGoalPrompt(prompt), true);
  assert.equal(goalTextOf("ふつうの依頼"), "ふつうの依頼");
  assert.equal(isGoalPrompt("ふつうの依頼"), false);
});

test("steps come from the last checklist block, not the first plan", () => {
  const output = "段取り:\n- [ ] 調べる\n- [ ] 直す\n\n作業しました。\n\n- [x] 調べる\n- [ ] 直す\n1. [X] 番号つき\n\n目標の状態: 続きあり";
  assert.deepEqual(parseGoalSteps(output), [
    { text: "調べる", done: true }, { text: "直す", done: false }, { text: "番号つき", done: true },
  ]);
  assert.deepEqual(parseGoalSteps("チェックリストなし"), []);
  assert.deepEqual(parseGoalSteps(null), []);
});

test("the verdict is read only from the end of the answer", () => {
  assert.equal(parseGoalVerdict("- [x] a\n目標の状態: 完了"), "done");
  assert.equal(parseGoalVerdict("目標の状態：**続きあり**\n"), "continue");
  assert.equal(parseGoalVerdict("何かが要る\n目標の状態: 確認待ち"), "needs_user");
  assert.equal(parseGoalVerdict("終わりました"), null);
  // 本文の途中で触れただけの行は、状態として読まない。
  assert.equal(parseGoalVerdict("目標の状態: 完了\n" + "行\n".repeat(10)), null);
});

test("it continues only when the AI says so, the run succeeded, and the cap is not reached", () => {
  const more = done("- [x] a\n- [ ] b\n目標の状態: 続きあり");
  assert.deepEqual(nextGoalAction({ rounds: 1, run: more }), { type: "continue" });
  assert.equal(nextGoalAction({ rounds: GOAL_MAX_ROUNDS, run: more }).type, "stop");
  assert.match(nextGoalAction({ rounds: GOAL_MAX_ROUNDS, run: more }).reason, /上限/u);
  assert.equal(nextGoalAction({ rounds: 1, run: more, stoppedByUser: true }).type, "stop");
  assert.deepEqual(nextGoalAction({ rounds: 1, run: more, pendingActions: 1 }), { type: "wait" });
  assert.deepEqual(nextGoalAction({ rounds: 1, run: { status: "running" } }), { type: "wait" });
});

test("it never continues after a failure, a cancel, a failed verification, or silence", () => {
  const text = "- [ ] b\n目標の状態: 続きあり";
  assert.equal(nextGoalAction({ rounds: 1, run: { status: "failed", finalOutput: text } }).type, "stop");
  assert.equal(nextGoalAction({ rounds: 1, run: { status: "cancelled", finalOutput: text } }).type, "stop");
  assert.equal(nextGoalAction({ rounds: 1, run: done(text, { verification: { status: "failed" } }) }).type, "stop");
  assert.equal(nextGoalAction({ rounds: 1, run: done("できました") }).type, "stop");
  assert.equal(nextGoalAction({ rounds: 1, run: done("要確認\n目標の状態: 確認待ち") }).type, "stop");
  assert.equal(nextGoalAction({ rounds: 1, run: null }).type, "stop");
});

test("a claimed completion with unfinished steps is not a completion", () => {
  assert.deepEqual(nextGoalAction({ rounds: 2, run: done("- [x] a\n- [x] b\n目標の状態: 完了") }), { type: "finish" });
  assert.deepEqual(nextGoalAction({ rounds: 2, run: done("やりました\n目標の状態: 完了") }), { type: "finish" });
  const claimed = nextGoalAction({ rounds: 2, run: done("- [x] a\n- [ ] b\n目標の状態: 完了") });
  assert.equal(claimed.type, "stop");
  assert.match(claimed.reason, /残っています/u);
});

test("the store keeps one goal, survives a reload, and tolerates broken storage", () => {
  const data = new Map();
  const storage = { getItem: (k) => data.get(k) ?? null, setItem: (k, v) => data.set(k, v), removeItem: (k) => data.delete(k) };
  const store = createGoalStore(storage);
  assert.equal(store.get(), null);
  store.begin(" 目標 ", "run-1", { allowWrite: true });
  store.addRound("run-2");
  store.addRound("run-2");
  assert.deepEqual(store.get().runIds, ["run-1", "run-2"]);
  assert.equal(createGoalStore(storage).get().text, "目標");
  assert.equal(createGoalStore(storage).get().form.allowWrite, true);
  store.settle("stopped", "止めました");
  assert.equal(createGoalStore(storage).get().status, "stopped");
  store.clear();
  assert.equal(createGoalStore(storage).get(), null);
  data.set("hub.ai.goal", "{broken");
  assert.equal(createGoalStore(storage).get(), null);
  const throwing = { getItem() { throw new Error("blocked"); }, setItem() { throw new Error("blocked"); }, removeItem() {} };
  const fallback = createGoalStore(throwing);
  assert.equal(fallback.begin("x", "r", {}).text, "x");
});
