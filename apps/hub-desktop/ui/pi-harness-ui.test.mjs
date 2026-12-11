import { createAiDraftStore, normalizeDraft, renderDraftCards } from './pi-work-ai-drafts.mjs';
import { approvalDetailLine } from './pi-approval.mjs';
import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createRequire } from 'node:module';
import { assignCalls, createPlanStore, currentStep, normalizePlan, planProgress, renderPlan } from './pi-work-plan.mjs';
import { createChangeSummary, lineDelta, renderChangeSummary } from './pi-changes-summary.mjs';
import { bindOtherMenu, placeMenu } from './pi-other-menu.mjs';
import { createPiModelPicker } from './pi-model-picker.mjs';
import { renderPiWorkHistory } from './pi-work-history.mjs';
import { PI_WORK_MAX_PROMPT_CHARS } from './pi-work.mjs';
const { JSDOM } = createRequire(process.env.HUB_TEST_PACKAGE ?? new URL('../../../package.json', import.meta.url))('jsdom');
const doc = (html = '<body></body>') => new JSDOM(html, { pretendToBeVisual: true });
const fmt = (ms) => `${Math.round(ms / 1000)}秒`;
const items = [{ id: 'a', text: '読む', status: 'done' }, { id: 'b', text: '直す', status: 'in_progress' }, { id: 'c', text: '確かめる', status: 'pending' }];

test('prompt limit is 16000 in the UI constant', () => assert.equal(PI_WORK_MAX_PROMPT_CHARS, 16000));

test('normalizePlan accepts the event shape and drops anything malformed', () => {
  assert.deepEqual(normalizePlan({ runId: 'r', items })?.items.map((i) => i.status), ['done', 'in_progress', 'pending']);
  assert.equal(normalizePlan({ runId: 'r', items: [{ id: 'a', text: 'x', status: 'weird' }] }).items[0].status, 'pending');
  for (const bad of [null, [], {}, { runId: 'r' }, { runId: 'r', items: [] }, { runId: '', items }, { runId: 'r', items: [{ id: 'a', text: ' ' }] },
    { runId: 'r', items: [{ id: 'a', text: 'x' }, { id: 'a', text: 'y' }] }, { runId: 'r', items: ['x'] }, { runId: 'r', items: Array.from({ length: 51 }, (_, i) => ({ id: String(i), text: 't' })) }]) assert.equal(normalizePlan(bad), null);
  assert.equal([...normalizePlan({ runId: 'r', items: [{ id: 'a', text: 'あ'.repeat(500) }] }).items[0].text].length, 200);
  assert.equal(normalizePlan({ runId: 'r', items: [{ id: 'a', text: 'a\u0000b\nc' }] }).items[0].text, 'a b c');
});

test('plan store remembers when each step started and ignores a no-op update', () => {
  let clock = 1000; const store = createPlanStore({ now: () => clock });
  assert.equal(store.update({ runId: 'r', items: [{ id: 'a', text: 'x', status: 'in_progress' }, { id: 'b', text: 'y', status: 'pending' }] }, 2), true);
  assert.equal(store.get('r').items[0].startCalls, 2); assert.equal(store.get('r').items[1].startCalls, null);
  const version = store.version; clock = 5000;
  assert.equal(store.update({ runId: 'r', items: [{ id: 'a', text: 'x', status: 'in_progress' }, { id: 'b', text: 'y', status: 'pending' }] }, 9), false);
  assert.equal(store.version, version);
  assert.equal(store.update({ runId: 'r', items: [{ id: 'a', text: 'x', status: 'done' }, { id: 'b', text: 'y', status: 'in_progress' }] }, 5), true);
  const [a, b] = store.get('r').items;
  assert.deepEqual([a.startCalls, a.doneAt, b.startCalls, b.startedAt], [2, 5000, 5, 5000]);
  assert.equal(store.update('garbage', 0), false); assert.equal(store.get('missing'), null);
});

