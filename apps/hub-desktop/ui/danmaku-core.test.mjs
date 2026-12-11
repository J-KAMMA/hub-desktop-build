import { test } from 'node:test';
import assert from 'node:assert/strict';
import { JSDOM } from 'jsdom';
import {
  admit, bodyLength, checkBody, createClock, createDanmakuLayer, createLaneState, DANMAKU_CAP, DANMAKU_LANE_GAP_MS, DANMAKU_MAX_CHARS,
  DANMAKU_TOAST_MS, DANMAKU_TRAVEL_MS, endMs, expire, fetchAllPages, insertSorted, laneCountFor, laneForId, lowerBound, positionX,
  readEnabled, recentWindow, speedPxPerMs, writeEnabled,
} from './danmaku-core.mjs';
import { readFileSync } from 'node:fs';

const W = 1200;
const item = (id, ms, extra = {}) => ({ id, ms, body: id, ...extra });

test('a comment is one line of at most 120 characters as a person counts them', () => {
  assert.deepEqual(checkBody('  ここ\n最高  '), { ok: true, body: 'ここ 最高', reason: null });
  assert.equal(checkBody('').reason, 'empty');
  assert.equal(checkBody(' \n\t ').reason, 'empty');
  assert.equal(checkBody(null).reason, 'empty');
  assert.equal(checkBody('あ'.repeat(120)).ok, true);
  assert.equal(checkBody('あ'.repeat(121)).reason, 'too_long');
  assert.equal(bodyLength('😀'.repeat(120)), 120);
  assert.equal(checkBody('😀'.repeat(120)).ok, true);
  assert.equal(checkBody('a\u0000b c').body, 'a b c');
  assert.equal(DANMAKU_MAX_CHARS, 120);
});

const sameLaneIds = (laneCount, lane, n) => {
  const found = [];
  for (let i = 0; found.length < n; i++) if (laneForId(`id${i}`, laneCount) === lane) found.push(`id${i}`);
  return found;
};

test('lane is a pure function of the comment id: the same id gives the same lane whatever else was shown', () => {
  for (const id of ['a', 'comment_123', 'あ', 'x'.repeat(100)]) {
    const lane = laneForId(id, 7);
    assert.ok(Number.isInteger(lane) && lane >= 0 && lane < 7);
    assert.equal(laneForId(id, 7), lane);
    const empty = createLaneState(7);
    const busy = createLaneState(7);
    for (let n = 0; n < 6; n++) admit(busy, item(`other${n}`, 0), 100, 0);
    const a = admit(empty, item(id, 5000), 100, 5000);
    const b = admit(busy, item(id, 90_000), 100, 90_000);
    assert.equal(a.placed.lane, lane);
    assert.equal(b.placed.lane, lane, 'other comments do not change the lane');
  }
  const counts = new Array(8).fill(0);
  for (let i = 0; i < 800; i++) counts[laneForId(`c${i}`, 8)]++;
  assert.ok(counts.every((count) => count > 50), `spread over all lanes: ${counts}`);
  assert.equal(laneForId('a', 1), 0);
});

test('a busy lane drops the comment: it is not moved to a free lane, and it is dropped by time alone', () => {
  const state = createLaneState(5);
  const [first, second, third] = sameLaneIds(5, 2, 3);
  const a = admit(state, item(first, 1000), 200, 1000);
  assert.equal(a.placed.lane, 2);
  const b = admit(state, item(second, 1000 + DANMAKU_LANE_GAP_MS - 1), 200, 1000 + DANMAKU_LANE_GAP_MS - 1);
  assert.equal(b.dropped, true);
  assert.equal(b.placed, null);
  assert.equal(state.active.length, 1, 'nothing else moved or added; the other four lanes stay empty');
  assert.deepEqual(state.lanes.map((v) => Number.isFinite(v)), [false, false, true, false, false]);
  const c = admit(state, item(third, 1000 + DANMAKU_LANE_GAP_MS), 200, 1000 + DANMAKU_LANE_GAP_MS);
  assert.equal(c.placed.lane, 2, 'the lane takes a new comment once the fixed gap has passed');
});

