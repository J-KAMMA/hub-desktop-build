import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { createMusicRadio, normalizeRadioSeed, radioButton, radioDetailIds, radioWorkKey, RADIO_REFILL_AT } from './music-radio.mjs';
import { musicMenuItems } from './music-track-menu.mjs';
import { renderMusicCollection } from './music-artist-album.mjs';

const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const tick = () => new Promise((resolve) => setTimeout(resolve, 0));
const vid = (prefix, n) => `${prefix}${String(n).padStart(10, '0')}`.slice(0, 11);
const work = (prefix, n, extra = {}) => ({ id: `yt-${vid(prefix, n)}`, title: `曲 ${prefix}${n}`, artist: `歌手 ${prefix}${n}`, services: [{ provider: 'youtube', url: `https://music.youtube.com/watch?v=${vid(prefix, n)}`, embedUrl: `https://www.youtube-nocookie.com/embed/${vid(prefix, n)}` }], ...extra });
const works = (prefix, count) => Array.from({ length: count }, (_, n) => work(prefix, n));
const batch = (list, exhausted = false, name = '千本桜 のラジオ') => ({ station: { name }, works: list, exhausted });

/** A radio wired to fakes: load answers from a script; play records the work and the dock callbacks. */
function harness(script, { playResult = () => true } = {}) {
  const calls = [], played = [], told = [];
  let handlers = null;
  const radio = createMusicRadio({
    load: async (seed, exclude) => { calls.push({ seed, exclude: [...exclude] }); const next = script.shift(); if (next instanceof Error) throw next; if (!next) throw new Error('no more'); return next; },
    play: (item, options) => { handlers = options; played.push(item.id); return playResult(item); },
    announce: (state) => told.push(state),
  });
  return { radio, calls, played, told, get handlers() { return handlers; } };
}

test('a seed is a work id, an artist name or a tag, and nothing else', () => {
  assert.deepEqual(normalizeRadioSeed({ kind: 'seed', id: 'yt-abc_DEF-123' }), { kind: 'seed', id: 'yt-abc_DEF-123' });
  assert.deepEqual(normalizeRadioSeed({ kind: 'seed', id: 'music:a1b2c3d4-0000-4000-8000-000000000001' }).kind, 'seed');
  assert.deepEqual(normalizeRadioSeed({ kind: 'artist', name: ' 和楽器バンド ' }), { kind: 'artist', name: '和楽器バンド' });
  assert.deepEqual(normalizeRadioSeed({ kind: 'tag', tag: '#ギター' }), { kind: 'tag', tag: 'ギター' });
  for (const bad of [null, {}, { kind: 'x' }, { kind: 'seed', id: '../a' }, { kind: 'seed', id: 'a b' }, { kind: 'seed', id: 'a'.repeat(129) }, { kind: 'artist', name: '' }, { kind: 'artist', name: 'a\nb' }, { kind: 'artist', name: 'あ'.repeat(121) }, { kind: 'tag', tag: '#' }, { kind: 'tag', tag: 'あ'.repeat(61) }]) {
    assert.equal(normalizeRadioSeed(bad), null, JSON.stringify(bad));
  }
});

test('the hub_detail arguments are [kind, value] plus the newest 200 played ids', () => {
  assert.deepEqual(radioDetailIds({ kind: 'artist', name: 'A' }), ['artist', 'A']);
  assert.deepEqual(radioDetailIds({ kind: 'seed', id: 'x' }, ['a', 'b']), ['seed', 'x', 'a,b']);
  const many = Array.from({ length: 250 }, (_, n) => `id${n}`);
  const [, , list] = radioDetailIds({ kind: 'tag', tag: 't' }, many);
  assert.equal(list.split(',').length, 200);
  assert.equal(list.split(',').at(-1), 'id249');
  assert.deepEqual(radioDetailIds({ kind: 'tag', tag: 't' }, ['bad id', 'ok']), ['tag', 't', 'ok']);
});

