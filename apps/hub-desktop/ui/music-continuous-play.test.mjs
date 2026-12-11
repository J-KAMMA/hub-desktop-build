// 一覧から押した曲の続きを、Hub の曲と YouTube の作品を行き来しながら順に流す（2026-12-05 所有者「1曲で止まる」）。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { JSDOM } from 'jsdom';
import * as q from './music-queue.mjs';
import { youtubeSource, createMusicYoutubeSession } from './music-youtube.mjs';
import { planShelfPlayback, loadVariedRecommended, seededRandom, seededShuffle } from './music-home.mjs';
import { createShelfStore } from './music-shelves.mjs';
import { createPlayMode } from './music-play-mode.mjs';

const uuid = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const hub = n => ({ id: `music:${uuid(n)}`, title: `H${n}`, artist: 'a' });
const vid = n => String(n).padStart(11, 'v');
const yt = n => ({ id: `yt${n}`, title: `Y${n}`, artist: 'a', services: [{ provider: 'youtube', url: `https://www.youtube.com/watch?v=${vid(n)}`, embedUrl: `https://www.youtube-nocookie.com/embed/${vid(n)}` }] });
const keys = list => list.map(q.mixedEntryKey);

test('model: mixed list dedupes, converts music: works to Hub tracks, drops unplayable, caps at 200', () => {
  const list = q.buildMixedList([hub(1), yt(1), { ...hub(1) }, { id: 'x', services: [] }, yt(2), hub(2)], null, { isPlayable: e => e.kind === 'track' || youtubeSource(e.work) !== null });
  assert.deepEqual(keys(list), [`t:${uuid(1)}`, 'w:yt1', 'w:yt2', `t:${uuid(2)}`]);
  const big = Array.from({ length: 300 }, (_, i) => yt(i + 1));
  assert.equal(q.buildMixedList(big).length, 200);
  const late = q.buildMixedList(big, big[250]);
  assert.equal(late.length, 50); assert.equal(q.mixedEntryKey(late[0]), 'w:yt251');
});

test('model: adjacent walks across kinds, skips unplayable in both directions, null at the ends or for an unknown key', () => {
  const list = q.buildMixedList([hub(1), yt(1), yt(2), hub(2)]);
  const skip2 = { isPlayable: e => e.kind === 'track' || e.work.id !== 'yt1' };
  assert.equal(q.mixedEntryKey(q.adjacentMixedEntry(list, `t:${uuid(1)}`, 1)), 'w:yt1');
  assert.equal(q.mixedEntryKey(q.adjacentMixedEntry(list, `t:${uuid(1)}`, 1, skip2)), 'w:yt2');
  assert.equal(q.mixedEntryKey(q.adjacentMixedEntry(list, `t:${uuid(2)}`, -1)), 'w:yt2');
  assert.equal(q.adjacentMixedEntry(list, `t:${uuid(2)}`, 1), null);
  assert.equal(q.adjacentMixedEntry(list, `t:${uuid(1)}`, -1), null);
  assert.equal(q.adjacentMixedEntry(list, 'w:nope', 1), null);
});

test('model: queue edits keep external works and mirror the Hub tracks', () => {
  const list = q.buildMixedList([hub(1), yt(1), hub(2)]);
  const queue = q.normalizeMusicQueue([{ id: uuid(1) }, { id: uuid(3) }, { id: uuid(2) }]);
  const next = q.reconcileMixedList(list, queue);
  assert.deepEqual(keys(next), [`t:${uuid(1)}`, `t:${uuid(3)}`, 'w:yt1', `t:${uuid(2)}`]);
  assert.equal(q.mixedMatchesQueue(next, queue), true);
  assert.equal(q.mixedMatchesQueue(list, queue), false);
});

const source = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
const a = source.indexOf('// 続けて再生する一覧。'), b = source.indexOf('function searchMusicCatalog(', a);
assert.ok(a > 0 && b > a);
const block = source.slice(a, b);

