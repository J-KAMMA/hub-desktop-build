// 他のHubのデジタル商品をアプリ内で買う（2026-12-12、docs/hub-cross-hub-checkout-2026-12-12/DESIGN.md）。
// 窓が渡すのは origin・商品ID・国・注文IDだけ。端末の接続（そのHubの承認ページ）、注文の検査、送金の組み立て、
// 確認ダイアログ、注文への取引の報告は Rust（remote_hub_checkout.rs）。ここは calldata もアクセストークンも持たない。
// 主なHubの購入（digital-checkout.mjs）とは別の道。主なHubの鍵・assertion はここを通らない。
const ORIGIN = /^(https:\/\/[a-z0-9.-]+(:\d{1,5})?|http:\/\/(localhost|127\.0\.0\.1|\[::1\])(:\d{1,5})?)$/;
const STATES = new Set(['signed_out', 'pending', 'registered', 'expired']);
const err = code => new Error(code);
const codeOf = cause => (typeof cause === 'string' ? cause : cause instanceof Error ? cause.message : '');

export const isRemoteOrigin = origin => typeof origin === 'string' && ORIGIN.test(origin);

function checkedStatus(origin, status) {
  if (!status || status.origin !== origin || !STATES.has(status.state)) throw err('remote_account_state_invalid');
  const code = status.state === 'pending' && /^\d{4}$/.test(status.userCode ?? '') ? status.userCode : null;
  return { state: status.state, userCode: code, shippingAddress: status.shippingAddress === true };
}

// 配送先（2026-12-12「買えるようにする」）。この注文のためにこの端末で打った住所だけ。保存しない・ログに出さない。
// Rust がもう一度形を確かめ、送り先のHubの origin を出したネイティブの確認のあとで、そのHubのCommerceにだけ送る。
const ADDRESS_FIELDS = { name: 80, postalCode: 16, country: 2, region: 80, locality: 80, line1: 120, line2: 120, phone: 24 };
const OPTIONAL = new Set(['line2', 'phone']);
const BIDI = /[\u0000-\u001f\u007f‎‏‪-‮⁦-⁩]/;
export function checkedAddress(input) {
  if (!input || typeof input !== 'object') throw err('remote_purchase_address_invalid');
  const out = {};
  for (const [key, max] of Object.entries(ADDRESS_FIELDS)) {
    const raw = typeof input[key] === 'string' ? input[key].trim() : '';
    if (!raw) { if (OPTIONAL.has(key)) continue; throw err('remote_purchase_address_invalid'); }
    if ([...raw].length > max || BIDI.test(raw)) throw err('remote_purchase_address_invalid');
    out[key] = raw;
  }
  if (!/^[A-Z]{2}$/.test(out.country) || !/^[A-Za-z0-9 -]+$/.test(out.postalCode) || (out.phone && !/^[0-9+()\- ]+$/.test(out.phone))) throw err('remote_purchase_address_invalid');
  return out;
}
const ORDER_STATES = new Set(['awaiting_payment', 'expired', 'paid', 'submitted']);

