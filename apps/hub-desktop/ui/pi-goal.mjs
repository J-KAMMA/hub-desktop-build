// 目標（2026-11-13 所有者承認）。
//
// ふつうの依頼は「1回頼んで1回終わる」。目標は、AI が段取りに割り、終わるまで回を重ねて進める。
// 回と回のあいだは、既存の再開経路（resumeRunId）でつなぐ。この部品は画面を持たない：
// 依頼文の組み立て、返答からの段取りと「完了／続きあり」の読み取り、次にすることの判断だけを行う。
//
// 安全の線（所有者の決定）：
//   - 続きの回は、最初に利用者が許した権限のまま始める。権限を足すことはしない。
//   - 回数には上限がある。承認待ち・失敗・中断・利用者の停止で止まる。
//   - AI が「完了」も「続きあり」も言わなかったら、続けない（黙って回し続けない）。

/** 1つの目標で自動的に始める回の上限（最初の回を含む）。 */
export const GOAL_MAX_ROUNDS = 5;

/** 依頼文のうち、利用者が書いた目標と、Hub が足した指示とを分ける行。画面には上だけを出す。 */
export const GOAL_INSTRUCTION_MARK = "――― Hub からの進め方の指示 ―――";

const INSTRUCTIONS = [
  GOAL_INSTRUCTION_MARK,
  "上は達成したい目標です。次の進め方を守ってください。",
  "1. 最初に、目標を達成するための段取りを、チェックリスト（「- [ ] 段取り」の形、3〜8個）で書く。",
  "2. 段取りを上から順に実行する。",
  "3. 返答の最後に、段取りの全部をもう一度チェックリストで書く。済んだものは「- [x]」、まだのものは「- [ ]」。",
  "4. そのあとの最後の1行に、状態を書く。全部済んだら「目標の状態: 完了」。まだ残っていれば「目標の状態: 続きあり」。",
  "   人の判断や、こちらからは得られない情報が要るときは「目標の状態: 確認待ち」と書き、その前に何が要るかを書く。",
  "済んでいない段取りを済んだことにしない。確かめていないことを確かめたと書かない。",
].join("\n");

export const GOAL_CONTINUE_PROMPT = [
  "目標の続きを進めてください。まだ済んでいない段取りを上から順に実行します。",
  "返答の最後に、段取りの全部をチェックリスト（済みは「- [x]」、まだは「- [ ]」）で書き、",
  "最後の1行に「目標の状態: 完了」「目標の状態: 続きあり」「目標の状態: 確認待ち」のどれかを書いてください。",
].join("\n");

/** 目標の文から、最初の回の依頼文を作る。目標が先頭なので、一覧や題名には目標がそのまま出る。 */
export function buildGoalPrompt(goal) {
  return `${String(goal ?? "").trim()}\n\n${INSTRUCTIONS}`;
}

/** 依頼文から、利用者が書いた部分だけを取り出す。目標でない依頼文はそのまま返す。 */
export function goalTextOf(prompt) {
  const text = String(prompt ?? "");
  const index = text.indexOf(GOAL_INSTRUCTION_MARK);
  return (index < 0 ? text : text.slice(0, index)).trim();
}

export function isGoalPrompt(prompt) {
  return String(prompt ?? "").includes(GOAL_INSTRUCTION_MARK);
}

/**
 * 返答の中の、最後のチェックリストを読む。
 * 行が続いている一かたまりを1つのチェックリストとみなし、最後のかたまりを使う
 * （最初に書いた段取りではなく、返答の最後に書き直した進み具合を出すため）。
 */
export function parseGoalSteps(output) {
  const blocks = [];
  let current = null;
  for (const line of String(output ?? "").split(/\r?\n/u)) {
    const match = /^\s*(?:[-*]|\d+[.)])\s*\[([ xX✓✔])\]\s*(.+?)\s*$/u.exec(line);
    if (match) {
      if (!current) { current = []; blocks.push(current); }
      current.push({ text: match[2].slice(0, 200), done: match[1] !== " " });
    } else if (line.trim() !== "") {
      current = null;
    }
  }
  return (blocks.at(-1) ?? []).slice(0, 12);
}

