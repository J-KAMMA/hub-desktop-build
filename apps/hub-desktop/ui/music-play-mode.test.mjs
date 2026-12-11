// シャッフル・リピート・音量の記憶（2026-12-06）。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createPlayMode, loadVolume, saveVolume } from './music-play-mode.mjs';

const memory = () => { const map = new Map(); return { getItem: k => map.get(k) ?? null, setItem: (k, v) => map.set(k, String(v)), map }; };

test('modes are remembered on the device and repeat cycles off → all → one → off', () => {
  const storage = memory();
  const mode = createPlayMode({ storage });
  assert.equal(mode.shuffle, false); assert.equal(mode.repeat, 'off');
  mode.toggleShuffle(); mode.cycleRepeat();
  const again = createPlayMode({ storage });
  assert.equal(again.shuffle, true); assert.equal(again.repeat, 'all');
  assert.deepEqual([again.cycleRepeat(), again.cycleRepeat()], ['one', 'off']);
  storage.setItem('hub.music.playMode', '{bad');
  assert.equal(createPlayMode({ storage }).repeat, 'off');
});

test('pickNext never repeats until all are played; dry looks without choosing', () => {
  const mode = createPlayMode({ random: () => 0 });
  mode.reset('a');
  assert.equal(mode.pickNext(['a', 'b', 'c'], 'a', { dry: true }), 'b');
  assert.equal(mode.pickNext(['a', 'b', 'c'], 'a', { dry: true }), 'b');
  const first = mode.pickNext(['a', 'b', 'c'], 'a'); mode.mark(first);
  const second = mode.pickNext(['a', 'b', 'c'], first); mode.mark(second);
  assert.deepEqual([first, second].sort(), ['b', 'c']);
  assert.equal(mode.pickNext(['a', 'b', 'c'], second), null);
  assert.equal(mode.pickNext(['a', 'b', 'c'], second, { wrap: true, dry: true }) !== null, true);
  assert.notEqual(mode.pickNext(['a', 'b', 'c'], second, { wrap: true }), second, 'the song that just ended does not play twice in a row');
  assert.equal(mode.pickNext(['solo'], 'solo', { wrap: true }), 'solo');
});

test('volume is kept between launches and bad values fall back to 80%', () => {
  const storage = memory();
  assert.equal(loadVolume(storage), 0.8);
  saveVolume(storage, 0.35); assert.equal(loadVolume(storage), 0.35);
  saveVolume(storage, 0); assert.equal(loadVolume(storage), 0);
  storage.setItem('hub.music.volume', '7'); assert.equal(loadVolume(storage), 0.8);
  assert.equal(loadVolume(null), 0.8);
});

test('the shared engine uses the mode: repeat one replays, media keys are wired, volume is restored', () => {
  const app = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  assert.match(app, /if \(musicPlayMode\.repeat === "one"\) \{ musicAudio\.currentTime = 0;/);
  assert.match(app, /musicAudio\.volume = loadVolume\(musicStorage\);/);
  for (const action of ['play', 'pause', 'nexttrack', 'previoustrack', 'seekto']) assert.ok(app.includes(`setHandler("${action}"`), action);
});

test('the bottom bar has shuffle, repeat and mute, and all three surfaces share one mode engine', () => {
  const html = readFileSync(new URL('./index.html', import.meta.url), 'utf8');
  const app = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  for (const id of ['music-shuffle', 'music-repeat', 'music-mute']) assert.equal(html.split(`id="${id}"`).length, 2, id);
  assert.match(html, /id="music-shuffle"[^>]*><\/button><button id="music-prev"/);
  assert.match(html, /id="music-next"[^>]*>⏭<\/button><button id="music-repeat"/);
  assert.equal(app.split('...musicModeEngine,').length, 3, 'mini player and rail card get the same engine');
});
