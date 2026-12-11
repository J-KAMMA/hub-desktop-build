// Harness market (docs/hub-harness-market/DESIGN.md sections 4 and 8): the per-run spend cap, the private mark, the run's spend
// display and the wallet's per-token auto-approve limits. Everything here is hidden until the release flag
// (`harness_market_released`, a native compile-time constant, off) says otherwise. Amounts are decimal strings and BigInt only:
// 1 JPYC is 10^18, and no asset is ever converted into another.
import { ASSETS } from './ai-market.mjs';

/** The four assets a cap may name, in display order. Ids and decimals come from ai-market.mjs. */
export const CAP_ASSETS = Object.freeze(['usdc', 'jpyc', 'eurc', 'avax']);
export const CAP_MULTIPLE = 10n; // a run cap is at most 10 x the per-call hard cap
export const symbolOf = (id) => ASSETS[id]?.symbol ?? '';
const idOf = (symbol) => CAP_ASSETS.find((id) => ASSETS[id].symbol === String(symbol).toUpperCase()) ?? null;

/** The largest cap of one asset in atomic units. */
export const maxCapAtomic = (id) => ASSETS[id].cap * CAP_MULTIPLE;

/**
 * A decimal the user typed -> atomic units as a string. `{ atomic: null }` for an empty or zero entry (no cap);
 * `{ invalid: true }` for text that is not a plain decimal within the asset's precision; `clamped` when it was cut to the maximum.
 */
export function capToAtomic(text, id) {
  const asset = ASSETS[id];
  if (!asset) return { atomic: null, invalid: true };
  const raw = String(text ?? '').trim();
  if (!raw) return { atomic: null };
  const match = /^(\d{1,15})(?:\.(\d{1,18}))?$/u.exec(raw);
  if (!match || (match[2] ?? '').length > asset.decimals) return { atomic: null, invalid: true };
  let value = BigInt(match[1]) * 10n ** BigInt(asset.decimals) + BigInt((match[2] ?? '').padEnd(asset.decimals, '0') || '0');
  if (value === 0n) return { atomic: null };
  const max = maxCapAtomic(id);
  const clamped = value > max;
  if (clamped) value = max;
  return { atomic: value.toString(), clamped };
}

/** Atomic units -> the decimal text of that asset (no float, trailing zeros trimmed). */
export function atomicText(atomic, id) {
  const asset = ASSETS[id];
  if (!asset || !/^\d{1,40}$/u.test(String(atomic ?? ''))) return '0';
  const value = BigInt(atomic);
  const unit = 10n ** BigInt(asset.decimals);
  const frac = (value % unit).toString().padStart(asset.decimals, '0').replace(/0+$/u, '');
  return frac ? `${value / unit}.${frac}` : String(value / unit);
}

/** `{usdc: "5", jpyc: ""}` -> `{ budget: {USDC: "5000000"} | null, clamped: [ids], invalid: [ids] }`. */
export function readBudget(values) {
  const budget = {}, clamped = [], invalid = [];
  for (const id of CAP_ASSETS) {
    const result = capToAtomic(values?.[id], id);
    if (result.invalid) invalid.push(id);
    else if (result.atomic) { budget[symbolOf(id)] = result.atomic; if (result.clamped) clamped.push(id); }
  }
  return { budget: Object.keys(budget).length ? budget : null, clamped, invalid };
}

/** The per-asset spend of a run (`market_run_spend`) as rows: settled, and in doubt (未確定) when there is any. */
export function spendRows(summary) {
  if (!summary || typeof summary !== 'object') return [];
  const rows = [];
  for (const [symbol, entry] of Object.entries(summary)) {
    const id = idOf(symbol);
    if (!id || !entry || typeof entry !== 'object') continue;
    const settled = atomicText(entry.settled, id), doubt = atomicText(entry.doubt, id);
    const cap = atomicText(entry.cap, id);
    if (settled === '0' && doubt === '0' && cap === '0') continue;
    rows.push({ id, symbol: ASSETS[id].symbol, settled, doubt: doubt === '0' ? null : doubt, cap: cap === '0' ? null : cap });
  }
  return rows.sort((a, b) => CAP_ASSETS.indexOf(a.id) - CAP_ASSETS.indexOf(b.id));
}

/** One line: `USDC 1.5 · 未確定 0.2 / JPYC 300`. Empty when the run paid nothing. */
export function spendText(summary) {
  return spendRows(summary).map((row) => `${row.symbol} ${row.settled}${row.doubt ? ` · 未確定 ${row.doubt}` : ''}`).join(' / ');
}

