import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { createRequire } from 'node:module';

const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const read = (name) => readFileSync(new URL(name, import.meta.url), 'utf8');
const app = read('./app.js');
const html = read('./index.html');
const document = new JSDOM(html).window.document;

test('app.js drives DMs through the native dm_* commands and the three dm:// events', () => {
  for (const command of ['dm_conversations']) assert.ok(app.includes(`invoke("${command}")`), command);
  assert.ok(app.includes('createNativeDm({'));
  assert.ok(app.includes('window.__TAURI__.event.listen(name,'));
  const module = read('./dm-native.mjs');
  for (const command of ['dm_conversations', 'dm_thread', 'dm_open', 'dm_send', 'dm_mark_read', 'dm_accept', 'dm_block', 'dm_enable', 'dm_disable', 'dm_set_visibility', 'dm_status']) assert.ok(module.includes(`"${command}"`), command);
  for (const event of ['dm://message', 'dm://status', 'dm://key-changed']) assert.ok(module.includes(event), event);
});

test('the central DM view no longer reads the server conversation API', () => {
  const start = app.indexOf('// --- メッセージ（端末どうしの DM） ---'), end = app.indexOf('// --- 右列 ---');
  assert.ok(start >= 0 && end > start);
  const central = app.slice(start, end);
  for (const old of ['scoped_dm', 'dm_snapshot', 'start_dm', 'read_conversation', 'send_message', 'api/client/conversations', 'name: "conversations"']) assert.ok(!central.includes(old), old);
  assert.ok(!app.includes('action: "start_dm"'));
  assert.ok(app.includes('openDmWith(profile.id)'));
});

test('mail is gone: no mail_* invoke, no mail view, no email channel', () => {
  assert.ok(!/mail_[a-z_]+/.test(app));
  for (const old of ['channel=email', 'view: "mail"', 'data-view="mail"', 'loadMail', 'openMail']) assert.ok(!app.includes(old), old);
  for (const file of readdirSync(new URL('.', import.meta.url))) {
    if (!/\.(mjs|js|html)$/.test(file) || /\.test\.mjs$/.test(file)) continue;
    const text = read(`./${file}`);
    assert.ok(!/invoke\(["']mail_/.test(text), file);
    assert.ok(!text.includes('/messages?channel=email'), file);
  }
  assert.equal(document.querySelector('[data-view="mail"]'), null);
  assert.equal(document.querySelector('#view-mail'), null);
  assert.equal(document.querySelector('#rail-mail'), null);
});

test('the messages screen keeps its list, thread and composer, and has no attachment slot', () => {
  for (const id of ['messages-list', 'thread-list', 'thread-state', 'thread-form', 'thread-input', 'messages-state']) assert.ok(document.getElementById(id), id);
  assert.equal(document.getElementById('thread-attach'), null);
  assert.equal(document.getElementById('thread-input').maxLength, 4000);
});

test('settings hold one DM host and use only semantic colour tokens', () => {
  assert.ok(document.querySelector('#view-settings #settings-dm #settings-dm-control'));
  assert.ok(!app.includes('directMessages'));
  const css = read('./dm-native.css');
  assert.ok(!/#[0-9a-fA-F]{3,8}\b|rgba?\(|hsla?\(|\bwhite\b|\bblack\b/.test(css));
  assert.ok(html.includes('dm-native.css'));
});

test('the profile and rail entries reach the same native opener', () => {
  assert.ok(app.includes('async function openDmWith(profileId)'));
  assert.ok(app.includes('nativeDm.openWith(profileId)'));
  assert.ok(app.includes('dmView.openErrorView(document,code)'));
});
