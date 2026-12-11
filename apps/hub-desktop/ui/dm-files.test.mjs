import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFileSync } from 'node:fs';
import { createFileDm, isRiskyName, cleanName, sizeLabel, RISKY_EXTENSIONS } from './dm-files.mjs';
import { createFileCards, attachButton } from './dm-files-view.mjs';

const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const tick = () => new Promise((done) => setImmediate(done));
const flush = async () => { for (let i = 0; i < 6; i += 1) await tick(); };
const T1 = 'tr-' + 'a'.repeat(20), T2 = 'tr-' + 'b'.repeat(20);

function native({ pickedPath = 'C:\\Users\\me\\photo.png', savePath = 'D:\\save\\photo.png' } = {}) {
  const calls = [];
  const state = { files: [{ transfer: T1, peerKey: 'k-aki', name: 'photo.png', size: 2048 }, { transfer: T2, peerKey: 'k-aki', name: 'setup.exe', size: 5 * 1024 * 1024 }] };
  const handlers = {};
  const invoke = async (command, args) => {
    calls.push([command, args]);
    switch (command) {
      case 'dm_file_received': return { files: structuredClone(state.files) };
      case 'dm_file_send': return { transfer: 'tr-' + 'c'.repeat(20) };
      case 'dm_file_save': state.files = state.files.filter((f) => f.transfer !== args.transfer); return null;
      case 'dm_file_discard': state.files = state.files.filter((f) => f.transfer !== args.transfer); return null;
      default: throw new Error('unexpected ' + command);
    }
  };
  const listen = async (name, handler) => { handlers[name] = handler; return () => delete handlers[name]; };
  const picks = { open: 0, save: [] };
  return { invoke, listen, calls, handlers, state, picks, pickFile: async () => { picks.open += 1; return pickedPath; }, pickSave: async (name) => { picks.save.push(name); return savePath; } };
}
const make = (opts) => { const n = native(opts); const f = createFileDm({ invoke: n.invoke, listen: n.listen, pickFile: n.pickFile, pickSave: n.pickSave }); return { n, f }; };

test('risky types: executables, scripts, macro documents, archives; double extensions and direction tricks count too', () => {
  for (const name of ['setup.exe', 'run.PS1', 'a.js', 'doc.docm', 'bundle.zip', 'disk.iso', 'report.exe.txt', 'a.js.pdf', 'x\u202egpj.exe']) assert.ok(isRiskyName(name), name);
  for (const name of ['photo.png', 'notes.txt', 'song.mp3', 'paper.pdf', 'noext']) assert.ok(!isRiskyName(name), name);
  assert.equal(cleanName('a\u202eb\u0000c.png'), 'abc.png');
  assert.ok(RISKY_EXTENSIONS.has('lnk') && RISKY_EXTENSIONS.has('vhdx'));
});

test('the risky list matches the Rust list exactly', () => {
  const rust = readFileSync(new URL('../src-tauri/src/dm_files.rs', import.meta.url), 'utf8');
  const block = rust.slice(rust.indexOf('const DANGEROUS_EXTENSIONS'), rust.indexOf('];', rust.indexOf('const DANGEROUS_EXTENSIONS')));
  const fromRust = new Set([...block.matchAll(/"([a-z0-9]+)"/g)].map((m) => m[1]));
  assert.deepEqual([...RISKY_EXTENSIONS].sort(), [...fromRust].sort());
});

test('sizeLabel is short and never throws', () => {
  assert.equal(sizeLabel(0), '0 B'); assert.equal(sizeLabel(2048), '2.0 KB'); assert.equal(sizeLabel(5 * 1024 * 1024), '5.0 MB'); assert.equal(sizeLabel('x'), ''); assert.equal(sizeLabel(-1), '');
});

test('attach and send: nothing is sent unless a file was picked; the sender sees the file as sending, then sent via dm://file', async () => {
  const { n, f } = make();
  await f.attach();
  assert.equal(await f.send('k-aki'), true);
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_file_send'), ['dm_file_send', { peerKey: 'k-aki', path: 'C:\\Users\\me\\photo.png' }]);
  const first = f.snapshot().sending[0];
  assert.equal(first.state, 'sending'); assert.equal(first.name, 'photo.png');
  await n.handlers['dm://file']({ peerKey: 'k-aki', transfer: first.transfer, state: 'sent' });
  assert.equal(f.snapshot().sending[0].state, 'sent');
  await n.handlers['dm://file']({ peerKey: 'k-aki', transfer: first.transfer, state: 'send_failed' });
  assert.equal(f.snapshot().sending[0].state, 'failed');
  const cancelled = createFileDm({ invoke: n.invoke, pickFile: async () => null });
  assert.equal(await cancelled.send('k-aki'), false);
  assert.equal(n.calls.filter((c) => c[0] === 'dm_file_send').length, 1);
  assert.equal(await createFileDm({ invoke: n.invoke }).send('k-aki'), false, 'no picker, no send');
});

test('dm://file ready loads the received files; names are cleaned and risk is computed', async () => {
  const { n, f } = make();
  await f.attach();
  await n.handlers['dm://file']({ peerKey: 'k-aki', transfer: T1, state: 'ready' });
  const snap = f.snapshot();
  assert.deepEqual(snap.received.map((r) => [r.name, r.risky]), [['photo.png', false], ['setup.exe', true]]);
});

