import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { createStickerDm, checkPackText } from './dm-stickers.mjs';
import { createStickerPicker, stickerUrl } from './dm-stickers-view.mjs';
import { createReceipts, renderReceipts, RECEIPT_DEFAULTS } from './dm-receipts.mjs';

const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const tick = () => new Promise((done) => setImmediate(done));
const flush = async () => { for (let i = 0; i < 6; i += 1) await tick(); };
const PNG = 'iVBORw0KGgo'; // base64url, enough for the picker's decoder
const pack = (over = {}) => ({
  v: 1, id: 'pk-' + 'a'.repeat(10), name: 'ねこ', author: 'A'.repeat(43), sig: 'S'.repeat(86),
  license: { kind: 'own', holder: '自分', scope: '' },
  stickers: [{ id: 's1', mime: 'image/png', data: PNG }, { id: 's2', mime: 'image/webp', data: PNG }], ...over,
});

test('checkPackText: the licence field is required, with the holder, and a scope when licensed', () => {
  assert.equal(checkPackText(JSON.stringify(pack())).ok, true);
  const noLicense = pack(); delete noLicense.license;
  assert.deepEqual(checkPackText(JSON.stringify(noLicense)), { ok: false, error: 'license_required' });
  assert.equal(checkPackText(JSON.stringify(pack({ license: { kind: 'own', holder: '  ' } }))).error, 'license_required');
  assert.equal(checkPackText(JSON.stringify(pack({ license: { kind: 'borrowed', holder: 'x' } }))).error, 'license_required');
  assert.equal(checkPackText(JSON.stringify(pack({ license: { kind: 'licensed', holder: '作者さん', scope: '' } }))).error, 'license_required');
  assert.equal(checkPackText(JSON.stringify(pack({ license: { kind: 'licensed', holder: '作者さん', scope: 'この端末のDMで送る用途' } }))).ok, true);
  assert.equal(checkPackText(JSON.stringify(pack({ license: { kind: 'own', holder: 'x'.repeat(201) } }))).error, 'license_required');
});

test('checkPackText: shape, name, count and image types are checked before anything is called', () => {
  assert.equal(checkPackText('').error, 'pack_format');
  assert.equal(checkPackText('{not json').error, 'pack_format');
  assert.equal(checkPackText(JSON.stringify(pack({ name: '' }))).error, 'pack_format');
  assert.equal(checkPackText(JSON.stringify(pack({ name: 'x'.repeat(41) }))).error, 'pack_format');
  assert.equal(checkPackText(JSON.stringify(pack({ stickers: [] }))).error, 'pack_format');
  assert.equal(checkPackText(JSON.stringify(pack({ stickers: Array.from({ length: 121 }, (_, i) => ({ id: `s${i}`, mime: 'image/png', data: PNG })) }))).error, 'pack_format');
  assert.equal(checkPackText(JSON.stringify(pack({ stickers: [{ id: 's', mime: 'image/svg+xml', data: PNG }] }))).error, 'pack_format');
  assert.equal(checkPackText(JSON.stringify(pack({ stickers: [{ id: 's', mime: 'image/gif', data: PNG }] }))).error, 'pack_format');
});

function native() {
  const calls = [];
  const state = { packs: [] };
  const invoke = async (command, args) => {
    calls.push([command, args]);
    switch (command) {
      case 'dm_sticker_packs': return structuredClone(state.packs);
      case 'dm_sticker_import': state.packs.push(JSON.parse(args.pack)); return { id: JSON.parse(args.pack).id };
      case 'dm_sticker_delete': state.packs = state.packs.filter((p) => p.id !== args.pack); return null;
      case 'dm_sticker_send': return { transfer: 'tr-' + 'd'.repeat(20) };
      case 'dm_receipts': return args?.set ? structuredClone(args.set) : { one_to_one_read: true, group_read: false, typing: false };
      default: throw new Error('unexpected ' + command);
    }
  };
  return { invoke, calls, state };
}

