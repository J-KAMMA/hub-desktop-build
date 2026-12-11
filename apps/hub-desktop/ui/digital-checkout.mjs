// デジタル商品をアプリ内で買う（Fuji）。順序は固定：
//   purchase_order（ネイティブが注文を作り、calldata を検査して返す）→ approve（今回の額だけ）→ payErc20 → 注文へ取引を知らせる → 台帳を済みに。
// 支払いは wallet_send_contract（ネットワーク・宛先・金額・手数料の確認つき）だけを通る。自動承認の道は使わない。
// 秘密・鍵・保有アドレスはここへ来ない（Rust が持つ）。ここが持つのは注文番号とアクセストークンと取引ハッシュだけ。
import { MAINNET_CHAIN_ID, chainsFor, pinnedContract } from './market-pins.mjs';
const CHAIN_IDS = chainsFor('paymentV4', 'purchaseSbt');
const PRESIGN = new Set(['wallet_user_rejected', 'wallet_confirm_busy', 'wallet_confirm_unavailable', 'wallet_fee_unavailable', 'wallet_fee_expired', 'wallet_fee_stale']);
const err = code => new Error(code);
const isHex = (v, bytes) => typeof v === 'string' && new RegExp(`^0x[0-9a-fA-F]{${bytes * 2}}$`).test(v);
const isData = v => typeof v === 'string' && v.length <= 65538 && v.length % 2 === 0 && /^0x[0-9a-fA-F]*$/.test(v);
const codeOf = cause => (typeof cause === 'string' ? cause : cause instanceof Error ? cause.message : '');

function checked(plan) {
  if (!plan || !CHAIN_IDS.includes(plan.chainId) || (plan.chainId === MAINNET_CHAIN_ID && !pinnedContract(plan.chainId, 'paymentV4', plan.payment?.to)) || !Number.isSafeInteger(plan.index) || plan.index < 0
    || typeof plan.orderId !== 'string' || !/^[A-Za-z0-9_-]{1,200}$/.test(plan.orderId) || typeof plan.accessToken !== 'string' || !plan.accessToken
    || !Number.isFinite(Date.parse(plan.expiresAt)) || !/^[1-9]\d{0,38}$/.test(String(plan.amountAtomic))
    || !isHex(plan.tokenContract, 20) || !isHex(plan.approval?.to, 20) || !isData(plan.approval?.data) || !isHex(plan.payment?.to, 20) || !isData(plan.payment?.data)
    || plan.approval.to.toLowerCase() !== plan.tokenContract.toLowerCase()) throw err('digital_checkout_invalid');
  return plan;
}

export function createDigitalCheckout({ invoke } = {}) {
  if (typeof invoke !== 'function') throw err('digital_checkout_invalid');
  let busy = false;
  const send = async (plan, call, summary, phase) => {
    try {
      const hash = await invoke('wallet_send_contract', { chainId: plan.chainId, to: call.to, valueWei: '0x0', data: call.data, summary, recoveryOrderId: plan.orderId, recoveryPhase: phase });
      if (!isHex(hash, 32)) throw err('digital_checkout_unknown');
      return hash;
    } catch (cause) {
      const code = codeOf(cause);
      if (PRESIGN.has(code) || code.startsWith('wallet_chain_switch_required')) throw err(code);
      throw err('digital_checkout_unknown');
    }
  };
  return {
    busy: () => busy,
    /** @returns {Promise<{orderId:string, transactionHash:string}>} */
    async buy({ productId, title, token, billingCountry }) {
      if (busy) throw err('digital_checkout_busy');
      if (typeof productId !== 'string' || typeof title !== 'string' || !isHex(token, 20) || !/^[A-Z]{2}$/.test(billingCountry ?? '')) throw err('digital_checkout_invalid');
      busy = true;
      try {
        const plan = checked(await invoke('purchase_order', { productId, title, token, billingCountry }));
        if (Date.parse(plan.expiresAt) <= Date.now()) throw err('digital_checkout_expired');
        await send(plan, plan.approval, `${title}の支払い承認（今回の額だけ）`, 'approval');
        if (Date.parse(plan.expiresAt) <= Date.now()) throw err('digital_checkout_expired');
        const transactionHash = await send(plan, plan.payment, `${title}の代金`, 'payment');
        // 送金は済んだ。ここから先の失敗は「払ったが記録が未了」。注文は取引ハッシュで後から照合できる。
        await invoke('commerce_order_submit', { orderId: plan.orderId, accessToken: plan.accessToken, transactionHash });
        await invoke('purchase_finish', { index: plan.index, orderId: plan.orderId });
        return { orderId: plan.orderId, transactionHash };
      } finally { busy = false; }
    },
  };
}

const ERROR_TEXT = {
  wallet_user_rejected: '取り消しました',
  digital_checkout_busy: '処理中です',
  digital_checkout_expired: '注文の期限が切れました',
  digital_checkout_unknown: '送信の結果を確認できません。ウォレットの履歴を見てください',
  digital_checkout_invalid: '購入できません',
  purchase_order_mismatch: '注文の内容が合いません。購入を中止しました',
};
export const digitalErrorText = cause => ERROR_TEXT[codeOf(cause)] ?? '購入できませんでした';

/** 商品に使えるチェーン（本番網が開いていればそれを先に、なければ Fuji）の価格があれば、その token（小文字）を返す。無ければ null。 */
export function digitalFujiToken(raw) {
  if (raw?.fulfillmentType !== 'digital' || !Array.isArray(raw.tokenPrices)) return null;
  const entry = [...CHAIN_IDS].reverse().map(chainId => raw.tokenPrices.find(p => p?.chainId === chainId && isHex(p.tokenAddress, 20) && /^[1-9]\d*$/.test(String(p.amountAtomic ?? '')))).find(Boolean);
  return entry ? entry.tokenAddress.toLowerCase() : null;
}
