import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { codexChoice, CODEX_NOTE, renderEnginePicker } from './pi-work-engine.mjs';
import { buildPiWorkRequest, piWorkErrorText } from './pi-work.mjs';

const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const dom = () => {
  const { document } = new JSDOM('<section id="wrap" hidden><select id="engine"></select><p id="note" hidden></p></section>').window;
  return { wrap: document.querySelector('#wrap'), select: document.querySelector('#engine'), note: document.querySelector('#note') };
};
const ready = { id: 'codex', label: 'Codex', available: true, version: '0.155.1', reason: null, detail: null, note: 'x' };

test('only a well-formed Codex row from the backend becomes a choice', () => {
  assert.deepEqual(codexChoice(ready), { available: true, hidden: false, version: '0.155.1', detail: '' });
  assert.equal(codexChoice(null), null);
  assert.equal(codexChoice({ id: 'thin', available: true }), null);
  assert.equal(codexChoice({ id: 'codex', available: 'yes' }), null);
  assert.equal(codexChoice({ ...ready, version: '<b>x</b>' }).version, '');
});

test('Codex that is not installed is not offered; an unusable one is shown disabled with its reason', () => {
  assert.equal(codexChoice({ id: 'codex', available: false, reason: 'codex_not_installed', detail: 'x' }).hidden, true);
  const old = codexChoice({ id: 'codex', available: false, reason: 'codex_version_too_old', detail: 'Codex 0.150.0' });
  assert.deepEqual([old.available, old.hidden], [false, false]);
  assert.match(old.detail, /版が古い/);
  assert.equal(codexChoice({ id: 'codex', available: false, reason: 'other', detail: '' }).hidden, true);
});

test('the picker lists Codex only when the backend says it can run, and the note says each ask is confirmed', () => {
  const none = dom();
  renderEnginePicker(none, null);
  assert.equal(none.wrap.hidden, true);
  assert.deepEqual([...none.select.options].map((option) => option.value), ['']);

  const usable = dom();
  renderEnginePicker(usable, codexChoice(ready));
  assert.equal(usable.wrap.hidden, false);
  assert.deepEqual([...usable.select.options].map((option) => option.value), ['', 'codex']);
  assert.equal(usable.note.textContent, CODEX_NOTE);
  assert.match(CODEX_NOTE, /1件ずつ確認/);
  assert.equal(usable.select.value, '', 'standard stays the default');
  usable.select.value = 'codex';
  assert.equal(usable.select.value, 'codex');

  const stale = dom();
  renderEnginePicker(stale, codexChoice({ id: 'codex', available: false, reason: 'codex_version_too_old', detail: 'x' }));
  assert.equal(stale.wrap.hidden, false);
  assert.equal(stale.select.options[1].disabled, true);
  assert.equal(stale.select.value, '', 'an unusable Codex is not the selection');
});

test('a new Codex run sends the engine and nothing that would widen it', () => {
  const request = buildPiWorkRequest({
    workspace: 'C:/work', prompt: '直して', engine: 'codex', model: 'ollama/m', connection: '', allowWrite: true, allowExec: true, allowHttp: true,
  });
  assert.deepEqual(request, { workspace: 'C:/work', prompt: '直して', allowWrite: false, allowExec: false, allowHttp: false, engine: 'codex' });
});

test('Codex refuses what it cannot do instead of dropping it silently', () => {
  const base = { workspace: 'C:/work', prompt: 'x', engine: 'codex' };
  assert.throws(() => buildPiWorkRequest({ ...base, verifyProgram: 'npm', verifyArgs: 'test' }), /Codex では/);
  assert.throws(() => buildPiWorkRequest({ ...base, checkers: [{ program: 'tsc' }] }), /Codex では/);
  assert.throws(() => buildPiWorkRequest({ ...base, bestOf: '2' }), /Codex では/);
  assert.throws(() => buildPiWorkRequest({ ...base, resumeRunId: 'r1' }), /続けられません/);
  assert.match(piWorkErrorText('codex_version_too_old'), /更新/);
  assert.equal(buildPiWorkRequest({ workspace: 'C:/w', prompt: 'x', engine: 'rm -rf' }).engine, 'thin');
});