test('assignCalls puts each call under the latest step started by then, in time order', () => {
  const steps = [{ id: 'a', startCalls: 1 }, { id: 'b', startCalls: 3 }, { id: 'c', startCalls: null }];
  assert.deepEqual(assignCalls(steps, 6), [null, 'a', 'a', 'b', 'b', 'b']);
  assert.deepEqual(assignCalls([{ id: 'a', startCalls: 0 }, { id: 'b', startCalls: 0 }], 2), ['b', 'b']);
  assert.deepEqual(assignCalls(steps, 0), []);
});

const trace = (document, n) => { const ul = document.createElement('ul'); ul.className = 'piw-trace'; for (let i = 0; i < n; i++) { const li = document.createElement('li'); li.textContent = `call${i}`; ul.append(li); } return ul; };
test('renderPlan highlights the current step and collapses tool calls under their step', () => {
  const dom = doc(), d = dom.window.document;
  const planned = [{ id: 'a', text: '読む', status: 'done', startCalls: 0, startedAt: 0, doneAt: 4000 }, { id: 'b', text: '直す', status: 'in_progress', startCalls: 2, startedAt: 4000, doneAt: null }, { id: 'c', text: '確かめる', status: 'pending', startCalls: null, startedAt: null, doneAt: null }];
  const root = renderPlan({ document: d, items: planned, trace: trace(d, 5), live: true, now: 10000, formatDuration: fmt });
  assert.equal(root.querySelector('.piw-plan-head').textContent, '1/3');
  const steps = [...root.querySelectorAll('.piw-step')];
  assert.deepEqual(steps.map((s) => s.dataset.status), ['done', 'in_progress', 'pending']);
  assert.equal(steps[1].getAttribute('aria-current'), 'step'); assert.equal(steps[0].hasAttribute('aria-current'), false);
  const [first, second] = steps.map((s) => s.querySelector('details'));
  assert.equal(first.open, false); assert.equal(second.open, true);
  assert.deepEqual([...first.querySelectorAll('li')].map((l) => l.textContent), ['call0', 'call1']);
  assert.deepEqual([...second.querySelectorAll('li')].map((l) => l.textContent), ['call2', 'call3', 'call4']);
  assert.equal(second.querySelector('.piw-step-count').textContent, '3');
  assert.equal(steps[2].querySelector('details'), null);
  assert.equal(steps[0].querySelector('.piw-step-time').textContent, '4秒'); assert.equal(steps[1].querySelector('.piw-step-time').textContent, '6秒'); assert.equal(steps[2].querySelector('.piw-step-time').textContent, '');
  assert.equal(second.dataset.detailKey, 'step:b'); assert.equal(second.dataset.autoOpen, '1');
  dom.window.close();
});
test('renderPlan keeps calls made before the first step outside the steps, and works with no calls at all', () => {
  const dom = doc(), d = dom.window.document;
  const planned = [{ id: 'a', text: 'x', status: 'in_progress', startCalls: 2, startedAt: 0, doneAt: null }];
  const root = renderPlan({ document: d, items: planned, trace: trace(d, 3), live: false, now: 0, formatDuration: fmt });
  assert.deepEqual([...root.querySelectorAll(':scope > .piw-trace > li')].map((l) => l.textContent), ['call0', 'call1']);
  assert.equal(root.querySelector('details').open, false);
  const bare = renderPlan({ document: d, items: items.map((i) => ({ ...i, startCalls: null, startedAt: null, doneAt: null })), trace: null, live: true, now: 0, formatDuration: fmt });
  assert.equal(bare.querySelectorAll('details').length, 0); assert.equal(bare.querySelectorAll('.piw-step').length, 3);
  assert.equal(currentStep(items).id, 'b'); assert.deepEqual(planProgress(items), { done: 1, total: 3 });
  dom.window.close();
});