/** 返答の最後の「目標の状態:」の行を読む。無ければ null。 */
export function parseGoalVerdict(output) {
  const lines = String(output ?? "").split(/\r?\n/u).map((line) => line.trim()).filter(Boolean);
  for (let index = lines.length - 1; index >= 0 && index >= lines.length - 6; index -= 1) {
    const match = /目標の状態\s*[:：]\s*\**\s*(完了|続きあり|確認待ち)/u.exec(lines[index]);
    if (match) return { 完了: "done", 続きあり: "continue", 確認待ち: "needs_user" }[match[1]];
  }
  return null;
}

/**
 * 回が終わったあと、次にすることを決める。
 * 返り値の type：
 *   wait      まだ動いている、または承認待ち。何もしない。
 *   continue  次の回を自動で始める。
 *   finish    目標は完了。
 *   stop      止まる。reason を利用者に見せる。
 */
export function nextGoalAction({ rounds, run, pendingActions = 0, stoppedByUser = false, maxRounds = GOAL_MAX_ROUNDS }) {
  if (stoppedByUser) return { type: "stop", reason: "止めました" };
  if (!run) return { type: "stop", reason: "実行が見つかりません" };
  if (pendingActions > 0) return { type: "wait" };
  if (run.status === "running") return { type: "wait" };
  if (run.status === "cancelled") return { type: "stop", reason: "中断しました" };
  if (run.status !== "done") return { type: "stop", reason: "途中で失敗しました" };
  if (run.verification?.status === "failed") return { type: "stop", reason: "指定の検証に合格しませんでした" };
  const verdict = parseGoalVerdict(run.finalOutput);
  const steps = parseGoalSteps(run.finalOutput);
  if (verdict === "done") {
    // 「完了」と言いながら段取りが残っているなら、完了として扱わない。
    if (steps.some((step) => !step.done)) return { type: "stop", reason: "AI は完了と報告しましたが、済んでいない段取りが残っています" };
    return { type: "finish" };
  }
  if (verdict === "needs_user") return { type: "stop", reason: "確認が要ります" };
  if (verdict !== "continue") return { type: "stop", reason: "AI が進み具合を報告しませんでした" };
  if (rounds >= maxRounds) return { type: "stop", reason: `自動で続ける上限（${maxRounds}回）に達しました` };
  return { type: "continue" };
}

/**
 * 目標の状態を持つ小さな置き場。1つの画面で進められる目標は1つ（実行が1つずつなので）。
 * storage は localStorage 相当。壊れた値や使えない storage では、空として動く。
 */
export function createGoalStore(storage, key = "hub.ai.goal") {
  const read = () => {
    try {
      const value = JSON.parse(storage?.getItem(key) ?? "null");
      if (!value || typeof value !== "object" || typeof value.text !== "string" || !Array.isArray(value.runIds)) return null;
      return value;
    } catch { return null; }
  };
  const write = (goal) => {
    try { if (goal) storage?.setItem(key, JSON.stringify(goal)); else storage?.removeItem(key); } catch { /* 保存できなくても動く */ }
  };
  let goal = read();
  return {
    get: () => goal,
    /** 新しい目標を始める。form は続きの回で同じ権限・同じモデルを使うための控え。 */
    begin(text, runId, form) {
      goal = { text: String(text).trim(), runIds: [runId], status: "active", reason: "", form };
      write(goal);
      return goal;
    },
    addRound(runId) {
      if (!goal || goal.runIds.includes(runId)) return goal;
      goal = { ...goal, runIds: [...goal.runIds, runId] };
      write(goal);
      return goal;
    },
    settle(status, reason = "") {
      if (!goal) return null;
      goal = { ...goal, status, reason };
      write(goal);
      return goal;
    },
    clear() { goal = null; write(null); },
  };
}
