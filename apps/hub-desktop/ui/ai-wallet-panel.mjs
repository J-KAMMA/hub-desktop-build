// The AI wallet card of the wallet settings (AGENTS.md "AI wallet 2026-12-08"; docs/hub-ai-economy/DESIGN.md).
// A separate account of this device that an AI run may spend from, only while the switch is on and only within the
// per-payment and per-day limits set here. The figures live on the device (Rust); this screen shows and sets them and never
// holds a key. The address is public: funding it is an ordinary send from the wallet, so the card only offers it as a recipient.
// Short labels and symbols, no explanatory sentences, textContent only, existing semantic classes only.
import { atomicToUnits, unitsToAtomic } from './harness-market.mjs';

const CHAIN_NAMES = Object.freeze({ 43113: 'Avalanche Fuji' });
const chainName = (id) => CHAIN_NAMES[Number(id)] ?? String(id);
const ADDRESS = /^0x[0-9a-fA-F]{40}$/u;
const TOKEN = /^0x[0-9a-f]{40}$/u;
const SYMBOL = /^[\x21-\x7e]{1,12}$/u;
const ATOMIC = /^\d{1,40}$/u;
export const MAX_LISTING_COUNT = 50;

const node = (document, tag, text, className) => {
  const element = document.createElement(tag);
  if (text) element.textContent = text;
  if (className) element.className = className;
  return element;
};

const shortAddress = (value) => (ADDRESS.test(value) ? `${value.slice(0, 6)}…${value.slice(-4)}` : '');

/** The device's answer, cut down to what this screen draws. Anything malformed is dropped, never guessed. */
export function readStatus(raw) {
  if (!raw || typeof raw !== 'object') return null;
  const tokens = [], caps = [];
  for (const item of Array.isArray(raw.tokens) ? raw.tokens.slice(0, 50) : []) {
    if (Number.isSafeInteger(item?.chainId) && TOKEN.test(String(item.token)) && SYMBOL.test(String(item.symbol)) && Number.isInteger(item.decimals) && item.decimals >= 0 && item.decimals <= 36) {
      tokens.push({ chainId: item.chainId, token: item.token, symbol: item.symbol, decimals: item.decimals });
    }
  }
  for (const item of Array.isArray(raw.caps) ? raw.caps.slice(0, 50) : []) {
    if (Number.isSafeInteger(item?.chainId) && TOKEN.test(String(item.token)) && ATOMIC.test(String(item.perPayment)) && ATOMIC.test(String(item.perDay)) && ATOMIC.test(String(item.spentToday ?? '0'))) {
      caps.push({
        chainId: item.chainId, token: item.token, symbol: SYMBOL.test(String(item.symbol)) ? item.symbol : '', decimals: Number.isInteger(item.decimals) ? item.decimals : 0,
        perPayment: String(item.perPayment), perDay: String(item.perDay), spentToday: String(item.spentToday ?? '0'),
      });
    }
  }
  const listing = raw.listing && ATOMIC.test(String(raw.listing.priceCap)) && Number.isInteger(raw.listing.countCap) && Number.isInteger(raw.listing.decimals)
    ? { priceCap: String(raw.listing.priceCap), countCap: raw.listing.countCap, decimals: raw.listing.decimals, symbol: SYMBOL.test(String(raw.listing.symbol)) ? raw.listing.symbol : '', actor: typeof raw.listing.actor === 'string' ? raw.listing.actor : '', maxReferralBps: Number.isInteger(raw.listing.maxReferralBps) && raw.listing.maxReferralBps >= 0 && raw.listing.maxReferralBps <= 10000 ? raw.listing.maxReferralBps : null }
    : null;
  return { on: raw.on === true, address: typeof raw.address === 'string' && ADDRESS.test(raw.address) ? raw.address : '', tokens, caps, listing };
}

/** 12.5 (percent, at most two decimals, 0 to 100) to basis points; undefined when it is not such a number. */
export function percentToBps(text) {
  const m = /^(\d{1,3})(?:\.(\d{1,2}))?$/u.exec(String(text ?? '').trim());
  if (!m) return undefined;
  const bps = Number(m[1]) * 100 + Number((m[2] ?? '').padEnd(2, '0'));
  return bps <= 10000 ? bps : undefined;
}

function percentOfBps(bps) {
  return String(bps / 100);
}

/** Whether the owner's actor URL is something the device will accept: https, no credentials, no fragment, at most 300 characters. */
export function actorOk(text) {
  const raw = String(text ?? '').trim();
  if (raw === '') return true;
  if (raw.length > 300) return false;
  try {
    const url = new URL(raw);
    return url.protocol === 'https:' && !url.username && !url.password && !url.hash && url.hostname.includes('.');
  } catch { return false; }
}