test('lineDelta counts added and removed lines', () => {
  assert.deepEqual(lineDelta('', 'a\nb'), { added: 2, removed: 0 });
  assert.deepEqual(lineDelta('a\nb', ''), { added: 0, removed: 2 });
  assert.deepEqual(lineDelta('a\nb\nc', 'a\nX\nc'), { added: 1, removed: 1 });
  assert.deepEqual(lineDelta('a\nb\nc\nd', 'a\nc\nd\ne'), { added: 1, removed: 1 });
  assert.deepEqual(lineDelta('same', 'same'), { added: 0, removed: 0 });
  assert.deepEqual(lineDelta('x\n'.repeat(3000), 'y\n'.repeat(3000)), { added: 3000, removed: 3000 });
});

test('renderChangeSummary shows +/− per file, the overflow count and an open button', () => {
  const dom = doc(), d = dom.window.document; let opened = 0;
  const el = renderChangeSummary({ document: d, rows: [{ path: 'a.ts', added: 3, removed: 1 }, { path: 'b.ts', added: null, removed: null }], total: 7, onOpen: () => opened++ });
  d.body.append(el);
  const rows = [...el.querySelectorAll('.piw-cs-row')];
  assert.equal(rows[0].querySelector('.piw-cs-add').textContent, '+3'); assert.equal(rows[0].querySelector('.piw-cs-del').textContent, '−1');
  assert.equal(rows[1].querySelector('.piw-cs-add'), null);
  assert.equal(el.querySelector('.piw-cs-more').textContent, 'ほか5件');
  el.querySelector('.piw-changes-open').click(); assert.equal(opened, 1);
  assert.equal(el.querySelector('.piw-changes-open').textContent, '変更を見る');
  dom.window.close();
});

const sha = (text) => createHash('sha256').update(text).digest('hex');
const uuid = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
function changedRun(files) {
  return { id: uuid(900), changes: { coverage: 'hub_file_tools', baseline: 'before_first_write', status: 'tracked', reason: null, untrackedCommands: false,
    items: files.map((f, i) => ({ id: uuid(i + 1), path: f.path, kind: f.before === null ? 'created' : 'modified', beforeSha256: f.before === null ? null : sha(f.before), afterSha256: sha(f.after), status: 'available' })) } };
}
test('createChangeSummary reads the diffs of the top 5 files only and fills in the counts', async () => {
  const dom = doc(), d = dom.window.document;
  const files = Array.from({ length: 7 }, (_, i) => ({ path: `src/f${i}.ts`, before: i === 0 ? null : 'a\nb', after: i === 0 ? 'x\ny\nz' : 'a\nc\nd' }));
  const run = changedRun(files); const asked = [];
  const invoke = async (command, args) => {
    asked.push(command); const item = run.changes.items.find((x) => x.id === args.changeId), f = files[run.changes.items.indexOf(item)];
    return { runId: run.id, changeId: item.id, path: item.path, before: f.before ?? '', after: f.after, beforeSha256: item.beforeSha256, afterSha256: item.afterSha256, status: item.status, currentState: 'matches', coverage: 'hub_file_tools', baseline: 'before_first_write' };
  };
  const cache = new Map(), handle = createChangeSummary({ document: d, run, invoke, cache, isCurrent: () => true, onOpen() {} }); d.body.append(handle.element);
  assert.equal(handle.element.querySelectorAll('.piw-cs-row').length, 5); assert.equal(handle.element.querySelector('.piw-cs-add'), null);
  await handle.ready;
  assert.equal(asked.length, 5);
  const rows = [...handle.element.querySelectorAll('.piw-cs-row')].map((r) => r.textContent);
  assert.equal(rows[0], 'src/f0.ts+30'.replace('+30', '+3−0')); assert.equal(rows[1], 'src/f1.ts+2−1');
  assert.equal(handle.element.querySelector('.piw-cs-more').textContent, 'ほか2件');
  assert.ok(d.body.contains(handle.element));
  // 2回目はキャッシュから即座に数が出て、差分は読み直さない
  const again = createChangeSummary({ document: d, run, invoke, cache, isCurrent: () => true }); await again.ready;
  assert.equal(asked.length, 5); assert.ok(again.element.querySelector('.piw-cs-add'));
  dom.window.close();
});
test('createChangeSummary falls back to paths only when a diff cannot be read or the record is invalid', async () => {
  const dom = doc(), d = dom.window.document;
  const run = changedRun([{ path: 'a.ts', before: 'a', after: 'b' }]);
  const failing = createChangeSummary({ document: d, run, invoke: async () => { throw Error('no'); }, isCurrent: () => true }); await failing.ready;
  assert.equal(failing.element.querySelector('.piw-cs-row .piw-cs-path').textContent, 'a.ts'); assert.equal(failing.element.querySelector('.piw-cs-add'), null);
  const broken = createChangeSummary({ document: d, run: { id: 'x', changes: { nope: 1 } }, invoke: async () => ({}), isCurrent: () => true }); await broken.ready;
  assert.equal(broken.element.querySelectorAll('.piw-cs-row').length, 0);
  dom.window.close();
});