test('start fetches the first batch, plays the first track in the shared frame and names the station', async () => {
  const h = harness([batch(works('a', 8))]);
  assert.equal(await h.radio.start({ kind: 'seed', id: 'yt-a0' }), true);
  assert.deepEqual(h.calls[0], { seed: { kind: 'seed', id: 'yt-a0' }, exclude: [] });
  assert.deepEqual(h.played, [works('a', 1)[0].id]);
  assert.equal(h.radio.state().station.name, '千本桜 のラジオ');
  assert.equal(h.radio.active(), true);
  assert.equal(radioWorkKey(work('a', 0)), `music:radio:${work('a', 0).id}`);
});

test('only works the embed can play are queued; an empty or failing first batch starts nothing', async () => {
  const mixed = [work('a', 0, { services: [{ provider: 'spotify', url: 'https://open.spotify.com/track/x' }] }), work('a', 1), { id: 'music:a1b2c3d4-0000-4000-8000-000000000001', title: 'Hub original', services: [] }];
  const h = harness([batch(mixed)]);
  assert.equal(await h.radio.start({ kind: 'tag', tag: 'x' }), true);
  assert.deepEqual(h.played, [work('a', 1).id]);
  assert.equal(h.radio.state().length, 1);
  const none = harness([batch([])]);
  assert.equal(await none.radio.start({ kind: 'tag', tag: 'x' }), false);
  assert.equal(none.radio.active(), false);
  assert.deepEqual(none.played, []);
  const broken = harness([new Error('503')]);
  assert.equal(await broken.radio.start({ kind: 'tag', tag: 'x' }), false);
  assert.equal(broken.radio.active(), false);
  assert.equal(await none.radio.start({ kind: 'seed', id: '../x' }), false);
});

test('a track that ends plays the next one; the skip button does the same', async () => {
  const h = harness([batch(works('a', 8))]);
  await h.radio.start({ kind: 'seed', id: 'yt-a0' });
  h.handlers.onEnded(); await tick();
  assert.equal(h.played.at(-1), works('a', 2)[1].id);
  h.handlers.onNext(); await tick();
  assert.equal(h.played.at(-1), works('a', 3)[2].id);
  assert.equal(h.radio.state().index, 2);
});

test('with 3 tracks left it fetches more, naming everything queued, and plays on into the new batch', async () => {
  const first = works('a', 8), second = works('b', 8);
  const h = harness([batch(first), batch(second)]);
  await h.radio.start({ kind: 'seed', id: first[0].id });
  for (let step = 1; step <= 3; step += 1) { h.handlers.onEnded(); await tick(); }
  assert.equal(h.radio.state().index, 3);
  assert.equal(h.calls.length, 1, '4 tracks left: not yet');
  h.handlers.onEnded(); await tick(); await tick();
  assert.equal(h.radio.state().index, 4);
  assert.equal(h.calls.length, 2, '3 tracks left: ask for more');
  assert.deepEqual(h.calls[1].exclude, first.map((item) => item.id));
  assert.equal(h.radio.state().length, 16);
  for (let step = 5; step <= 8; step += 1) { h.handlers.onEnded(); await tick(); }
  assert.equal(h.radio.state().index, 8);
  assert.equal(h.played.at(-1), second[0].id);
  assert.equal(RADIO_REFILL_AT, 3);
});

test('a track named twice is queued once', async () => {
  const first = works('a', 5);
  const h = harness([batch(first), batch([first[4], ...works('b', 3)])]);
  await h.radio.start({ kind: 'seed', id: first[0].id });
  h.handlers.onEnded(); await tick(); await tick();
  assert.deepEqual(h.radio.state().length, 8);
});

test('the radio ends when the queue is spent and the server has no more', async () => {
  const first = works('a', 3);
  const h = harness([batch(first, true)]);
  await h.radio.start({ kind: 'seed', id: first[0].id });
  h.handlers.onEnded(); await tick();
  h.handlers.onEnded(); await tick();
  assert.equal(h.radio.active(), true);
  h.handlers.onEnded(); await tick(); await tick();
  assert.equal(h.radio.active(), false);
  assert.equal(h.calls.length, 1, 'an exhausted station is not asked again');
});

