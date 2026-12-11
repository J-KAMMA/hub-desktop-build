// 鍵つき投稿を開いたとき、この端末の購入記録が合えば自動で開ける。
// 照合・署名・Hubへの送信は Rust の purchase_unlock の中で終わる（秘密は窓を通らない）。窓が受け取るのは結果の1語だけ。
// 購入が無い・別の商品の門・ハブが拒んだ場合は、何も起きず鍵つきのまま。同じ門には1回だけ試す（読み込みで繰り返さない）。
const GATE_ID = /^[A-Za-z0-9_-]{1,80}$/;

export function createPurchaseUnlock({ invoke } = {}) {
  if (typeof invoke !== 'function') throw new Error('purchase_unlock_invalid');
  const tried = new Set();
  return {
    /** @returns {Promise<'opened'|'none'|'denied'|'unavailable'|'skipped'>} */
    async attempt(gateId, onOpened) {
      if (typeof gateId !== 'string' || !GATE_ID.test(gateId) || tried.has(gateId)) return 'skipped';
      tried.add(gateId);
      let result;
      try { result = await invoke('purchase_unlock', { gateId }); } catch { return 'none'; }
      if (result === 'unavailable') tried.delete(gateId);
      if (result === 'opened') { await onOpened?.(); return 'opened'; }
      return ['none', 'denied', 'unavailable'].includes(result) ? result : 'none';
    },
  };
}