/**
 * `copy(text)` puts the address on the clipboard; `onSend(address)` opens the wallet's own send (optional). Neither runs unless the
 * owner presses the button.
 */
export function createAiWalletPanel({ document, invoke, copy = null, onSend = null }) {
  const element = node(document, 'div', '', 'card');
  element.id = 'settings-ai-wallet';
  element.dataset.setting = 'AIの財布';
  element.dataset.keywords = 'AI 財布 ウォレット 上限 自動 P2P 出品 アドレス';
  element.hidden = true; // shown by the first answer of the device
  element.append(node(document, 'h3', 'AIの財布', 'setting-label'));
  const state = node(document, 'p', '', 'meta');
  state.setAttribute('role', 'status');

  const toggle = node(document, 'button', 'AIの財布', 'btn btn-secondary piw-ai-wallet-switch');
  toggle.type = 'button';
  toggle.setAttribute('role', 'switch');
  toggle.setAttribute('aria-checked', 'false');

  // The address: copy and send. Hidden while the device has no seed.
  const addressRow = node(document, 'div', '', 'piw-market-limit piw-ai-wallet-address');
  const addressText = node(document, 'strong', '');
  const copyButton = node(document, 'button', '⧉', 'btn btn-ghost');
  copyButton.type = 'button'; copyButton.setAttribute('aria-label', 'コピー'); copyButton.title = 'コピー';
  const sendButton = node(document, 'button', '↑', 'btn btn-ghost');
  sendButton.type = 'button'; sendButton.setAttribute('aria-label', '送る'); sendButton.title = '送る';
  addressRow.append(addressText, copyButton, sendButton);
  addressRow.hidden = true;

  const list = node(document, 'div', '', 'piw-market-limits');

  // Add or change one token's limits.
  const addRow = node(document, 'div', '', 'piw-market-limit piw-market-limit-add');
  const tokenSelect = document.createElement('select');
  tokenSelect.setAttribute('aria-label', 'トークン');
  const field = (key, label, placeholder) => {
    const wrap = node(document, 'label', label);
    const input = document.createElement('input');
    input.type = 'text'; input.autocomplete = 'off'; input.spellcheck = false; input.placeholder = placeholder;
    input.setAttribute('aria-label', label); input.dataset.field = key;
    wrap.append(input);
    return { wrap, input };
  };
  const once = field('payment', '1回', '0'), day = field('day', '1日', '0');
  once.input.inputMode = day.input.inputMode = 'decimal';
  const saveCap = node(document, 'button', '保存', 'btn btn-secondary');
  saveCap.type = 'button';
  addRow.append(tokenSelect, once.wrap, day.wrap, saveCap);

  // Listing limits: the highest price, how many live listings, the owner's actor URL (the signed listing carries it).
  const listRow = node(document, 'div', '', 'piw-market-limit piw-ai-wallet-listing');
  const listIcon = node(document, 'strong', '出品');
  const price = field('price', '価格', '0'), count = field('count', '数', '5'), actor = field('actor', 'URL', 'https://');
  const refCap = field('referralCap', 'AI出品の紹介率上限 %', '');
  price.input.inputMode = 'decimal'; count.input.inputMode = 'numeric'; refCap.input.inputMode = 'decimal';
  const saveListing = node(document, 'button', '保存', 'btn btn-secondary');
  saveListing.type = 'button';
  listRow.append(listIcon, price.wrap, count.wrap, actor.wrap, refCap.wrap, saveListing);

  element.append(toggle, addressRow, list, addRow, listRow, state);

  let current = null;
  let destroyed = false;

  const say = (text) => { state.textContent = text; };
  const selected = () => current?.tokens.find((t) => `${t.chainId}:${t.token}` === tokenSelect.value) ?? null;

  function capRow(cap) {
    const line = node(document, 'div', '', 'piw-market-limit');
    line.dataset.chain = String(cap.chainId); line.dataset.token = cap.token;
    line.append(node(document, 'strong', cap.symbol || `${cap.token.slice(0, 6)}…${cap.token.slice(-4)}`), node(document, 'span', chainName(cap.chainId), 'meta'));
    line.append(node(document, 'span', `1回 ${atomicToUnits(cap.perPayment, cap.decimals)}`), node(document, 'span', `1日 ${atomicToUnits(cap.perDay, cap.decimals)}`), node(document, 'span', `今日 ${atomicToUnits(cap.spentToday, cap.decimals)}`, 'meta'));
    const remove = node(document, 'button', '×', 'btn btn-ghost');
    remove.type = 'button'; remove.setAttribute('aria-label', '解除'); remove.title = '解除';
    remove.addEventListener('click', async () => {
      try { await invoke('ai_wallet_cap_set', { chainId: cap.chainId, token: cap.token, perPayment: '0', perDay: '0' }); say(''); } catch { say('保存できませんでした'); }
      await refresh();
    });
    line.append(remove);
    return line;
  }

  function draw(status) {
    current = status;
    toggle.setAttribute('aria-checked', status.on ? 'true' : 'false');
    addressRow.hidden = !status.address;
    addressText.textContent = shortAddress(status.address);
    addressText.title = '';
    sendButton.hidden = typeof onSend !== 'function';
    copyButton.hidden = typeof copy !== 'function';
    list.replaceChildren(...status.caps.map(capRow));
    const keep = tokenSelect.value;
    tokenSelect.replaceChildren(...status.tokens.map((token) => {
      const option = document.createElement('option');
      option.value = `${token.chainId}:${token.token}`; option.textContent = `${token.symbol} · ${chainName(token.chainId)}`;
      return option;
    }));
    if (keep && [...tokenSelect.options].some((o) => o.value === keep)) tokenSelect.value = keep;
    saveCap.disabled = status.tokens.length === 0;
    if (status.listing) {
      listIcon.textContent = status.listing.symbol ? `出品 ${status.listing.symbol}` : '出品';
      if (document.activeElement !== price.input) price.input.value = status.listing.priceCap === '0' ? '' : atomicToUnits(status.listing.priceCap, status.listing.decimals);
      if (document.activeElement !== count.input) count.input.value = String(status.listing.countCap);
      if (document.activeElement !== actor.input) actor.input.value = status.listing.actor;
      if (document.activeElement !== refCap.input) refCap.input.value = status.listing.maxReferralBps === null ? '' : percentOfBps(status.listing.maxReferralBps);
    }
    listRow.hidden = !status.listing;
  }

  async function refresh() {
    if (destroyed) return;
    let status = null;
    try { status = readStatus(await invoke('ai_wallet_status')); } catch { status = null; }
    if (destroyed) return;
    if (!status) { element.hidden = true; return; }
    element.hidden = false;
    draw(status);
  }

  toggle.addEventListener('click', async () => {
    const on = toggle.getAttribute('aria-checked') !== 'true';
    try { await invoke('ai_wallet_set_on', { on }); say(''); } catch { say('保存できませんでした'); }
    await refresh();
  });
  copyButton.addEventListener('click', async () => {
    if (typeof copy !== 'function' || !current?.address) return;
    try { await copy(current.address); say('⧉'); } catch { say('コピーできませんでした'); }
  });
  sendButton.addEventListener('click', () => {
    if (typeof onSend === 'function' && current?.address) onSend(current.address);
  });
  saveCap.addEventListener('click', async () => {
    const token = selected();
    if (!token) return;
    const a = unitsToAtomic(once.input.value, token.decimals), b = unitsToAtomic(day.input.value, token.decimals);
    // Empty or zero on either side removes nothing here: it is not a limit (the × removes one).
    if (a.invalid || b.invalid || !a.atomic || !b.atomic || BigInt(b.atomic) < BigInt(a.atomic)) { say('入力を確認してください'); return; }
    try {
      await invoke('ai_wallet_cap_set', { chainId: token.chainId, token: token.token, perPayment: a.atomic, perDay: b.atomic });
      once.input.value = day.input.value = '';
      say('');
    } catch { say('保存できませんでした'); }
    await refresh();
  });
  saveListing.addEventListener('click', async () => {
    const listing = current?.listing;
    if (!listing) return;
    const cap = price.input.value.trim() === '' ? { atomic: '0' } : unitsToAtomic(price.input.value, listing.decimals);
    const number = Number(count.input.value);
    const refBps = refCap.input.value.trim() === '' ? null : percentToBps(refCap.input.value);
    if (refBps === undefined) { say('入力を確認してください'); return; }
    if (cap.invalid || !cap.atomic || !/^\d{1,2}$/u.test(count.input.value.trim()) || number < 1 || number > MAX_LISTING_COUNT || !actorOk(actor.input.value)) { say('入力を確認してください'); return; }
    try {
      await invoke('ai_wallet_listing_set', { priceCap: cap.atomic, countCap: number, actor: actor.input.value.trim(), maxReferralBps: refBps });
      say('');
    } catch { say('保存できませんでした'); }
    await refresh();
  });

  return { element, refresh, destroy() { destroyed = true; element.remove(); } };
}
