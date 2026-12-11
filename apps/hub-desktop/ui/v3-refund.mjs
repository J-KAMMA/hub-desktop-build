// 販売者の返金（Marketplace V3・デジタル）。順序は固定：
//   purchase_v3_refund_prepare（ネイティブが Commerce の返金依頼を取り、承認の額・呼び先・calldata を検査して返す）
//   → approve（今回の額だけ）→ refundErc20。どちらも販売者のウォレットから、確認つきの wallet_send_contract で送る。
// 返金の確定は Commerce がチェーンから照合する。ここは確定を待たない。
import { MAINNET_CHAIN_ID, chainsFor, pinnedContract } from './market-pins.mjs';
const CHAIN_IDS = chainsFor('paymentV4');
const AMOUNT = /^[1-9]\d{0,37}$/;
const PRESIGN = new Set(['wallet_user_rejected', 'wallet_confirm_busy', 'wallet_confirm_unavailable', 'wallet_fee_unavailable', 'wallet_fee_expired', 'wallet_fee_stale']);
const err = code => new Error(code);
const isHex = (v, bytes) => typeof v === 'string' && new RegExp(`^0x[0-9a-fA-F]{${bytes * 2}}$`).test(v);
const isData = v => typeof v === 'string' && v.length <= 65538 && v.length % 2 === 0 && /^0x[0-9a-fA-F]*$/.test(v);
const codeOf = cause => (typeof cause === 'string' ? cause : cause instanceof Error ? cause.message : '');
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

function checked(plan, orderId, key) {
  if (!plan || plan.orderId !== orderId || !CHAIN_IDS.includes(plan.chainId) || !pinnedContract(plan.chainId, key, plan.contract) || !/^[1-9]\d{0,38}$/.test(String(plan.amountAtomic))
    || !isHex(plan.contract, 20) || !isHex(plan.approval?.to, 20) || !isData(plan.approval?.data) || !isHex(plan.refund?.to, 20) || !isData(plan.refund?.data)
    || plan.refund.to.toLowerCase() !== plan.contract.toLowerCase()) throw err('v3_refund_invalid');
  // 全額になる返金だけが、購入の証の取り消し（V4 の決済契約への呼び出し）を伴う。
  if (plan.revoke != null && (!isHex(plan.revoke.to, 20) || !isData(plan.revoke.data) || !pinnedContract(plan.chainId, 'paymentV4', plan.revoke.to))) throw err('v3_refund_invalid');
  return plan;
}

export function createV3Refund({ invoke, wait = ms => new Promise(resolve => setTimeout(resolve, ms)) } = {}) {
  if (typeof invoke !== 'function') throw err('v3_refund_invalid');
  let busy = false;
  const send = async (plan, call, summary) => {
    try {
      const hash = await invoke('wallet_send_contract', { chainId: plan.chainId, to: call.to, valueWei: '0x0', data: call.data, summary });
      if (!isHex(hash, 32)) throw err('v3_refund_unknown');
      return hash;
    } catch (cause) {
      const code = codeOf(cause);
      if (PRESIGN.has(code) || code.startsWith('wallet_chain_switch_required')) throw err(code);
      throw err('v3_refund_unknown');
    }
  };
  return {
    busy: () => busy,
    // amountAtomic を渡すと一部返金、省くと残り全部。V4 でない古い注文は全額だけ従来の道に落とす。
    async refund(orderId, amountAtomic) {
      if (busy) throw err('v3_refund_busy');
      if (typeof orderId !== 'string' || !UUID.test(orderId)) throw err('v3_refund_invalid');
      if (amountAtomic != null && (typeof amountAtomic !== 'string' || !AMOUNT.test(amountAtomic))) throw err('v3_refund_invalid');
      busy = true;
      try {
        let plan;
        try {
          plan = checked(await invoke('purchase_v4_refund_prepare', { orderId, amountAtomic: amountAtomic ?? null }), orderId, 'authorizedRefund');
        } catch (cause) {
          if (!codeOf(cause).startsWith('marketplace_v4_order_required') || amountAtomic != null) throw cause;
          plan = checked(await invoke('purchase_v3_refund_prepare', { orderId }), orderId, 'paymentV4');
        }
        if (plan.expiresAt && Date.parse(plan.expiresAt) <= Date.now()) throw err('v3_refund_expired');
        await send(plan, plan.approval, '返金の承認（今回の額だけ）');
        if (plan.expiresAt && Date.parse(plan.expiresAt) <= Date.now()) throw err('v3_refund_expired');
        const transactionHash = await send(plan, plan.refund, '購入者への返金');
        if (!plan.revoke) return { orderId, transactionHash };
        // 取り消しは返金の確定後でないと通らない。誰でも送れる呼び出しなので、確定まで間をあけて数回だけ試し、だめでも返金は済んでいる。
        for (let attempt = 0; attempt < 6; attempt += 1) {
          await wait(attempt === 0 ? 4000 : 6000);
          try { return { orderId, transactionHash, revokeHash: await send(plan, plan.revoke, '購入の証の取り消し') }; }
          catch (cause) { if (codeOf(cause) === 'wallet_user_rejected') break; }
        }
        return { orderId, transactionHash, revokeHash: null };
      } finally { busy = false; }
    },
  };
}
const ERROR_TEXT = {
  wallet_user_rejected: '取り消しました',
  v3_refund_busy: '処理中です',
  v3_refund_expired: '期限が切れました。もう一度',
  v3_refund_unknown: '送信の結果を確認できません。ウォレットの履歴を見てください',
  purchase_refund_mismatch: '返金の内容が合いません。中止しました',
};
export const v3RefundErrorText = cause => ERROR_TEXT[codeOf(cause)] ?? '返金できませんでした';