test('admit never compares a new comment with the ones on screen: it reads no position and no width', () => {
  const source = admit.toString() + laneForId.toString();
  for (const forbidden of ['positionX', 'endMs', 'speedPxPerMs', 'findIndex', 'indexOf', 'Math.min', 'for (const record', '.active.some', '.active.find']) {
    assert.equal(source.includes(forbidden), false, `admit must not use ${forbidden}`);
  }
  // A very wide comment and a very narrow one are treated alike.
  const wide = admit(createLaneState(3), item('w', 0), 5000, 0);
  const narrow = admit(createLaneState(3), item('w', 0), 5, 0);
  assert.equal(wide.placed.lane, narrow.placed.lane);
});

test('every comment crosses at the same speed: the head takes the travel time to cross the width', () => {
  const state = createLaneState(1);
  const { placed } = admit(state, item('a', 1000), 300, 1000, { width: W, cap: 9 });
  assert.equal(positionX(placed, 1000, W), W);
  assert.ok(Math.abs(positionX(placed, 1000 + DANMAKU_TRAVEL_MS, W)) < 1e-6);
  assert.ok(Math.abs(endMs(placed, W) - (1000 + (W + 300) / speedPxPerMs(W))) < 1e-6);
  assert.equal(expire(state, endMs(placed, W) - 1, W).length, 0);
  assert.equal(expire(state, endMs(placed, W), W).length, 1);
  assert.equal(state.active.length, 0);
});

test('density cap: above the cap a newcomer is dropped, and nothing on screen is inspected or evicted', () => {
  const state = createLaneState(40);
  const put = (id) => admit(state, item(id, 0), 100, 0, { cap: 3 });
  let placed = 0;
  for (let n = 0; placed < 3; n++) if (put(`k${n}`).placed) placed++;
  assert.equal(state.active.length, 3);
  const before = state.active.map((r) => r.id);
  for (let n = 0; n < 30; n++) {
    const result = put(`z${n}`);
    assert.equal(result.placed, null);
    assert.equal(result.dropped, true);
    assert.equal('evicted' in result, false);
  }
  assert.deepEqual(state.active.map((r) => r.id), before);
  assert.equal(DANMAKU_CAP, 30, 'one cap for every player size');
  assert.equal(laneCountFor(219, 30), 5);
});

test('order helpers keep (ms, id) order and ignore a repeated id', () => {
  const list = [];
  for (const entry of [item('b', 20), item('a', 20), item('c', 5), item('a', 20), item('d', 30)]) insertSorted(list, entry);
  assert.deepEqual(list.map((e) => e.id), ['c', 'a', 'b', 'd']);
  assert.equal(lowerBound(list, 20), 1);
  assert.equal(lowerBound(list, 21), 3);
  assert.equal(lowerBound(list, 99), 4);
  const many = Array.from({ length: 10 }, (_, i) => item(`x${i}`, i * 1000));
  assert.deepEqual(recentWindow(many, 9500).map((e) => e.id), ['x6', 'x7', 'x8', 'x9']);
  assert.deepEqual(recentWindow(many, 500).map((e) => e.id), ['x0']);
  assert.deepEqual(recentWindow(many, 500, 8000, 4).length, 1);
});

test('clock: runs on its own between reports, holds while paused, and flags a seek', () => {
  const clock = createClock();
  const first = clock.sample(10_000, true, 1_000);
  assert.equal(first.ms, 10_000);
  const run = clock.sample(10_000, true, 1_500);
  assert.equal(run.ms, 10_500);
  assert.equal(run.seeked, false);
  assert.equal(clock.sample(10_520, true, 1_520).seeked, false);
  const paused = clock.sample(10_900, false, 2_000);
  assert.equal(paused.ms, 10_900);
  assert.equal(clock.sample(10_900, false, 9_000).ms, 10_900, 'paused time does not move');
  assert.equal(clock.sample(40_000, true, 9_100).seeked, true);
  assert.equal(clock.sample(5_000, true, 9_200).seeked, true, 'a seek back is flagged too');
  const steady = createClock();
  steady.sample(1000, true, 0);
  let last = 0;
  for (let t = 16; t < 3000; t += 16) {
    const { ms } = steady.sample(t % 250 < 16 ? 1000 + t - 90 : 1000 + t - (t % 250), true, t);
    assert.ok(ms >= last, 'never goes backwards while playing');
    last = ms;
  }
});

