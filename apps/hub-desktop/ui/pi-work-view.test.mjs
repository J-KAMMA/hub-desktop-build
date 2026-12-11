import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { toolKind, toolLabel, toolIcon, formatDuration, workedText, changedFilesOf, changesSummaryText } from './pi-work-view.mjs';
const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');

test('tool names map to the five row kinds with short Japanese labels; unknown tools keep their name', () => {
  assert.deepEqual(['hub_read', 'hub_list', 'hub_write', 'hub_edit', 'hub_exec', 'codex_command', 'hub_http', 'hub_web_search', 'mystery'].map(toolKind), ['read', 'list', 'write', 'edit', 'command', 'command', 'http', 'search', 'other']);
  assert.equal(toolLabel({ name: 'hub_exec', detail: 'npm test' }), 'コマンドを実行：npm test');
  assert.equal(toolLabel({ name: 'hub_edit', detail: 'src/a.ts' }), 'ファイルを編集：src/a.ts');
  assert.equal(toolLabel({ name: 'hub_read' }), 'ファイルを読む');
  assert.equal(toolLabel({ name: 'mystery', detail: 'x\ny' }), 'mystery：x y');
  assert.equal(toolLabel({}), 'tool');
});
test('every kind draws a 16px-class icon from plain paths and hostile names add no markup', () => {
  const document = new JSDOM('<main></main>').window.document;
  for (const kind of ['read', 'list', 'write', 'edit', 'command', 'http', 'search', 'pay', 'finish', 'other', 'unknown']) {
    const svg = toolIcon(document, kind); assert.equal(svg.namespaceURI, 'http://www.w3.org/2000/svg'); assert.equal(svg.getAttribute('aria-hidden'), 'true'); assert.ok(svg.querySelectorAll('path').length >= 1);
  }
  const label = toolLabel({ name: '<img src=x onerror=bad()>', detail: '<b>' }); document.body.append(Object.assign(document.createElement('span'), { textContent: label })); assert.equal(document.querySelector('img,b'), null);
});
test('durations and the 「作業しました」 line', () => {
  assert.deepEqual([0, 8e3, 72e3, 60e3, 3723e3, -1, NaN].map(formatDuration), ['0秒', '8秒', '1分12秒', '1分', '1時間2分', '', '']);
  assert.equal(workedText({ startedAtMs: 1000, endedAtMs: 73000 }), '1分12秒 作業しました'); assert.equal(workedText({ startedAtMs: 1000 }), '作業しました'); assert.equal(workedText({ startedAtMs: 1000, endedAtMs: null }), '作業しました'); assert.equal(workedText(null), '作業しました');
});
test('the change summary counts recorded files only', () => {
  assert.equal(changedFilesOf({ changes: { items: [{}, {}, {}] } }), 3); assert.equal(changedFilesOf({ changes: null }), 0); assert.equal(changedFilesOf({}), 0); assert.equal(changedFilesOf(null), 0);
  assert.equal(changesSummaryText(3), '3 個のファイルを変更');
});