test('placeMenu clamps inside the viewport and mirrors for right-to-left', () => {
  const rect = { left: 280, right: 308, top: 10, bottom: 38 }, viewport = { width: 1280, height: 800 };
  assert.deepEqual(placeMenu({ rect, width: 168, height: 140, viewport, rtl: false }), { left: 140, top: 42 });
  assert.deepEqual(placeMenu({ rect, width: 168, height: 140, viewport, rtl: true }), { left: 280, top: 42 });
  assert.equal(placeMenu({ rect: { left: 2, right: 30, top: 10, bottom: 38 }, width: 168, height: 140, viewport, rtl: false }).left, 8);
  assert.equal(placeMenu({ rect: { left: 1250, right: 1278, top: 10, bottom: 38 }, width: 168, height: 140, viewport, rtl: true }).left, 1104);
  assert.equal(placeMenu({ rect: { left: 100, right: 128, top: 760, bottom: 788 }, width: 168, height: 140, viewport, rtl: false }).top, 616);
});
test('the menu opens from either "⋯" button, closes on choice, outside press and Escape, and keeps one owner', () => {
  const dom = doc('<body><button id="a"></button><button id="b"></button><div id="m" hidden><button id="goals">目標</button><button id="ideas">アイデア</button></div><p id="out"></p></body>');
  const d = dom.window.document, menu = d.querySelector('#m'), a = d.querySelector('#a'), b = d.querySelector('#b');
  const bound = bindOtherMenu(d, { menu, triggers: [a, b, null] });
  a.click(); assert.equal(menu.hidden, false); assert.equal(a.getAttribute('aria-expanded'), 'true'); assert.equal(b.getAttribute('aria-expanded'), 'false');
  b.click(); assert.equal(menu.hidden, true);
  b.click(); assert.equal(menu.hidden, false); assert.equal(b.getAttribute('aria-expanded'), 'true');
  d.querySelector('#goals').click(); assert.equal(menu.hidden, true); assert.equal(b.getAttribute('aria-expanded'), 'false');
  a.click(); d.querySelector('#out').dispatchEvent(new dom.window.Event('pointerdown', { bubbles: true })); assert.equal(menu.hidden, true);
  a.click(); d.dispatchEvent(new dom.window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); assert.equal(menu.hidden, true);
  bound.destroy(); a.click(); assert.equal(menu.hidden, true);
  dom.window.close();
});

test('an empty history is one short line with an icon, and the menu items are no longer inside the list', () => {
  const dom = doc(), d = dom.window.document;
  const nodes = renderPiWorkHistory({ document: d, entries: [], groupBy: 'status', onSelect() {} });
  assert.equal(nodes.length, 1);
  assert.equal(nodes[0].className, 'meta piw-history-empty'); assert.ok(nodes[0].querySelector('svg')); assert.equal(nodes[0].textContent, '作業はまだありません');
  dom.window.close();
});