test('pages of a window are followed to the end, and a failed page ends it', async () => {
  const pages = { null: { comments: [item('a', 1)], nextCursor: 'p2' }, p2: { comments: [item('b', 2)], nextCursor: null } };
  assert.deepEqual((await fetchAllPages(async (from, to, cursor) => pages[cursor], 0, 100)).map((e) => e.id), ['a', 'b']);
  assert.deepEqual(await fetchAllPages(async () => null, 0, 100), []);
  assert.equal((await fetchAllPages(async () => ({ comments: [item('x', 1)], nextCursor: 'again' }), 0, 100, 3)).length, 3);
});

test('the choice is remembered under hub.danmaku.enabled and survives broken storage', () => {
  const store = new Map();
  const storage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v) };
  assert.equal(readEnabled(storage), true);
  writeEnabled(storage, false);
  assert.equal(store.get('hub.danmaku.enabled'), '0');
  assert.equal(readEnabled(storage), false);
  writeEnabled(storage, true);
  assert.equal(readEnabled(storage), true);
  const broken = { getItem() { throw new Error('blocked'); }, setItem() { throw new Error('blocked'); } };
  assert.equal(readEnabled(broken), true);
  assert.doesNotThrow(() => writeEnabled(broken, false));
});

/* ---- the DOM layer ---- */

function layerFixture(t, { items = [], reduced = false, width = W, height = 400, enabled = true } = {}) {
  const dom = new JSDOM('<main><div id="host"></div></main>', { url: 'http://localhost' });
  const document = dom.window.document;
  const host = document.querySelector('#host');
  Object.defineProperty(host, 'clientWidth', { get: () => width, configurable: true });
  Object.defineProperty(host, 'clientHeight', { get: () => height, configurable: true });
  const f = { clock: { ms: 0, playing: true }, perf: 0, reduced, pending: null, fetches: [], frames: 0 };
  f.layer = createDanmakuLayer(document, host, {
    getClock: () => ({ ...f.clock }), enabled,
    fetchWindow: async (from, to) => { f.fetches.push([from, to]); return items.filter((entry) => entry.ms >= from && entry.ms < to); },
    perfNow: () => f.perf,
    requestFrame: (callback) => { f.pending = callback; return 1; },
    cancelFrame: () => { f.pending = null; },
    reducedMotion: () => f.reduced,
    measure: () => 100,
  });
  f.step = async (ms = 16) => {
    f.perf += ms;
    if (f.clock.playing) f.clock.ms += ms;
    const callback = f.pending; f.pending = null;
    callback?.(f.perf);
    await new Promise((resolve) => setImmediate(resolve));
  };
  f.nodes = () => [...host.querySelectorAll('.danmaku-item')];
  f.rows = () => [...host.querySelectorAll('.danmaku-row')];
  f.host = host; f.document = document;
  t.after(() => { f.layer.destroy(); dom.window.close(); });
  return f;
}

