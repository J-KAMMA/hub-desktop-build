import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { createYouTubeDock } from './yt-dock.mjs';
import { createVideoDanmaku, watchDanmakuSource } from './video-danmaku.mjs';

const tick = () => new Promise((resolve) => setImmediate(resolve));
const VIDEO = 'video_1';

function fixture(t, { signedIn = true, clock = { ms: 12_345, playing: true }, respond = null, stored = null } = {}) {
  const dom = new JSDOM('<main><div id="host"></div></main>', { url: 'http://localhost', pretendToBeVisual: true });
  const { document } = dom.window;
  const host = document.querySelector('#host');
  Object.defineProperty(host, 'clientWidth', { get: () => 900, configurable: true });
  Object.defineProperty(host, 'clientHeight', { get: () => 400, configurable: true });
  const store = new Map(stored ? [['hub.danmaku.enabled', stored]] : []);
  const storage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v) };
  const f = { dom, document, host, store, calls: [], clock, frames: [] };
  const source = { host, getClock: () => f.clock, release() { f.released = true; } };
  const invoke = async (name, args) => {
    f.calls.push([name, args]);
    if (respond) return respond(name, args, f);
    if (name === 'hub_detail') return { comments: [], nextCursor: null };
    return { comment: { id: 'new1', ms: args.options.offsetMs, body: args.options.body } };
  };
  f.d = createVideoDanmaku(document, {
    videoId: VIDEO, source, invoke, signedIn, storage,
    layerOptions: { requestFrame: (cb) => { f.pending = cb; return 1; }, cancelFrame() {}, perfNow: () => f.perf ?? 0, measure: () => 80, reducedMotion: () => false },
  });
  document.querySelector('main').append(f.d.element);
  f.step = async () => { f.perf = (f.perf ?? 0) + 16; const cb = f.pending; f.pending = null; cb?.(f.perf); await tick(); };
  t.after(() => { f.d.destroy(); dom.window.close(); });
  return f;
}

test('the bar is an icon toggle and a line: no visible words, names in labels, a send icon', (t) => {
  const f = fixture(t);
  const bar = f.d.element;
  assert.equal(bar.querySelector('.vd-toggle svg') !== null, true);
  assert.equal(bar.querySelector('.vd-send svg') !== null, true);
  assert.equal(bar.querySelector('.vd-toggle').textContent, '');
  assert.equal(bar.querySelector('.vd-toggle').getAttribute('aria-pressed'), 'true');
  assert.equal(bar.querySelector('.vd-toggle').getAttribute('aria-label'), '流れるコメントを隠す');
  assert.equal(bar.querySelector('.vd-input').getAttribute('aria-label'), 'この場面にコメント');
  assert.equal(bar.querySelector('.vd-input').placeholder, 'この場面にコメント');
});

test('the toggle hides the layer and is remembered under hub.danmaku.enabled', (t) => {
  const f = fixture(t);
  const toggle = f.d.element.querySelector('.vd-toggle');
  toggle.click();
  assert.equal(f.store.get('hub.danmaku.enabled'), '0');
  assert.equal(f.d.layer.isEnabled(), false);
  assert.equal(toggle.getAttribute('aria-pressed'), 'false');
  assert.equal(toggle.getAttribute('aria-label'), '流れるコメントを表示');
  assert.equal(f.d.layer.layer.hidden, true);
  toggle.click();
  assert.equal(f.store.get('hub.danmaku.enabled'), '1');
  assert.equal(f.d.layer.isEnabled(), true);
});

test('a remembered off state starts off', (t) => {
  const f = fixture(t, { stored: '0' });
  assert.equal(f.d.layer.isEnabled(), false);
  assert.equal(f.d.element.querySelector('.vd-toggle').getAttribute('aria-pressed'), 'false');
});

