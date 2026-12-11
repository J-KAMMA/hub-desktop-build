import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { createRequire } from 'node:module';
import { createMessaging } from './dm-messaging.mjs';

const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const here = (name) => new URL(`./${name}`, import.meta.url);
const read = (name) => readFileSync(here(name), 'utf8');
const NEW_MODULES = ['dm-msg-common.mjs', 'dm-groups.mjs', 'dm-groups-view.mjs', 'dm-devices.mjs', 'dm-devices-view.mjs', 'dm-files.mjs', 'dm-files-view.mjs', 'dm-stickers.mjs', 'dm-stickers-view.mjs', 'dm-receipts.mjs', 'dm-relay.mjs', 'dm-messaging.mjs'];
const stripComments = (text) => text.replace(/\/\*[\s\S]*?\*\//g, '').split('\n').filter((line) => !line.trim().startsWith('//')).join('\n');
const RAW_COLOUR = /#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|hwb|lab|lch|oklch|oklab)\(|(?<![-\w])(?:white|black)(?![-\w])/;

test('colours: the new stylesheet and modules use semantic tokens only, never raw colours', () => {
  const css = stripComments(read('dm-messaging.css'));
  assert.ok(!RAW_COLOUR.test(css), 'css has no raw colour');
  for (const name of NEW_MODULES) {
    const code = stripComments(read(name));
    assert.ok(!/#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla)\(|\.style\.(?:color|background)|setAttribute\(["']style/.test(code), `${name} sets no colour`);
  }
});

test('colours: every var(--token) in the new stylesheet is defined by the Hub palette or an existing desktop stylesheet', () => {
  const css = stripComments(read('dm-messaging.css'));
  const used = new Set([...css.matchAll(/var\((--[a-z0-9-]+)/g)].map((m) => m[1]));
  const sources = [readFileSync(new URL('../../hub/app/color-system.css', import.meta.url), 'utf8'),
    ...readdirSync(new URL('./', import.meta.url)).filter((f) => f.endsWith('.css') && f !== 'dm-messaging.css').map((f) => read(f))].join('\n');
  const withFallback = new Set(['--font-mono', '--ds-type-title-size', '--ds-type-meta-size']);
  for (const token of used) {
    if (withFallback.has(token)) { assert.match(css, new RegExp(`var\\(${token},`), `${token} has a fallback`); continue; }
    assert.ok(new RegExp(`${token}\\s*:`).test(sources), `${token} is defined`);
  }
});

test('RTL: the stylesheet has no physical left/right; only the back arrow is flipped under html[dir=rtl]', () => {
  const css = stripComments(read('dm-messaging.css'));
  assert.ok(!/margin-(?:left|right)|padding-(?:left|right)|border-(?:left|right)|text-align:\s*(?:left|right)|float:\s*(?:left|right)|(?:^|[;{\s])(?:left|right)\s*:/m.test(css), 'no physical properties');
  assert.match(css, /html\[dir="rtl"\] #hub-shell \.dm-group-back \.ic \{ transform: scaleX\(-1\)/);
  for (const name of NEW_MODULES) {
    const code = read(name).replace(/(?:input|text|node)\.dir = "ltr"|\.dir = "auto"/g, '');
    assert.ok(!/\.dir\s*=\s*["'](?:ltr|rtl)["']/.test(code), `${name} does not force a page direction`);
  }
});

test('copy: the new views write no explanatory sentences; text is short labels, numbers and coded notices only', () => {
  for (const name of ['dm-groups-view.mjs', 'dm-devices-view.mjs', 'dm-files-view.mjs', 'dm-stickers-view.mjs', 'dm-receipts.mjs']) {
    const code = stripComments(read(name));
    for (const [, literal] of code.matchAll(/"([^"\n]*[ぁ-んァ-ヶ一-龥][^"\n]*)"/g)) {
      assert.ok(literal.length <= 14, `${name}: "${literal}" is a short label`);
      assert.ok(!/[。、！？]/.test(literal), `${name}: "${literal}" is not a sentence`);
    }
  }
});

test('the page links the stylesheet and has every mount point the wiring uses', () => {
  const html = read('index.html');
  assert.ok(html.includes('<link rel="stylesheet" href="./dm-messaging.css">'));
  const doc = new JSDOM(html).window.document;
  for (const id of ['messages-groups', 'messages-group-thread', 'messages-files', 'messages-stickers', 'settings-dm-devices', 'settings-dm-receipts', 'settings-dm-relay']) assert.ok(doc.getElementById(id), id);
  assert.ok(doc.querySelector('.messages-layout #messages-group-thread'), 'the group thread sits inside the messages layout');
  assert.ok(doc.querySelector('#settings-dm-devices').closest('[data-settings-panel="privacy"]'));
  const app = read('app.js');
  assert.match(app, /import \{ createMessaging \} from "\.\/dm-messaging\.mjs"/);
  assert.match(app, /import \{ qrSvg as walletQrSvg \} from "\.\/wallet-qr\.mjs"/);
  assert.match(app, /void dmMessaging\.attach\(\)/);
  assert.match(app, /void dmMessaging\.load\(\)/);
  assert.match(app, /prepend\(\.\.\.dmMessaging\.composerButtons\(\)\)/);
});

function fakeInvoke() {
  const calls = [];
  const invoke = async (command, args) => {
    calls.push([command, args]);
    switch (command) {
      case 'dm_group_list': case 'dm_sticker_packs': return [];
      case 'dm_devices': return { linked: false, devices: [] };
      case 'dm_status': return { mailboxRole: 'none' };
      case 'dm_file_received': return { files: [] };
      case 'dm_receipts': return { one_to_one_read: true, group_read: false, typing: false };
      default: throw new Error('unexpected ' + command);
    }
  };
  return { invoke, calls };
}

test('createMessaging: load reads every area once; attach registers exactly the five dm:// events of this lane and destroy releases them', async () => {
  const w = new JSDOM('<!doctype html><body></body>').window;
  const { invoke, calls } = fakeInvoke();
  const handlers = {};
  const m = createMessaging({ document: w.document, invoke, listen: async (name, h) => { handlers[name] = h; return () => delete handlers[name]; }, activePeer: () => 'k-aki' });
  await m.attach();
  assert.deepEqual(Object.keys(handlers).sort(), ['dm://file', 'dm://group-changed', 'dm://group-left', 'dm://group-message', 'dm://link']);
  await m.load();
  assert.deepEqual(calls.map((c) => c[0]).sort(), ['dm_devices', 'dm_file_received', 'dm_group_list', 'dm_receipts', 'dm_relay_get', 'dm_status', 'dm_sticker_packs']);
  for (const key of ['groupList', 'groupThread', 'devices', 'files', 'stickers', 'receipts']) assert.ok(m.mounts[key] instanceof w.HTMLElement, key);
  const [attach, sticker] = m.composerButtons();
  assert.ok(attach.querySelector('svg') && sticker.querySelector('svg'));
  assert.equal(attach.textContent + sticker.textContent, '', 'icon buttons carry no text');
  m.destroy();
  assert.deepEqual(Object.keys(handlers), []);
  w.close();
});

test('createMessaging: the attach button asks for a file only when a conversation is open', async () => {
  const w = new JSDOM('<!doctype html><body></body>').window;
  const calls = [];
  let peer = null;
  const invoke = async (command, args) => { calls.push([command, args]); return command === 'dm_pick_file' ? null : null; };
  const m = createMessaging({ document: w.document, invoke, activePeer: () => peer });
  const [attach] = m.composerButtons();
  attach.click();
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(calls.length, 0, 'no conversation, no picker');
  peer = 'k-aki';
  attach.click();
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(calls.map((c) => c[0]), ['dm_pick_file'], 'the picker was asked for, and cancelling sent nothing');
  w.close();
});

// The commands the new screens call; each must be registered as a tauri command.
test('commands: every command the new screens invoke exists in Rust', () => {
  const rust = readdirSync(new URL('../src-tauri/src/', import.meta.url)).filter((f) => f.endsWith('.rs')).map((f) => readFileSync(new URL(`../src-tauri/src/${f}`, import.meta.url), 'utf8')).join('\n');
  const registered = new Set([...rust.matchAll(/#\[tauri::command\][\s\S]*?fn\s+([a-z0-9_]+)/g)].map((m) => m[1]));
  const used = new Set();
  for (const name of NEW_MODULES) for (const [, command] of read(name).matchAll(/["'](dm_[a-z0-9_]+)["']/g)) used.add(command);
  for (const notCommand of ['dm_disabled', 'dm_unknown', 'dm_link_invalid', 'dm_group_invalid', 'dm_file_invalid', 'dm_sticker_invalid', 'dm_receipts_invalid', 'dm_relay_invalid']) used.delete(notCommand);
  const missing = [...used].filter((command) => !registered.has(command)).sort();
  assert.deepEqual(missing, [], 'every command the screens invoke is registered in Rust');
});
