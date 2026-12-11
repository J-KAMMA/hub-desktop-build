import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { JSDOM } from 'jsdom';
import { canPublish, createNativeMusicApi, formatBytes, formatClock, musicError, openMusicUploadDialog, renderMusicUpload, sortMine, stateOf } from './music-upload.mjs';

const tick = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setTimeout(resolve, 0)); };
const read = (name) => readFileSync(new URL(name, import.meta.url), 'utf8');
const ID = '11111111-1111-4111-8111-111111111111';
const track = (patch = {}) => ({ id: ID, title: '曲', artist: 'A', album: '', byteSize: 3_000_000, durationSeconds: 90, createdAt: '2026-12-08T00:00:00Z', scanStatus: 'pending', publicationStatus: 'draft', ...patch });
const picked = { fileId: 'f1', name: 'song.flac', size: 3_000_000, durationSeconds: 90 };
const byText = (host, text) => [...host.querySelectorAll('button')].find((node) => node.getAttribute('aria-label') === text || node.textContent === text);

// 状態を持つ見せかけの Music。upload / publish の呼びを記録し、検査の結果は clean() で動かす。
function fakeApi({ uploadError, listError, publishError, pickError } = {}) {
  const calls = [];
  let uploads = [];
  const api = {
    calls,
    clean: () => { uploads = uploads.map((item) => ({ ...item, scanStatus: 'clean' })); },
    reject: () => { uploads = uploads.map((item) => ({ ...item, scanStatus: 'rejected' })); },
    list: async () => { calls.push(['list']); if (listError) throw new Error(listError); return { uploads }; },
    pickFile: async () => { calls.push(['pick']); if (pickError) throw new Error(pickError); return picked; },
    upload: async (input) => { calls.push(['upload', input]); if (uploadError) throw new Error(uploadError); uploads = [track({ title: input.title, artist: input.artist })]; return { uploadId: ID }; },
    publish: async (id) => { calls.push(['publish', id]); if (publishError) throw new Error(publishError); uploads = uploads.map((item) => ({ ...item, publicationStatus: 'published' })); },
    unpublish: async (id) => { calls.push(['unpublish', id]); uploads = uploads.map((item) => ({ ...item, publicationStatus: 'draft' })); },
    remove: async (id) => { calls.push(['delete', id]); uploads = uploads.filter((item) => item.id !== id); },
    onProgress: (handler) => { api.progress = handler; return () => { api.progress = null; }; },
  };
  return api;
}

function mount(api, extra = {}) {
  const { document } = new JSDOM('<body><div id="h"></div></body>').window;
  const host = document.querySelector('#h');
  const timers = [];
  const studio = renderMusicUpload(host, { document, api, setTimer: (fn) => { timers.push(fn); return timers.length; }, clearTimer() {}, ...extra });
  return { document, host, studio, poll: async () => { await timers[0](); await tick(); } };
}

async function fillAndUpload(host) {
  host.querySelector('.mu-drop').click();
  await tick();
  host.querySelector('[aria-label="アーティスト"]').value = 'アーティスト';
  host.querySelector('[aria-label="アーティスト"]').dispatchEvent(new host.ownerDocument.defaultView.Event('input'));
  const box = host.querySelector('.mu-check input');
  box.checked = true;
  box.dispatchEvent(new host.ownerDocument.defaultView.Event('change'));
  await tick();
  byText(host, 'アップロード').click();
  await tick();
}

test('upload, then scan pending: publish is shown but disabled; clean enables it; publish is a separate press', async () => {
  const api = fakeApi();
  const { host, poll, studio } = mount(api);
  await tick();
  await fillAndUpload(host);
  const sent = api.calls.find((call) => call[0] === 'upload')[1];
  assert.deepEqual([sent.fileId, sent.title, sent.artist, sent.rightsAttested], ['f1', 'song', 'アーティスト', true]);
  assert.ok(!api.calls.some((call) => call[0] === 'publish'), 'uploading must not publish');
  assert.ok(host.textContent.includes('検査中'));
  assert.equal(byText(host, '公開').disabled, true);
  // 検査が終わるまで待ち続ける（検査中の間だけ取り直す）。
  await poll();
  assert.equal(byText(host, '公開').disabled, true);
  api.clean();
  await poll();
  assert.ok(host.textContent.includes('検査済み'));
  assert.equal(byText(host, '公開').disabled, false);
  assert.ok(!api.calls.some((call) => call[0] === 'publish'), 'clean alone must not publish');
  byText(host, '公開').click();
  await tick();
  assert.deepEqual(api.calls.find((call) => call[0] === 'publish'), ['publish', ID]);
  assert.ok(host.textContent.includes('公開中'));
  assert.ok(byText(host, '非公開'));
  studio.destroy();
});