/** A stopped-by-cap run offers the resume action; nothing else does. */
export const canRaiseCap = (run) => run?.status === 'stopped_budget';

/** Market rows of the usage view grouped by the local run ID. Rows without a run stay out of every group. */
export function groupUsageByRun(rows) {
  const groups = new Map();
  for (const row of Array.isArray(rows) ? rows : []) {
    if (row?.source !== 'market' || typeof row.run !== 'string' || !row.run) continue;
    const group = groups.get(row.run) ?? { run: row.run, paidAtomic: 0n, calls: 0, rows: [] };
    group.paidAtomic += Number.isFinite(Number(row.paidAtomic)) && Number(row.paidAtomic) > 0 ? BigInt(Math.trunc(Number(row.paidAtomic))) : 0n;
    group.calls += Number.isFinite(row.runs) ? row.runs : 0;
    group.rows.push(row);
    groups.set(row.run, group);
  }
  return [...groups.values()];
}

const node = (document, tag, text, className) => {
  const element = document.createElement(tag);
  if (text) element.textContent = text;
  if (className) element.className = className;
  return element;
};

/** The cap inputs and the private mark of the start dialog. Hidden until `show(true)`. */
export function createCapPanel(document, { onChange = () => {} } = {}) {
  const root = node(document, 'section', '', 'piw-verify piw-market');
  root.hidden = true;
  const title = node(document, 'h4', '支払い上限');
  root.append(title);
  const inputs = new Map();
  for (const id of CAP_ASSETS) {
    const label = node(document, 'label', symbolOf(id), 'piw-market-cap');
    const input = document.createElement('input');
    input.type = 'text'; input.inputMode = 'decimal'; input.autocomplete = 'off'; input.spellcheck = false;
    input.placeholder = '0'; input.dataset.asset = id; input.setAttribute('aria-label', `${symbolOf(id)} 上限`);
    input.addEventListener('input', () => { input.classList.remove('is-invalid'); onChange(); });
    input.addEventListener('blur', () => { // show the clamped value the user will actually get
      const result = capToAtomic(input.value, id);
      if (result.invalid) input.classList.add('is-invalid');
      else if (result.clamped) input.value = atomicText(result.atomic, id);
      onChange();
    });
    label.append(input);
    inputs.set(id, input);
    root.append(label);
  }
  const privateLabel = node(document, 'label', '秘密', 'piw-market-private');
  const privateBox = document.createElement('input');
  privateBox.type = 'checkbox'; privateBox.setAttribute('aria-label', '秘密');
  privateBox.addEventListener('change', onChange);
  privateLabel.prepend(privateBox);
  root.append(privateLabel);
  const values = () => Object.fromEntries(CAP_ASSETS.map((id) => [id, inputs.get(id).value]));
  return {
    root,
    show(on) { root.hidden = on !== true; },
    /** `{ budget, privateRun, invalid }`; `budget` is null when no cap is entered. */
    read() {
      const { budget, invalid } = readBudget(values());
      for (const id of CAP_ASSETS) inputs.get(id).classList.toggle('is-invalid', invalid.includes(id));
      return { budget, privateRun: privateBox.checked, invalid };
    },
    clear() { for (const input of inputs.values()) input.value = ''; privateBox.checked = false; },
    open() { root.hidden = false; root.closest('details')?.setAttribute('open', ''); inputs.get('usdc').focus(); },
  };
}

/** The chains an agent purchase may name (the marketplace mainnets and Base Sepolia). Names are labels only. */
export const LIMIT_CHAINS = Object.freeze([
  [43114, 'Avalanche'], [8453, 'Base'], [42161, 'Arbitrum'], [1, 'Ethereum'], [137, 'Polygon'], [56, 'BNB'], [10, 'OP'], [130, 'Unichain'],
  [480, 'World Chain'], [42220, 'Celo'], [7777777, 'Zora'], [324, 'zkSync'], [143, 'Monad'], [59144, 'Linea'], [57073, 'Ink'], [100, 'Gnosis'],
  [999, 'HyperEVM'], [84532, 'Base Sepolia'],
]);
const chainName = (id) => LIMIT_CHAINS.find(([chain]) => chain === Number(id))?.[1] ?? String(id);