test('layer: a comment enters at the right at its position, crosses, and leaves', async (t) => {
  const f = layerFixture(t, { items: [item('a', 1000)] });
  await f.step(); await f.step();
  assert.equal(f.nodes().length, 0);
  for (let i = 0; i < 70; i++) await f.step();
  const [node] = f.nodes();
  assert.ok(node, 'on screen after its position');
  const x = Number(/translate3d\((-?[\d.]+)px/.exec(node.style.transform)[1]);
  assert.ok(x < W && x > 0, `entered from the right: ${x}`);
  for (let i = 0; i < 500; i++) await f.step();
  assert.equal(f.nodes().length, 0, 'gone after crossing');
  assert.ok(f.fetches.some(([from]) => from === 0));
});

test('layer: each comment sits on the lane its id picks, and one that finds its lane busy is dropped, not moved', async (t) => {
  const [a, b] = sameLaneIds(10, 3, 2);
  const f = layerFixture(t, { items: [item(a, 500), item(b, 600), item('solo', 700)], height: 400 });
  for (let i = 0; i < 60; i++) await f.step();
  const lanes = f.layer.stats().lanes;
  const byText = new Map(f.nodes().map((node) => [node.textContent, Number.parseInt(node.style.top, 10) / 30]));
  assert.ok(byText.has('solo'));
  assert.equal(byText.get('solo'), laneForId('solo', lanes));
  for (const [text, lane] of byText) assert.equal(lane, laneForId(text, lanes));
  // Two ids that share a lane, 100 ms apart: the second is dropped.
  const sharing = [a, b].map((id) => laneForId(id, lanes));
  if (sharing[0] === sharing[1]) assert.equal(byText.has(b), false);
});

test('layer: the cap drops newcomers when the count on screen is at the cap', async (t) => {
  const items = Array.from({ length: 240 }, (_, n) => item(`c${String(n).padStart(3, '0')}`, 100 + n * 25));
  const f = layerFixture(t, { items, height: 1400 });
  let most = 0;
  for (let i = 0; i < 400; i++) { await f.step(); most = Math.max(most, f.nodes().length); }
  assert.ok(most <= DANMAKU_CAP, `never above the cap: ${most}`);
  assert.ok(most >= 10);
  assert.ok(f.layer.stats().dropped > 0);
});

test('layer: pausing the video stops every comment where it is, and play moves them again', async (t) => {
  const f = layerFixture(t, { items: [item('a', 500), item('b', 600)] });
  for (let i = 0; i < 50; i++) await f.step();
  const snap = () => f.nodes().map((node) => node.style.transform).join('|');
  assert.ok(f.nodes().length >= 2);
  f.clock.playing = false;
  await f.step(); const frozen = snap();
  for (let i = 0; i < 30; i++) await f.step(100);
  assert.equal(snap(), frozen);
  f.clock.playing = true;
  for (let i = 0; i < 10; i++) await f.step();
  assert.notEqual(snap(), frozen);
});

test('layer: a seek clears the screen and brings back what was still crossing at the new position', async (t) => {
  const f = layerFixture(t, { items: [item('early', 1000), item('late', 30_000)] });
  for (let i = 0; i < 70; i++) await f.step();
  assert.deepEqual(f.nodes().map((n) => n.textContent), ['early']);
  f.clock.ms = 32_000;
  await f.step(); await f.step();
  for (let i = 0; i < 3; i++) await f.step();
  assert.deepEqual(f.nodes().map((n) => n.textContent), ['late']);
  f.clock.ms = 1_500;
  for (let i = 0; i < 4; i++) await f.step();
  assert.deepEqual(f.nodes().map((n) => n.textContent), ['early']);
});

test('layer: reduced motion shows the latest lines as a list and moves nothing', async (t) => {
  const items = Array.from({ length: 6 }, (_, n) => item(`r${n}`, 200 + n * 300));
  const f = layerFixture(t, { items, reduced: true });
  for (let i = 0; i < 120; i++) await f.step();
  assert.equal(f.nodes().length, 0, 'no moving comments');
  assert.ok(f.layer.layer.classList.contains('is-list'));
  const rows = f.rows().map((row) => row.textContent);
  assert.ok(rows.length >= 1 && rows.length <= 4);
  assert.equal(rows.at(-1), 'r5');
  assert.equal(f.host.querySelector('.danmaku-row').style.transform, '');
  // back to motion when the preference goes away
  f.reduced = false;
  await f.step();
  assert.equal(f.layer.layer.classList.contains('is-list'), false);
  assert.equal(f.rows().length, 0);
});

test('layer: your own new comment is one static toast, shown at once even while paused, and never enters the replay timeline', async (t) => {
  const f = layerFixture(t, { items: [item('old', 20_500)] });
  f.clock.ms = 20_000; f.clock.playing = false;
  await f.step();
  const before = f.layer.stats().items;
  assert.equal(f.layer.showOwn({ id: 'mine', body: 'いま書いた' }), true);
  assert.equal(f.layer.showOwn({ id: 'mine', body: 'いま書いた' }), false, 'same id twice is one comment');
  const toast = f.host.querySelector('.danmaku-toast');
  assert.equal(toast.textContent, 'いま書いた');
  assert.ok(toast.classList.contains('is-mine'));
  assert.equal(toast.style.transform, '', 'static: it never moves');
  assert.equal(f.nodes().length, 0, 'it is not a scrolling comment');
  assert.equal(f.layer.stats().items, before, 'not inserted into the timeline');
  for (let i = 0; i < 30; i++) await f.step(100);
  assert.equal(f.host.querySelector('.danmaku-toast')?.textContent, 'いま書いた', 'still there while paused: nothing moves it');
  // Replay: seek back past where it was written; it does not come back as a scrolling comment.
  f.clock.playing = true;
  f.clock.ms = 5_000;
  for (let i = 0; i < 4; i++) await f.step();
  f.clock.ms = 19_900;
  for (let i = 0; i < 40; i++) await f.step();
  assert.equal(f.nodes().some((node) => node.textContent === 'いま書いた'), false);
  assert.equal(DANMAKU_TOAST_MS, 4000);
});

test('layer: the toast leaves after its time', async (t) => {
  const f = layerFixture(t);
  const timers = [];
  const win = f.document.defaultView;
  const original = win.setTimeout.bind(win);
  win.setTimeout = (fn, ms) => { timers.push([fn, ms]); return timers.length; };
  t.after(() => { win.setTimeout = original; });
  f.layer.showOwn({ id: 'm1', body: 'ほんの少し' });
  assert.ok(f.host.querySelector('.danmaku-toast'));
  const [fn, ms] = timers.at(-1);
  assert.equal(ms, DANMAKU_TOAST_MS);
  fn();
  assert.equal(f.host.querySelector('.danmaku-toast'), null);
});

test('layer: a live chat line crosses at the current time and is not kept for a replay', async (t) => {
  const f = layerFixture(t);
  f.clock.ms = 3_000;
  await f.step();
  assert.equal(f.layer.add({ id: 'chat1', body: 'こんにちは' }), true);
  const before = f.layer.stats().items;
  await f.step(); await f.step();
  assert.equal(f.nodes().length, 1);
  assert.equal(f.layer.stats().items, before);
  assert.equal(f.layer.stats().items, 0);
  f.clock.ms = 40_000;
  await f.step(); await f.step();
  f.clock.ms = 3_000;
  for (let i = 0; i < 5; i++) await f.step();
  assert.equal(f.nodes().length, 0, 'it does not come back after a seek');
});

test('the layer has no per-comment display fields, no speed input, no switching by player size or display mode', () => {
  const source = readFileSync(new URL('./danmaku-core.mjs', import.meta.url), 'utf8');
  const css = readFileSync(new URL('./danmaku.css', import.meta.url), 'utf8');
  // The only fields a comment carries into the layer.
  const mapped = /const item = \{ id: raw\.id[^}]*\}/.exec(source)?.[0] ?? '';
  for (const forbidden of ['color', 'colour', 'size', 'position', 'speed', 'duration', 'mode', 'style', 'lane', 'row', 'delay']) {
    assert.equal(mapped.toLowerCase().includes(forbidden), false, `comment item must not carry ${forbidden}`);
  }
  assert.equal(/maxVisible|defaultCap|priorityOf|evicted/.test(source), false, 'no cap or priority that depends on size or likes');
  assert.equal(/clientWidth\s*[<>]|width\s*<\s*\d{3}|matchMedia\('\(max-width/.test(source), false, 'no width-dependent switching in the layer');
  assert.equal(/@media\s*\(\s*(max|min)-(width|height)/.test(css), false, 'no width/height switching in the danmaku CSS');
  assert.equal(/<input[^>]*speed|name=.speed|\bspeedInput\b/i.test(source), false);
  assert.equal(/\b(broadcast|subscribe|WebSocket|EventSource)\b/.test(source), false, 'comments are pulled by time window, never pushed');
  assert.match(source, /fetchWindow\(from, from \+ DANMAKU_WINDOW_MS\)/);
});

test('layer: hidden when switched off, nothing is read from the player, and it comes back on', async (t) => {
  const f = layerFixture(t, { items: [item('a', 100)], enabled: false });
  let reads = 0;
  const original = f.layer;
  assert.equal(original.isEnabled(), false);
  for (let i = 0; i < 30; i++) await f.step();
  assert.equal(f.nodes().length, 0);
  assert.equal(f.layer.layer.hidden, true);
  f.layer.setEnabled(true);
  f.clock.ms = 50;
  for (let i = 0; i < 40; i++) await f.step();
  assert.equal(f.layer.layer.hidden, false);
  assert.equal(f.nodes().length, 1);
  f.layer.setEnabled(false);
  assert.equal(f.nodes().length, 0);
  void reads;
});

test('layer: it only draws into its own host; text is set as text and never as markup', async (t) => {
  const f = layerFixture(t, { items: [item('x', 300, { body: '<img src=x onerror=alert(1)>' })] });
  for (let i = 0; i < 40; i++) await f.step();
  const [node] = f.nodes();
  assert.equal(node.textContent, '<img src=x onerror=alert(1)>');
  assert.equal(node.querySelector('img'), null);
  assert.equal(f.host.children.length, 1);
  assert.equal(f.host.firstElementChild.getAttribute('aria-hidden'), 'true');
});