test('comments are read a window at a time through hub_detail, following the cursor', async (t) => {
  const pages = {
    video_timed_comments: { comments: [{ id: 'a', ms: 100, body: 'one' }], nextCursor: '100.a' },
    video_timed_comments_page: { comments: [{ id: 'b', ms: 200, body: 'two' }], nextCursor: null },
  };
  const f = fixture(t, { clock: { ms: 0, playing: true }, respond: (name, args) => (name === 'hub_detail' ? pages[args.name] : null) });
  await f.step(); await f.step();
  const reads = f.calls.filter(([name]) => name === 'hub_detail');
  assert.deepEqual(reads[0][1], { name: 'video_timed_comments', ids: [VIDEO, '0', '60000'] });
  assert.deepEqual(reads[1][1], { name: 'video_timed_comments_page', ids: [VIDEO, '0', '60000', '100.a'] });
  assert.equal(f.d.layer.stats().items, 2);
});

test('a comment is written at the player time through the fixed action and appears at once', async (t) => {
  const f = fixture(t);
  const input = f.d.element.querySelector('.vd-input'), form = f.d.element.querySelector('.vd-form');
  assert.equal(f.d.element.querySelector('.vd-send').disabled, true, 'empty line cannot be sent');
  input.value = '  ここが好き\n';
  input.dispatchEvent(new f.dom.window.Event('input'));
  assert.equal(f.d.element.querySelector('.vd-send').disabled, false);
  form.dispatchEvent(new f.dom.window.Event('submit', { cancelable: true }));
  await tick();
  const call = f.calls.find(([name]) => name === 'hub_client_action');
  assert.deepEqual(call[1], { action: 'video_timed_comment_create', target: VIDEO, options: { body: 'ここが好き', offsetMs: 12_345 } });
  assert.equal(input.value, '');
  await f.step(); await f.step();
  const mine = f.host.querySelector('.danmaku-toast.is-mine');
  assert.equal(mine?.textContent, 'ここが好き', 'shown once as a static line');
  assert.equal(f.host.querySelector('.danmaku-item'), null, 'not a scrolling comment: it is not in the replay timeline');
  assert.equal(f.d.layer.stats().items, 0);
});

test('the line is capped at 120 characters and refuses to send more', (t) => {
  const f = fixture(t);
  const input = f.d.element.querySelector('.vd-input');
  input.value = 'あ'.repeat(200);
  input.dispatchEvent(new f.dom.window.Event('input'));
  assert.equal(Array.from(input.value).length, 120);
});

test('signed out, or before the player reports a time, the line is closed', (t) => {
  assert.equal(fixture(t, { signedIn: false }).d.element.querySelector('.vd-input').disabled, true);
  assert.equal(fixture(t, { signedIn: false }).d.element.querySelector('.vd-input').placeholder, 'ログインするとコメントできます');
  assert.equal(fixture(t, { clock: null }).d.element.querySelector('.vd-input').disabled, true);
});

test('refusals show one short line and nothing is drawn', async (t) => {
  for (const [code, text] of [['video_locked', 'この動画の閲覧条件を満たすとコメントできます。'], ['rate_limited', '少し待ってからもう一度送ってください。'], ['whatever', 'コメントできませんでした。時間をおいてもう一度お試しください。']]) {
    const f = fixture(t, { respond: (name) => { if (name === 'hub_client_action') throw `error:${code}`; return { comments: [], nextCursor: null }; } });
    const input = f.d.element.querySelector('.vd-input');
    input.value = 'x'; input.dispatchEvent(new f.dom.window.Event('input'));
    f.d.element.querySelector('.vd-form').dispatchEvent(new f.dom.window.Event('submit', { cancelable: true }));
    await tick();
    const note = f.d.element.querySelector('.vd-note');
    assert.equal(note.hidden, false);
    assert.equal(note.textContent, text);
    assert.equal(f.d.layer.stats().items, 0);
  }
});

test('destroy removes the layer and the bar and lets the source go', (t) => {
  const f = fixture(t);
  f.d.destroy();
  assert.equal(f.host.querySelector('.danmaku-layer'), null);
  assert.equal(f.d.element.isConnected, false);
  assert.equal(f.released, true);
});