test('import: without a licence no command is issued; with one it is, and the pack becomes active', async () => {
  const n = native();
  const s = createStickerDm({ invoke: n.invoke });
  const bad = pack(); delete bad.license;
  assert.equal(await s.importPack(JSON.stringify(bad)), false);
  assert.equal(s.snapshot().error, 'license_required');
  assert.equal(n.calls.filter((c) => c[0] === 'dm_sticker_import').length, 0);
  const text = JSON.stringify(pack());
  assert.equal(await s.importPack(text), true);
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_sticker_import'), ['dm_sticker_import', { pack: text }]);
  assert.equal(s.snapshot().active, pack().id);
  assert.equal(s.snapshot().error, null);
});

test('Rust refusing a pack (bad signature) shows up as the error code', async () => {
  const n = native();
  const refusing = createStickerDm({ invoke: async (c, a) => { if (c === 'dm_sticker_import') throw 'bad_signature'; return n.invoke(c, a); } });
  assert.equal(await refusing.importPack(JSON.stringify(pack())), false);
  assert.equal(refusing.snapshot().error, 'bad_signature');
});

test('send only known stickers to a real peer; the picker closes after sending; delete drops the pack', async () => {
  const n = native();
  n.state.packs = [pack()];
  const s = createStickerDm({ invoke: n.invoke });
  await s.load();
  s.togglePicker(true);
  assert.equal(await s.send('k-aki', pack().id, 'nope'), false);
  assert.equal(await s.send(null, pack().id, 's1'), false);
  assert.equal(n.calls.filter((c) => c[0] === 'dm_sticker_send').length, 0);
  assert.equal(await s.send('k-aki', pack().id, 's1'), true);
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_sticker_send'), ['dm_sticker_send', { peerKey: 'k-aki', pack: pack().id, sticker: 's1' }]);
  assert.equal(s.snapshot().picker, false);
  assert.equal(await s.remove(pack().id), true);
  assert.equal(s.snapshot().packs.length, 0);
});

function kit(t) {
  const w = new JSDOM('<!doctype html><html dir="rtl"><body></body></html>').window;
  t.after(() => w.close());
  const n = native(); n.state.packs = [pack(), pack({ id: 'pk-' + 'b'.repeat(10), name: 'いぬ' })];
  const holder = {}, urls = [];
  const picker = createStickerPicker(w.document, {
    onChoose: (id) => holder.s.choose(id), onSend: (p, st) => holder.s.send('k-aki', p, st), onImport: (text) => holder.s.importPack(text), onToggle: () => holder.s.togglePicker(),
    makeUrl: (blob) => { urls.push(blob.type); return 'blob:test/' + urls.length; },
  });
  holder.s = createStickerDm({ invoke: n.invoke, onChange: (snap) => picker.update(snap) });
  w.document.body.append(picker.root);
  return { w, n, s: holder.s, picker, doc: w.document, urls };
}

test('picker: hidden until opened; tabs per pack; stickers are blob images; clicking sends; RTL document renders', async (t) => {
  const { doc, s, n, urls, picker } = kit(t);
  await s.load();
  assert.equal(doc.querySelector('.dm-stickers').hidden, true);
  const toggle = picker.toggleButton();
  assert.ok(toggle.querySelector('svg'));
  toggle.click();
  assert.equal(doc.querySelector('.dm-stickers').hidden, false);
  assert.equal(doc.querySelectorAll('.dm-sticker-tab').length, 2);
  assert.equal(doc.querySelectorAll('.dm-sticker img').length, 2);
  assert.ok(doc.querySelector('.dm-sticker img').src.startsWith('blob:'));
  assert.deepEqual(urls, ['image/png', 'image/webp']);
  doc.querySelectorAll('.dm-sticker-tab')[1].click();
  assert.ok(doc.querySelector('.dm-sticker-tab.active').textContent === 'いぬ');
  doc.querySelectorAll('.dm-sticker-tab')[0].click();
  doc.querySelector('.dm-sticker').click();
  await flush();
  assert.ok(n.calls.some((c) => c[0] === 'dm_sticker_send' && c[1].sticker === 's1'));
  assert.equal(doc.querySelector('.dm-stickers').hidden, true);
});