function setup(t, { anonymous = false, unplayable = [], playMode = createPlayMode() } = {}) {
  const dom = new JSDOM('<main><div id="panel" hidden></div><div id="bar" hidden></div></main>', { url: 'http://localhost' });
  t.after(() => dom.window.close());
  const { document } = dom.window;
  const log = [], dockCalls = [];
  let playingKey = null, api;
  const bad = new Set(unplayable);
  const dock = {
    play(options) { dockCalls.push(options); if (bad.has(options.id)) { options.onUnplayable?.(options.id); return false; } playingKey = options.key; return true; },
    stop() { playingKey = null; }, isPlaying: key => key === playingKey, release() {}, subscribe() { return () => {}; },
  };
  const musicYoutube = createMusicYoutubeSession({ document, bar: document.getElementById('bar'), hubAsset() {}, dock,
    advance: { step: delta => api.musicListActive() && api.musicStep(delta), has: delta => api.musicListActive() && api.musicHasStep(delta) } });
  const musicPlayer = { queue: [], currentId: null, currentTrack: null, currentIndex: -1 };
  const ctx = {
    musicQueue: q, musicPlayMode: playMode, youtubeSource, youtubeAnonymous: () => anonymous, ytUnplayable: () => ({ has: id => bad.has(id) }),
    musicYoutube, musicPlayer, musicAudio: { pause() { log.push('pause'); } }, musicRadio: { stop() { log.push('radio-stop'); } },
    planShelfPlayback, playPeerMusic() { log.push('peer'); }, peerYoutubeWork: e => ({ id: `peer:${e.id}`, services: [{ provider: 'youtube', url: `https://www.youtube.com/watch?v=${e.youtubeId}` }] }),
    playMusicTrack(track, queue = musicPlayer.queue) {
      log.push(`hub:${track.id.slice(-2)}`);
      musicPlayer.currentTrack = { ...track }; musicPlayer.currentId = track.id;
      musicPlayer.queue = q.normalizeMusicQueue(queue); musicPlayer.currentIndex = musicPlayer.queue.findIndex(x => x.id === track.id);
    },
    openMusicWorkInRail(work) { log.push(`rail:${work.id}`); return musicYoutube.play({ work, panel: document.getElementById('panel') }); },
  };
  vm.createContext(ctx);
  api = vm.runInContext(`let musicList = [];\n${block}\n({ startMusicList, playMusicEntries, playMusicEntry, musicStep, musicHasStep, musicListActive, musicListNeighbor, list: () => musicList, setList: v => { musicList = v; } })`, ctx);
  return { api, log, dockCalls, musicYoutube, musicPlayer, ended: () => dockCalls.at(-1).onEnded() };
}

test('a shelf of YouTube works advances on onEnded and stops at the end', t => {
  const f = setup(t);
  assert.equal(f.api.playMusicEntries([1, 2, 3].map(n => ({ kind: 'work', work: yt(n) }))), true);
  assert.equal(f.musicYoutube.active(), 'yt1');
  f.ended(); assert.equal(f.musicYoutube.active(), 'yt2');
  f.ended(); assert.equal(f.musicYoutube.active(), 'yt3');
  assert.equal(f.musicYoutube.hasNext(), false);
  f.ended(); assert.equal(f.dockCalls.length, 3);
});

test('a mixed list passes from a Hub track to a YouTube work and back, with prev and next walking the same order', t => {
  const f = setup(t);
  const entries = [{ kind: 'track', track: { ...hub(1), id: uuid(1) } }, { kind: 'work', work: yt(1) }, { kind: 'work', work: hub(2) }];
  assert.equal(f.api.playMusicEntries(entries), true);
  assert.deepEqual(f.log, ['radio-stop', 'hub:01']);
  assert.equal(f.api.musicHasStep(1), true); assert.equal(f.api.musicHasStep(-1), false);
  f.api.musicStep(1);                                   // Hub ended -> YouTube
  assert.equal(f.musicYoutube.active(), 'yt1'); assert.ok(f.log.includes('rail:yt1'));
  assert.equal(f.api.musicHasStep(-1), true);
  f.ended();                                            // YouTube ended -> Hub
  assert.equal(f.log.at(-1), 'hub:02'); assert.equal(f.musicPlayer.currentId, uuid(2));
  f.api.musicStep(-1);                                  // previous goes back to YouTube
  assert.equal(f.musicYoutube.active(), 'yt1');
  assert.equal(f.api.musicStep(-1), true); assert.equal(f.log.at(-1), 'hub:01');
});

test('one tap on a list item queues the rest from that point', t => {
  const f = setup(t);
  const items = [yt(1), yt(2), hub(3), yt(4)];
  assert.equal(f.api.startMusicList(items, items[1]), true);
  assert.equal(f.musicYoutube.active(), 'yt2');
  f.ended(); assert.equal(f.log.at(-1), 'hub:03');
  f.api.musicStep(1); assert.equal(f.musicYoutube.active(), 'yt4');
  assert.equal(f.api.musicHasStep(1), false);
});

test('unplayable and anonymous-mode works are skipped, also when only found out while loading', t => {
  const f = setup(t, { unplayable: [vid(2)] });
  const items = [yt(1), yt(2), yt(3)];
  f.api.startMusicList(items, items[0]);
  f.ended(); assert.equal(f.musicYoutube.active(), 'yt3');
  const g = setup(t, { unplayable: [] });
  g.api.startMusicList(items, items[0]);
  g.dockCalls.at(-1).onUnplayable(vid(1)); // embed refused after load: move on
  assert.equal(g.musicYoutube.active(), 'yt2');
  const tor = setup(t, { anonymous: true });
  tor.api.startMusicList([hub(1), yt(1), hub(2)], hub(1));
  tor.api.musicStep(1);
  assert.equal(tor.log.at(-1), 'hub:02'); assert.equal(tor.dockCalls.length, 0);
});