test('a bad video id is refused before anything is built', () => {
  const dom = new JSDOM('<main></main>');
  assert.throws(() => createVideoDanmaku(dom.window.document, { videoId: '../x', source: null, invoke: async () => null, signedIn: true }), /invalid_video/);
});

/* ---- where the layer goes ---- */

test('Hub video: a layer is added inside the stage and the clock is the media element', () => {
  const dom = new JSDOM('<div class="vh-stage"><video class="vh-native-player"></video></div>');
  const stage = dom.window.document.querySelector('.vh-stage'), media = stage.querySelector('video');
  Object.defineProperty(media, 'currentTime', { value: 7.25, configurable: true });
  const source = watchDanmakuSource(stage, { id: 'hub-1', provider: 'hub' }, null);
  assert.ok(stage.querySelector('.vd-host'));
  assert.deepEqual(source.getClock(), { ms: 7250, playing: false });
  source.release();
  assert.equal(stage.querySelector('.vd-host'), null);
});

test('YouTube: the layer goes into the dock overlay and the clock is the dock position', () => {
  const dom = new JSDOM('<main class="workspace-main"><div id="slot"></div></main><div id="browser-stage"></div>', { url: 'http://localhost', pretendToBeVisual: true });
  const { document } = dom.window;
  const dock = createYouTubeDock({ document, invoke: async () => {}, stage: () => document.querySelector('#browser-stage') });
  const video = { id: 'yt-row-1', provider: 'youtube', sourceUrl: 'https://www.youtube.com/watch?v=jNQXAC9IVRw' };
  assert.equal(watchDanmakuSource(document.createElement('div'), video, dock), null, 'nothing playing in the dock yet');
  dock.play({ key: 'video:yt-row-1', id: 'jNQXAC9IVRw', title: 't', slot: document.querySelector('#slot') });
  const source = watchDanmakuSource(document.createElement('div'), video, dock);
  assert.equal(source.host, dock.element.querySelector('.yt-dock-overlay'));
  assert.equal(source.host.getAttribute('aria-hidden'), 'true');
  assert.equal(dock.element.querySelector('.yt-dock-body').contains(source.host), false, 'not inside the player body');
  assert.deepEqual(source.getClock(), { ms: 0, playing: false });
  // the dock learns the time from YouTube's own infoDelivery messages
  const iframe = dock.element.querySelector('iframe');
  Object.defineProperty(iframe, 'contentWindow', { configurable: true, value: { postMessage() {} } });
  dom.window.dispatchEvent(new dom.window.MessageEvent('message', { data: JSON.stringify({ event: 'infoDelivery', info: { currentTime: 61.7, playerState: 1 } }), origin: 'https://www.youtube-nocookie.com', source: iframe.contentWindow }));
  assert.deepEqual(source.getClock(), { ms: 61_700, playing: true });
  assert.equal(dock.clock('video:other'), null);
  assert.equal(dock.overlayHost('video:other'), null);
  dom.window.close();
});

test('other providers get no layer', () => {
  const dom = new JSDOM('<div></div>');
  assert.equal(watchDanmakuSource(dom.window.document.querySelector('div'), { id: 'v1', provider: 'vimeo', sourceUrl: 'https://vimeo.com/1' }, null), null);
});

test('the dock overlay is hidden in the mini player and the css is token-only', () => {
  const css = readFileSync(new URL('./danmaku.css', import.meta.url), 'utf8');
  assert.match(css, /\.yt-dock\.is-mini \.yt-dock-overlay\s*\{\s*display:\s*none/);
  const values = [...css.replace(/\/\*[\s\S]*?\*\//g, '').matchAll(/:\s*([^;{}]+);/g)].map((match) => match[1]);
  for (const value of values) assert.doesNotMatch(value, /#[0-9a-f]{3,8}\b|rgba?\(|hsla?\(|\b(?:white|black)\b/i, value);
  const html = readFileSync(new URL('./index.html', import.meta.url), 'utf8');
  assert.ok(html.includes('./danmaku.css'));
});