test('a skip at the very end waits for the refill that is already on its way', async () => {
  const first = works('a', 2);
  let release;
  const slow = new Promise((resolve) => { release = resolve; });
  const calls = [], played = [];
  let handlers;
  const radio = createMusicRadio({
    load: async (seed, exclude) => { calls.push(exclude.length); return calls.length === 1 ? batch(first) : slow; },
    play: (item, options) => { played.push(item.id); handlers = options; return true; },
  });
  await radio.start({ kind: 'seed', id: first[0].id });
  assert.equal(calls.length, 2, 'the short first batch already asks for more');
  handlers.onNext(); await tick();
  handlers.onNext(); await tick();
  assert.equal(played.length, 2);
  release(batch(works('b', 3)));
  await tick(); await tick();
  assert.equal(played.length, 3);
  assert.equal(played.at(-1), works('b', 3)[0].id);
  assert.equal(radio.active(), true);
});

test('three failed refills in a row stop asking, and the queue plays out', async () => {
  const first = works('a', 4);
  const h = harness([batch(first), new Error('1'), new Error('2'), new Error('3')]);
  await h.radio.start({ kind: 'seed', id: first[0].id });
  for (let step = 0; step < 3; step += 1) { h.handlers.onEnded(); await tick(); await tick(); }
  assert.equal(h.calls.length, 4);
  assert.equal(h.radio.active(), true);
  h.handlers.onEnded(); await tick(); await tick();
  assert.equal(h.calls.length, 4);
  assert.equal(h.radio.active(), false);
});

test('a track the embed refuses while playing moves on; one known to be unplayable is skipped without a double step', async () => {
  const first = works('a', 6);
  const h = harness([batch(first)], { playResult: (item) => item.id !== first[1].id });
  await h.radio.start({ kind: 'seed', id: first[0].id });
  h.handlers.onEnded(); await tick();
  assert.deepEqual(h.played, [first[0].id, first[1].id, first[2].id], 'the known-bad second track is skipped');
  assert.equal(h.radio.state().index, 2);
  h.handlers.onUnplayable(first[2].id); await tick();
  assert.equal(h.played.at(-1), first[3].id);
  assert.equal(h.radio.state().index, 3);
});

test('a callback from an earlier track or an earlier station does nothing', async () => {
  const first = works('a', 6);
  const h = harness([batch(first), batch(works('b', 6))]);
  await h.radio.start({ kind: 'seed', id: first[0].id });
  const old = h.handlers;
  h.handlers.onEnded(); await tick();
  old.onEnded(); old.onNext(); old.onUnplayable(); await tick();
  assert.equal(h.radio.state().index, 1, 'the first track is no longer the current one');
  await h.radio.start({ kind: 'artist', name: 'B' });
  const before = h.played.length;
  h.handlers.onEnded(); await tick();
  assert.equal(h.played.length, before + 1);
  old.onEnded(); await tick();
  assert.equal(h.played.length, before + 1);
});

test('starting a second radio replaces the first, and a late first answer is dropped', async () => {
  let release;
  const slow = new Promise((resolve) => { release = resolve; });
  const played = [];
  let n = 0;
  const radio = createMusicRadio({ load: async () => (++n === 1 ? slow : batch(works('b', 4), false, '二つめ')), play: (item) => { played.push(item.id); return true; } });
  const first = radio.start({ kind: 'artist', name: 'A' });
  await radio.start({ kind: 'artist', name: 'B' });
  release(batch(works('a', 4), false, '一つめ'));
  assert.equal(await first, false);
  assert.equal(radio.state().station.name, '二つめ');
  assert.deepEqual(played, [works('b', 1)[0].id]);
});

