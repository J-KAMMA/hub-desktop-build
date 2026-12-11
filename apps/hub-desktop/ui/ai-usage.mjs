// 設定「AI」の「使用量」：この PC で走らせた作業の記録から、今月のモデルごとの回数とトークン数を数える。
// チャット・スマホ・翻訳・Brave の分は byok_usage_month（回数とトークン数だけを月ごとに貯めた記録）から足す。
// 金額は出さない（値段の表を持たない）。請求額は提供元の画面で見る。
import { shortModelName } from './pi-model-picker.mjs';
import { groupUsageByRun } from './harness-market.mjs';

const BILLING = {
  anthropic: ['Anthropic', 'https://console.anthropic.com/settings/usage'],
  openai: ['OpenAI', 'https://platform.openai.com/usage'],
  openrouter: ['OpenRouter', 'https://openrouter.ai/activity'],
  google: ['Google AI Studio', 'https://aistudio.google.com/usage'],
  deepseek: ['DeepSeek', 'https://platform.deepseek.com/usage'],
  xai: ['xAI', 'https://console.x.ai/'],
  mistral: ['Mistral', 'https://console.mistral.ai/usage'],
};
const count = (value) => (Number.isFinite(value) && value > 0 ? value : 0);
const providerOf = (model) => String(model ?? '').split('/')[0].toLowerCase();
const SOURCE_LABELS = { work: '作業', chat: 'チャット', phone: 'スマホ', translate: '翻訳', web_search: 'Web検索', hubpedia: 'ハブペディア', market: 'マーケット' };
const usdc = (atomic) => `${(atomic / 1e6).toFixed(6).replace(/0+$/, '').replace(/\.$/, '')} USDC`;

/** byok_usage_month の行を、作業の行と同じ形にする。知らない使い道は捨てる。 */
export function apiUsageRows(value) {
  return (Array.isArray(value?.rows) ? value.rows : []).filter((row) => row && Object.hasOwn(SOURCE_LABELS, row.source) && row.source !== 'work')
    .map((row) => ({ source: row.source, model: String(row.model || '').slice(0, 200), runs: count(row.requests), requests: count(row.requests), input: count(row.inputTokens), output: count(row.outputTokens), paidAtomic: count(Number(row.paidAtomic)), ...(typeof row.run === 'string' && row.run ? { run: row.run } : {}) }))
    .filter((row) => row.model && row.runs);
}

/** 今月（この PC の時刻）に始めた作業を、モデルごとに足す。トークンが 0 の作業は数えない。 */
export function monthlyUsage(runs, now = Date.now()) {
  const from = new Date(now); from.setDate(1); from.setHours(0, 0, 0, 0);
  const rows = new Map();
  for (const run of Array.isArray(runs) ? runs : []) {
    if (!run || Number(run.startedAtMs) < from.getTime()) continue;
    const usage = run.usage ?? {};
    const input = count(usage.input) + count(usage.cacheRead) + count(usage.cacheWrite), output = count(usage.output);
    if (!input && !output) continue;
    const model = String(run.model || '').trim() || '既定のモデル';
    const row = rows.get(model) ?? { source: 'work', model, runs: 0, requests: 0, input: 0, output: 0 };
    row.runs += 1; row.requests += count(usage.requests); row.input += input; row.output += output;
    rows.set(model, row);
  }
  return [...rows.values()].sort((a, b) => (b.input + b.output) - (a.input + a.output));
}

export const formatTokens = (value) => value >= 1e6 ? `${(value / 1e6).toFixed(1)}M` : value >= 1e3 ? `${(value / 1e3).toFixed(1)}k` : String(value);

export function billingLinks(rows) {
  const seen = new Set();
  for (const row of rows) {
    const parts = row.model.split('/');
    // openrouter/anthropic/... は OpenRouter が請求する。
    if (parts.length > 1 && BILLING[providerOf(row.model)]) seen.add(providerOf(row.model));
  }
  return [...seen].map((key) => ({ key, label: BILLING[key][0], url: BILLING[key][1] }));
}

export function createAiUsagePanel({ document, invoke, now = () => Date.now(), openUrl = (url) => invoke('open_external', { url }) }) {
  const make = (tag, text, className) => { const node = document.createElement(tag); if (text) node.textContent = text; if (className) node.className = className; return node; };
  const element = make('div', '', 'card');
  element.id = 'settings-ai-usage';
  element.dataset.setting = 'AIの使用量';
  element.dataset.keywords = '使用量 トークン API 料金 請求 今月';
  const title = make('h3', '今月の使用量', 'setting-label');
  const body = make('div', '', 'ai-usage-body');
  const note = make('p', 'この PC から自分の鍵で使った分です。CLI の分は入りません。金額は各社の画面で確かめてください。', 'meta');
  element.append(title, body, note);

  async function refresh() {
    const [work, api] = await Promise.allSettled([invoke('pi_work_list', {}), invoke('byok_usage_month')]);
    if (work.status === 'rejected' && api.status === 'rejected') { body.replaceChildren(make('p', '読み込めませんでした。', 'meta')); return; }
    const rows = [...(work.status === 'fulfilled' ? monthlyUsage(work.value, now()) : []), ...(api.status === 'fulfilled' ? apiUsageRows(api.value) : [])]
      .sort((a, b) => (b.input + b.output) - (a.input + a.output) || b.runs - a.runs);
    if (!rows.length) { body.replaceChildren(make('p', 'まだありません', 'meta')); return; }
    const table = make('table', '', 'ai-usage-table');
    const head = make('tr');
    for (const label of ['モデル', '使い道', '回数', '入力', '出力']) head.append(make('th', label));
    table.append(head);
    for (const row of rows) {
      const tr = make('tr');
      const name = make('td', shortModelName(row.model) || row.model); name.title = row.model;
      tr.append(name, make('td', row.paidAtomic ? `${SOURCE_LABELS[row.source] ?? ''} · ${usdc(row.paidAtomic)}` : (SOURCE_LABELS[row.source] ?? '')), make('td', String(row.runs)), make('td', formatTokens(row.input)), make('td', formatTokens(row.output)));
      table.append(tr);
    }
    const nodes = [table];
    const runs = groupUsageByRun(rows);
    if (runs.length) {
      const list = make('ul', '', 'ai-usage-runs');
      for (const group of runs) {
        const paid = group.paidAtomic > 0n ? usdc(Number(group.paidAtomic)) : '';
        list.append(make('li', [`実行 ${group.run.slice(0, 8)}`, `${group.calls}回`, paid].filter(Boolean).join(' · ')));
      }
      nodes.push(list);
    }
    const links = billingLinks(rows);
    if (links.length) {
      const line = make('p', '', 'ai-usage-links');
      for (const link of links) {
        const button = make('button', `${link.label} の請求 ↗`, 'btn btn-ghost'); button.type = 'button';
        button.addEventListener('click', () => { void Promise.resolve(openUrl(link.url)).catch(() => undefined); });
        line.append(button);
      }
      nodes.push(line);
    }
    body.replaceChildren(...nodes);
  }
  return { element, refresh };
}
