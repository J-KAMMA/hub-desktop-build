// 端末ウォレットのソラナ（SOL・SPL）とビットコイン。仕様: docs/hub-desktop-wallet/SOL_BTC.md §5。
// 鍵・24語・署名はすべて Rust 側（wallet_seed / wallet_sol / wallet_btc）。ここは表示と入力だけで、
// 24語は reveal の答えを画面に出している間だけ持ち、閉じたら捨てる（保存・ログ・storage には置かない）。
// 送金は Rust のネイティブ確認ダイアログを必ず通る。ここに承認の近道は無い。

import { qrSvg } from "./wallet-qr.mjs";

const SOL_DECIMALS = 9;
const BTC_DECIMALS = 8;
const WORD_COUNT = 24;
const CHALLENGE_COUNT = 3;

const ICONS = {
  key: '<rect x="5" y="10" width="14" height="10" rx="2"/><path d="M8 10V7a4 4 0 0 1 8 0v3"/>',
  receive: '<path d="M12 4v14"/><path d="m6 12 6 6 6-6"/>',
  send: '<path d="M12 20V6"/><path d="m6 12 6-6 6 6"/>',
  copy: '<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>',
  done: '<path d="m5 12 5 5 9-10"/>',
  close: '<path d="M6 6l12 12M18 6 6 18"/>',
  warn: '<path d="M12 4 3 20h18z"/><path d="M12 10v4"/><path d="M12 17.5v.5"/>',
  refresh: '<path d="M20 11a8 8 0 1 0-2.3 5.7"/><path d="M20 5v6h-6"/>',
  restore: '<path d="M4 12a8 8 0 1 1 2.3 5.7"/><path d="M4 18v-6h6"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  eye: '<path d="M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/>',
};

const ERROR_TEXT = {
  wallet_declined: "取り消しました。",
  wallet_providers_disagree: "読み取り先の答えが合いません。送れません。",
  wallet_btc_amount_too_large: "金額が大きすぎます。",
  wallet_btc_insufficient_funds: "確認済みの残高が足りません。",
  wallet_btc_insufficient_spendable: "使える残高が足りません（少額の出力は使いません）。",
  wallet_btc_amount_too_small: "金額が小さすぎます。",
  wallet_btc_fee_rate_invalid: "手数料の値が正しくありません。",
  wallet_btc_fee_too_high: "手数料が高すぎます。",
  wallet_btc_already_confirmed: "もう確認されています。",
  wallet_btc_not_replaceable: "この取引は上乗せできません。",
  wallet_sol_insufficient_funds: "残高が足りません。",
  wallet_sol_simulation_mismatch: "試した結果が表示と合いません。送れません。",
  wallet_sol_simulation_failed: "試し実行で失敗しました。送れません。",
  wallet_sol_mint_unknown: "このトークンは扱えません。",
  wallet_tron_insufficient_funds: "残高が足りません。",
  wallet_tron_fee_too_high: "燃える TRX が多すぎます。送れません。",
  wallet_tron_token_unknown: "このトークンは扱えません。",
  wallet_xrp_insufficient_funds: "使える残高が足りません（予約額は使えません）。",
  wallet_xrp_amount_below_reserve: "新しい口座には、予約額以上を送る必要があります。",
  wallet_xrp_destination_tag_required: "この宛先には宛先タグが必要です。",
  wallet_xrp_destination_deposit_auth: "この宛先は、事前承認した相手からしか受け取れません。",
  wallet_xrp_fee_too_high: "手数料が高すぎます。",
  wallet_xlm_insufficient_funds: "使える残高が足りません（予約額は使えません）。",
  wallet_xlm_amount_below_reserve: "新しい口座には、最低額以上を送る必要があります。",
  wallet_xlm_destination_unfunded: "この宛先はまだ作られていません。USDC は送れません。",
  wallet_xlm_destination_no_trustline: "この宛先は USDC を受け取れる設定になっていません。",
  wallet_xlm_no_trustline: "USDC を受け取る設定（トラストライン）がありません。",
  wallet_xlm_trustline_exists: "USDC はもう受け取れる設定です。",
  wallet_xlm_memo_required: "この宛先にはメモが必要です。",
  wallet_xlm_fee_too_high: "手数料が高すぎます。",
  wallet_xlm_asset_unknown: "この資産は扱えません。",
  wallet_ton_insufficient_funds: "残高が足りません。",
  wallet_ton_insufficient_gas: "手数料の TON が足りません。",
  wallet_ton_token_unverified: "USDT の確認が取れません。送れません。",
  wallet_ton_token_unknown: "このトークンは扱えません。",
  wallet_ton_not_a_wallet: "この口座はこのウォレットの形ではありません。",
  wallet_ton_account_unusable: "この口座は使えない状態です。",
  wallet_near_insufficient_funds: "使える残高が足りません（保管料の予約分は使えません）。",
  wallet_near_destination_unknown: "この宛先はまだ作られていません。USDC は送れません。",
  wallet_near_token_unverified: "USDC の確認が取れません。送れません。",
  wallet_near_token_unknown: "このトークンは扱えません。",
  wallet_near_no_access_key: "この口座にはこのウォレットの鍵がありません。",
  wallet_near_fee_too_high: "手数料が高すぎます。",
  wallet_atom_insufficient_funds: "残高が足りません。",
  wallet_atom_fee_too_high: "手数料が高すぎます。",
  wallet_atom_account_unsupported: "この口座は送金に使えない種類です。",
  wallet_aptos_insufficient_funds: "残高が足りません。",
  wallet_aptos_fee_too_high: "手数料が高すぎます。",
  wallet_aptos_key_rotated: "この口座の鍵が差し替えられています。送れません。",
  wallet_aptos_simulation_failed: "試し実行で失敗しました。送れません。",
  wallet_aptos_token_unknown: "このトークンは扱えません。",
  wallet_aptos_token_unverified: "USDC の確認が取れません。送れません。",
  provider_not_independent: "この網は、独立した2つの窓口が無いので送れません。",
  wallet_network_mismatch: "ネットワークが合いません。送れません。",
  wallet_tron_recipient_is_contract: "契約のアドレスには USDT を送れません（戻りません）。",
  wallet_tron_changed_after_approval: "承認のあいだに内容が変わりました。送れません。",
  wallet_ton_changed_after_approval: "承認のあいだに内容が変わりました。送れません。",
  wallet_xlm_changed_after_approval: "承認のあいだに内容が変わりました。送れません。",
  wallet_xlm_destination_limit_exceeded: "宛先の USDC の受け取り枠が足りません。",
  wallet_address_invalid: "宛先が正しくありません。",
  wallet_seed_invalid: "24語が正しくありません。",
  wallet_seed_exists: "24語はもうあります。",
  wallet_seed_missing: "24語がありません。",
  wallet_params_invalid: "入力が正しくありません。",
  wallet_network_unsupported: "このネットワークは使えません。",
  credential_store_unavailable: "端末の保管庫を開けません。",
};

