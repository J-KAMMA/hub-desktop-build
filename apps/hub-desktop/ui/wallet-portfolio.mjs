// 「すべてのネットワーク」表示（2026-12-05 所有者「メタマスクみたいに全部のチェーンがまとめて見れるように」）。
//
// 表示の絞り込みだけで、選択中のネットワークは変えない。残高は Rust の wallet_portfolio（読み取りのみ・
// chainId照合・予備RPC・匿名モードならTor）が返したものだけを描く。送る・受け取る・交換は選択中のチェーンで動き、
// 別のチェーンの行から送るときは、既存の明示的な切り替え確認を通す（このモジュールは切り替えない）。
// 合計金額（12/05 所有者「すべてのネットワークで資産額が足されて表示されるように」）：RealDEX の priceInUsdc（手元でプールを読み、
// 公開RPCを2つ以上照合）で行ごとにUSDCへ換算して足す。値の出ない行は足さず、金額も出さない。円は JPYC の値で割る。取れなければドル。

import { formatUnits } from "./wallet-network.mjs";
import { applyLogo, chainLogo, nativeLogo, tokenLogo } from "./wallet-logos.mjs";
import { dexEnabled } from "./features.mjs";

export const ALL_NETWORKS_KEY = "hub.wallet.allNetworks";

export const defaultWalletStorage = (document) => { try { return document?.defaultView?.localStorage ?? null; } catch { return null; } };
export const readAllNetworks = (storage) => { try { return storage?.getItem(ALL_NETWORKS_KEY) === "1"; } catch { return false; } };
export const writeAllNetworks = (storage, on) => { try { if (on) storage?.setItem(ALL_NETWORKS_KEY, "1"); else storage?.removeItem(ALL_NETWORKS_KEY); } catch { /* 覚えられなくても表示は続ける */ } };

const RAW = /^\d{1,60}$/;
const ZERO_ADDRESS = "0x0000000000000000000000000000000000000000";
const ADDRESS = /^0x[0-9a-fA-F]{40}$/;
export const JPYC_ADDRESS = "0xE7C3D8C9a439feDe00D2600032D5dB0Be71C3c29";
const JPYC_CHAINS = [43114, 137, 1];
export const PRICE_CONCURRENCY = 3;
// 画面のCSPは外のRPCを止めるので、交換の欄と同じく許可した宛先だけ Rust の realdex_fetch へ回してから読む。
const defaultLoadPrice = async ({ document, invoke }) => {
  // DEX は開発専用（2026-12-12）：公開版は価格の読み出し（RealDEX）を持たない。合計・前日比は出さない。
  if (!dexEnabled()) return null;
  const { installRealdexFetch } = await import("./rail-swap.mjs");
  await installRealdexFetch(document.defaultView, invoke, async () => (await import("./realdex-hosts.mjs")).default);
  return (await import("./realdex.mjs")).priceInUsdc;
};
// 前日比は先にプールの記録（RealDEX の priceChange24h：observe を公開RPC2つで照合）から読む。読めなければ端末の記録に戻る。
const defaultLoadChange = async ({ document, invoke }) => {
  if (!dexEnabled()) return null;
  await defaultLoadPrice({ document, invoke });
  return (await import("./realdex.mjs")).priceChange24h ?? null;
};

