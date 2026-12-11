// AIの接続が無いときの状態。pi_work_models の結果（接続・CLIを足した後の一覧）から「使えるものが無い」を判定する。
// 分からないとき（ready が無い・一覧が取れない）は止めない。止めるのは、使えないと確かに言えるときだけ。
export const NO_CONNECTION_TEXT = 'AIの接続がありません';
export const ADD_CONNECTION_TEXT = '接続を追加';

const listOf = (value) => (value instanceof Set ? [...value] : Array.isArray(value) ? value : null);

/** {missing: boolean}。catalog は pi_work_models（接続を足した後）の本体。 */
export function aiConnectionState({ catalog, marketCount = 0, codexAvailable = false } = {}) {
  if (!catalog || typeof catalog !== 'object') return { missing: false };
  if (['env', 'byok', 'local'].includes(catalog.defaultSource)) return { missing: false };
  if (codexAvailable === true || Number(marketCount) > 0) return { missing: false };
  const ready = listOf(catalog.ready);
  if (ready === null) return { missing: false };
  if (ready.length > 0) return { missing: false };
  // 既定が代替（fallback）で、実際に入っている・届くモデルが1つも無い。
  return { missing: catalog.defaultSource === 'fallback' };
}

/** 送信ボタンの説明。接続が無いときだけ理由を返す。 */
export const sendBlockReason = (state) => (state?.missing ? NO_CONNECTION_TEXT : '');