test('polling stops asking when nothing is waiting', async () => {
  const api = fakeApi();
  const { poll, studio } = mount(api);
  await tick();
  const before = api.calls.length;
  await poll();
  assert.equal(api.calls.length, before, 'no uploads, no poll');
  studio.destroy();
});

test('a rejected scan never offers publishing', async () => {
  const api = fakeApi();
  const { host, poll } = mount(api);
  await tick();
  await fillAndUpload(host);
  api.reject();
  await poll();
  assert.ok(host.textContent.includes('拒否'));
  assert.equal(byText(host, '公開').disabled, true);
  assert.equal(canPublish(track({ scanStatus: 'rejected' })), false);
});

test('unknown or missing states fail closed to waiting', () => {
  for (const scanStatus of [undefined, '', 'ok', 'CLEAN', 'passed', null, 3]) {
    assert.equal(canPublish(track({ scanStatus })), false, String(scanStatus));
    assert.equal(stateOf(track({ scanStatus })).key, 'pending');
  }
  assert.equal(canPublish(track({ scanStatus: 'clean', publicationStatus: 'published' })), false);
  assert.equal(canPublish(track({ scanStatus: 'clean' })), true);
  assert.equal(stateOf(track({ publicationStatus: 'published', scanStatus: 'pending' })).key, 'published');
  assert.deepEqual(sortMine([track({ id: 'a', scanStatus: 'clean' }), track({ id: 'b' }), track({ id: 'c', publicationStatus: 'published', scanStatus: 'clean' })]).map((item) => item.id), ['b', 'a', 'c']);
});

test('upload needs a file, names and the rights check; nothing is sent otherwise', async () => {
  const api = fakeApi();
  const { host, studio } = mount(api);
  await tick();
  assert.equal(byText(host, 'アップロード').disabled, true, 'no file yet');
  host.querySelector('.mu-drop').click();
  await tick();
  assert.equal(byText(host, 'アップロード').disabled, true, 'rights not checked');
  const box = host.querySelector('.mu-check input');
  box.checked = true;
  box.dispatchEvent(new host.ownerDocument.defaultView.Event('change'));
  await tick();
  assert.equal(byText(host, 'アップロード').disabled, false);
  // 名前が空なら押しても送らない。
  host.querySelector('[aria-label="曲名"]').value = '';
  host.querySelector('[aria-label="曲名"]').dispatchEvent(new host.ownerDocument.defaultView.Event('input'));
  byText(host, 'アップロード').click();
  await tick();
  assert.ok(!api.calls.some((call) => call[0] === 'upload'));
  assert.ok(host.textContent.includes('曲名とアーティスト'));
  studio.destroy();
});

test('an upload failure shows a short reason, keeps the form, and leaves no phantom track', async () => {
  const api = fakeApi({ uploadError: 'native_music:duplicate_upload' });
  const { host, studio } = mount(api);
  await tick();
  await fillAndUpload(host);
  assert.ok(host.textContent.includes('同じ音源がすでにあります'));
  assert.ok(host.querySelector('.mu-drop').textContent.includes('song.flac'), 'the picked file stays for a retry');
  assert.equal(host.querySelectorAll('.mu-item').length, 0);
  assert.ok(!host.textContent.includes('送りました'));
  studio.destroy();
});

test('raw error text is never shown: unknown failures read as the fallback', async () => {
  const api = fakeApi({ uploadError: 'Bearer abc.def.ghi denied for subject 123' });
  const { host, studio } = mount(api);
  await tick();
  await fillAndUpload(host);
  assert.ok(host.textContent.includes('アップロードできませんでした'));
  assert.ok(!/Bearer|subject|abc\.def/u.test(host.textContent));
  studio.destroy();
  assert.equal(musicError('native_music:something_new', 'x'), 'x');
  assert.equal(musicError(new Error('desktop_not_connected'), 'x'), 'Hubアカウントの登録が必要です。');
  assert.match(musicError('unknown command native_music_upload', 'x'), /まだ使えません/u);
  assert.match(musicError('native_music:upload_too_large', 'x'), /100MB/u);
});

