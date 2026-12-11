// P2P マーケットの注文の控え（docs/hub-p2p-market/DESIGN.md）。端末の localStorage だけに置く。Hub のサーバーへは送らない。
// 持つのは、出品の写し（題・金額）と、注文の ID（contractId・エスクロー ID）と、こちらの役割だけ。住所・鍵・署名は持たない。
// 状態（入金済み・出荷済みなど）は控えには置かず、開くたびに端末が2本の公開RPCで読み直す。

export const ORDERS_KEY = 'hub.p2pMarket.orders';
export const MAX_ORDERS = 200;
const ROLES = new Set(['buyer', 'seller']);
const HEX32 = /^0x[0-9a-f]{64}$/;
const LISTING_ID = /^[0-9a-f]{32}$/;

const text = (value, max) => (typeof value === 'string' ? value.replace(/[\u0000-\u001f\u007f]/g, ' ').trim().slice(0, max) : '');

/** 控えを読めるものだけに整える。形の悪い行は捨てる。 */
export function sanitizeOrder(raw) {
  if (!raw || typeof raw !== 'object') return null;
  const chainId = Number(raw.chainId);
  const escrowId = typeof raw.escrowId === 'string' ? raw.escrowId.toLowerCase() : '';
  if (!Number.isSafeInteger(chainId) || chainId <= 0 || !HEX32.test(escrowId) || !ROLES.has(raw.role)) return null;
  const contractId = typeof raw.contractId === 'string' && HEX32.test(raw.contractId.toLowerCase()) ? raw.contractId.toLowerCase() : '';
  const listingId = typeof raw.listingId === 'string' && LISTING_ID.test(raw.listingId) ? raw.listingId : '';
  const revision = Number.isSafeInteger(raw.revision) && raw.revision > 0 ? raw.revision : 0;
  const createdAt = Number.isFinite(Number(raw.createdAt)) ? Math.max(0, Math.trunc(Number(raw.createdAt))) : 0;
  return {
    chainId, escrowId, contractId, role: raw.role, listingId, revision,
    title: text(raw.title, 120), priceText: text(raw.priceText, 40), symbol: text(raw.symbol, 12),
    sellerActor: /^https:\/\//.test(raw.sellerActor ?? '') ? text(raw.sellerActor, 300) : '',
    createdAt,
  };
}

export function loadOrders(storage) {
  try {
    const parsed = JSON.parse(storage?.getItem(ORDERS_KEY) ?? '[]');
    if (!Array.isArray(parsed)) return [];
    const seen = new Set();
    const out = [];
    for (const raw of parsed) {
      const order = sanitizeOrder(raw);
      const key = order && `${order.chainId}:${order.escrowId}`;
      if (!order || seen.has(key)) continue;
      seen.add(key);
      out.push(order);
    }
    return out.slice(0, MAX_ORDERS);
  } catch { return []; }
}

export function saveOrders(storage, orders) {
  try { storage?.setItem(ORDERS_KEY, JSON.stringify(orders.slice(0, MAX_ORDERS))); return true; } catch { return false; }
}

/** 同じ注文（網とエスクロー ID）は1行。新しい行を先頭に置く。 */
export function addOrder(orders, raw) {
  const order = sanitizeOrder(raw);
  if (!order) return orders;
  const rest = orders.filter((o) => !(o.chainId === order.chainId && o.escrowId === order.escrowId));
  const previous = orders.find((o) => o.chainId === order.chainId && o.escrowId === order.escrowId);
  const merged = sanitizeOrder({ ...previous, ...Object.fromEntries(Object.entries(order).filter(([, v]) => v !== '' && v !== 0)) });
  return [merged, ...rest].slice(0, MAX_ORDERS);
}

export function removeOrder(orders, chainId, escrowId) {
  return orders.filter((o) => !(o.chainId === chainId && o.escrowId === String(escrowId).toLowerCase()));
}

/**
 * 売り手へ送る DM の下書き。住所は空欄にして、打つのは本人。注文の ID を載せるので、売り手は注文を追加できる。
 * Hub のサーバーを通らない（DM は端末どうし）。
 */
export function addressDraft(order) {
  const lines = [
    `P2P注文 ${order.title || ''}`.trim(),
    `注文ID ${order.escrowId}`,
    order.listingId ? `出品 ${order.listingId}${order.revision ? ` v${order.revision}` : ''}` : '',
    order.priceText ? `金額 ${order.priceText}${order.symbol ? ` ${order.symbol}` : ''}` : '',
    '宛名:',
    '住所:',
    '電話:',
  ];
  return lines.filter(Boolean).join('\n');
}

/** 注文 ID（0x…64桁）を、DM の文などから拾う。 */
export function findEscrowId(value) {
  const match = /0x[0-9a-fA-F]{64}/.exec(String(value ?? ''));
  return match ? match[0].toLowerCase() : null;
}

const LABELS = {
  no_root_key: '根鍵がありません',
  no_actor: 'Hubのプロフィールが必要です',
  wallet_user_rejected: '取り消しました',
  p2p_own_listing: '自分の出品です',
  p2p_listing_unavailable: '出品が見つかりません',
  p2p_chain_unavailable: 'チェーンに届きません',
  p2p_chain_mismatch: 'チェーンが違います',
  p2p_chain_disagree: 'チェーンの答えが割れました',
  p2p_chain_bad_answer: 'チェーンの答えが読めません',
  p2p_chain_pin_mismatch: '契約が固定値と違います',
  p2p_fund_not_confirmed: '入金を確認できません',
  p2p_action_unavailable: '今は押せません',
  p2p_action_invalid: '操作が正しくありません',
  p2p_not_your_order: '自分の注文ではありません',
  p2p_bad_id: '注文IDが正しくありません',
  p2p_bad_address: 'アドレスが正しくありません',
  p2p_bad_referral: '紹介率が正しくありません',
  copy_failed: 'コピーできません',
  p2p_dm_unresolved: '売り手を特定できません',
  p2p_dm_linked: 'この端末では送れません',
  dm_disabled: 'DMがオフです',
  desktop_not_connected: '未接続です',
  unknown_peer: '売り手に届きません',
  not_accepted: '売り手に届きません',
  listing_price: '金額が正しくありません',
  listing_malformed: '入力が正しくありません',
  listing_unknown: '出品がありません',
  listing_chain: 'このネットワークは未対応です',
  listing_escrow_unpinned: '契約が固定値と違います',
  listing_token_unpinned: 'トークンが固定値と違います',
  listing_expired: '期限切れです',
  portable_identity_unavailable: '根鍵を使えません',
  market_tx_reverted: '取引が失敗しました',
  market_tx_pending: '確定を待っています',
  wallet_chain_unsupported: 'このネットワークは未対応です',
  media_unavailable: 'ノードを使えません',
};

/** エラーの語を、短い表示へ。知らない語はそのまま見せる（textContent で出す）。 */
export function errorLabel(error) {
  const raw = String(error?.message ?? error ?? '').trim();
  const code = raw.split(':')[0];
  return LABELS[code] ?? LABELS[raw] ?? (raw || '失敗しました');
}

export const KIND_LABEL = { physical: '物', digital: 'データ' };
export const ACTION_ICON = { markShipped: 'shipping', confirm: 'purchased', release: 'purchased', reclaim: 'sort', refundBySeller: 'sort', withdraw: 'cart' };
export const STATE_LABEL = { funded: '入金済み', shipped: '出荷済み', released: '支払い済み', refunded: '返金済み', none: '—' };