// USDC（6桁）の量を、JPYC 1枚あたりのUSDC（6桁）で円に、無ければドルにする。
export function formatValue(usdc, jpycPerUnit) {
  if (typeof usdc !== "bigint") return "";
  if (typeof jpycPerUnit === "bigint" && jpycPerUnit > 0n) {
    const yen = Number(usdc) / Number(jpycPerUnit);
    return `¥${yen.toLocaleString("ja-JP", { maximumFractionDigits: yen < 10 ? 2 : 0 })}`;
  }
  const usd = Number(usdc) / 1e6;
  return `$${usd.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}
const validName = (value) => typeof value === "string" && value.length > 0 && value.length <= 80;

// 前日比：priceInUsdc で出た値から1単位あたりの値段を端末に残し、約24時間前の記録と比べる。値段の外部取得はしない。
// 記録は「chainId:token」ごとに1時間に1件、30時間より古いものは捨てる。比べる相手は 20〜28 時間前のうち24時間に最も近い記録。
export const PRICE_HISTORY_KEY = "hub.wallet.priceHistory";
const HOUR = 3_600_000;
const UNIT = 10n ** 18n;
export const unitPrice = (value, raw) => {
  try { const amount = BigInt(raw); return typeof value === "bigint" && value >= 0n && amount > 0n ? value * UNIT / amount : null; } catch { return null; }
};
export function readPriceHistory(storage) {
  try {
    const saved = JSON.parse(storage?.getItem(PRICE_HISTORY_KEY) ?? "{}");
    if (!saved || typeof saved !== "object" || Array.isArray(saved)) return {};
    const clean = {};
    for (const [key, list] of Object.entries(saved)) {
      if (!/^\d{1,12}:0x[0-9a-fA-F]{40}$/.test(key) || !Array.isArray(list)) continue;
      const rows = list.filter((r) => Number.isSafeInteger(r?.t) && typeof r?.p === "string" && /^\d{1,78}$/.test(r.p)).slice(-40);
      if (rows.length) clean[key] = rows;
    }
    return clean;
  } catch { return {}; }
}
export function recordPrice(history, key, unit, now) {
  if (typeof unit !== "bigint") return history;
  const list = (history[key] ?? []).filter((r) => now - r.t <= 30 * HOUR && r.t <= now);
  if (!list.length || now - list[list.length - 1].t >= HOUR) list.push({ t: now, p: unit.toString() });
  return { ...history, [key]: list };
}
export function dayAgoPrice(list, now) {
  let best = null;
  for (const r of Array.isArray(list) ? list : []) {
    const age = now - r.t;
    if (age < 20 * HOUR || age > 28 * HOUR) continue;
    if (!best || Math.abs(age - 24 * HOUR) < Math.abs(now - best.t - 24 * HOUR)) best = r;
  }
  return best ? BigInt(best.p) : null;
}
// 変化率（％）。比べる値が無い・0なら null。
export function changePercent(current, previous) {
  if (typeof current !== "bigint" || typeof previous !== "bigint" || previous <= 0n) return null;
  return Number((current - previous) * 1_000_000n / previous) / 10_000;
}
export function formatChange(percent) {
  if (typeof percent !== "number" || !Number.isFinite(percent)) return null;
  const rounded = Math.round(percent * 100) / 100;
  const trend = rounded > 0 ? "up" : rounded < 0 ? "down" : "flat";
  const text = `${rounded > 0 ? "+" : rounded < 0 ? "−" : ""}${Math.abs(rounded).toFixed(2)}%`;
  return { text, trend };
}

// Rust の答えを行に直す。形の違うものは捨てる（表示に使わない）。
// 並び：残高のある行をネットワークの許可リスト順（ネイティブ→トークン）、続いてエラー、残高0は別。
export function portfolioRows(chains) {
  const holdings = [], zero = [], errors = [];
  for (const chain of Array.isArray(chains) ? chains : []) {
    if (!Number.isSafeInteger(chain?.chainId) || chain.chainId <= 0 || !validName(chain.chainName) || !validName(chain.symbol)) continue;
    const base = { chainId: chain.chainId, chainName: chain.chainName };
    const nativeOk = typeof chain.native?.balanceWei === "string" && RAW.test(chain.native.balanceWei);
    let failed = !nativeOk;
    const push = (row, raw) => (BigInt(raw) > 0n ? holdings : zero).push(row);
    if (nativeOk) {
      push({ ...base, symbol: chain.symbol, label: formatUnits(chain.native.balanceWei, 18), native: true, token: ZERO_ADDRESS, raw: chain.native.balanceWei }, chain.native.balanceWei);
      for (const token of Array.isArray(chain.tokens) ? chain.tokens : []) {
        if (!validName(token?.symbol) || !Number.isSafeInteger(token?.decimals)) continue;
        const label = typeof token.balanceRaw === "string" && RAW.test(token.balanceRaw) ? formatUnits(token.balanceRaw, token.decimals) : null;
        if (label === null) { failed = true; continue; }
        push({ ...base, symbol: token.symbol, label, native: false, token: ADDRESS.test(token?.address ?? "") ? token.address : null, raw: token.balanceRaw }, token.balanceRaw);
      }
    }
    if (failed) errors.push(base);
  }
  return { holdings, zero, errors };
}

const node = (document, tag, className, text) => {
  const el = document.createElement(tag);
  if (className) el.className = className;
  if (text !== undefined) el.textContent = text;
  return el;
};
const GLYPHS = {
  retry: '<path d="M20 11a8 8 0 1 0-2.3 5.7"/><path d="M20 5v6h-6"/>',
  send: '<path d="M12 19V5m-6 6 6-6 6 6"/>',
};
const iconButton = (document, className, label, glyph, onClick) => {
  const button = node(document, "button", className);
  button.type = "button";
  button.setAttribute("aria-label", label);
  button.title = label;
  button.innerHTML = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${GLYPHS[glyph]}</svg>`;
  button.onclick = onClick;
  return button;
};
const tintOf = (symbol) => String([...String(symbol)].reduce((sum, ch) => sum + ch.codePointAt(0), 0) % 4);
const initial = (text) => [...String(text)][0]?.toUpperCase() ?? "?";