test('picker: import form refuses a pack without a licence and shows a coded notice; a valid pack imports', async (t) => {
  const { doc, s, n } = kit(t);
  await s.load(); s.togglePicker(true);
  doc.querySelector('.dm-sticker-add').click();
  const form = doc.querySelector('.dm-sticker-import');
  const bad = pack(); delete bad.license;
  form.querySelector('textarea').value = JSON.stringify(bad);
  form.dispatchEvent(new doc.defaultView.Event('submit', { cancelable: true }));
  await flush();
  assert.equal(doc.querySelector('.dm-notice').dataset.dmError, 'license_required');
  assert.equal(n.calls.filter((c) => c[0] === 'dm_sticker_import').length, 0);
  const form2 = doc.querySelector('.dm-sticker-import');
  form2.querySelector('textarea').value = JSON.stringify(pack({ id: 'pk-' + 'c'.repeat(10), name: 'うさぎ' }));
  form2.dispatchEvent(new doc.defaultView.Event('submit', { cancelable: true }));
  await flush();
  assert.equal(n.calls.filter((c) => c[0] === 'dm_sticker_import').length, 1);
  assert.equal(doc.querySelector('.dm-sticker-tab.active').textContent, 'うさぎ');
});

test('stickerUrl: a broken image payload gives no URL rather than throwing', () => {
  assert.equal(stickerUrl({ mime: 'image/png', data: '***' }, () => 'blob:x'), '');
  assert.equal(stickerUrl(null, () => 'blob:x'), '');
  assert.equal(stickerUrl({ mime: 'image/png', data: PNG }), '');
});

// ---- receipts ----
test('receipts: 1:1 read on, group read and typing off by default; set writes the whole three-field object', async () => {
  assert.deepEqual({ ...RECEIPT_DEFAULTS }, { one_to_one_read: true, group_read: false, typing: false });
  const n = native();
  const r = createReceipts({ invoke: n.invoke });
  await r.load();
  assert.deepEqual({ one_to_one_read: r.snapshot().one_to_one_read, group_read: r.snapshot().group_read, typing: r.snapshot().typing }, { one_to_one_read: true, group_read: false, typing: false });
  assert.equal(await r.set('typing', true), true);
  assert.deepEqual(n.calls.at(-1), ['dm_receipts', { set: { one_to_one_read: true, group_read: false, typing: true } }]);
  assert.equal(await r.set('bogus', true), false);
  assert.equal(await r.set('typing', 'yes'), false);
  assert.equal(n.calls.filter((c) => c[1]?.set).length, 1);
});

test('receipts: a failing read falls back to the defaults, never to more sharing', async () => {
  const r = createReceipts({ invoke: async () => { throw 'dm_disabled'; } });
  assert.equal(await r.load(), false);
  assert.deepEqual({ a: r.snapshot().one_to_one_read, b: r.snapshot().group_read, c: r.snapshot().typing }, { a: true, b: false, c: false });
  assert.equal(r.snapshot().error, 'dm_disabled');
});

test('receipts view: three icon switches with labels as tooltips; toggling calls back with the key and the new value', async (t) => {
  const w = new JSDOM('<!doctype html><html dir="rtl"><body></body></html>').window; t.after(() => w.close());
  const seen = [];
  const box = renderReceipts(w.document, { ...RECEIPT_DEFAULTS, error: null }, (key, value) => seen.push([key, value]));
  w.document.body.append(box);
  const rows = [...box.querySelectorAll('.dm-toggle-row')];
  assert.deepEqual(rows.map((row) => row.dataset.receipt), ['one_to_one_read', 'group_read', 'typing']);
  assert.deepEqual(rows.map((row) => row.querySelector('input').checked), [true, false, false]);
  assert.ok(rows.every((row) => row.querySelector('svg')));
  rows[2].querySelector('input').click();
  rows[0].querySelector('input').click();
  assert.deepEqual(seen, [['typing', true], ['one_to_one_read', false]]);
});