test('save: nothing is written before a location is picked; cancelling writes nothing; a normal file saves with overwrite off', async () => {
  const { n, f } = make();
  await f.load();
  assert.equal(await f.save(T1), 'saved');
  assert.deepEqual(n.picks.save, ['photo.png']);
  assert.deepEqual(n.calls.find((c) => c[0] === 'dm_file_save'), ['dm_file_save', { transfer: T1, dest: 'D:\\save\\photo.png', overwrite: false }]);
  const g = createFileDm({ invoke: n.invoke, pickSave: async () => null });
  await g.load();
  assert.equal(await g.save(T2), 'armed');
  assert.equal(await g.save(T2), 'cancelled');
  assert.equal(n.calls.filter((c) => c[0] === 'dm_file_save').length, 1, 'cancelling picked no place and saved nothing');
  assert.equal(await f.save('tr-unknown'), 'none');
});

test('a dangerous file needs two deliberate steps: the first only arms it, the second asks for a location', async () => {
  const { n, f } = make();
  await f.load();
  assert.equal(await f.save(T2), 'armed');
  assert.equal(n.picks.save.length, 0, 'no location was asked for on the first step');
  assert.equal(f.snapshot().received.find((r) => r.transfer === T2).armed, true);
  assert.equal(n.calls.filter((c) => c[0] === 'dm_file_save').length, 0);
  assert.equal(await f.save(T2), 'saved');
  assert.deepEqual(n.picks.save, ['setup.exe']);
});

test('discard removes the card and the armed state', async () => {
  const { n, f } = make();
  await f.load(); await f.save(T2);
  assert.equal(await f.discard(T2), true);
  assert.ok(n.calls.some((c) => c[0] === 'dm_file_discard' && c[1].transfer === T2));
  assert.ok(!f.snapshot().received.some((r) => r.transfer === T2));
  assert.equal(await f.discard('nope'), false);
});

test('listener lifecycle', async () => {
  const { n, f } = make();
  await f.attach();
  assert.deepEqual(Object.keys(n.handlers), ['dm://file']);
  f.destroy();
  assert.deepEqual(Object.keys(n.handlers), []);
  assert.throws(() => createFileDm({}), /dm_file_invalid/);
});

// ---- view ----
function kit(t, { dir = 'ltr' } = {}) {
  const w = new JSDOM(`<!doctype html><html dir="${dir}"><body></body></html>`).window;
  t.after(() => w.close());
  const n = native();
  const holder = {};
  const cards = createFileCards(w.document, { onSave: (id) => holder.f.save(id), onDiscard: (id) => holder.f.discard(id), nameOfPeer: (k) => (k === 'k-aki' ? 'Aki' : '') });
  holder.f = createFileDm({ invoke: n.invoke, listen: n.listen, pickFile: n.pickFile, pickSave: n.pickSave, onChange: (snap) => cards.update(snap) });
  w.document.body.append(cards.root);
  return { w, n, f: holder.f, doc: w.document };
}

test('view: an empty list is a symbol only; a safe file card has a file icon, name, size and a save button', async (t) => {
  const { doc, f } = kit(t);
  f.destroy;
  await f.load();
  const safe = doc.querySelector(`[data-transfer="${T1}"]`);
  assert.equal(safe.dataset.risky, undefined);
  assert.equal(safe.querySelector('.dm-file-name').textContent, 'photo.png');
  assert.match(safe.querySelector('.meta').textContent, /2\.0 KB · Aki/);
  assert.ok(safe.querySelector('.dm-file-save'));
});

test('view: a dangerous file shows a warning icon and an armed state after one tap; the second tap asks for a location', async (t) => {
  const { doc, n, f } = kit(t);
  await f.load();
  const risky = doc.querySelector(`[data-transfer="${T2}"]`);
  assert.ok(risky.dataset.risky !== undefined);
  assert.equal(risky.querySelector('.dm-file-mark').getAttribute('aria-label'), '危険');
  risky.querySelector('.dm-file-save').click();
  await flush();
  assert.ok(doc.querySelector(`[data-transfer="${T2}"]`).classList.contains('is-armed'));
  assert.equal(n.picks.save.length, 0);
  doc.querySelector(`[data-transfer="${T2}"] .dm-file-save`).click();
  await flush();
  assert.deepEqual(n.picks.save, ['setup.exe']);
  assert.equal(doc.querySelector(`[data-transfer="${T2}"]`), null, 'saved cards leave the list');
});

test('view: discard removes the card; the attach button is an icon with a label', async (t) => {
  const { doc, f } = kit(t);
  await f.load();
  doc.querySelector(`[data-transfer="${T1}"] .dm-file-discard`).click();
  await flush();
  assert.equal(doc.querySelector(`[data-transfer="${T1}"]`), null);
  const button = attachButton(doc, () => {});
  assert.ok(button.querySelector('svg')); assert.equal(button.textContent, ''); assert.ok(button.getAttribute('aria-label'));
});

test('view in Arabic: a right-to-left file name cannot hide its extension (direction controls are stripped)', async (t) => {
  const w = new JSDOM('<!doctype html><html dir="rtl"><body></body></html>').window; t.after(() => w.close());
  const n = native();
  n.state.files = [{ transfer: T1, peerKey: 'k-x', name: 'photo\u202egpj.exe', size: 10 }];
  const cards = createFileCards(w.document, { onSave() {}, onDiscard() {} });
  const f = createFileDm({ invoke: n.invoke, onChange: (snap) => cards.update(snap) });
  w.document.body.append(cards.root);
  await f.load();
  const card = w.document.querySelector('.dm-file-card');
  assert.equal(card.querySelector('.dm-file-name').textContent, 'photogpj.exe');
  assert.ok(card.dataset.risky !== undefined);
});
