// Time-synced scrolling video comments ("danmaku"): the part that is the same on Hub Web and Hub Desktop.
// Pure layout functions first (lanes, density cap, clock), then one DOM layer that draws them over a player.
// Design-around rules (docs/hub-video-danmaku/PATENT-SCREEN-2026-12-03.md, section 8): a comment's lane is a pure function
// of its id; the layer never compares a new comment with the ones on screen and never moves one to another place; a comment
// that finds its lane busy is dropped; there is one fixed size and one fixed cap; a viewer's own new comment is a static
// toast, not a part of the replay timeline.
// This file is copied byte for byte to apps/hub-desktop/ui/danmaku-core.mjs; lib/danmaku-core.test.ts fails if they differ.
// The layer only reads a clock (the player's current time) and draws into a host element Hub owns. It never touches the
// player, the video or the page the player came from.

/** A comment is at most this long, counted in characters as a person counts them. */
export const DANMAKU_MAX_CHARS = 120;
/** The head of a comment crosses the whole width in this long. Every comment moves at the same speed, so none catches another. */
export const DANMAKU_TRAVEL_MS = 6000;
/** A lane takes a new comment only this long after its previous entry. A busy lane drops the comment; nothing is moved. */
export const DANMAKU_LANE_GAP_MS = 1800;
/** At most this many comments are on screen. Above it, a newcomer is dropped. One value for every player size. */
export const DANMAKU_CAP = 30;
/** The viewer's own new comment stays as a static line this long. */
export const DANMAKU_TOAST_MS = 4000;
/** Comments are fetched one window at a time. */
export const DANMAKU_WINDOW_MS = 60_000;
export const DANMAKU_STORAGE_KEY = 'hub.danmaku.enabled';
const SEEK_JUMP_MS = 1500;
const CLOCK_TOLERANCE_MS = 400;
const LIST_WINDOW_MS = 8000;
const LIST_MAX = 4;

/* ---- text ---- */

export function bodyLength(text) {
  return typeof text === 'string' ? Array.from(text).length : 0;
}

/** One line, collapsed spaces. Returns the cleaned text and whether it may be sent. */
export function checkBody(text) {
  const body = typeof text === 'string' ? text.normalize('NFKC').replace(/[\p{Cc}\p{Zl}\p{Zp}]+/gu, ' ').replace(/\s+/gu, ' ').trim() : '';
  if (!body) return { ok: false, body: '', reason: 'empty' };
  if (bodyLength(body) > DANMAKU_MAX_CHARS) return { ok: false, body, reason: 'too_long' };
  return { ok: true, body, reason: null };
}

/* ---- layout (these mutate the state they are given) ---- */

export function speedPxPerMs(width) {
  return Math.max(1, width) / DANMAKU_TRAVEL_MS;
}