export function createRemoteCheckout({ invoke, theme = () => 'dark', wait = ms => new Promise(resolve => setTimeout(resolve, ms)), pollMs = 3000, maxPolls = 200 } = {}) {
  if (typeof invoke !== 'function') throw err('remote_checkout_invalid');
  const known = new Map();
  const keptOrders = new Map();
  const busy = new Set();
  const guard = origin => { if (!isRemoteOrigin(origin)) throw err('remote_hub_origin_invalid'); };
  const set = (origin, status) => { const next = checkedStatus(origin, status); known.set(origin, next); return next; };
  return {
    /** 端末に残っている接続の状態（未読込なら null）。描画用で、通信しない。 */
    status: origin => known.get(origin) ?? null,
    async refresh(origin) {
      guard(origin);
      return set(origin, await invoke('remote_hub_account_status', { origin }));
    },
    /** そのHubの承認ページを開き、承認か期限切れまで待つ。onUpdate は状態が変わるたびに呼ばれる。 */
    async connect(origin, onUpdate = () => {}) {
      guard(origin);
      if (busy.has(origin)) return known.get(origin) ?? null;
      busy.add(origin);
      try {
        let status = set(origin, await invoke('remote_hub_account_connect', { origin, theme: theme() === 'light' ? 'light' : 'dark' }));
        onUpdate(status);
        for (let i = 0; status.state === 'pending' && i < maxPolls; i += 1) {
          await wait(pollMs);
          status = set(origin, await invoke('remote_hub_account_poll', { origin }));
          onUpdate(status);
        }
        return status;
      } finally { busy.delete(origin); }
    },
    async forget(origin) {
      guard(origin);
      await invoke('remote_hub_account_forget', { origin });
      known.set(origin, { state: 'signed_out', userCode: null, shippingAddress: false });
    },
    /** @returns {Promise<{orderId:string, transactionHash:string, submitted:boolean}>} */
    async buy({ origin, productId, billingCountry, shippingAddress = null }) {
      guard(origin);
      if (typeof productId !== 'string' || !/^[A-Za-z0-9_-]{1,128}$/.test(productId) || !/^[A-Z]{2}$/.test(billingCountry ?? '')) throw err('remote_purchase_params_invalid');
      if (known.get(origin)?.state !== 'registered') throw err('desktop_not_connected');
      const address = shippingAddress === null ? null : checkedAddress(shippingAddress);
      if (address && !known.get(origin)?.shippingAddress) throw err('remote_purchase_physical_unsupported');
      if (busy.has(origin)) throw err('remote_purchase_busy');
      busy.add(origin);
      try {
        const plan = await invoke('remote_purchase_order', address ? { origin, productId, billingCountry, shippingAddress: address } : { origin, productId, billingCountry });
        if (!plan || plan.origin !== origin || typeof plan.orderId !== 'string' || !/^[0-9a-f-]{36}$/.test(plan.orderId)) throw err('remote_purchase_mismatch');
        return await this.pay(origin, plan.orderId, true);
      } catch (cause) {
        if (codeOf(cause) === 'desktop_not_connected') known.set(origin, { state: 'signed_out', userCode: null, shippingAddress: false });
        throw cause;
      } finally { busy.delete(origin); }
    },
    /** 端末に残した注文（再起動後も）を払う。送金の組み立てと確認は Rust。 */
    async pay(origin, orderId, inside = false) {
      guard(origin);
      if (typeof orderId !== 'string' || !/^[0-9a-f-]{36}$/.test(orderId)) throw err('remote_purchase_params_invalid');
      if (!inside && busy.has(origin)) throw err('remote_purchase_busy');
      if (!inside) busy.add(origin);
      try {
        const paid = await invoke('remote_purchase_pay', { origin, orderId });
        if (!paid || !/^0x[0-9a-fA-F]{64}$/.test(paid.transactionHash ?? '')) throw err('remote_purchase_unknown');
        return { orderId, transactionHash: paid.transactionHash, submitted: paid.submitted === true };
      } finally { if (!inside) busy.delete(origin); }
    },
    /** 送金済みでHubに届いていない注文を、もう一度そのHubに知らせる（チェーンには何も送らない）。 */
    async resubmit(origin, orderId) {
      guard(origin);
      if (typeof orderId !== 'string' || !/^[0-9a-f-]{36}$/.test(orderId)) throw err('remote_purchase_params_invalid');
      const out = await invoke('remote_purchase_resubmit', { origin, orderId });
      return { submitted: out?.submitted === true };
    },
    /** 端末に残っている、そのHubの注文（アクセストークンは含まない）。 */
    async orders(origin) {
      guard(origin);
      const list = await invoke('remote_purchase_orders', { origin });
      if (!Array.isArray(list)) throw err('remote_purchase_state_invalid');
      const out = list.filter(o => o && o.origin === origin && typeof o.orderId === 'string' && /^[0-9a-f-]{36}$/.test(o.orderId) && ORDER_STATES.has(o.state))
        .map(o => ({ orderId: o.orderId, productId: typeof o.productId === 'string' ? o.productId : '', title: String(o.title ?? ''), state: o.state,
          amount: typeof o.amount === 'string' ? o.amount : null, symbol: typeof o.symbol === 'string' ? o.symbol : null }));
      keptOrders.set(origin, out);
      return out;
    },
    /** 最後に読んだ、そのHubの残した注文（描画用で、通信しない）。 */
    kept: origin => keptOrders.get(origin) ?? [],
  };
}

const ERROR_TEXT = {
  wallet_user_rejected: '取り消しました',
  desktop_not_connected: 'このHubに接続してください',
  remote_purchase_busy: '処理中です',
  remote_purchase_no_price: 'この商品は購入できません',
  remote_purchase_mismatch: '注文の内容が合いません。購入を中止しました',
  remote_purchase_expired: '注文の期限が切れました',
  remote_hub_unavailable: 'Hubに接続できません',
  remote_hub_link_unsupported: 'このHubには接続できません',
  remote_purchase_physical_unsupported: 'このHubは配送先を受け付けていません',
  remote_purchase_address_invalid: '配送先を確かめてください',
  remote_purchase_address_required: '配送先を確かめてください',
};
export const remoteErrorText = cause => {
  const code = codeOf(cause);
  if (code.startsWith('wallet_chain_switch_required')) return 'ウォレットのネットワークを切り替えてください';
  return ERROR_TEXT[code] ?? '購入できませんでした';
};