test('without a connected account the screen offers no upload form at all', async () => {
  for (const [error, text] of [['desktop_not_connected', 'Hubアカウント'], ['native_music:music_link_required', 'Musicの連携'], ['native_music:unauthenticated', 'ログイン']]) {
    const api = fakeApi({ listError: error });
    const { host, studio } = mount(api);
    await tick();
    assert.ok(host.textContent.includes(text), error);
    assert.equal(host.querySelector('.mu-drop'), null, 'no upload before the account is ready');
    assert.equal(byText(host, 'アップロード'), undefined);
    studio.destroy();
  }
});

test('publish refused by Music (scan not clean) is reported and the list is reloaded', async () => {
  const api = fakeApi({ publishError: 'native_music:track_not_clean' });
  const { host, studio } = mount(api);
  await tick();
  await fillAndUpload(host);
  api.clean();
  assert.equal(byText(host, '公開').disabled, true, 'the screen still shows the old state until it asks again');
  // 更新して clean を見てから押す。Music が断ったら文を出す。
  byText(host, '更新').click();
  await tick();
  assert.equal(byText(host, '公開').disabled, false);
  const listsBefore = api.calls.filter((call) => call[0] === 'list').length;
  byText(host, '公開').click();
  await tick();
  assert.ok(host.textContent.includes('検査が終わるまで公開できません'));
  assert.ok(api.calls.filter((call) => call[0] === 'list').length > listsBefore, 'the list is reloaded after a failed publish');
  assert.ok(!host.textContent.includes('公開中'));
  studio.destroy();
});

test('delete asks first; declining sends nothing', async () => {
  const api = fakeApi();
  const asked = [];
  const { host, studio } = mount(api, { confirmDelete: (item) => { asked.push(item.id); return false; } });
  await tick();
  await fillAndUpload(host);
  byText(host, '削除').click();
  await tick();
  assert.deepEqual(asked, [ID]);
  assert.ok(!api.calls.some((call) => call[0] === 'delete'));
  studio.destroy();
  const second = fakeApi();
  const again = mount(second, { confirmDelete: () => true });
  await tick();
  await fillAndUpload(again.host);
  byText(again.host, '削除').click();
  await tick();
  assert.deepEqual(second.calls.find((call) => call[0] === 'delete'), ['delete', ID]);
  assert.equal(again.host.querySelectorAll('.mu-item').length, 0);
  again.studio.destroy();
});

test('a file the picker cannot open reports a short reason and keeps uploading disabled', async () => {
  const api = fakeApi({ pickError: 'native_music:invalid_duration' });
  const { host, studio } = mount(api);
  await tick();
  host.querySelector('.mu-drop').click();
  await tick();
  assert.ok(host.textContent.includes('長さを読み取れません'));
  assert.equal(byText(host, 'アップロード').disabled, true);
  studio.destroy();
});

test('progress from the native side drives the meter and ends with the upload', async () => {
  const api = fakeApi();
  let release;
  api.upload = (input) => new Promise((resolve) => { api.calls.push(['upload', input]); release = () => resolve({ uploadId: ID }); });
  const { host, studio } = mount(api);
  await tick();
  host.querySelector('.mu-drop').click();
  await tick();
  host.querySelector('[aria-label="アーティスト"]').value = 'A';
  host.querySelector('[aria-label="アーティスト"]').dispatchEvent(new host.ownerDocument.defaultView.Event('input'));
  const box = host.querySelector('.mu-check input');
  box.checked = true;
  box.dispatchEvent(new host.ownerDocument.defaultView.Event('change'));
  await tick();
  byText(host, 'アップロード').click();
  await tick();
  api.progress(42);
  await tick();
  assert.equal(host.querySelector('.mu-meter').getAttribute('aria-valuenow'), '42');
  assert.equal(byText(host, '送信中').disabled, true, 'no second upload while one is running');
  release();
  await tick();
  assert.equal(host.querySelector('.mu-meter'), null);
  assert.equal(api.progress, null, 'the listener is released');
  studio.destroy();
});