test('the model picker shows the resolved default first and a one-line hint per model, and tolerates no hints', async () => {
  const run = async (hints) => {
    const dom = doc('<body><input id="m"><datalist id="l"></datalist><button id="r"></button><p id="s"></p><button id="chip"><span id="cl"></span></button><div id="pop" hidden><input id="q"><div id="o"></div></div></body>');
    const d = dom.window.document, q = (id) => d.getElementById(id);
    const ui = { chip: q('chip'), chipLabel: q('cl'), popover: q('pop'), search: q('q'), options: q('o') };
    const picker = createPiModelPicker(d, { input: q('m'), list: q('l'), refreshButton: q('r'), status: q('s'), ui, getContext: () => ({ engine: 'pi', key: 'k' }),
      invoke: async () => ({ models: ['a/small', 'b/big', 'c/other'], default: 'b/big', ready: ['a/small', 'b/big', 'c/other'], ...(hints === undefined ? {} : { hints }) }) });
    await picker.ready; ui.chip.click();
    const result = { opts: [...q('o').querySelectorAll('.piw-model-option')].map((n) => ({ model: n.dataset.model, hint: n.querySelector('.piw-model-hint')?.textContent ?? null })) };
    picker.destroy(); dom.window.close(); return result;
  };
  const withHints = await run({ 'b/big': '長い作業向き', 'a/small': '  軽い\n質問  ', 'c/other': 12, 'bad id': 'x' });
  assert.deepEqual(withHints.opts.map((o) => o.model), ['', 'b/big', 'a/small', 'c/other']);
  assert.equal(withHints.opts[0].hint, '長い作業向き'); assert.equal(withHints.opts[1].hint, '長い作業向き'); assert.equal(withHints.opts[2].hint, '軽い 質問'); assert.equal(withHints.opts[3].hint, null);
  const none = await run(undefined); assert.ok(none.opts.every((o) => o.hint === null)); assert.equal(none.opts.length, 4);
  const broken = await run('nope'); assert.ok(broken.opts.every((o) => o.hint === null));
});

test('AI drafts: event and run record merge by id, malformed ones are dropped, cards open without publishing', () => {
  const dom = doc(), d = dom.window.document;
  const good = { id: 'd1', kind: 'post', title: '題', body: '本文', language: 'ja', createdAtMs: 5 };
  assert.deepEqual(normalizeDraft(good), good);
  for (const bad of [null, [], { ...good, kind: 'mail' }, { ...good, body: ' ' }, { ...good, id: '' }, { ...good, title: 'x'.repeat(241) }]) assert.equal(normalizeDraft(bad), null);
  const store = createAiDraftStore();
  assert.equal(store.add({ runId: 'r', draft: good }), true); assert.equal(store.add({ runId: 'r', draft: good }), false); assert.equal(store.add({ runId: 'r', draft: { ...good, kind: 'x' } }), false);
  const run = { id: 'r', drafts: [good, { ...good, id: 'd2', kind: 'article', title: '' }, 'junk'] };
  assert.deepEqual(store.of(run).map((x) => x.id), ['d1', 'd2']);
  let opened = null;
  const root = renderDraftCards({ document: d, drafts: store.of(run), onOpen: (x) => { opened = x; } });
  const buttons = [...root.querySelectorAll('button')];
  assert.deepEqual(buttons.map((b) => b.textContent), ['下書きを開く', '下書きを開く']);
  assert.equal(root.querySelectorAll('.piw-draft-title')[1].textContent, '本文');
  buttons[1].click(); assert.equal(opened.kind, 'article');
  dom.window.close();
});

test('approval detail lines: browser as origin · action · label with the URL as tooltip, draft as its title', () => {
  assert.deepEqual(approvalDetailLine({ kind: 'browser', action: 'click', origin: 'https://example.com', url: 'https://example.com/a?b=1', label: '送信前の確認', role: 'button' }), { text: 'https://example.com · 押す · 送信前の確認', title: 'https://example.com/a?b=1' });
  assert.equal(approvalDetailLine({ kind: 'browser', action: 'open', origin: 'https://x.test', url: 'https://x.test/' }).text, 'https://x.test · 開く');
  assert.deepEqual(approvalDetailLine({ kind: 'draft', title: ' 週報 ' }), { text: '週報', title: '' });
  for (const other of [null, {}, { kind: 'browser' }, { kind: 'draft', title: '' }, { path: 'a' }]) assert.equal(approvalDetailLine(other), null);
});
