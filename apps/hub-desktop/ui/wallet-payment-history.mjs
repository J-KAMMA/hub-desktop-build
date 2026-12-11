// The wallet's own record of payment signatures (x402 and prepaid vouchers): `wallet_payment_history`, newest first, paged.
// Amounts are decimal strings and BigInt only; a row with an unknown asset or a malformed amount is dropped, never guessed.
import { ASSETS } from './ai-market.mjs';
import { CAP_ASSETS, assetIdOf, atomicText, shortAddress } from './harness-market.mjs';

export const PAGE = 20;

const timeText = (iso) => {
  const time = Date.parse(iso);
  return Number.isFinite(time) ? new Date(time).toLocaleString('ja-JP', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' }) : '';
};

/** `rows` of `wallet_payment_history` -> `{ asset, amount, payee, at, auto }[]`. */
export function paymentRows(rows) {
  if (!Array.isArray(rows)) return [];
  const out = [];
  for (const row of rows.slice(0, 100)) {
    const id = assetIdOf(row?.asset);
    if (!id || !CAP_ASSETS.includes(id) || !/^\d{1,40}$/u.test(String(row.atomic ?? '')) || !['auto', 'approved', 'ai'].includes(row.kind)) continue;
    out.push({ asset: ASSETS[id].symbol, amount: atomicText(row.atomic, id), payee: shortAddress(row.payee), at: timeText(row.at), auto: row.kind === 'auto', ai: row.kind === 'ai' });
  }
  return out;
}

const node = (document, tag, text, className) => {
  const element = document.createElement(tag);
  if (text) element.textContent = text;
  if (className) element.className = className;
  return element;
};

/** The payment history list: amount, asset, payee (short), time and a 自動 badge for auto-approved ones. */
export function createPaymentHistory({ document, invoke }) {
  const element = node(document, 'section', '', 'wallet-section wallet-payment-history');
  element.setAttribute('aria-label', '支払いの履歴');
  const list = node(document, 'div');
  const state = node(document, 'p', '', 'wallet-note');
  state.setAttribute('role', 'status');
  const more = node(document, 'button', '⌄', 'btn btn-ghost');
  more.type = 'button'; more.hidden = true; more.setAttribute('aria-label', 'さらに表示'); more.title = 'さらに表示';
  // No reload glyph: the list reloads each time the 支払い tab is opened (rail-wallet.mjs).
  element.append(list, state, more);
  let offset = 0, pending = false, destroyed = false;
  const draw = (rows) => {
    for (const row of paymentRows(rows)) {
      const line = node(document, 'div', '', 'wallet-list-row wallet-payment-row');
      const icon = node(document, 'span', '↑', 'wallet-history-icon');
      icon.setAttribute('aria-hidden', 'true');
      const main = node(document, 'span', '', 'wallet-history-main');
      const title = node(document, 'strong', `${row.amount} ${row.asset}`);
      if (row.auto) title.append(' ', node(document, 'span', '自動', 'wallet-payment-badge'));
      if (row.ai) title.append(' ', node(document, 'span', 'AI', 'wallet-payment-badge'));
      main.append(title, node(document, 'span', [row.payee, row.at].filter(Boolean).join(' · '), 'wallet-note'));
      line.append(icon, main);
      list.append(line);
    }
  };
  async function load(reset) {
    if (pending || destroyed) return;
    pending = true;
    if (reset) { offset = 0; list.replaceChildren(); }
    try {
      const page = await invoke('wallet_payment_history', { offset, limit: PAGE });
      if (destroyed) return;
      const rows = Array.isArray(page?.rows) ? page.rows : [];
      draw(rows);
      offset += rows.length;
      more.hidden = page?.hasMore !== true || rows.length === 0;
      state.textContent = offset === 0 ? '支払いはまだありません' : '';
    } catch {
      state.textContent = '履歴を取得できませんでした';
      more.hidden = true;
    }
    pending = false;
  }
  more.addEventListener('click', () => void load(false));
  const ready = load(true);
  return { element, ready, reload: () => load(true), destroy() { destroyed = true; element.remove(); } };
}
