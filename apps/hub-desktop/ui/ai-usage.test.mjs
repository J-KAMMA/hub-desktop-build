import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { monthlyUsage, billingLinks, formatTokens, createAiUsagePanel, apiUsageRows } from './ai-usage.mjs';
const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');

const now = new Date(2026, 10, 22, 12).getTime();
const run = (model, input, output, startedAtMs = now - 1000, extra = {}) => ({ model, startedAtMs, usage: { requests: 2, input, output, cacheRead: 0, cacheWrite: 0, ...extra } });

test('sums this month per model, skips last month and empty runs', () => {
  const rows = monthlyUsage([
    run('anthropic/claude-sonnet-4-5', 1000, 200),
    run('anthropic/claude-sonnet-4-5', 500, 100, now - 2000, { cacheRead: 300 }),
    run('ollama/qwen2.5:3b', 50, 10),
    run('openai/gpt-5', 9999, 9999, new Date(2026, 9, 31, 23).getTime()),
    run('openai/gpt-5', 0, 0),
  ], now);
  assert.deepEqual(rows.map(r => [r.model, r.runs, r.requests, r.input, r.output]), [
    ['anthropic/claude-sonnet-4-5', 2, 4, 1800, 300],
    ['ollama/qwen2.5:3b', 1, 2, 50, 10],
  ]);
});

test('billing links follow who bills, not the model maker', () => {
  const links = billingLinks([{ model: 'openrouter/anthropic/claude-sonnet-4-5' }, { model: 'anthropic/x' }, { model: 'ollama/q' }, { model: 'bare' }]);
  assert.deepEqual(links.map(l => l.key), ['openrouter', 'anthropic']);
});

test('token labels stay short', () => {
  assert.equal(formatTokens(950), '950');
  assert.equal(formatTokens(12_345), '12.3k');
  assert.equal(formatTokens(2_500_000), '2.5M');
});

test('panel shows a row per model and opens the billing page', async () => {
  const { document } = new JSDOM('<body></body>').window;
  const opened = [];
  const panel = createAiUsagePanel({ document, now: () => now, openUrl: url => opened.push(url),
    invoke: async (name) => name === 'pi_work_list' ? [run('openrouter/anthropic/claude-sonnet-4-5', 1500, 20)]
      : { month: '2026-11', rows: [{ source: 'chat', model: 'anthropic/claude-haiku-4-5', requests: 3, inputTokens: 40, outputTokens: 9 }] } });
  await panel.refresh();
  const cells = [...panel.element.querySelectorAll('td')].map(td => td.textContent);
  assert.deepEqual(cells, ['claude-sonnet-4-5', '作業', '1', '1.5k', '20', 'claude-haiku-4-5', 'チャット', '3', '40', '9']);
  assert.equal(panel.element.querySelector('td').title, 'openrouter/anthropic/claude-sonnet-4-5');
  panel.element.querySelector('.ai-usage-links button').click();
  assert.deepEqual(opened, ['https://openrouter.ai/activity']);
});

test('panel says so when empty or unreadable', async () => {
  const { document } = new JSDOM('<body></body>').window;
  const empty = createAiUsagePanel({ document, now: () => now, invoke: async () => [] });
  await empty.refresh();
  assert.equal(empty.element.querySelector('.ai-usage-body').textContent, 'まだありません');
  const brokenApiOnly = createAiUsagePanel({ document, now: () => now, invoke: async (name) => { if (name === 'byok_usage_month') throw new Error('x'); return [run('a/b', 5, 1)]; } });
  await brokenApiOnly.refresh();
  assert.equal(brokenApiOnly.element.querySelectorAll('tr').length, 2, 'one side failing still shows the other');
  const broken = createAiUsagePanel({ document, now: () => now, invoke: async () => { throw new Error('x'); } });
  await broken.refresh();
  assert.equal(broken.element.querySelector('.ai-usage-body').textContent, '読み込めませんでした。');
});

test('API rows keep known sources only and drop empty ones', () => {
  const rows = apiUsageRows({ rows: [{ source: 'web_search', model: 'brave-search', requests: 4, inputTokens: 0, outputTokens: 0 }, { source: 'evil', model: 'x', requests: 1 }, { source: 'chat', model: 'a/b', requests: 0 }, null] });
  assert.deepEqual(rows.map(r => [r.source, r.model, r.runs]), [['web_search', 'brave-search', 4]]);
  assert.deepEqual(apiUsageRows(null), []);
});

test('market rows show what was paid', async () => {
  const { document } = new JSDOM('<body></body>').window;
  const panel = createAiUsagePanel({ document, now: () => now, invoke: async (name) => name === 'pi_work_list' ? []
    : { rows: [{ source: 'market', model: 'echo.example/echo', requests: 2, inputTokens: 0, outputTokens: 0, paidAtomic: '20000', network: 'eip155:43113' }] } });
  await panel.refresh();
  assert.deepEqual([...panel.element.querySelectorAll('td')].map(td => td.textContent), ['echo', 'マーケット · 0.02 USDC', '2', '0', '0']);
});
