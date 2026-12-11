// 作業の計画欄（純粋な部品）。AI が立てた計画（やることリスト）を上に出し、いまの手順を示し、
// 道具の呼び出しはそれが起きた手順の下にたたむ。計画は window の `pi-work:plan` から来る（別の担当が足す）。
//   detail: { runId, items: [{ id, text, status: 'pending' | 'in_progress' | 'done' }] }
// 来なければ何も出さず、従来の道具の一覧のままにする。

export const PLAN_STATUSES = Object.freeze(['pending', 'in_progress', 'done']);
const MAX_ITEMS = 50, MAX_TEXT = 200, MAX_RUNS = 20;
const control = /[\u0000-\u001f\u007f-\u009f]/g;

/// 受け取った形が違えば null。1件でも壊れていれば計画ごと捨てる（途中までの計画を出さない）。
export function normalizePlan(detail) {
  if (detail === null || typeof detail !== 'object' || Array.isArray(detail)) return null;
  const runId = typeof detail.runId === 'string' ? detail.runId.trim() : '';
  if (!runId || runId.length > 128 || !Array.isArray(detail.items) || detail.items.length === 0 || detail.items.length > MAX_ITEMS) return null;
  const ids = new Set(), items = [];
  for (const raw of detail.items) {
    if (raw === null || typeof raw !== 'object' || Array.isArray(raw)) return null;
    const id = typeof raw.id === 'string' || Number.isSafeInteger(raw.id) ? String(raw.id) : '';
    const text = typeof raw.text === 'string' ? raw.text.replace(control, ' ').replace(/\s+/g, ' ').trim() : '';
    if (!id || id.length > 64 || ids.has(id) || !text) return null;
    ids.add(id);
    items.push({ id, text: [...text].length > MAX_TEXT ? `${[...text].slice(0, MAX_TEXT - 1).join('')}…` : text, status: PLAN_STATUSES.includes(raw.status) ? raw.status : 'pending' });
  }
  return { runId, items };
}

/// 計画の置き場。手順が「始まった」ときの道具の数と時刻を覚え、道具をどの手順の下に畳むかの根拠にする。
export function createPlanStore({ now = Date.now } = {}) {
  const plans = new Map();
  let version = 0;
  return {
    get version() { return version; },
    get(runId) { return plans.get(runId) ?? null; },
    /// callCount = その時点で見えている道具の呼び出しの数。変わったときだけ true。
    update(detail, callCount = 0) {
      const plan = normalizePlan(detail);
      if (!plan) return false;
      const before = plans.get(plan.runId)?.items ?? [];
      const at = now();
      const items = plan.items.map((item) => {
        const old = before.find((candidate) => candidate.id === item.id);
        const started = item.status !== 'pending';
        return {
          ...item,
          startCalls: old?.startCalls ?? (started ? Math.max(0, callCount) : null),
          startedAt: old?.startedAt ?? (started ? at : null),
          doneAt: item.status === 'done' ? old?.doneAt ?? at : null
        };
      });
      if (JSON.stringify(items) === JSON.stringify(before)) return false;
      plans.delete(plan.runId); plans.set(plan.runId, { runId: plan.runId, items });
      while (plans.size > MAX_RUNS) plans.delete(plans.keys().next().value);
      version += 1;
      return true;
    }
  };
}

/// 道具の呼び出し i(0..count-1) を、時間の順に、始まっている手順のうち最後に始まったものへ割り当てる。
/// どの手順より前の呼び出しは null（計画の外）。同じ時点で始まった手順が並ぶときは、後ろの手順に入れる。
export function assignCalls(items, count) {
  const result = [];
  for (let i = 0; i < count; i++) {
    let best = null;
    for (const item of items) if (item.startCalls !== null && item.startCalls <= i && (best === null || item.startCalls >= best.startCalls)) best = item;
    result.push(best ? best.id : null);
  }
  return result;
}

export const currentStep = (items) => items.find((item) => item.status === 'in_progress') ?? null;
export const planProgress = (items) => ({ done: items.filter((item) => item.status === 'done').length, total: items.length });

const MARK = { done: '✓', in_progress: '', pending: '' };
/// 計画欄。trace は toolRowsEl が作った <ul class="piw-trace">（li が道具1件）。li を手順の下へ移して返す。
export function renderPlan({ document, items, trace = null, live = false, now = Date.now(), formatDuration = () => '' }) {
  const lis = trace ? [...trace.children] : [];
  const owner = assignCalls(items, lis.length);
  const root = document.createElement('section');
  root.className = 'piw-plan'; root.setAttribute('aria-label', '計画');
  const { done, total } = planProgress(items);
  const head = document.createElement('p'); head.className = 'piw-plan-head';
  head.textContent = `${done}/${total}`;
  head.title = `${total} 手順のうち ${done} 完了`;
  root.append(head);
  const loose = lis.filter((_, index) => owner[index] === null);
  if (loose.length) { const ul = document.createElement('ul'); ul.className = 'piw-trace'; ul.append(...loose); root.append(ul); }
  const list = document.createElement('ol'); list.className = 'piw-plan-steps';
  for (const item of items) {
    const mine = lis.filter((_, index) => owner[index] === item.id);
    const current = item.status === 'in_progress';
    const li = document.createElement('li'); li.className = 'piw-step'; li.dataset.status = item.status;
    if (current) li.setAttribute('aria-current', 'step');
    const mark = document.createElement('span'); mark.className = 'piw-step-mark'; mark.textContent = MARK[item.status]; mark.setAttribute('aria-hidden', 'true');
    const text = document.createElement('span'); text.className = 'piw-step-text'; text.textContent = item.text; text.title = item.text;
    const time = document.createElement('span'); time.className = 'piw-step-time';
    const stamp = item.startedAt === null ? '' : formatDuration((item.doneAt ?? (live ? now : item.startedAt)) - item.startedAt);
    time.textContent = item.status === 'pending' ? '' : stamp;
    if (!mine.length) {
      const row = document.createElement('div'); row.className = 'piw-step-row'; row.append(mark, text, time);
      li.append(row);
    } else {
      const details = document.createElement('details'); details.className = 'piw-step-calls';
      details.dataset.detailKey = `step:${item.id}`; details.dataset.autoOpen = current && live ? '1' : '0'; details.open = current && live;
      const summary = document.createElement('summary'); summary.className = 'piw-step-row';
      const count = document.createElement('span'); count.className = 'piw-step-count'; count.textContent = String(mine.length); count.title = `道具 ${mine.length} 件`;
      const chevron = document.createElement('span'); chevron.className = 'piw-chevron'; chevron.setAttribute('aria-hidden', 'true');
      summary.append(mark, text, time, count, chevron);
      const ul = document.createElement('ul'); ul.className = 'piw-trace'; ul.append(...mine);
      details.append(summary, ul); li.append(details);
    }
    list.append(li);
  }
  root.append(list);
  return root;
}