/** A token address, or the chain's coin (`native` or the zero address) as the zero address. `null` for anything else. */
export function tokenOf(text) {
  const raw = String(text ?? '').trim();
  if (/^native$/iu.test(raw)) return '0x0000000000000000000000000000000000000000';
  return /^0x[0-9a-fA-F]{40}$/u.test(raw) ? raw.toLowerCase() : null;
}

/**
 * A decimal the user typed -> atomic units of a token with `decimals` places, as a string. `{ atomic: null }` for an empty or
 * zero entry; `{ invalid: true }` for anything that is not a plain decimal or has more fraction digits than the token has.
 */
export function unitsToAtomic(text, decimals) {
  const places = Number(decimals);
  if (!Number.isInteger(places) || places < 0 || places > 36) return { atomic: null, invalid: true };
  const raw = String(text ?? '').trim();
  if (!raw) return { atomic: null };
  const match = /^(\d{1,30})(?:\.(\d{1,36}))?$/u.exec(raw);
  if (!match || (match[2] ?? '').length > places) return { atomic: null, invalid: true };
  const value = BigInt(match[1]) * 10n ** BigInt(places) + BigInt((match[2] ?? '').padEnd(places, '0') || '0');
  if (value === 0n) return { atomic: null };
  if (value >= 2n ** 128n) return { atomic: null, invalid: true };
  return { atomic: value.toString() };
}

/** Atomic units -> the decimal text of a token with `decimals` places (no float, trailing zeros trimmed). */
export function atomicToUnits(atomic, decimals) {
  const places = Number(decimals);
  if (!/^\d{1,40}$/u.test(String(atomic ?? '')) || !Number.isInteger(places) || places < 0 || places > 36) return '0';
  const value = BigInt(atomic), unit = 10n ** BigInt(places);
  const frac = (value % unit).toString().padStart(places, '0').replace(/0+$/u, '');
  return frac ? `${value / unit}.${frac}` : String(value / unit);
}

/**
 * The wallet settings card: per token (chain + address), 自動で払う上限 (1回 / 1日) in that token's own units. The device's own
 * screen: the list it shows comes from the device and goes nowhere else. A new row reads the symbol and decimals from the chain
 * through the device (two RPC hosts that agree); with no agreed answer there is nothing to save.
 */
