// 連携中のアドレスの一覧と、Hub連携の解除（2026-11-28 にウォレット画面の「…」の中へ移した）。
// Hub連携はアドレスとチェーンの組で扱う。解除は確認の後だけ書き、書いた後は読み直して消えたことを確かめる。
// 結果が分からないときは自動で書き直さず、再確認だけを許す。

export function validWalletLink(link) {
  return Boolean(link && typeof link.address === "string" && /^0x[0-9a-fA-F]{40}$/.test(link.address)
    && Number.isSafeInteger(link.chainId) && link.chainId > 0
    && typeof link.network === "string" && link.network.trim() && link.network.length <= 80
    && !/[\u0000-\u001f\u007f-\u009f]/u.test(link.network));
}

export const walletLinkKey = (link) => `${link.address.toLowerCase()}:${link.chainId}`;

const text = (document, tag, className, value) => {
  const node = document.createElement(tag);
  node.className = className;
  node.textContent = value;
  return node;
};

// isLive：画面・アカウント・世代が開いたときと同じあいだだけ true。
export function createWalletLinkedList({ document, data, invoke, isLive, showNotice, loadCatalog, describeError = String }) {
  const accounts = Array.isArray(data?.accounts) ? data.accounts : [];
  const links = Array.isArray(data?.links) ? data.links : [];
  const root = text(document, "div", "wallet-linked-list", "");
  const accountMap = new Map(accounts.filter((account) => typeof account?.address === "string" && account.address).map((account) => [account.address.toLowerCase(), account]));
  const linkedRows = new Map(links.filter(validWalletLink).map((link) => [walletLinkKey(link), { address: link.address, account: accountMap.get(link.address.toLowerCase()), link: { ...link } }]));
  for (const [key, account] of accountMap) {
    if (![...linkedRows.values()].some((item) => item.address.toLowerCase() === key)) linkedRows.set(`account:${key}`, { address: account.address, account });
  }
  const invalid = links.some((link) => !validWalletLink(link));
  if (!linkedRows.size && !invalid) {
    root.append(text(document, "p", "wallet-note", "連携中のアドレスはありません"));
    return { element: root };
  }
  const current = () => isLive() && root.isConnected;
  let selected = null, busy = false, recheckRequired = false;
  const message = text(document, "p", "wallet-note", invalid ? "一部の連携情報を確認できないため、その項目は操作できません。更新して確認してください。" : "");
  message.setAttribute("role", "status");
  const preview = document.createElement("div");
  preview.className = "wallet-action-panel";
  preview.hidden = true;
  const summary = text(document, "p", "wallet-note", "");
  const confirm = text(document, "button", "deny", "確認して連携を解除");
  const cancel = text(document, "button", "head-action", "取消");
  const recheck = text(document, "button", "head-action", "連携状態を再確認");
  confirm.type = cancel.type = recheck.type = "button";
  recheck.hidden = true;
  const sync = () => {
    for (const button of root.querySelectorAll("button[data-wallet-unlink]")) button.disabled = busy || recheckRequired;
    confirm.disabled = busy || recheckRequired;
    cancel.disabled = recheck.disabled = busy;
    recheck.hidden = !recheckRequired;
  };
  const verifyAbsent = async (link) => {
    if (!current()) return null;
    const fresh = await invoke("hub_client", { name: "wallet" });
    if (!current()) return null;
    if (!Array.isArray(fresh?.links) || !fresh.links.every(validWalletLink)) throw new Error("ウォレットの連携状態を確認できませんでした。");
    return !fresh.links.some((item) => walletLinkKey(item) === walletLinkKey(link));
  };
  const finish = () => {
    if (!current()) return;
    showNotice("対象のHub連携が解除されていることを確認しました。");
    void loadCatalog("wallet");
  };
  confirm.onclick = async () => {
    if (!current() || busy || recheckRequired || !selected) return;
    const link = selected;
    busy = true; sync(); message.textContent = "Hubとの連携を解除しています…";
    try {
      const result = await invoke("hub_client_action", { action: "wallet_unlink", options: { address: link.address, chainId: link.chainId } });
      if (!current()) return;
      if (typeof result?.unlinked !== "boolean") throw new Error("解除の応答を確認できませんでした。");
      if (await verifyAbsent(link) === true) finish();
      else if (current()) throw new Error("対象の連携が残っています。状態を再確認してください。");
    } catch (error) {
      if (current()) { recheckRequired = true; message.textContent = `${describeError(error)} 連携状態を再確認してください。`; }
    } finally { if (current()) { busy = false; sync(); } }
  };
  recheck.onclick = async () => {
    if (!current() || busy || !selected) return;
    busy = true; sync(); message.textContent = "連携状態を確認しています…";
    try {
      if (await verifyAbsent(selected) === true) finish();
      else if (current()) { recheckRequired = false; message.textContent = "対象の連携は残っています。確認後に解除できます。"; }
    } catch (error) { if (current()) message.textContent = describeError(error); }
    finally { if (current()) { busy = false; sync(); } }
  };
  cancel.onclick = () => {
    if (!current() || busy) return;
    if (recheckRequired) { message.textContent = "結果を確認するため、先に連携状態を再確認してください。"; return; }
    selected = null; preview.hidden = true; message.textContent = "";
  };
  preview.append(summary, text(document, "p", "wallet-note", "Hubプロフィールとの連携だけを解除します。この端末のウォレットや資産は削除しません。"), confirm, cancel, recheck);
  for (const item of linkedRows.values()) {
    const detail = [item.account?.namespace, ...(item.account?.networks ?? []), item.link ? `${item.link.network} · Chain ID ${item.link.chainId}` : "", item.account?.verificationStatus === "watch_only" ? "閲覧のみ" : "", (item.link?.visibility ?? item.account?.visibility) === "public" ? "公開" : ""].filter(Boolean);
    const row = document.createElement("div");
    row.className = "wallet-list-row";
    row.append(text(document, "strong", "mono", item.address), text(document, "span", "wallet-note", [...new Set(detail)].join(" · ")));
    if (item.link && !data?.hubUnavailable) {
      const unlink = text(document, "button", "head-action", "この連携を解除");
      unlink.type = "button";
      unlink.dataset.walletUnlink = walletLinkKey(item.link);
      unlink.dataset.walletAddress = item.link.address.toLowerCase();
      unlink.dataset.walletChainId = String(item.link.chainId);
      unlink.onclick = () => {
        if (!current() || busy || recheckRequired) return;
        selected = item.link; preview.hidden = false;
        summary.textContent = `${item.link.address}（${item.link.network} · Chain ID ${item.link.chainId}）のHub連携を解除します。`;
        message.textContent = "内容を確認してください。"; sync(); confirm.focus();
      };
      row.append(unlink);
    }
    root.append(row);
  }
  root.append(preview, message);
  return { element: root };
}