/** The lane of a comment: a hash of its id alone (FNV-1a), so it depends on no other comment. */
export function laneForId(id, laneCount) {
  let hash = 0x811c9dc5;
  const text = String(id);
  for (let i = 0; i < text.length; i++) {
    hash ^= text.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash % Math.max(1, Math.trunc(laneCount) || 1);
}

export function laneCountFor(height, laneHeight, usable = 0.78) {
  return Math.max(1, Math.floor((Math.max(0, height) * usable) / Math.max(1, laneHeight)));
}

export function createLaneState(laneCount) {
  // lanes[n] is the video time of lane n's last entry.
  return { lanes: Array.from({ length: Math.max(1, laneCount) }, () => -Infinity), active: [] };
}

/** Left edge of a comment at `nowMs`. It enters at `width` and leaves when its right edge passes 0. */
export function positionX(record, nowMs, width) {
  return width - (nowMs - record.startMs) * speedPxPerMs(width);
}

export function endMs(record, width) {
  return record.startMs + (width + record.widthPx) / speedPxPerMs(width);
}

export function expire(state, nowMs, width) {
  const gone = [];
  state.active = state.active.filter((record) => {
    if (endMs(record, width) > nowMs) return true;
    gone.push(record);
    return false;
  });
  return gone;
}

/**
 * Try to put a comment on screen. `startMs` is the video time it enters at.
 * The lane comes from the comment's id alone. If that lane took an entry less than DANMAKU_LANE_GAP_MS ago, or the count on
 * screen has reached the cap, the comment is dropped: it is never moved to another lane and nothing on screen is looked at.
 * Returns { placed, dropped }.
 */
export function admit(state, item, widthPx, startMs, { cap = DANMAKU_CAP } = {}) {
  const result = { placed: null, dropped: false };
  if (state.active.length >= cap) { result.dropped = true; return result; }
  const lane = laneForId(item.id, state.lanes.length);
  if (startMs - state.lanes[lane] < DANMAKU_LANE_GAP_MS) { result.dropped = true; return result; }
  const record = { id: item.id, item, lane, startMs, widthPx };
  state.lanes[lane] = startMs;
  state.active.push(record);
  result.placed = record;
  return result;
}

/** Index of the first item at or after `ms` in a list sorted by `ms`. */
export function lowerBound(items, ms) {
  let low = 0, high = items.length;
  while (low < high) {
    const mid = (low + high) >> 1;
    if (items[mid].ms < ms) low = mid + 1; else high = mid;
  }
  return low;
}

/** Insert keeping order by (ms, id); an id already present is ignored. Returns true when added. */
export function insertSorted(items, item) {
  let index = lowerBound(items, item.ms);
  while (index < items.length && items[index].ms === item.ms) {
    if (items[index].id === item.id) return false;
    if (items[index].id > item.id) break;
    index++;
  }
  // The same id may sit later among equal positions.
  for (let i = index; i < items.length && items[i].ms === item.ms; i++) if (items[i].id === item.id) return false;
  items.splice(index, 0, item);
  return true;
}

/** The comments to show as a plain list when motion is reduced: the latest few that were written just before `nowMs`. */
export function recentWindow(items, nowMs, windowMs = LIST_WINDOW_MS, max = LIST_MAX) {
  const end = lowerBound(items, nowMs + 1);
  const from = lowerBound(items, nowMs - windowMs);
  return items.slice(Math.max(from, end - max), end);
}

/* ---- clock ---- */

/**
 * Smooths a player clock that only reports a few times a second. While playing it runs on the local clock; it takes the
 * player's value when the two drift apart, and follows a jump (a seek) at once. Paused, it holds the player's value.
 */
export function createClock() {
  let baseMs = 0, basePerf = 0, lastSource = NaN, shown = 0;
  return {
    sample(sourceMs, playing, perfNow) {
      if (!Number.isFinite(sourceMs)) return { ms: shown, seeked: false };
      if (!playing) {
        const seeked = Math.abs(sourceMs - shown) > SEEK_JUMP_MS || sourceMs < shown - 800;
        baseMs = sourceMs; basePerf = perfNow; lastSource = sourceMs; shown = sourceMs;
        return { ms: shown, seeked };
      }
      let seeked = false;
      if (sourceMs !== lastSource) {
        const diff = sourceMs - (baseMs + (perfNow - basePerf));
        if (Math.abs(diff) > SEEK_JUMP_MS || diff < -800) { seeked = true; baseMs = sourceMs; basePerf = perfNow; }
        else if (Math.abs(diff) > CLOCK_TOLERANCE_MS) { baseMs = sourceMs; basePerf = perfNow; }
        lastSource = sourceMs;
      }
      let ms = baseMs + (perfNow - basePerf);
      if (!seeked && ms < shown) ms = shown;
      shown = ms;
      return { ms, seeked };
    },
    reset(ms = 0) { baseMs = ms; basePerf = 0; lastSource = NaN; shown = ms; },
  };
}

/* ---- the layer ---- */

function reducedMotionNow(win) {
  try { return Boolean(win?.matchMedia?.('(prefers-reduced-motion: reduce)')?.matches); } catch { return false; }
}

/**
 * Draws comments into `host`. `host` is an element Hub owns that sits over the player; it is cleared of everything but
 * the layer. getClock() returns { ms, playing } or null while the player is not ready.
 * fetchWindow(fromMs, toMs) returns every visible comment whose position is in [fromMs, toMs) as { id, ms, body, likes?, mine? }.
 * Nothing here reads or changes the player.
 */
export function createDanmakuLayer(document, host, {
  getClock, fetchWindow = async () => [], enabled = true, laneHeight = 30,
  perfNow = () => (typeof performance === 'object' ? performance.now() : Date.now()),
  requestFrame = (callback) => (document.defaultView?.requestAnimationFrame?.(callback) ?? setTimeout(() => callback(perfNow()), 16)),
  cancelFrame = (handle) => { if (document.defaultView?.cancelAnimationFrame) document.defaultView.cancelAnimationFrame(handle); else clearTimeout(handle); },
  reducedMotion = () => reducedMotionNow(document.defaultView),
  measure = (element) => element.getBoundingClientRect().width,
} = {}) {
  const win = document.defaultView;
  const layer = document.createElement('div');
  layer.className = 'danmaku-layer';
  layer.setAttribute('aria-hidden', 'true');
  const list = document.createElement('ul');
  list.className = 'danmaku-list';
  layer.append(list);
  host.append(layer);

  const items = [];
  const loaded = new Map();
  const nodes = new Map();
  const played = new Set();
  const queue = [];
  const ownShown = new Set();
  const clock = createClock();
  let state = createLaneState(5);
  let cursor = 0, width = 0, height = 0, handle = null, destroyed = false, on = Boolean(enabled), lastMs = -1, listKey = '', lastReduced = false;
  const stats = { frames: 0, admitted: 0, dropped: 0, fetched: 0 };
  let toast = null, toastTimer = null;

  const size = () => {
    width = host.clientWidth || layer.clientWidth || width;
    height = host.clientHeight || layer.clientHeight || height;
    const lanes = laneCountFor(height || 360, laneHeight);
    if (lanes !== state.lanes.length) { state = createLaneState(lanes); clearNodes(); cursor = lowerBound(items, Math.max(0, lastMs)); }
  };
  const observer = typeof win?.ResizeObserver === 'function' ? new win.ResizeObserver(() => size()) : null;
  observer?.observe(host);

  function clearNodes() {
    for (const node of nodes.values()) node.element.remove();
    nodes.clear();
    state.active = [];
    queue.length = 0;
    state.lanes.fill(-Infinity);
  }

  function clearToast() {
    if (toastTimer !== null) { win?.clearTimeout?.(toastTimer); toastTimer = null; }
    toast?.remove();
    toast = null;
  }

  function windowIndex(ms) { return Math.max(0, Math.floor(ms / DANMAKU_WINDOW_MS)); }
  function ensureWindow(index) {
    if (loaded.has(index) || destroyed) return;
    loaded.set(index, 'loading');
    const from = index * DANMAKU_WINDOW_MS;
    Promise.resolve(fetchWindow(from, from + DANMAKU_WINDOW_MS)).then((got) => {
      if (destroyed) return;
      loaded.set(index, 'done');
      for (const raw of Array.isArray(got) ? got : []) {
        if (!raw || typeof raw.id !== 'string' || !Number.isFinite(raw.ms) || typeof raw.body !== 'string' || !raw.body) continue;
        const item = { id: raw.id, ms: Math.max(0, Math.trunc(raw.ms)), body: Array.from(raw.body).slice(0, DANMAKU_MAX_CHARS).join(''), likes: raw.likes ?? 0, mine: raw.mine === true };
        if (insertSorted(items, item)) stats.fetched++;
      }
      cursor = lowerBound(items, Math.max(0, lastMs));
    }).catch(() => { loaded.delete(index); });
  }

  function place(item, startMs, nowMs) {
    const element = document.createElement('li');
    element.className = `danmaku-item${item.mine ? ' is-mine' : ''}`;
    element.textContent = item.body;
    layer.append(element);
    const widthPx = Math.ceil(measure(element)) || item.body.length * 18;
    const result = admit(state, item, widthPx, startMs);
    if (!result.placed) { element.remove(); stats.dropped++; return; }
    element.style.top = `${result.placed.lane * laneHeight}px`;
    element.style.transform = `translate3d(${width}px,0,0)`;
    nodes.set(item.id, { element, record: result.placed });
    stats.admitted++;
    void nowMs;
  }

  function paintList(nowMs) {
    const recent = recentWindow(items, nowMs);
    const key = recent.map((item) => item.id).join(',');
    if (key === listKey) return;
    listKey = key;
    list.replaceChildren(...recent.map((item) => {
      const row = document.createElement('li');
      row.className = `danmaku-row${item.mine ? ' is-mine' : ''}`;
      row.textContent = item.body;
      return row;
    }));
  }

  function frame() {
    handle = null;
    if (destroyed) return;
    stats.frames++;
    const reading = on ? getClock() : null;
    const reduced = reducedMotion();
    layer.classList.toggle('is-list', reduced);
    layer.hidden = !on;
    if (reading && Number.isFinite(reading.ms)) {
      if (!width || !observer) size();
      const sample = clock.sample(reading.ms, reading.playing !== false, perfNow());
      const nowMs = sample.ms;
      ensureWindow(windowIndex(nowMs));
      if (nowMs % DANMAKU_WINDOW_MS > DANMAKU_WINDOW_MS - 10_000) ensureWindow(windowIndex(nowMs) + 1);
      if (nowMs < DANMAKU_TRAVEL_MS) ensureWindow(0);
      if (windowIndex(nowMs - DANMAKU_TRAVEL_MS) !== windowIndex(nowMs)) ensureWindow(windowIndex(nowMs - DANMAKU_TRAVEL_MS));
      if (reduced) {
        if (!lastReduced) { clearNodes(); }
        queue.length = 0;
        paintList(nowMs);
      } else {
        if (lastReduced) { list.replaceChildren(); listKey = ''; cursor = lowerBound(items, nowMs); }
        if (sample.seeked) {
          clearNodes();
          played.clear();
          // Comments written just before the new position are still crossing the screen: bring them back in order.
          const from = lowerBound(items, nowMs - DANMAKU_TRAVEL_MS);
          cursor = from;
        }
        if (width > 0 && queue.length) {
          // Live chat lines wait here and enter at the current time, even while paused.
          for (const gone of expire(state, nowMs, width)) { nodes.get(gone.id)?.element.remove(); nodes.delete(gone.id); }
          while (queue.length) {
            const item = queue.shift();
            if (!played.has(item.id)) { played.add(item.id); place(item, nowMs, nowMs); }
          }
          for (const { element, record } of nodes.values()) element.style.transform = `translate3d(${Math.round(positionX(record, nowMs, width) * 10) / 10}px,0,0)`;
        }
        if (Math.abs(nowMs - lastMs) >= 0.5 && width > 0) {
          for (const gone of expire(state, nowMs, width)) { nodes.get(gone.id)?.element.remove(); nodes.delete(gone.id); }
          while (cursor < items.length && items[cursor].ms <= nowMs) {
            const item = items[cursor++];
            if (nowMs - item.ms < DANMAKU_TRAVEL_MS && !played.has(item.id)) { played.add(item.id); place(item, item.ms, nowMs); }
          }
          for (const { element, record } of nodes.values()) element.style.transform = `translate3d(${Math.round(positionX(record, nowMs, width) * 10) / 10}px,0,0)`;
        }
      }
      lastReduced = reduced;
      lastMs = nowMs;
    }
    schedule();
  }
  function schedule() { if (!destroyed && handle === null) handle = requestFrame(frame); }
  schedule();

  return {
    layer,
    /**
     * A live chat line: it crosses at the current time. It is not kept, so a seek or a replay never brings it back, and it
     * goes through the same fixed-lane rule as every other comment (a busy lane or the cap drops it).
     */
    add(raw) {
      const item = { id: String(raw.id), ms: 0, body: String(raw.body), likes: 0, mine: raw.mine === true };
      if (played.has(item.id) || queue.some((entry) => entry.id === item.id)) return false;
      queue.push(item);
      return true;
    },
    /**
     * A comment the viewer just wrote, shown once as a short static line. It is not put in the replay timeline: it comes back
     * on a replay only when the comments are fetched again. Returns false for a repeated id.
     */
    showOwn(raw) {
      const id = String(raw.id);
      if (toast?.dataset.id === id || ownShown.has(id)) return false;
      ownShown.add(id);
      clearToast();
      const element = document.createElement('div');
      element.className = 'danmaku-toast is-mine';
      element.dataset.id = id;
      element.textContent = Array.from(String(raw.body)).slice(0, DANMAKU_MAX_CHARS).join('');
      layer.append(element);
      toast = element;
      toastTimer = win?.setTimeout ? win.setTimeout(clearToast, DANMAKU_TOAST_MS) : null;
      return true;
    },
    setEnabled(next) { on = Boolean(next); layer.hidden = !on; if (!on) { clearNodes(); clearToast(); list.replaceChildren(); listKey = ''; } else { cursor = lowerBound(items, Math.max(0, lastMs - DANMAKU_TRAVEL_MS)); } },
    isEnabled: () => on,
    /** Drop everything loaded (the video changed). */
    reset() { items.length = 0; loaded.clear(); played.clear(); queue.length = 0; ownShown.clear(); clearToast(); clearNodes(); list.replaceChildren(); listKey = ''; cursor = 0; lastMs = -1; clock.reset(0); },
    stats: () => ({ ...stats, active: state.active.length, items: items.length, lanes: state.lanes.length }),
    destroy() { destroyed = true; clearToast(); if (handle !== null) cancelFrame(handle); observer?.disconnect(); layer.remove(); },
  };
}

/** Fetches a window page by page through `getPage(fromMs, toMs, cursor)` -> { comments, nextCursor }. */
export async function fetchAllPages(getPage, fromMs, toMs, maxPages = 10) {
  const out = [];
  let cursor = null;
  for (let page = 0; page < maxPages; page++) {
    const got = await getPage(fromMs, toMs, cursor);
    if (!got || !Array.isArray(got.comments)) break;
    out.push(...got.comments);
    cursor = got.nextCursor ?? null;
    if (!cursor) break;
  }
  return out;
}

export function readEnabled(storage) {
  try { return storage?.getItem(DANMAKU_STORAGE_KEY) !== '0'; } catch { return true; }
}
export function writeEnabled(storage, on) {
  try { storage?.setItem(DANMAKU_STORAGE_KEY, on ? '1' : '0'); } catch { /* the choice just is not remembered */ }
}