export function createAutoApprovePanel({ document, invoke }) {
  const element = node(document, 'div', '', 'card');
  element.id = 'settings-wallet-auto-approve';
  element.dataset.setting = '自動で払う上限';
  element.dataset.keywords = '自動 払う 上限 承認 ウォレット マーケット';
  element.hidden = true;
  element.append(node(document, 'h3', '自動で払う上限', 'setting-label'));
  const state = node(document, 'p', '', 'meta');
  state.setAttribute('role', 'status');
  const list = node(document, 'div', '', 'piw-market-limits');
  element.append(list);

  // The add row.
  const row = node(document, 'div', '', 'piw-market-limit piw-market-limit-add');
  const chain = document.createElement('select');
  chain.setAttribute('aria-label', 'チェーン');
  for (const [id, name] of LIMIT_CHAINS) {
    const option = document.createElement('option');
    option.value = String(id); option.textContent = name;
    chain.append(option);
  }
  const field = (key, label, placeholder) => {
    const wrap = node(document, 'label', label);
    const input = document.createElement('input');
    input.type = 'text'; input.autocomplete = 'off'; input.spellcheck = false; input.placeholder = placeholder;
    input.setAttribute('aria-label', label); input.dataset.field = key;
    wrap.append(input);
    return { wrap, input };
  };
  const token = field('token', 'トークン', '0x… / native'), once = field('payment', '1回', '0'), day = field('day', '1日', '0');
  once.input.inputMode = day.input.inputMode = 'decimal';
  const info = node(document, 'span', '', 'meta piw-market-limit-info');
  const save = node(document, 'button', '保存', 'btn btn-secondary');
  save.type = 'button';
  save.disabled = true;
  row.append(chain, token.wrap, info, once.wrap, day.wrap, save);
  element.append(row);

  // The token as the chain says it is: symbol and decimals, or nothing (unverified).
  let read = null; // { chainId, token, symbol, decimals } for what the inputs name right now
  let asked = 0;
  async function lookup() {
    const ask = ++asked;
    read = null; save.disabled = true; info.textContent = '';
    const address = tokenOf(token.input.value);
    if (!address) { info.textContent = token.input.value.trim() ? '未確認' : ''; return; }
    const chainId = Number(chain.value);
    let answer = null;
    try { answer = await invoke('wallet_auto_approve_token_info', { chainId, token: address }); } catch { answer = null; }
    if (ask !== asked) return;
    const symbol = typeof answer?.symbol === 'string' ? answer.symbol : '';
    if (!/^[\x21-\x7e]{1,12}$/u.test(symbol) || !Number.isInteger(answer?.decimals) || answer.decimals < 0 || answer.decimals > 36) { info.textContent = '未確認'; return; }
    read = { chainId, token: address, symbol, decimals: answer.decimals };
    info.textContent = `${symbol} · ${answer.decimals}`;
    save.disabled = false;
  }
  token.input.addEventListener('change', lookup);
  chain.addEventListener('change', lookup);
  save.addEventListener('click', async () => {
    if (!read) return;
    const a = unitsToAtomic(once.input.value, read.decimals), b = unitsToAtomic(day.input.value, read.decimals);
    if (a.invalid || b.invalid || !a.atomic || !b.atomic) { state.textContent = '入力を確認してください'; return; }
    try {
      await invoke('wallet_auto_approve_set', { chainId: read.chainId, token: read.token, perPayment: a.atomic, perDay: b.atomic });
      once.input.value = day.input.value = token.input.value = '';
      read = null; save.disabled = true; info.textContent = '';
      state.textContent = '';
      await refresh();
    } catch { state.textContent = '保存できませんでした'; }
  });

  // AIの購入: its own switch, off by default (AGENTS.md, agent purchases 2026-12-07). Rust holds the value.
  const agent = node(document, 'button', 'AIの購入', 'btn btn-secondary piw-agent-purchases');
  agent.type = 'button';
  agent.setAttribute('role', 'switch');
  agent.setAttribute('aria-checked', 'false');
  agent.addEventListener('click', async () => {
    const on = agent.getAttribute('aria-checked') !== 'true';
    try {
      await invoke('wallet_agent_purchases_set', { on });
      state.textContent = '';
    } catch { state.textContent = '保存できませんでした'; }
    await refresh();
  });
  element.append(agent, state);

  function limitRow(item) {
    const line = node(document, 'div', '', 'piw-market-limit');
    line.dataset.chain = String(item.chainId); line.dataset.token = item.token;
    line.append(node(document, 'strong', item.symbol || tokenShort(item.token)), node(document, 'span', chainName(item.chainId), 'meta'));
    line.append(node(document, 'span', `1回 ${atomicToUnits(item.perPayment, item.decimals)}`), node(document, 'span', `1日 ${atomicToUnits(item.perDay, item.decimals)}`));
    const remove = node(document, 'button', '×', 'btn btn-ghost');
    remove.type = 'button'; remove.setAttribute('aria-label', '解除'); remove.title = '解除';
    remove.addEventListener('click', async () => {
      try { await invoke('wallet_auto_approve_remove', { chainId: item.chainId, token: item.token }); state.textContent = ''; } catch { state.textContent = '保存できませんでした'; }
      await refresh();
    });
    line.append(remove);
    return line;
  }
  const tokenShort = (value) => `${value.slice(0, 6)}…${value.slice(-4)}`;

  async function refresh() {
    let items = [];
    try { items = await invoke('wallet_auto_approve_list'); } catch { items = []; }
    const rows = [];
    for (const item of Array.isArray(items) ? items.slice(0, 200) : []) {
      if (!Number.isSafeInteger(item?.chainId) || !tokenOf(item.token) || !/^\d{1,40}$/u.test(String(item.perPayment)) || !/^\d{1,40}$/u.test(String(item.perDay))) continue;
      rows.push(limitRow({ chainId: item.chainId, token: item.token, symbol: typeof item.symbol === 'string' && /^[\x21-\x7e]{1,12}$/u.test(item.symbol) ? item.symbol : '', decimals: Number.isInteger(item.decimals) ? item.decimals : 0, perPayment: String(item.perPayment), perDay: String(item.perDay) }));
    }
    list.replaceChildren(...rows);
    let agentOn = false;
    try { agentOn = (await invoke('wallet_agent_purchases_get')) === true; } catch { agentOn = false; }
    agent.setAttribute('aria-checked', agentOn ? 'true' : 'false');
  }
  return { element, refresh, show(on) { element.hidden = on !== true; } };
}

export const assetIdOf = idOf;