// ------------------------------------------------------------------ 純粋な部品（試験の対象）

/** 10進の表記を最小単位の整数文字列に。桁あふれ・0・負・指数表記は null。 */
export function parseUnits(text, decimals) {
  const value = String(text ?? "").trim();
  const match = /^(\d{1,20})(?:\.(\d{1,20}))?$/.exec(value);
  if (!match) return null;
  const fraction = match[2] ?? "";
  if (fraction.length > decimals) return null;
  const atomic = BigInt(match[1] + fraction.padEnd(decimals, "0"));
  if (atomic <= 0n || atomic > 18446744073709551615n) return null;
  return atomic.toString();
}

export function formatUnits(raw, decimals) {
  if (typeof raw !== "string" && typeof raw !== "number" && typeof raw !== "bigint") return "—";
  let atomic;
  try { atomic = BigInt(raw); } catch { return "—"; }
  const base = 10n ** BigInt(decimals);
  const whole = atomic / base;
  const fraction = (atomic % base).toString().padStart(decimals, "0").replace(/0+$/, "");
  return fraction ? `${whole}.${fraction}` : String(whole);
}

export const looksLikeSolAddress = (value) => /^[1-9A-HJ-NP-Za-km-z]{32,44}$/.test(String(value ?? "").trim());
/** ドージ・ライト・キャッシュ。宛先の形だけ見る（正しさは Rust 側が検証する）。 */
export const COINS = {
  doge: { symbol: "DOGE", name: "Dogecoin", scheme: "dogecoin" },
  ltc: { symbol: "LTC", name: "Litecoin", scheme: "litecoin" },
  bch: { symbol: "BCH", name: "Bitcoin Cash", scheme: "" },
};
export function looksLikeCoinAddress(coin, value) {
  const text = String(value ?? "").trim();
  // Rust が受けるものに合わせる。DOGE は D（P2PKH）と 9・A（P2SH）、LTC は ltc1・L（P2PKH）・M（P2SH）、BCH は CashAddr だけ。
  if (coin === "doge") return /^[D9A][1-9A-HJ-NP-Za-km-z]{25,34}$/.test(text);
  if (coin === "ltc") return /^ltc1[a-z0-9]{20,90}$/i.test(text) || /^[LM][1-9A-HJ-NP-Za-km-z]{25,34}$/.test(text);
  if (coin === "bch") return /^(bitcoincash:)?[qp][a-z0-9]{41}$/i.test(text);
  return false;
}

/**
 * 口座型の網（Tron・XRP Ledger・Stellar・TON・NEAR・Cosmos Hub・Aptos）。宛先の形だけ見る（正しさは Rust 側が検証する）。
 * `pick` は残高の答えから最小単位の整数文字列を取り出す（無ければ null）。`extra` は送り先の追加欄。
 */
