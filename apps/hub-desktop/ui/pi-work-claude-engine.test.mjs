import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { codexChoice, claudeChoice, CODEX_NOTE, CLAUDE_NOTE, engineNote, renderEnginePicker } from './pi-work-engine.mjs';
import { buildPiWorkRequest, claudeModelAlias, piWorkErrorText } from './pi-work.mjs';

const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');
const dom = () => {
  const { document } = new JSDOM('<section id="wrap" hidden><select id="engine"></select><p id="note" hidden></p></section>').window;
  return { wrap: document.querySelector('#wrap'), select: document.querySelector('#engine'), note: document.querySelector('#note') };
};
const changed = (select) => select.dispatchEvent(new select.ownerDocument.defaultView.Event('change'));
const codexReady = { id: 'codex', label: 'Codex', available: true, version: '0.155.1', reason: null, detail: null, note: 'x' };
const claudeReady = { id: 'claude', label: 'Claude Code', available: true, version: '2.1.322', reason: null, detail: null, note: 'x' };

test('only a well-formed Claude row becomes a choice, and it is not mistaken for Codex', () => {
  assert.deepEqual(claudeChoice(claudeReady), { available: true, hidden: false, version: '2.1.322', detail: '' });
  assert.equal(claudeChoice(null), null);
  assert.equal(claudeChoice(codexReady), null);
  assert.equal(codexChoice(claudeReady), null);
  assert.equal(claudeChoice({ ...claudeReady, available: 'yes' }), null);
  assert.equal(claudeChoice({ ...claudeReady, version: '<b>x</b>' }).version, '');
});

test('Claude Code that is not installed is hidden; one that is installed but unusable is shown disabled with a short reason', () => {
  assert.equal(claudeChoice({ id: 'claude', available: false, reason: 'claude_not_installed', detail: 'x' }).hidden, true);
  const out = claudeChoice({ id: 'claude', available: false, reason: 'claude_not_logged_in', detail: 'not logged in' });
  assert.deepEqual([out.available, out.hidden], [false, false]);
  assert.match(out.detail, /ログインしていない/);
  assert.equal(claudeChoice({ id: 'claude', available: false, reason: 'other', detail: '' }).hidden, true);
});

test('the picker lists Claude Code after Codex, with a note that only says each action is confirmed', () => {
  const both = dom();
  renderEnginePicker(both, codexChoice(codexReady), claudeChoice(claudeReady));
  assert.deepEqual([...both.select.options].map((option) => option.value), ['', 'codex', 'claude']);
  assert.equal(both.select.options[2].textContent, 'Claude Code 2.1.322');
  assert.equal(both.select.options[2].disabled, false);
  assert.equal(both.wrap.hidden, false);
  assert.equal(both.select.value, '', 'standard stays the default');
  both.select.value = 'claude';
  changed(both.select);
  assert.equal(both.note.textContent, CLAUDE_NOTE);
  assert.match(CLAUDE_NOTE, /1件ずつ確認/);
  assert.ok(!/ログイン|正直|注意/.test(CLAUDE_NOTE), 'no disclaimer copy');
  both.select.value = 'codex';
  changed(both.select);
  assert.equal(both.note.textContent, CODEX_NOTE);

  const only = dom();
  renderEnginePicker(only, null, claudeChoice(claudeReady));
  assert.deepEqual([...only.select.options].map((option) => option.value), ['', 'claude']);
  assert.equal(only.wrap.hidden, false);
  assert.equal(only.note.textContent, CLAUDE_NOTE);

  const unusable = dom();
  renderEnginePicker(unusable, codexChoice(null), claudeChoice({ id: 'claude', available: false, reason: 'claude_not_logged_in', detail: 'x' }));
  assert.equal(unusable.select.options[1].disabled, true);
  assert.match(unusable.note.textContent, /ログインしていない/);
  assert.equal(unusable.select.value, '', 'an unusable Claude Code is not the selection');

  const missing = dom();
  renderEnginePicker(missing, null, claudeChoice({ id: 'claude', available: false, reason: 'claude_not_installed', detail: 'x' }));
  assert.equal(missing.wrap.hidden, true);
  assert.deepEqual([...missing.select.options].map((option) => option.value), ['']);
  assert.equal(engineNote('', null, null), '');
});

test('a Claude Code run sends the engine, only its three model names and no widened permissions', () => {
  const base = { workspace: 'C:/work', prompt: '直して', engine: 'claude', connection: 'x', allowWrite: true, allowExec: true, allowHttp: true };
  assert.deepEqual(buildPiWorkRequest({ ...base, model: 'ollama/m' }), { workspace: 'C:/work', prompt: '直して', allowWrite: false, allowExec: false, allowHttp: false, engine: 'claude' });
  assert.equal(buildPiWorkRequest({ ...base, model: 'opus' }).model, 'opus');
  assert.equal(buildPiWorkRequest({ ...base, model: 'cli:claude/haiku' }).model, 'haiku');
  assert.equal(buildPiWorkRequest({ ...base, model: 'claude/sonnet' }).model, 'sonnet');
  assert.equal(buildPiWorkRequest({ ...base, model: '--dangerously-skip-permissions' }).model, undefined);
  assert.equal(claudeModelAlias('Opus'), 'opus');
  assert.equal(claudeModelAlias('gpt-5'), '');
});

test('Claude Code refuses what it cannot do and may resume its own run', () => {
  const base = { workspace: 'C:/work', prompt: 'x', engine: 'claude' };
  assert.throws(() => buildPiWorkRequest({ ...base, verifyProgram: 'npm', verifyArgs: 'test' }), /Claude Code では/);
  assert.throws(() => buildPiWorkRequest({ ...base, checkers: [{ program: 'tsc' }] }), /Claude Code では/);
  assert.throws(() => buildPiWorkRequest({ ...base, bestOf: '2' }), /Claude Code では/);
  const resumed = buildPiWorkRequest({ ...base, resumeRunId: 'r1' });
  assert.deepEqual([resumed.engine, resumed.resumeRunId], ['claude', 'r1']);
  assert.match(piWorkErrorText('claude_not_logged_in'), /ログイン/);
  assert.match(piWorkErrorText('claude_resume_unavailable'), /続けられません/);
});