test('the shared frame decides when the station ends: closed, or another track took it over', async () => {
  const first = works('a', 6);
  const mk = async () => { const h = harness([batch(first)]); await h.radio.start({ kind: 'seed', id: first[0].id }); return h; };
  let h = await mk();
  h.radio.observeDock({ key: radioWorkKey(first[0]), playing: true });
  assert.equal(h.radio.active(), true);
  h.radio.observeDock({ key: 'music:other', playing: true });
  assert.equal(h.radio.active(), false);
  h = await mk();
  h.radio.observeDock({ key: null, playing: false });
  assert.equal(h.radio.active(), false, 'the × on the frame');
  h = await mk();
  h.radio.observeDock({ key: null });
  h.radio.observeDock({ key: 'x' });
  assert.equal(h.radio.active(), false);
});

test('the frame changing while the radio itself starts a track does not end the station', async () => {
  const first = works('a', 6);
  let radio;
  const seen = [];
  radio = createMusicRadio({
    load: async () => batch(first),
    play: (item) => { radio.observeDock({ key: radioWorkKey(item) }); radio.observeDock({ key: null }); seen.push(item.id); return true; },
  });
  await radio.start({ kind: 'seed', id: first[0].id });
  assert.equal(radio.active(), true);
  assert.deepEqual(seen, [first[0].id]);
});

test('the track menu offers ラジオ only when the screen can start one', () => {
  const deps = (extra) => ({ favorite() {}, addToPlaylist() {}, share() {}, report() {}, openExternal() {}, ...extra });
  const labels = (items) => items.filter((item) => typeof item === 'object').map((item) => item.label);
  const yt = work('a', 0);
  assert.equal(labels(musicMenuItems(yt, deps({}))).includes('ラジオ'), false);
  const started = [];
  const items = musicMenuItems(yt, deps({ radio: (item) => started.push(item.id) }));
  assert.deepEqual(labels(items).slice(0, 2), ['ラジオ', 'お気に入り']);
  items.find((item) => item.label === 'ラジオ').run();
  assert.deepEqual(started, [yt.id]);
  const hub = { id: 'music:a1b2c3d4-0000-4000-8000-000000000001', title: 'T' };
  assert.deepEqual(labels(musicMenuItems(hub, deps({ radio() {}, enqueue() {} }))).slice(0, 3), ['次に再生', 'ラジオ', 'お気に入り']);
});

test('the artist page has a radio button that starts that artist; an album page does not', async (t) => {
  const dom = new JSDOM('<div id="host"></div>', { url: 'http://localhost' });
  t.after(() => dom.window.close());
  const { document } = dom.window;
  const started = [];
  const render = (kind) => {
    const host = document.createElement('div');
    document.body.append(host);
    renderMusicCollection({ document, host, kind, name: '和楽器バンド', seed: [{ id: 'yt_1', title: '千本桜', artist: '和楽器バンド', services: [] }], load: async () => [], hubAsset: () => {}, actions: { startRadio: (seed) => started.push(seed) } });
    return host;
  };
  await tick();
  const artist = render('artist');
  const button = artist.querySelector('button.mc-radio');
  assert.ok(button, 'radio button on the artist page');
  assert.equal(button.textContent, 'ラジオ');
  assert.equal(button.querySelector('svg.radio-icon') !== null, true);
  assert.equal(button.getAttribute('aria-label'), '和楽器バンドのラジオを始める');
  button.click();
  assert.deepEqual(started, [{ kind: 'artist', name: '和楽器バンド' }]);
  assert.equal(render('album').querySelector('button.mc-radio'), null);
});

test('the radio button builds an svg icon and a label without innerHTML', () => {
  const dom = new JSDOM('', { url: 'http://localhost' });
  const button = radioButton(dom.window.document, { className: 'x', onClick() {} });
  assert.equal(button.tagName, 'BUTTON');
  assert.equal(button.type, 'button');
  assert.equal(button.querySelector('svg').namespaceURI, 'http://www.w3.org/2000/svg');
  assert.equal(button.querySelector('span').textContent, 'ラジオ');
  dom.window.close();
});