export const ACCOUNT_CHAINS = {
  trx: {
    name: "Tron", prefix: "wallet_tron", tokenArg: "token", address: /^T[1-9A-HJ-NP-Za-km-z]{33}$/, extra: null,
    assets: [{ symbol: "TRX", decimals: 6, token: null, pick: (b) => b.trx ?? null }, { symbol: "USDT", decimals: 6, token: "USDT", pick: (b) => b.usdt ?? null }],
  },
  xrp: {
    name: "XRP Ledger", prefix: "wallet_xrp", tokenArg: null, address: /^r[1-9A-HJ-NP-Za-km-z]{24,34}$/,
    extra: { key: "tag", label: "宛先タグ（あれば）", kind: "uint32" },
    assets: [{ symbol: "XRP", decimals: 6, token: null, pick: (b) => b.drops ?? null }],
  },
  xlm: {
    name: "Stellar", prefix: "wallet_xlm", tokenArg: "asset", address: /^G[A-Z2-7]{55}$/,
    extra: { key: "memo", label: "メモ（あれば）", kind: "text" },
    assets: [{ symbol: "XLM", decimals: 7, token: null, pick: (b) => b.xlm ?? null }, { symbol: "USDC", decimals: 7, token: "USDC", pick: (b) => b.usdc ?? null }],
  },
  ton: {
    name: "TON", prefix: "wallet_ton", tokenArg: "token", address: /^[EU]Q[A-Za-z0-9_+/-]{46}$/,
    extra: { key: "comment", label: "コメント（あれば。公開されます）", kind: "text" },
    assets: [{ symbol: "TON", decimals: 9, token: null, pick: (b) => b.ton ?? null }, { symbol: "USDT", decimals: 6, token: "USDT", pick: (b) => b.usdt ?? null }],
  },
  near: {
    name: "NEAR", prefix: "wallet_near", tokenArg: "token", address: /^(?:[0-9a-f]{64}|[a-z0-9_-]+(?:\.[a-z0-9_-]+)*\.near)$/, extra: null,
    assets: [{ symbol: "NEAR", decimals: 24, token: null, pick: (b) => b.near ?? null }, { symbol: "USDC", decimals: 6, token: "USDC", pick: (b) => b.usdc ?? null }],
  },
  atom: {
    name: "Cosmos Hub", prefix: "wallet_atom", tokenArg: null, address: /^cosmos1[02-9ac-hj-np-z]{38}$/,
    extra: { key: "memo", label: "メモ（あれば。公開されます）", kind: "text" },
    assets: [{ symbol: "ATOM", decimals: 6, token: null, pick: (b) => b.atom ?? null }],
  },
  aptos: {
    hidden: true, // 公開の窓口が両方 Aptos Labs で、独立した2系統にならない。送金の命令は provider_not_independent で断る。
    name: "Aptos", prefix: "wallet_aptos", tokenArg: "token", address: /^0x[0-9a-fA-F]{64}$/, extra: null,
    assets: [{ symbol: "APT", decimals: 8, token: null, pick: (b) => b.apt ?? null }, { symbol: "USDC", decimals: 6, token: "USDC", pick: (b) => b.usdc ?? null }],
  },
};
export function looksLikeAccountAddress(chain, value) {
  const info = ACCOUNT_CHAINS[chain];
  return Boolean(info) && info.address.test(String(value ?? "").trim());
}
/** 送金の命令と引数。追加欄が正しくなければ null。 */
export function accountSendRequest(chain, asset, to, atomic, extraText) {
  const info = ACCOUNT_CHAINS[chain];
  if (!info) return null;
  const args = { to, amount: atomic };
  if (asset.token && info.tokenArg) args[info.tokenArg] = asset.token;
  const extra = String(extraText ?? "").trim();
  if (info.extra && extra) {
    if (info.extra.kind === "uint32") {
      if (!/^\d{1,10}$/.test(extra) || Number(extra) > 4294967295) return null;
      args[info.extra.key] = Number(extra);
    } else args[info.extra.key] = extra;
  }
  return { command: `${info.prefix}_send`, args };
}

export const looksLikeBtcAddress = (value) => /^(bc1|tb1)[a-z0-9]{20,90}$/i.test(String(value ?? "").trim()) || /^[13mn2][1-9A-HJ-NP-Za-km-z]{25,40}$/.test(String(value ?? "").trim());

/** 入力された語を整える。12語・24語（取り込みで12語も入る、2026-12-12）でない・英小文字以外は null。 */
export function normalizeWords(text) {
  const words = String(text ?? "").trim().toLowerCase().split(/\s+/).filter(Boolean);
  return (words.length === WORD_COUNT || words.length === 12) && words.every((word) => /^[a-z]{3,8}$/.test(word)) ? words : null;
}

/** 書き写しの確かめに聞く位置（重ならない3つ、小さい順）。`random(n)` は 0..n-1。 */
export function pickChallenge(random, count = WORD_COUNT) {
  const picked = new Set();
  for (let attempt = 0; picked.size < CHALLENGE_COUNT && attempt < 64; attempt += 1) picked.add(random(count));
  for (let index = 0; picked.size < CHALLENGE_COUNT; index += 1) picked.add(index);
  return [...picked].sort((a, b) => a - b);
}

export function checkChallenge(words, indexes, answers) {
  return Array.isArray(words) && indexes.length === answers.length && indexes.every((index, i) => words[index] === String(answers[i] ?? "").trim().toLowerCase());
}

const cryptoRandom = (limit) => {
  const buffer = new Uint32Array(1);
  const ceiling = 0x1_0000_0000 - (0x1_0000_0000 % limit);
  do { globalThis.crypto.getRandomValues(buffer); } while (buffer[0] >= ceiling);
  return buffer[0] % limit;
};

// ------------------------------------------------------------------ 画面