test('the api maps to fixed verbs and never carries a path', async () => {
  const calls = [];
  const api = createNativeMusicApi(async (name, args) => { calls.push([name, args]); return name === 'native_music_request' && args.op === 'list' ? { uploads: [track()] } : null; }, undefined);
  assert.equal((await api.list()).uploads.length, 1);
  await api.publish(ID);
  await api.unpublish(ID);
  await api.remove(ID);
  await api.pickFile();
  await api.upload({ fileId: 'f' });
  assert.deepEqual(calls.map((call) => call[0]), ['native_music_request', 'native_music_request', 'native_music_request', 'native_music_request', 'native_music_pick_file', 'native_music_upload']);
  assert.deepEqual(calls.slice(1, 4).map((call) => call[1].op), ['publish', 'unpublish', 'delete']);
  assert.equal(typeof api.onProgress(() => {}), 'function', 'no listener source is not an error');
  let heard = 0;
  const listening = createNativeMusicApi(async () => null, (name, handler) => { assert.equal(name, 'native-music-progress'); handler({ percent: 7 }); return () => {}; });
  listening.onProgress((percent) => { heard = percent; });
  assert.equal(heard, 7);
});

test('the dialog opens once, closes from the button, and stops its poll', async () => {
  const { document } = new JSDOM('<body></body>').window;
  const api = fakeApi();
  let cleared = 0;
  const close = openMusicUploadDialog({ document, api, setTimer: () => 9, clearTimer: () => { cleared += 1; } });
  await tick();
  assert.equal(document.querySelectorAll('dialog.mu-dialog').length, 1);
  assert.ok(document.querySelector('dialog.mu-dialog').hasAttribute('open'));
  openMusicUploadDialog({ document, api });
  assert.equal(document.querySelectorAll('dialog.mu-dialog').length, 1, 'no second dialog');
  byText(document.querySelector('dialog'), '閉じる').click();
  await tick();
  assert.equal(document.querySelector('dialog.mu-dialog'), null);
  assert.equal(cleared, 1);
  assert.equal(typeof close, 'function');
});

test('labels are short: icons and a few characters, no explanatory sentences', async () => {
  const api = fakeApi();
  const { host, studio } = mount(api);
  await tick();
  await fillAndUpload(host);
  for (const node of host.querySelectorAll('button:not(.mu-drop), .mu-state, summary, label')) {
    assert.ok(node.textContent.trim().length <= 20, `${node.textContent} is too long for a label`);
    if (node.tagName === 'BUTTON') assert.ok(node.querySelector('svg'), `${node.textContent} has no icon`);
  }
  studio.destroy();
  assert.equal(formatBytes(1_572_864), '1.50 MB');
  assert.equal(formatClock(125), '2:05');
});

test('the desktop no longer opens the Web page for music upload, and the commands are registered', () => {
  const app = read('./app.js');
  assert.ok(!/openHubWebPath\(\s*['"]\/music\/upload/u.test(app), 'the web handoff is gone');
  assert.ok(app.includes("from './music-upload.mjs'"));
  assert.ok(/'曲を公開',\(\)=>void openMusicUpload\(\)/u.test(app));
  const native = read('../src-tauri/src/lib.rs');
  for (const name of ['native_music_request', 'native_music_pick_file', 'native_music_upload']) assert.ok(native.includes(`native_music::${name},`), name);
  assert.ok(native.includes('mod native_music;'));
  assert.ok(read('./index.html').includes('./music-upload.css'));
});

test('the music studio (AI provenance flow) is a different product and keeps its Web handoff', () => {
  assert.ok(read('./app.js').includes('openHubWebPath("/music/studio")'));
});

test('the module never talks to the network or to a Web path by itself', () => {
  const source = read('./music-upload.mjs');
  for (const forbidden of [/\bfetch\s*\(/u, /XMLHttpRequest/u, /localStorage/u, /\/music\/api/u, /\/music\/upload/u, /Bearer/u, /assertion/iu]) assert.doesNotMatch(source, forbidden, String(forbidden));
});

test('the stylesheet uses semantic tokens only', () => {
  const css = read('./music-upload.css').replace(/\/\*[\s\S]*?\*\//g, '');
  assert.doesNotMatch(css, /#[0-9a-f]{3,8}\b/iu, 'raw hex');
  assert.doesNotMatch(css, /\b(?:rgba?|hsla?)\(/iu, 'raw rgb/hsl');
  assert.doesNotMatch(css, /:\s*(?:white|black)\b/iu, 'named colour');
  assert.doesNotMatch(css, /(?:font-size|border-radius)\s*:\s*\d+(?:\.\d+)?px/u, 'raw type or radius px');
});