// onSendFrom({ chainId }) は呼ぶ側が決める（選択中なら送金欄を開く、別なら切り替え確認）。ここでは何も切り替えない。
// onTotal({ text, pending }) は合計金額。値の出た行だけを足し、1つも出なければ text は空。
export function createWalletPortfolio({ document, invoke, isCurrent = () => true, onSendFrom = null, onSummary = () => {}, onTotal = () => {}, loadPrice = defaultLoadPrice, loadChange = loadPrice === defaultLoadPrice ? defaultLoadChange : null, storage = defaultWalletStorage(document), now = () => Date.now() }) {
  const root = node(document, "div", "wallet-portfolio");
  const status = node(document, "p", "wallet-note wallet-portfolio-status is-loading", "確認中…");
  status.setAttribute("role", "status");
  root.append(status);
  let entries = [];
  let zeroOpen = false;
  let destroyed = false;
  const live = () => !destroyed && isCurrent();
  const prices = new Map(); // "chainId:token:raw" → USDC（6桁）か null
  let jpyc; // JPYC 1枚のUSDC。undefined は未取得
  let pricing = 0;
  const priceKey = (item) => `${item.chainId}:${item.token}:${item.raw}`;
  const valueText = (item) => formatValue(prices.get(priceKey(item)), jpyc);
  let history = readPriceHistory(storage);
  const historyKey = (item) => `${item.chainId}:${item.token}`;
  // 今の値と、同じ量を約24時間前の1単位の値段で数えた値。前の記録が無ければ null。
  const oracle = new Map(); // "chainId:token" → changeBps か null
  const previousValue = (item) => {
    const bps = oracle.get(historyKey(item));
    const value = prices.get(priceKey(item));
    if (Number.isSafeInteger(bps) && bps > -10_000 && typeof value === "bigint") return value * 10_000n / BigInt(10_000 + bps);
    const then = dayAgoPrice(history[historyKey(item)], now());
    try { return then === null ? null : then * BigInt(item.raw) / UNIT; } catch { return null; }
  };
  const remember = (item) => {
    const unit = unitPrice(prices.get(priceKey(item)), item.raw);
    if (unit === null) return;
    history = recordPrice(history, historyKey(item), unit, now());
    try { storage?.setItem(PRICE_HISTORY_KEY, JSON.stringify(history)); } catch { /* 覚えられなくても表示は続ける */ }
  };

  function reportTotal() {
    const { holdings } = portfolioRows(entries);
    let total = 0n, any = false, pending = pricing > 0, nowSum = 0n, thenSum = 0n;
    for (const item of holdings) {
      const value = prices.get(priceKey(item));
      if (typeof value === "bigint") {
        total += value; any = true;
        const before = previousValue(item);
        if (before !== null) { nowSum += value; thenSum += before; }
      }
      else if (value === undefined && item.token) pending = true;
    }
    onTotal({ text: any ? formatValue(total, jpyc) : "", pending, change: formatChange(changePercent(nowSum, thenSum)) });
  }

  // 行ごとに換算する。同時に3本まで（無料のRPCは一度に叩くと429で値が欠ける）。終わった行から金額が入る。
  async function priceAll() {
    pricing += 1;
    const priceInUsdc = await Promise.resolve().then(() => loadPrice({ document, invoke })).catch(() => null);
    if (!priceInUsdc || !live()) {
      pricing -= 1;
      for (const item of portfolioRows(entries).holdings) if (!prices.has(priceKey(item))) prices.set(priceKey(item), null);
      if (live()) paint();
      return;
    }
    const { holdings } = portfolioRows(entries);
    const todo = holdings.filter((item) => item.token && !prices.has(priceKey(item)));
    const jobs = [];
    if (jpyc === undefined) jobs.push(async () => {
      for (const chainId of JPYC_CHAINS) {
        const value = await priceInUsdc(chainId, JPYC_ADDRESS, 10n ** 18n);
        if (typeof value === "bigint" && value > 0n) { jpyc = value; return; }
      }
      jpyc = null;
    });
    for (const item of todo) jobs.push(async () => { prices.set(priceKey(item), await priceInUsdc(item.chainId, item.token, item.raw)); remember(item); });
    const changeOf = loadChange ? await Promise.resolve().then(() => loadChange({ document, invoke })).catch(() => null) : null;
    if (typeof changeOf === "function") {
      for (const item of todo) {
        const key = historyKey(item);
        if (oracle.has(key)) continue;
        oracle.set(key, null);
        jobs.push(async () => { const result = await changeOf(item.chainId, item.token); oracle.set(key, Number.isSafeInteger(result?.changeBps) ? result.changeBps : null); });
      }
    }
    let next = 0;
    const worker = async () => {
      while (next < jobs.length) {
        const job = jobs[next++];
        try { await job(); } catch { /* 値の無い行として残す */ }
        if (!live()) return;
        paint();
      }
    };
    await Promise.all(Array.from({ length: Math.min(PRICE_CONCURRENCY, jobs.length) }, worker));
    pricing -= 1;
    if (live()) paint();
  }

  const row = (item, holding) => {
    const el = node(document, "div", "wallet-list-row wallet-token-row wallet-portfolio-row");
    el.dataset.chainId = String(item.chainId);
    const avatar = node(document, "span", "wallet-token-avatar", initial(item.symbol));
    avatar.dataset.tint = tintOf(item.symbol);
    avatar.setAttribute("aria-hidden", "true");
    applyLogo(avatar, item.native ? nativeLogo(item.symbol) : tokenLogo(item.chainId, item.token));
    avatar.append(applyLogo(node(document, "span", "wallet-network-badge", initial(item.chainName)), chainLogo(item.chainId)));
    const name = node(document, "span", "wallet-token-name");
    const symbolEl = node(document, "strong", "", item.symbol);
    symbolEl.title = String(item.symbol);
    const chainEl = node(document, "span", "wallet-note", item.chainName);
    chainEl.title = String(item.chainName);
    name.append(symbolEl, chainEl);
    const amount = node(document, "span", "wallet-token-amount");
    const balanceEl = node(document, "span", "wallet-note wallet-token-balance", item.label);
    balanceEl.title = String(item.label);
    amount.append(balanceEl);
    const value = holding ? valueText(item) : "";
    if (value) {
      amount.append(node(document, "span", "wallet-note wallet-token-value", value));
      const before = previousValue(item);
      const change = before === null ? null : formatChange(changePercent(prices.get(priceKey(item)), before));
      if (change) {
        // 金額と同じ行に並べると列が広がり、ネットワーク名が切れる。別の行に置く。
        const badge = node(document, "span", "wallet-note wallet-token-change", change.text);
        badge.dataset.trend = change.trend;
        badge.title = "前日比";
        amount.append(badge);
      }
    }
    el.append(avatar, name, amount);
    if (item.native && holding && onSendFrom) el.append(iconButton(document, "wallet-portfolio-send", `${item.chainName} から送る`, "send", () => onSendFrom({ chainId: item.chainId })));
    return el;
  };

  const errorRow = (item) => {
    const el = node(document, "div", "wallet-list-row wallet-portfolio-error");
    el.dataset.chainId = String(item.chainId);
    el.append(node(document, "span", "wallet-portfolio-error-name", item.chainName), node(document, "span", "wallet-note", "—"),
      iconButton(document, "wallet-portfolio-retry", `${item.chainName} を再読み込み`, "retry", () => retry(item.chainId)));
    return el;
  };

  function paint() {
    const { holdings, zero, errors } = portfolioRows(entries);
    onSummary(new Set(holdings.map((item) => item.chainId)).size);
    reportTotal();
    const children = holdings.map((item) => row(item, true));
    children.push(...errors.map(errorRow));
    if (zero.length) {
      // 開閉の行：山形（開くと下向き）・名前・件数。ボタンなので Enter / Space で開閉できる。
      const toggle = node(document, "button", "wallet-portfolio-zero-toggle");
      toggle.type = "button";
      toggle.setAttribute("aria-expanded", String(zeroOpen));
      const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
      svg.setAttribute("viewBox", "0 0 24 24");
      svg.setAttribute("aria-hidden", "true");
      svg.setAttribute("class", "wallet-portfolio-zero-chevron");
      const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
      path.setAttribute("d", "M9 6l6 6-6 6");
      svg.append(path);
      toggle.append(svg, node(document, "span", "wallet-portfolio-zero-label", "残高0のトークン"), node(document, "span", "wallet-portfolio-zero-count", String(zero.length)));
      toggle.onclick = () => { zeroOpen = !zeroOpen; paint(); root.querySelector(".wallet-portfolio-zero-toggle")?.focus?.(); };
      children.push(toggle);
      if (zeroOpen) children.push(...zero.map((item) => row(item, false)));
    }
    if (!children.length) children.push(node(document, "p", "wallet-note wallet-token-empty", "残高はありません"));
    root.replaceChildren(...children);
  }

  const accept = (result) => {
    if (!Array.isArray(result?.chains)) throw new Error("bad_portfolio");
    return result.chains;
  };

  async function retry(chainId) {
    try {
      const fresh = accept(await invoke("wallet_portfolio", { chainIds: [chainId] }));
      if (!live()) return;
      const next = new Map(fresh.map((chain) => [chain?.chainId, chain]));
      entries = entries.map((entry) => next.get(entry?.chainId) ?? entry);
    } catch { /* エラー行のまま残す */ }
    if (live()) { paint(); priceAll(); }
  }

  const ready = Promise.resolve(invoke("wallet_portfolio", {})).then((result) => {
    if (!live()) return;
    entries = accept(result);
    paint();
    priceAll();
  }).catch(() => {
    if (!live()) return;
    status.classList.remove("is-loading");
    status.textContent = "取得できません";
    root.replaceChildren(status);
  });
  return { element: root, ready, destroy() { destroyed = true; root.replaceChildren(); } };
}