test('a track outside the list leaves the list inactive and the old queue behaviour applies', t => {
  const f = setup(t);
  f.api.startMusicList([hub(1), yt(1), hub(2)], hub(1));
  f.musicPlayer.queue = q.normalizeMusicQueue([{ id: uuid(7) }, { id: uuid(8) }]);
  f.musicPlayer.currentId = uuid(7);
  assert.equal(f.api.musicListActive(), false);
  f.api.musicStep(1); assert.equal(f.log.at(-1), 'hub:08');
});

test('shelf entries that are other-Hub audio-only peers are not queued', t => {
  const f = setup(t);
  assert.equal(f.api.playMusicEntries([{ kind: 'peer', peer: { key: 'k', audioPath: '/a' } }, { kind: 'work', work: yt(1) }]), true);
  assert.ok(f.log.includes('peer'));
});

test('varied recommendations: seeded, deduped, minus recent plays, fail-soft to the first page', async () => {
  const work = n => ({ id: `music:${uuid(n)}`, title: `w${n}` });
  const pages = { 0: { works: [work(1), work(2), work(3)], total: 200 }, 50: { works: [work(3), work(4)] }, 100: { works: [work(5)] }, 150: { works: [work(6)] } };
  const fetchPage = async offset => pages[offset];
  const history = [{ kind: 'track', track: { id: uuid(2) } }];
  const a1 = await loadVariedRecommended({ fetchPage, fetchRadio: async () => ({ works: [work(9)] }), history, seed: 7 });
  const a2 = await loadVariedRecommended({ fetchPage, fetchRadio: async () => ({ works: [work(9)] }), history, seed: 7 });
  assert.deepEqual(a1.map(x => x.id), a2.map(x => x.id));
  assert.equal(new Set(a1.map(x => x.id)).size, a1.length);
  assert.ok(!a1.some(x => x.id === `music:${uuid(2)}`));
  assert.ok(a1.some(x => x.id === `music:${uuid(9)}`));
  const orders = new Set();
  for (let seed = 1; seed < 12; seed++) orders.add((await loadVariedRecommended({ fetchPage, seed })).map(x => x.id).join());
  assert.ok(orders.size > 1);
  const soft = await loadVariedRecommended({ fetchPage: async o => { if (o) throw Error('x'); return pages[0]; }, fetchRadio: async () => { throw Error('y'); }, history, seed: 3 });
  assert.deepEqual(soft.map(x => x.id).sort(), [`music:${uuid(1)}`, `music:${uuid(3)}`]);
  await assert.rejects(loadVariedRecommended({ fetchPage: async () => { throw Error('down'); } }));
  assert.deepEqual(seededShuffle([1, 2, 3, 4], seededRandom(5)), seededShuffle([1, 2, 3, 4], seededRandom(5)));
});

test('shelf store reroll refreshes only the recommended loader and keeps the old shelf on failure', async () => {
  let n = 0, fail = false, tracks = 0;
  const store = createShelfStore({ loaders: { recommended: async () => { if (fail) throw Error('x'); return [{ id: `r${++n}`, title: 't' }]; }, tracks: () => { tracks++; return []; } } });
  await store.ensure();
  await store.reroll();
  assert.equal(n, 2);
  fail = true; await store.reroll(); assert.equal(n, 2);
});

test('repeat all goes back to the top of the list after the last entry; off stops there', t => {
  const mode = createPlayMode();
  const f = setup(t, { playMode: mode });
  f.api.startMusicList([hub(1), hub(2)], hub(2));
  assert.equal(f.api.musicHasStep(1), false);
  mode.cycleRepeat();
  assert.equal(mode.repeat, 'all');
  assert.equal(f.api.musicHasStep(1), true);
  f.api.musicStep(1);
  assert.equal(f.log.at(-1), 'hub:01');
});

test('shuffle plays every entry once in a random order, then stops unless repeat all', t => {
  let n = 0;
  const mode = createPlayMode({ random: () => [0.99, 0, 0.5][n++ % 3] });
  const f = setup(t, { playMode: mode });
  f.api.startMusicList([hub(1), hub(2), hub(3), hub(4)], hub(1));
  mode.toggleShuffle(`t:${uuid(1)}`);
  const seen = [];
  while (f.api.musicHasStep(1)) { f.api.musicStep(1); seen.push(f.log.at(-1)); }
  assert.deepEqual([...seen].sort(), ['hub:02', 'hub:03', 'hub:04']);
  assert.notDeepEqual(seen, ['hub:02', 'hub:03', 'hub:04'], 'not the list order');
  // 前の曲は流した順を戻る。
  f.api.musicStep(-1); assert.equal(f.log.at(-1), seen[1]);
  f.api.musicStep(-1); assert.equal(f.log.at(-1), seen[0]);
  f.api.musicStep(-1); assert.equal(f.log.at(-1), 'hub:01');
  assert.equal(f.api.musicHasStep(-1), false);
});
