// 音楽のラジオ（2026-11-29）。曲・歌手・タグから似た曲を続けて流す。Hub の Web と同じ動きをこの窓でも。
// ここは列の管理だけ。データは hub_detail('music_radio')（Rust の music_radio_path が引数を検べて公開カタログの1本を読む）、
// 再生は共有の YouTube 枠（yt-dock.mjs）。音声の取得・保存・中継はしない。再生できるのは YouTube の埋め込みだけ。
import { youtubeSource } from './music-youtube.mjs';

export const RADIO_REFILL_AT = 3;
/** サーバーに「流した曲」として知らせる件数の上限（Rust 側も200件まで）。 */
export const RADIO_MAX_EXCLUDE = 200;
const MAX_REFILL_FAILURES = 3;
const SEED_KINDS = new Set(['seed', 'artist', 'tag']);
const WORK_ID = /^[A-Za-z0-9:_-]{1,128}$/u;

export const radioWorkKey = (work) => `music:radio:${work.id}`;

/** 始める元。曲は作品のID、歌手とタグは名前。形が違えば null。 */
export function normalizeRadioSeed(seed) {
  if (!seed || typeof seed !== 'object' || !SEED_KINDS.has(seed.kind)) return null;
  if (seed.kind === 'seed') return typeof seed.id === 'string' && WORK_ID.test(seed.id) ? { kind: 'seed', id: seed.id } : null;
  const raw = String(seed.kind === 'artist' ? seed.name ?? '' : seed.tag ?? '').normalize('NFKC').trim();
  const text = seed.kind === 'tag' ? raw.replace(/^[#＃]+/u, '') : raw;
  if (!text || text.length > (seed.kind === 'tag' ? 60 : 120) || /[\u0000-\u001f\u007f]/u.test(text)) return null;
  return seed.kind === 'artist' ? { kind: 'artist', name: text } : { kind: 'tag', tag: text };
}

/** hub_detail の引数：[種類, 値, 流した曲のID（カンマ区切り）]。 */
export function radioDetailIds(seed, exclude = []) {
  const value = seed.kind === 'seed' ? seed.id : seed.kind === 'artist' ? seed.name : seed.tag;
  const recent = exclude.filter((id) => typeof id === 'string' && WORK_ID.test(id)).slice(-RADIO_MAX_EXCLUDE);
  return recent.length ? [seed.kind, value, recent.join(',')] : [seed.kind, value];
}

/**
 * deps:
 *  load(seed, exclude) -> {station:{name}, works, exhausted}   サーバーの1回分（約20曲）
 *  play(work, {station, onEnded, onNext, onUnplayable}) -> boolean   共有の枠で鳴らす。鳴らせなければ false
 *  announce(state)   局が変わったとき（任意）
 */
export function createMusicRadio({ load, play, announce = () => {}, refillAt = RADIO_REFILL_AT }) {
  let seed = null, station = null, queue = [], index = -1, exhausted = false, fetching = false, failures = 0, generation = 0, inPlay = false, pending = null;
  /** これまでに並べた曲のID（古い順）。サーバーへ「もう流した」と知らせる。 */
  let queued = [];
  const state = () => ({ active: station !== null, station, index, length: queue.length, loading: fetching && station === null, currentId: queue[index]?.id ?? null });
  const tell = () => { try { announce(state()); } catch { /* 表示の失敗で列を止めない */ } };

  function stop() {
    generation += 1;
    seed = null; station = null; queue = []; queued = []; index = -1; exhausted = false; fetching = false; failures = 0; inPlay = false; pending = null;
    tell();
  }

  const playable = (works) => (Array.isArray(works) ? works : []).filter((work) => work && typeof work.id === 'string' && youtubeSource(work) !== null && !queued.includes(work.id));

  /** 1回に1本だけ取りに行く。取りに行っている最中に「次」が来たら、その結果を待つ。 */
  function refill() {
    if (pending) return pending;
    if (!seed || exhausted || failures >= MAX_REFILL_FAILURES) return Promise.resolve(false);
    const mine = generation;
    const run = fetchMore(mine).finally(() => { if (pending === run) pending = null; });
    pending = run;
    return run;
  }

  async function fetchMore(mine) {
    fetching = true;
    try {
      const batch = await load(seed, queued);
      if (mine !== generation) return false;
      failures = 0;
      const works = playable(batch?.works);
      if (!works.length || batch?.exhausted) exhausted = true;
      for (const work of works) { queue.push(work); queued.push(work.id); }
      return works.length > 0;
    } catch {
      if (mine === generation) failures += 1;
      return false;
    } finally {
      if (mine === generation) fetching = false;
    }
  }

  /** いまの曲の後ろが少なくなったら足す（3曲を切ったとき）。 */
  const top = () => { if (queue.length - 1 - index <= refillAt) void refill(); };

  function handlers(work) {
    const mine = generation;
    const own = () => mine === generation && queue[index]?.id === work.id;
    return {
      onEnded: () => { if (own()) void next(); },
      onNext: () => { if (own()) void next(); },
      // 再生中に分かった「埋め込みできない」だけここへ来る。鳴らす前の判定は play の戻り値 false で扱う。
      onUnplayable: () => { if (!inPlay && own()) void next(); },
    };
  }

  /** index の曲を鳴らす。鳴らせない曲は飛ばし、足りなければ足す。列の終わりで止める。 */
  async function playFrom(start) {
    const mine = generation;
    for (let at = start; ; at += 1) {
      if (at >= queue.length) {
        if (!(await refill()) || mine !== generation) { if (mine === generation) stop(); return false; }
      }
      const work = queue[at];
      if (!work) { if (mine === generation) stop(); return false; }
      index = at;
      inPlay = true;
      let ok = false;
      try { ok = play(work, { station, ...handlers(work) }) === true; } catch { ok = false; } finally { inPlay = false; }
      if (mine !== generation) return false;
      if (ok) { tell(); top(); return true; }
    }
  }

  async function next() {
    if (!station) return false;
    return playFrom(index + 1);
  }

  async function start(raw) {
    const wanted = normalizeRadioSeed(raw);
    if (!wanted) return false;
    stop();
    const mine = ++generation;
    seed = wanted; fetching = true;
    tell();
    let batch;
    try { batch = await load(wanted, []); } catch { batch = null; }
    if (mine !== generation) return false;
    fetching = false;
    const works = playable(batch?.works);
    if (!works.length || !batch?.station) { seed = null; tell(); return false; }
    station = { name: String(batch.station.name ?? '').slice(0, 80) || 'ラジオ' };
    exhausted = Boolean(batch.exhausted);
    queue = [...works]; queued = works.map((work) => work.id); index = -1;
    return playFrom(0);
  }

  /** 共有の枠の状態を受ける。別のもの（ラジオの曲以外）が鳴り始めた／枠が閉じられたら、局を終える。 */
  function observeDock(dockState) {
    if (!station) return;
    const key = dockState?.key ?? null;
    const mine = queue[index] ? radioWorkKey(queue[index]) : null;
    if (key === null) { if (!inPlay) stop(); return; }
    if (key !== mine && !inPlay) stop();
  }

  return { start, next, stop, observeDock, state, active: () => station !== null };
}

/** 局を始めるボタン。丸い電波の記号と文字。 */
export function radioButton(document, { label = 'ラジオ', className = 'head-action mc-radio', onClick, ariaLabel = '' }) {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = className;
  const NS = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('class', 'radio-icon');
  const path = document.createElementNS(NS, 'path');
  path.setAttribute('d', 'M12 13.2a1.7 1.7 0 1 0 0-3.4 1.7 1.7 0 0 0 0 3.4ZM8.6 15.4a5 5 0 0 1 0-6.8M15.4 8.6a5 5 0 0 1 0 6.8M5.6 18.4a9.2 9.2 0 0 1 0-12.8M18.4 5.6a9.2 9.2 0 0 1 0 12.8');
  svg.append(path);
  const text = document.createElement('span');
  text.textContent = label;
  button.append(svg, text);
  if (ariaLabel) button.setAttribute('aria-label', ariaLabel);
  button.onclick = onClick;
  return button;
}