export const shortAddress = (value) => {
  const text = String(value ?? '');
  return /^0x[0-9a-fA-F]{40}$/u.test(text) ? `${text.slice(0, 6)}…${text.slice(-4)}` : text.slice(0, 24);
};

const timeText = (seconds) => {
  const value = Number(seconds);
  return Number.isFinite(value) && value > 0 ? new Date(value * 1000).toLocaleString('ja-JP', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' }) : '';
};

/** The doubts `market_doubts` returns -> rows the panel draws. Rows with an unknown asset or a malformed amount are dropped. */
export function doubtRows(list) {
  if (!Array.isArray(list)) return [];
  const rows = [];
  for (const item of list.slice(0, 200)) {
    const id = idOf(item?.asset);
    if (!id || typeof item.runId !== 'string' || !Number.isSafeInteger(item.id) || !/^\d{1,40}$/u.test(String(item.amount ?? ''))) continue;
    rows.push({
      runId: item.runId, id: item.id, asset: ASSETS[id].symbol, amount: atomicText(item.amount, id),
      who: String(item.label || '').slice(0, 60) || shortAddress(item.payTo),
      until: timeText(item.validBefore), at: timeText(item.at), canCheck: item.canCheck === true && item.busy !== true, busy: item.busy === true,
    });
  }
  return rows;
}

const CHECK_WORDS = { released: '戻しました', settled: '支払い済みでした', unchanged: 'まだ確定できません' };
const REASON_WORDS = { not_expired: '期限前', rpc_failed: '確認できません', pending: '承認待ち', tx_mismatch: '内容が一致しません' };

/**
 * 未確定（支払い後に結果が分からなかった分）の一覧。1件ずつ「確認」（チェーンで確かめ、証明できたときだけ戻す）か
 * 「支払い済みにする」（数えたまま確定する）。未払いにする道はチェーンの証明なしには無い。0件なら何も出さない。
 */
export function createDoubtPanel({ document, invoke, onChange = () => {} }) {
  const element = node(document, 'section', '', 'piw-verify piw-doubts');
  element.hidden = true;
  const head = node(document, 'h4', '未確定');
  const refreshButton = node(document, 'button', '↻', 'btn btn-ghost');
  refreshButton.type = 'button'; refreshButton.setAttribute('aria-label', '更新'); refreshButton.title = '更新';
  const status = node(document, 'p', '', 'meta');
  status.setAttribute('role', 'status');
  const list = node(document, 'div', '', 'piw-doubt-list');
  element.append(head, refreshButton, list, status);
  let busy = false;
  async function refresh() {
    let rows = [];
    try { rows = doubtRows(await invoke('market_doubts')); } catch { rows = []; }
    list.replaceChildren();
    element.hidden = rows.length === 0 && !status.textContent;
    for (const row of rows) {
      const line = node(document, 'div', '', 'piw-doubt');
      line.dataset.run = row.runId; line.dataset.id = String(row.id);
      const main = node(document, 'span', '', 'piw-doubt-main');
      main.append(node(document, 'strong', `${row.asset} ${row.amount}`), node(document, 'span', [row.who, row.until && `〜${row.until}`].filter(Boolean).join(' · '), 'meta'));
      const check = node(document, 'button', '確認', 'btn btn-ghost');
      check.type = 'button'; check.disabled = !row.canCheck; check.dataset.action = 'check';
      check.addEventListener('click', () => act(row, 'check'));
      const settled = node(document, 'button', '支払い済みにする', 'btn btn-ghost');
      settled.type = 'button'; settled.disabled = row.busy; settled.dataset.action = 'settled';
      settled.addEventListener('click', () => act(row, 'settled'));
      line.append(main, check, settled);
      list.append(line);
    }
    return rows.length;
  }
  async function act(row, how) {
    if (busy) return;
    busy = true; status.textContent = '';
    try {
      const result = await invoke('market_doubt_resolve', { runId: row.runId, id: row.id, how });
      const key = result?.result;
      status.textContent = key === 'unchanged' ? `${CHECK_WORDS.unchanged}（${REASON_WORDS[result.reason] ?? '確認できません'}）` : (CHECK_WORDS[key] ?? '');
      onChange();
    } catch { status.textContent = '確認できませんでした'; }
    busy = false;
    await refresh();
  }
  refreshButton.addEventListener('click', () => { status.textContent = ''; void refresh(); });
  return { element, refresh, show(on) { if (on !== true) element.hidden = true; } };
}