export function createSolBtcCard({ document, invoke, isCurrent = () => true, describeError = (error) => String(error?.message ?? error), developer = false, random = cryptoRandom }) {
  const make = (tag, className, text = "") => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text) node.textContent = text;
    return node;
  };
  const icon = (name) => {
    const node = make("span", "wallet-icon");
    node.setAttribute("aria-hidden", "true");
    node.innerHTML = `<svg class="ic" viewBox="0 0 24 24">${ICONS[name] ?? ""}</svg>`;
    return node;
  };
  const iconButton = (name, label) => {
    const button = make("button", "wallet-icon-button");
    button.type = "button";
    button.title = label;
    button.setAttribute("aria-label", label);
    button.append(icon(name));
    return button;
  };
  const textButton = (label, className = "head-action") => {
    const button = make("button", className, label);
    button.type = "button";
    return button;
  };
  const errorText = (error) => {
    const code = String(error?.message ?? error ?? "");
    for (const [key, text] of Object.entries(ERROR_TEXT)) if (code.includes(key)) return text;
    return describeError(error);
  };

  const element = make("section", "wallet-sb");
  element.dataset.walletSb = "true";
  const head = make("div", "wallet-sb-head");
  head.append(icon("key"), make("strong", "wallet-sb-title", "SOL · BTC"));
  const headActions = make("div", "wallet-sb-head-actions");
  const note = make("p", "wallet-note wallet-sb-note");
  note.setAttribute("role", "status");
  const seedZone = make("div", "wallet-sb-seed");
  const rows = make("div", "wallet-sb-rows");
  const panel = make("div", "wallet-sb-panel");
  panel.hidden = true;

  let testMode = false;
  let seed = null; // { exists, backedUp }
  let words = null; // 画面に出している間だけ
  const holdings = { sol: null, tokens: [], btc: null, coins: { doge: null, ltc: null, bch: null }, accounts: { trx: null, xrp: null, xlm: null, ton: null, near: null, atom: null, aptos: null } };
  const coinFees = {};
  let btcFees = null;
  // 手数料の見積もりは網ごとに違う。網を切り替えたら捨て、遅れて届いた古い答えも使わない。
  let feesGeneration = 0;
  let lastBtcTxid = null;
  let generation = 0;
  const networkArgs = () => (testMode ? { network: "test" } : {});
  const alive = () => isCurrent();

  if (developer) {
    const toggle = make("label", "wallet-sb-test");
    const box = document.createElement("input");
    box.type = "checkbox";
    box.name = "walletSbTest";
    box.onchange = () => { testMode = box.checked; btcFees = null; for (const key of Object.keys(coinFees)) delete coinFees[key]; feesGeneration += 1; element.dataset.test = String(testMode); closePanel(); void refresh(); };
    toggle.append(box, make("span", "", "テスト用"));
    headActions.append(toggle);
  }
  const refreshButton = iconButton("refresh", "更新");
  refreshButton.onclick = () => void refresh();
  headActions.append(refreshButton);
  head.append(headActions);
  element.append(head, seedZone, rows, panel, note);

  const say = (text) => { note.textContent = text; };
  function closePanel() { panel.hidden = true; panel.replaceChildren(); }
  // 語を出している間だけ: 60秒か窓を離れたら隠す。隠したら Rust に撮影の除外を戻させる（wallet_transfer.rs）。
  let wordsGuard = null;
  function stopWordsGuard() {
    if (!wordsGuard) return;
    clearTimeout(wordsGuard.timer);
    document.defaultView?.removeEventListener("blur", wordsGuard.blur);
    wordsGuard = null;
    invoke("wallet_export_hide").catch(() => {});
  }
  function armWordsGuard() {
    if (wordsGuard) return;
    const blur = () => wipeWords();
    wordsGuard = { blur, timer: setTimeout(wipeWords, 60_000) };
    wordsGuard.timer?.unref?.(); // node の試験で待たせない（窓では数値）
    document.defaultView?.addEventListener("blur", blur);
  }
  function wipeWords() { words = null; stopWordsGuard(); seedZone.replaceChildren(); renderSeedZone(); }

  // ---- 24語

  function renderSeedZone() {
    seedZone.replaceChildren();
    if (!seed) return;
    if (words) { renderWords(); return; }
    if (!seed.exists) {
      const create = textButton("作る");
      create.prepend(icon("plus"));
      create.onclick = async () => {
        create.disabled = true;
        try { await invoke("wallet_seed_create"); seed = { exists: true, backedUp: false }; await revealWords(); } catch (error) { say(errorText(error)); create.disabled = false; }
      };
      const restore = textButton("復元");
      restore.prepend(icon("restore"));
      restore.onclick = () => renderRestore();
      seedZone.append(create, restore);
      return;
    }
    const reveal = textButton("24語");
    reveal.prepend(icon("eye"));
    reveal.onclick = () => void revealWords();
    seedZone.append(reveal);
    if (!seed.backedUp) seedZone.append(warnMark("24語を書き写していません"));
  }

  const warnMark = (label) => {
    const mark = make("span", "wallet-sb-warn");
    mark.title = label;
    mark.setAttribute("role", "img");
    mark.setAttribute("aria-label", label);
    mark.append(icon("warn"));
    return mark;
  };

  async function revealWords() {
    try {
      const result = await invoke("wallet_seed_reveal");
      const list = normalizeWords(result?.words);
      if (!list) throw new Error("wallet_seed_invalid");
      words = list;
      renderWords();
    } catch (error) {
      say(errorText(error));
      renderSeedZone();
    }
  }

  function renderWords() {
    seedZone.replaceChildren();
    const grid = make("ol", "wallet-sb-words");
    words.forEach((word) => grid.append(make("li", "", word)));
    const close = iconButton("close", "閉じる");
    close.onclick = () => { wipeWords(); };
    const written = textButton("書き写した", "approve");
    written.onclick = () => renderChallenge();
    const actions = make("div", "wallet-sb-seed-actions");
    actions.append(written, close);
    // 画面の撮影・録画・共有に写さない（1行）。
    seedZone.append(make("p", "wallet-note wallet-sb-capture", "撮影・録画・共有に写さないでください。"), grid, actions);
    armWordsGuard();
  }

  function renderChallenge() {
    const indexes = pickChallenge(random, words.length);
    // 語の一覧は画面から消える。確かめの間は語を出さない。
    stopWordsGuard();
    seedZone.replaceChildren();
    const form = make("div", "wallet-sb-challenge");
    const inputs = indexes.map((index) => {
      const label = make("label", "", `${index + 1}`);
      const input = document.createElement("input");
      input.type = "text";
      input.autocomplete = "off";
      input.spellcheck = false;
      input.maxLength = 12;
      input.dataset.walletSbWord = String(index + 1);
      label.append(input);
      form.append(label);
      return input;
    });
    const confirm = textButton("確認", "approve");
    confirm.onclick = async () => {
      if (!checkChallenge(words, indexes, inputs.map((input) => input.value))) { say("合いません。もう一度見てください。"); return; }
      confirm.disabled = true;
      try {
        await invoke("wallet_seed_mark_backed_up");
        seed = { exists: true, backedUp: true };
        words = null;
        say("");
        renderSeedZone();
        renderRows();
      } catch (error) { say(errorText(error)); confirm.disabled = false; }
    };
    const back = iconButton("close", "戻る");
    // 語をもう一度出すときは、本人確認と撮影の除外からやり直す。
    back.onclick = () => { words = null; void revealWords(); };
    seedZone.append(form, confirm, back);
    inputs[0]?.focus();
  }

  function renderRestore() {
    seedZone.replaceChildren();
    const area = document.createElement("textarea");
    area.rows = 3;
    area.name = "walletSbRestore";
    area.spellcheck = false;
    area.autocomplete = "off";
    area.placeholder = "24";
    const go = textButton("復元", "approve");
    const cancel = iconButton("close", "やめる");
    cancel.onclick = () => { area.value = ""; renderSeedZone(); };
    go.onclick = async () => {
      const list = normalizeWords(area.value);
      if (!list) { say(ERROR_TEXT.wallet_seed_invalid); return; }
      go.disabled = true;
      try {
        await invoke("wallet_seed_restore", { words: list.join(" ") });
        area.value = "";
        seed = { exists: true, backedUp: true };
        say("");
        renderSeedZone();
        await refresh();
      } catch (error) { say(errorText(error)); go.disabled = false; }
    };
    seedZone.append(area, go, cancel);
    area.focus();
  }

  // ---- 資産の行

  function row(kind, { label, sub, balance, detail }) {
    const item = make("div", "wallet-list-row wallet-token-row wallet-sb-row");
    item.dataset.walletSbRow = kind;
    const avatar = make("span", "wallet-token-avatar", [...label][0] ?? "?");
    avatar.setAttribute("aria-hidden", "true");
    const name = make("span", "wallet-token-name");
    name.append(make("strong", "", label), make("span", "wallet-note", sub));
    const value = make("span", "wallet-note wallet-token-balance", balance);
    item.append(avatar, name, value);
    if (seed && !seed.backedUp && detail?.positive) item.append(warnMark("24語を書き写していません"));
    const receive = iconButton("receive", "受け取る");
    const send = iconButton("send", "送る");
    receive.onclick = () => void openReceive(detail);
    send.onclick = () => openSend(detail);
    item.append(receive, send);
    return item;
  }

  function renderRows() {
    rows.replaceChildren();
    if (!seed?.exists) return;
    const sol = holdings.sol;
    rows.append(row("sol", {
      label: "SOL", sub: testMode ? "Solana devnet" : "Solana",
      balance: sol === null ? "—" : formatUnits(sol, SOL_DECIMALS),
      detail: { family: "sol", symbol: "SOL", decimals: SOL_DECIMALS, positive: sol !== null && BigInt(sol) > 0n },
    }));
    for (const token of holdings.tokens) {
      const symbol = token.symbol ?? `${String(token.mint).slice(0, 4)}…`;
      rows.append(row("spl", {
        label: symbol, sub: "Solana", balance: formatUnits(token.amount, token.decimals),
        detail: { family: "sol", symbol, mint: token.mint, decimals: token.decimals, positive: BigInt(token.amount) > 0n },
      }));
    }
    const btc = holdings.btc;
    rows.append(row("btc", {
      label: "BTC", sub: testMode ? "Bitcoin signet" : "Bitcoin",
      balance: btc === null ? "—" : formatUnits(btc.confirmed, BTC_DECIMALS) + (btc.pending > 0 ? ` (+${formatUnits(btc.pending, BTC_DECIMALS)})` : ""),
      detail: { family: "btc", symbol: "BTC", decimals: BTC_DECIMALS, positive: btc !== null && (btc.confirmed > 0 || btc.pending > 0) },
    }));
    // ドージ・ライト・キャッシュは本物のネットワークだけ。テスト用の表示では出さない。
    if (!testMode) {
      for (const [key, info] of Object.entries(COINS)) {
        const held = holdings.coins[key];
        rows.append(row(key, {
          label: info.symbol, sub: info.name,
          balance: held === null ? "—" : formatUnits(held.confirmed, BTC_DECIMALS) + (held.pending > 0 ? ` (+${formatUnits(held.pending, BTC_DECIMALS)})` : ""),
          detail: { family: "coin", coin: key, symbol: info.symbol, decimals: BTC_DECIMALS, positive: held !== null && (held.confirmed > 0 || held.pending > 0) },
        }));
      }
      accountRows();
    }
  }

  function accountRows() {
    for (const [key, info] of Object.entries(ACCOUNT_CHAINS)) {
      if (info.hidden) continue;
      const held = holdings.accounts[key];
      const native = info.assets[0];
      const reserve = held?.reserve && /^\d+$/.test(String(held.reserve)) && BigInt(held.reserve) > 0n ? ` · 予約 ${formatUnits(held.reserve, native.decimals)} ${native.symbol}` : "";
      for (const asset of info.assets) {
        const raw = held ? asset.pick(held) : null;
        const shown = raw === null ? "—" : formatUnits(raw, asset.decimals);
        const trustline = key === "xlm" && asset.token === "USDC" && Boolean(held?.exists) && raw === null;
        rows.append(row(asset.token ? `${key}-${asset.symbol.toLowerCase()}` : key, {
          label: asset.symbol, sub: info.name + (asset.token ? "" : reserve),
          balance: shown,
          detail: { family: "acct", chain: key, asset, symbol: asset.symbol, decimals: asset.decimals, trustline, positive: raw !== null && /^\d+$/.test(String(raw)) && BigInt(raw) > 0n },
        }));
      }
    }
  }

  async function refresh() {
    const mine = ++generation;
    try {
      seed = await invoke("wallet_seed_status");
    } catch (error) { if (alive()) say(errorText(error)); return; }
    if (!alive() || mine !== generation) return;
    renderSeedZone();
    renderRows();
    if (!seed?.exists) return;
    const coinKeys = testMode ? [] : Object.keys(COINS);
    const [sol, btc, ...coinResults] = await Promise.allSettled([invoke("wallet_sol_balances", networkArgs()), invoke("wallet_btc_balance", networkArgs()), ...coinKeys.map((coin) => invoke("wallet_coin_balance", { coin }))]);
    if (!alive() || mine !== generation) return;
    holdings.sol = sol.status === "fulfilled" && typeof sol.value?.sol === "string" ? sol.value.sol : null;
    holdings.tokens = sol.status === "fulfilled" && Array.isArray(sol.value?.tokens) ? sol.value.tokens.filter((t) => typeof t?.mint === "string" && typeof t?.amount === "string" && Number.isInteger(t?.decimals)) : [];
    holdings.btc = btc.status === "fulfilled" && Number.isSafeInteger(btc.value?.confirmed) ? { confirmed: btc.value.confirmed, pending: Number.isSafeInteger(btc.value?.pending) ? btc.value.pending : 0 } : null;
    coinKeys.forEach((key, i) => {
      const r = coinResults[i];
      holdings.coins[key] = r.status === "fulfilled" && Number.isSafeInteger(r.value?.confirmed) ? { confirmed: r.value.confirmed, pending: Number.isSafeInteger(r.value?.pending) ? r.value.pending : 0 } : null;
    });
    const failed = [sol, btc, ...coinResults].find((result) => result.status === "rejected");
    if (failed) say(errorText(failed.reason));
    renderRows();
    // 口座型の網は、読み取りが遅いものもある。届いた順に表示する。
    if (testMode) return;
    for (const key of Object.keys(ACCOUNT_CHAINS).filter((k) => !ACCOUNT_CHAINS[k].hidden)) {
      void invoke(`${ACCOUNT_CHAINS[key].prefix}_balance`).then((value) => {
        if (!alive() || mine !== generation) return;
        holdings.accounts[key] = value && typeof value === "object" ? value : null;
        renderRows();
      }).catch((error) => {
        if (!alive() || mine !== generation) return;
        holdings.accounts[key] = null;
        say(errorText(error));
      });
    }
  }

  // ---- 受け取る・送る

  async function copyText(value, button) {
    try {
      await navigator.clipboard.writeText(value);
      button.replaceChildren(icon("done"));
      setTimeout(() => button.replaceChildren(icon("copy")), 1600);
    } catch { say("コピーできませんでした。"); }
  }

  async function openReceive(detail) {
    panel.hidden = false;
    panel.replaceChildren(make("p", "wallet-note", "…"));
    try {
      const address = detail.family === "sol"
        ? (await invoke("wallet_sol_account"))?.address
        : detail.family === "coin"
          ? (await invoke("wallet_coin_account", { coin: detail.coin }))?.receive
          : detail.family === "acct"
            ? (await invoke(`${ACCOUNT_CHAINS[detail.chain].prefix}_account`))?.address
            : (await invoke("wallet_btc_account", networkArgs()))?.receive;
      if (typeof address !== "string" || !address) throw new Error("rpc_bad_response");
      const code = make("div", "wallet-sb-qr");
      const scheme = detail.family === "btc" ? "bitcoin" : detail.family === "coin" ? COINS[detail.coin].scheme : "";
      code.innerHTML = qrSvg(scheme ? `${scheme}:${address}` : address);
      const text = make("p", "wallet-address mono", address);
      const copy = iconButton("copy", "アドレスをコピー");
      copy.onclick = () => void copyText(address, copy);
      const close = iconButton("close", "閉じる");
      close.onclick = closePanel;
      const bar = make("div", "wallet-sb-panel-bar");
      bar.append(make("strong", "", `${detail.symbol} ${testMode ? "(テスト用)" : ""}`.trim()), copy, close);
      panel.replaceChildren(bar, code, text);
    } catch (error) { say(errorText(error)); closePanel(); }
  }

  // USDC を受け取れる設定（トラストライン）を足す。送金とは別の、明示した操作。確認の窓がまた出る。
  function openTrustline(detail) {
    panel.hidden = false;
    const close = iconButton("close", "閉じる");
    close.onclick = closePanel;
    const bar = make("div", "wallet-sb-panel-bar");
    bar.append(make("strong", "", detail.symbol), close);
    const add = textButton("USDCを受け取れるようにする", "approve");
    add.onclick = async () => {
      add.disabled = true;
      say("確認の窓を見てください。");
      try {
        await invoke("wallet_xlm_add_trustline");
        say("追加しました。");
        closePanel();
        void refresh();
      } catch (error) { say(errorText(error)); } finally { add.disabled = false; }
    };
    panel.replaceChildren(bar, add);
  }

  function openSend(detail) {
    if (detail.trustline) { openTrustline(detail); return; }
    panel.hidden = false;
    const to = document.createElement("input");
    to.type = "text";
    to.name = "walletSbTo";
    to.spellcheck = false;
    to.autocomplete = "off";
    to.maxLength = 100;
    const toLabel = make("label", "", "宛先");
    toLabel.append(to);
    const amount = document.createElement("input");
    amount.type = "text";
    amount.name = "walletSbAmount";
    amount.inputMode = "decimal";
    amount.maxLength = 30;
    const amountLabel = make("label", "", `数量 ${detail.symbol}`);
    amountLabel.append(amount);
    const fields = make("div", "wallet-send-fields");
    fields.append(toLabel, amountLabel);
    const bar = make("div", "wallet-sb-panel-bar");
    const close = iconButton("close", "閉じる");
    close.onclick = closePanel;
    bar.append(make("strong", "", `${detail.symbol} ${testMode ? "(テスト用)" : ""}`.trim()), close);
    const children = [bar, fields];
    let tier = "normal";
    if (detail.family === "btc") {
      const tiers = make("div", "wallet-sb-tiers");
      tiers.setAttribute("role", "radiogroup");
      const buttons = {};
      for (const [key, label] of [["slow", "遅い"], ["normal", "普通"], ["fast", "速い"]]) {
        const button = textButton(label, "wallet-sb-tier");
        button.setAttribute("role", "radio");
        button.dataset.tier = key;
        button.onclick = () => { tier = key; for (const [name, other] of Object.entries(buttons)) other.setAttribute("aria-checked", String(name === tier)); };
        buttons[key] = button;
        tiers.append(button);
      }
      buttons.normal.setAttribute("aria-checked", "true");
      buttons.slow.setAttribute("aria-checked", "false");
      buttons.fast.setAttribute("aria-checked", "false");
      const paintRates = () => { for (const [key, button] of Object.entries(buttons)) if (btcFees) button.textContent = `${{ slow: "遅い", normal: "普通", fast: "速い" }[key]} ${btcFees[key]}`; };
      const generation = feesGeneration;
      void invoke("wallet_btc_fees", networkArgs()).then((fees) => { if (generation !== feesGeneration) return; btcFees = fees; paintRates(); }).catch((error) => say(errorText(error)));
      children.push(tiers);
      const send = textButton("確認して送る", "approve");
      send.onclick = async () => {
        const destination = to.value.trim();
        const sat = parseUnits(amount.value, BTC_DECIMALS);
        if (!looksLikeBtcAddress(destination)) { say("宛先が正しくありません。"); return; }
        if (!sat || !Number.isSafeInteger(Number(sat))) { say("数量が正しくありません。"); return; }
        const feeRate = Number(btcFees?.[tier]);
        if (!Number.isFinite(feeRate) || feeRate <= 0) { say("手数料を読めません。"); return; }
        send.disabled = true;
        say("確認の窓を見てください。");
        try {
          const result = await invoke("wallet_btc_send", { to: destination, amountSat: Number(sat), feeRate, ...networkArgs() });
          lastBtcTxid = result?.txid ?? null;
          say(`送りました ${String(lastBtcTxid).slice(0, 12)}…`);
          amount.value = "";
          renderBump(panelBumpSlot, () => tier);
          void refresh();
        } catch (error) { say(errorText(error)); } finally { send.disabled = false; }
      };
      const panelBumpSlot = make("div", "wallet-sb-bump");
      children.push(send, panelBumpSlot);
      if (lastBtcTxid) renderBump(panelBumpSlot, () => tier);
    } else if (detail.family === "coin") {
      const coin = detail.coin;
      const tiers = make("div", "wallet-sb-tiers");
      tiers.setAttribute("role", "radiogroup");
      const buttons = {};
      for (const [key, label] of [["slow", "遅い"], ["normal", "普通"], ["fast", "速い"]]) {
        const button = textButton(label, "wallet-sb-tier");
        button.setAttribute("role", "radio");
        button.dataset.tier = key;
        button.setAttribute("aria-checked", String(key === "normal"));
        button.onclick = () => { tier = key; for (const [name, other] of Object.entries(buttons)) other.setAttribute("aria-checked", String(name === tier)); };
        buttons[key] = button;
        tiers.append(button);
      }
      const unit = coin === "doge" ? "sat/B" : "sat/vB";
      const paintRates = () => { for (const [key, button] of Object.entries(buttons)) if (coinFees[coin]) button.textContent = `${{ slow: "遅い", normal: "普通", fast: "速い" }[key]} ${coinFees[coin][key]} ${unit}`; };
      const generation = feesGeneration;
      void invoke("wallet_coin_fees", { coin }).then((fees) => { if (generation !== feesGeneration) return; coinFees[coin] = fees; paintRates(); }).catch((error) => say(errorText(error)));
      const send = textButton("確認して送る", "approve");
      send.onclick = async () => {
        const destination = to.value.trim();
        const sat = parseUnits(amount.value, BTC_DECIMALS);
        if (!looksLikeCoinAddress(coin, destination)) { say("宛先が正しくありません。"); return; }
        if (!sat || !Number.isSafeInteger(Number(sat))) { say("数量が正しくありません。"); return; }
        const feeRate = Number(coinFees[coin]?.[tier]);
        if (!Number.isFinite(feeRate) || feeRate <= 0) { say("手数料を読めません。"); return; }
        send.disabled = true;
        say("確認の窓を見てください。");
        try {
          const result = await invoke("wallet_coin_send", { coin, to: destination, amountSat: Number(sat), feeRate });
          say(`送りました ${String(result?.txid ?? "").slice(0, 12)}…`);
          amount.value = "";
          void refresh();
        } catch (error) { say(errorText(error)); } finally { send.disabled = false; }
      };
      children.push(tiers, send);
    } else if (detail.family === "acct") {
      const info = ACCOUNT_CHAINS[detail.chain];
      const extra = document.createElement("input");
      extra.type = "text";
      extra.name = "walletSbExtra";
      extra.spellcheck = false;
      extra.autocomplete = "off";
      extra.maxLength = 120;
      if (info.extra) {
        const extraLabel = make("label", "", info.extra.label);
        extraLabel.append(extra);
        fields.append(extraLabel);
      }
      const send = textButton("確認して送る", "approve");
      send.onclick = async () => {
        const destination = to.value.trim();
        const atomic = parseUnits(amount.value, detail.decimals);
        if (!looksLikeAccountAddress(detail.chain, destination)) { say("宛先が正しくありません。"); return; }
        if (!atomic) { say("数量が正しくありません。"); return; }
        const request = accountSendRequest(detail.chain, detail.asset, destination, atomic, extra.value);
        if (!request) { say("入力が正しくありません。"); return; }
        send.disabled = true;
        say("確認の窓を見てください。");
        try {
          const result = await invoke(request.command, request.args);
          say(`送りました ${String(result?.txid ?? "").slice(0, 12)}…`);
          amount.value = "";
          void refresh();
        } catch (error) { say(errorText(error)); } finally { send.disabled = false; }
      };
      children.push(send);
    } else {
      const send = textButton("確認して送る", "approve");
      send.onclick = async () => {
        const destination = to.value.trim();
        const atomic = parseUnits(amount.value, detail.decimals);
        if (!looksLikeSolAddress(destination)) { say("宛先が正しくありません。"); return; }
        if (!atomic) { say("数量が正しくありません。"); return; }
        send.disabled = true;
        say("確認の窓を見てください。");
        try {
          const args = { to: destination, amount: atomic, ...networkArgs() };
          if (detail.mint) args.mint = detail.mint;
          const result = await invoke("wallet_sol_send", args);
          say(`送りました ${String(result?.signature ?? "").slice(0, 12)}…`);
          amount.value = "";
          void refresh();
        } catch (error) { say(errorText(error)); } finally { send.disabled = false; }
      };
      children.push(send);
    }
    panel.replaceChildren(...children);
    to.focus();
  }

  // 直前に送ったビットコインの取引の手数料を上げる（RBF）。確認の窓でまた承認が要る。
  function renderBump(slot, currentTier) {
    slot.replaceChildren();
    if (!lastBtcTxid) return;
    const bump = textButton("手数料を上げる");
    bump.onclick = async () => {
      const feeRate = Number(btcFees?.[currentTier()]);
      if (!Number.isFinite(feeRate) || feeRate <= 0) { say("手数料を読めません。"); return; }
      bump.disabled = true;
      say("確認の窓を見てください。");
      try {
        const result = await invoke("wallet_btc_bump", { txid: lastBtcTxid, feeRate, ...networkArgs() });
        lastBtcTxid = result?.txid ?? lastBtcTxid;
        say(`上げました ${String(lastBtcTxid).slice(0, 12)}…`);
        void refresh();
      } catch (error) { say(errorText(error)); } finally { bump.disabled = false; }
    };
    slot.append(bump);
  }

  const ready = refresh();
  return { element, ready, refresh, dispose: () => { words = null; generation += 1; } };
}
