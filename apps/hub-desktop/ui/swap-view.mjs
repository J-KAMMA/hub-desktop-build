// 左列の「交換」（2026-12-03 所有者依頼）：右列ウォレットの交換欄と同じ部品を、中央の広い画面で開く。
// 部品・規則は rail-swap.mjs と同じ（見積は端末で公開RPCを2つ照合、署名は確認画面で1回ずつ、手数料は足さない）。
// ウォレットの主な行には交換ボタンを置かない（所有者の決まり）。ここは左列からだけ開く。

import { createRailSwap } from "./rail-swap.mjs";

const text = (document, tag, className, value) => { const node = document.createElement(tag); if (className) node.className = className; node.textContent = value; return node; };

/**
 * root に交換画面を1つだけ置く。開き直しても作り直さない（入力中の数量や経路を消さない）。
 * ウォレットのネットワークが変わっていたら作り直す。
 */
export async function mountSwapView({ document, root, invoke, describeError = String, isCurrent = () => true }) {
  let status = null;
  try { status = await invoke("wallet_status"); } catch (error) {
    if (!isCurrent()) return;
    root.replaceChildren(text(document, "p", "wallet-note", `ウォレットを開けません。${describeError(error)}`));
    delete root.dataset.swapFor;
    return;
  }
  if (!isCurrent()) return;
  if (!status?.address) {
    root.replaceChildren(text(document, "p", "wallet-note", "この端末のウォレットを作ると使えます。"));
    delete root.dataset.swapFor;
    return;
  }
  const key = `${status.address.toLowerCase()}|${status.chainId}`;
  if (root.dataset.swapFor === key && root.childElementCount) return;
  root.dataset.swapFor = key;
  const swap = createRailSwap({ document, invoke, status, describeError, isCurrent: () => root.isConnected && root.dataset.swapFor === key, wide: true });
  swap.element.classList.add("swap-view-sheet");
  // 中央は広いので2列（左に入力、右にチャートと経路）。横に伸びすぎないよう幅だけ決める（desktop-shell.css は Hub 側の持ち物なので CSSOM で）。
  Object.assign(swap.element.style, { maxWidth: "1100px", marginInline: "auto", width: "100%" });
  root.replaceChildren(swap.element);
  // 画面の区画は既定で幅 600px に収まる。交換だけは2列を置けるよう広げる（区画の style だけ、他の画面には触れない）。
  const panel = root.closest(".view");
  if (panel) Object.assign(panel.style, { maxWidth: "1160px", width: "100%", boxSizing: "border-box" });
}
