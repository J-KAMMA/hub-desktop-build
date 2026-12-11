// AI market (2026-11-04, docs/hub-ai-market/DESIGN.md), slice 1: pure policy for market endpoints in the AI view.
// Nothing here stores a key or a prompt. The Desktop calls a listed endpoint directly; Hub never proxies it.
// Testnets only while MAINNET_ENABLED is false (it is false): every mainnet network id is refused, and so is a quote above the
// listed maximum. Avalanche C-Chain mainnet (eip155:43114) is wired but closed: see docs/mainnet-readiness/MAINNET-SWITCH.md.

export const MARKET_REF_PREFIX = 'market:';
export const MARKET_NETWORK = 'eip155:43113'; // 新しい出品の既定（Avalanche Fuji）
// Testnets this slice may pay on. Anything else (every mainnet included) is refused.
export const TESTNET_NETWORKS = Object.freeze(['eip155:43113', 'eip155:84532']);
// Mainnet master switch for the UI. Flip to true only in the reviewed release that turns mainnet on (MAINNET-SWITCH.md step 9);
// the native side has its own switch (MAINNET_ENABLED in byok/market.rs) and the Hub only lists mainnet when its env flag is set.
export const MAINNET_ENABLED = true;
export const MAINNET_NETWORK = 'eip155:43114'; // Avalanche C-Chain, native USDC 0xb97e...a6e (USD Coin / 2 / 6 decimals)
export const NETWORK_LABEL = Object.freeze({ 'eip155:43113': 'Avalanche Fuji（テスト網）', 'eip155:84532': 'Base Sepolia（テスト網）', 'eip155:43114': 'Avalanche（本番）' });
export const REAL_USDC_WARNING = '本物の USDC が実際に支払われます（テスト用ではありません）。';
/** The networks a payment may use: the testnets, plus mainnet only when its switch is on. Defaults to the module switch. */
export const allowedNetworks = (mainnetEnabled = MAINNET_ENABLED) => (mainnetEnabled === true ? [...TESTNET_NETWORKS, MAINNET_NETWORK] : [...TESTNET_NETWORKS]);
export const FEE_BPS = 100; // 1% Hub fee, same as the marketplace (HUB_MARKETPLACE_FEE_BPS)
export const MAX_PRICE_ATOMIC = 100_000_000; // USDC hard cap per call (owner, 2026-11-29: USDC 100, JPYC 15,000, AVAX 10; never converted)

/** The assets a listing can be priced in. Ids and decimals are fixed; amounts are decimal strings, never JS numbers, because 1 JPYC is 10^18. */
export const ASSET_IDS = Object.freeze(['usdc', 'jpyc', 'avax', 'eurc']);
export const ASSETS = Object.freeze({
  usdc: Object.freeze({ symbol: 'USDC', decimals: 6, cap: 100_000_000n }),
  jpyc: Object.freeze({ symbol: 'JPYC', decimals: 18, cap: 15_000n * 10n ** 18n }),
  avax: Object.freeze({ symbol: 'AVAX', decimals: 18, cap: 10n * 10n ** 18n }),
  eurc: Object.freeze({ symbol: 'EURC', decimals: 6, cap: 100_000_000n }),
});
const ATOMIC = /^[1-9]\d{0,29}$/;

/** An atomic amount in its own unit with exact decimals (integers only, no float); trailing zeros trimmed. */
export function assetAmountText(atomic, id) {
  const asset = ASSETS[id];
  if (!asset) throw new Error('market_asset_unknown');
  const text = typeof atomic === 'bigint' ? atomic.toString() : String(atomic);
  if (!/^\d{1,30}$/.test(text)) throw new Error('market_amount_invalid');
  const unit = 10n ** BigInt(asset.decimals);
  const value = BigInt(text);
  const whole = value / unit;
  const frac = (value % unit).toString().padStart(asset.decimals, '0').replace(/0+$/, '');
  return frac ? `${whole}.${frac}` : String(whole);
}
export const assetPriceText = (atomic, id) => `${assetAmountText(atomic, id)} ${ASSETS[id].symbol}`;

/** The listing's per-asset prices: only known assets, once each, string amounts within the asset's cap and price <= max. */
function listedPrices(raw) {
  if (!Array.isArray(raw)) return [];
  const out = [];
  for (const p of raw.slice(0, 3)) {
    if (!p || typeof p !== 'object' || !ASSET_IDS.includes(p.asset) || out.some((o) => o.asset === p.asset)) continue;
    if (typeof p.priceAtomic !== 'string' || typeof p.maxPriceAtomic !== 'string' || !ATOMIC.test(p.priceAtomic) || !ATOMIC.test(p.maxPriceAtomic)) continue;
    const price = BigInt(p.priceAtomic); const max = BigInt(p.maxPriceAtomic);
    if (price > max || max > ASSETS[p.asset].cap) continue;
    out.push(Object.freeze({ asset: p.asset, priceAtomic: p.priceAtomic, maxPriceAtomic: p.maxPriceAtomic }));
  }
  return Object.freeze(out);
}

/** The USDC price used for ordering: a listing without a USDC price comes last, and no sort compares one asset with another. */
export const usdcUnitPrice = (l) => (l.maxPriceAtomic > 0 ? (l.priceAtomic ?? l.maxPriceAtomic) : Infinity);
export const DISCLOSURE_TEXT = 'プロンプトはこの提供者に届きます';
export const DATA_DISCLOSURE_TEXT = '送ったデータはこの提供者に届きます'; // AI 以外の窓口
export const DATA_HANDLING_LABEL = '提供者の申告';
export const DISCLOSURE_KEY = 'hub.desktop.ai.market.disclosed';
export const FILTERS = Object.freeze(['cheapest', 'fastest', 'no_retention', 'attested']);
// API market (2026-11-04): AI endpoints are one kind of listing. The AI picker shows kind "ai" only.
export const KINDS = Object.freeze(['ai', 'maps', 'translation', 'weather', 'search', 'conversion', 'compute', 'data', 'other']);
export const KIND_LABEL = Object.freeze({ ai: 'AI', maps: '地図', translation: '翻訳', weather: '天気', search: '検索', conversion: '変換', compute: '計算', data: 'データ', other: 'その他' });
export const FILTER_LABEL = Object.freeze({ cheapest: '安い順', fastest: '速い順（申告）', no_retention: '保存しない', attested: '証明つき' });
// Content from these places is private by definition, whatever the caller forgot to mark.
const PRIVATE_SOURCES = new Set(['personal_node', 'dm', 'mail', 'vault', 'wallet', 'gated', 'account', 'private']);

const ADDRESS = /^0x[0-9a-fA-F]{40}$/;
const MODEL = /^[A-Za-z0-9][A-Za-z0-9._:/@+-]{0,199}$/;

function httpsBase(value) {
  if (typeof value !== 'string' || !value || value.length > 512 || /[\s\u0000-\u001f\u007f]/u.test(value)) return null;
  let url;
  try { url = new URL(value); } catch { return null; }
  if (url.protocol !== 'https:' || !url.hostname || url.username || url.password || url.search || url.hash) return null;
  const host = url.hostname.replace(/^\[|\]$/g, '').toLowerCase();
  if (host === 'localhost' || host.endsWith('.localhost') || host.endsWith('.local') || host.endsWith('.internal') || host === '::1') return null;
  if (/^(0|10|127)\./.test(host) || /^192\.168\./.test(host) || /^169\.254\./.test(host) || /^172\.(1[6-9]|2\d|3[01])\./.test(host)) return null;
  return url.href.replace(/\/+$/, '');
}

/** One listing from the Hub API, or null. The shape has no key field; unknown fields are dropped. */
export function normalizeListing(raw, { mainnetEnabled = MAINNET_ENABLED } = {}) {
  if (!raw || typeof raw !== 'object' || (raw.type !== 'ai.endpoint' && raw.type !== 'api.endpoint')) return null;
  // ai.endpoint is the wire type for kind ai (and for rows from before the API market, which carry no kind).
  const kind = raw.kind === undefined && raw.type === 'ai.endpoint' ? 'ai' : raw.kind;
  if (!KINDS.includes(kind) || (kind === 'ai') !== (raw.type === 'ai.endpoint')) return null;
  const baseUrl = httpsBase(raw.baseUrl);
  const models = Array.isArray(raw.modelIds) ? raw.modelIds.filter((m) => typeof m === 'string' && MODEL.test(m)) : [];
  const prices = listedPrices(raw.prices);
  // The legacy field is the USDC maximum. A listing priced only in other assets carries 0 there and lists its prices.
  const price = prices.length > 0 && !(Number.isSafeInteger(raw.maxPriceAtomic) && raw.maxPriceAtomic >= 1) ? 0 : raw.maxPriceAtomic;
  const dh = raw.dataHandling;
  if (typeof raw.id !== 'string' || !/^[0-9a-f-]{36}$/.test(raw.id) || !baseUrl) return null;
  // Models belong to kind ai only: an AI listing needs one, any other kind must not carry one.
  if (kind === 'ai' ? !models.length : (Array.isArray(raw.modelIds) && raw.modelIds.length > 0)) return null;
  if (!Number.isSafeInteger(price) || price > MAX_PRICE_ATOMIC || (price < 1 && prices.length === 0)) return null;
  if (!allowedNetworks(mainnetEnabled).includes(raw.network) || typeof raw.sellerAddress !== 'string' || !ADDRESS.test(raw.sellerAddress)) return null;
  // The payee is the seller's splitter (1% Hub fee / rest to the seller, on-chain). It must differ from the seller.
  if (typeof raw.payeeAddress !== 'string' || !ADDRESS.test(raw.payeeAddress) || raw.payeeAddress.toLowerCase() === raw.sellerAddress.toLowerCase()) return null;
  if (!dh || typeof dh.retention !== 'boolean' || typeof dh.training !== 'boolean' || typeof dh.processingRegion !== 'string') return null;
  const providerName = typeof raw.providerName === 'string' ? raw.providerName.slice(0, 80) : '';
  if (!providerName) return null;
  return Object.freeze({
    id: raw.id, kind, providerName, baseUrl, modelIds: Object.freeze(models.slice(0, 20)), network: raw.network,
    maxPriceAtomic: price,
    // Display fields for the API market view. A per-call price above the maximum (or missing, on old rows) shows as the maximum.
    priceAtomic: Number.isSafeInteger(raw.priceAtomic) && raw.priceAtomic >= 1 && raw.priceAtomic <= price ? raw.priceAtomic : price,
    prices,
    purpose: typeof raw.purpose === 'string' ? raw.purpose.replace(/\s+/g, ' ').trim().slice(0, 300) : '',
    openapiUrl: typeof raw.openapiUrl === 'string' && /^https:\/\/[^\s]{1,1016}$/u.test(raw.openapiUrl) ? raw.openapiUrl : null,
    createdAt: typeof raw.createdAt === 'string' && !Number.isNaN(Date.parse(raw.createdAt)) ? raw.createdAt : null,
    declaredLatencyMs: Number.isSafeInteger(raw.declaredLatencyMs) && raw.declaredLatencyMs > 0 ? raw.declaredLatencyMs : null,
    dataHandling: Object.freeze({ retention: dh.retention, training: dh.training, processingRegion: dh.processingRegion.slice(0, 40) }),
    // Attestation is not verified anywhere yet, so a listing's own flag is never trusted here.
    attested: false,
    sellerAddress: raw.sellerAddress.toLowerCase(),
    payeeAddress: raw.payeeAddress.toLowerCase(),
    tools: raw.tools === true || raw.supportsTools === true || raw.toolCalls === true, // the harness needs tool calls (market_model_no_tools)
    x402Verified: raw.x402Verified === true, // Hub が出品時に 402 の応答を確かめた印（表示と絞り込みだけに使う）
    prepaid: listedPrepaid(raw.prepaid),
    monthly: listedMonthly(raw.monthly),
  });
}

// 前払い（支払いの口）と月額。形が違えば無いものとして扱う（使える道を増やさない）。
function listedPrepaid(p) {
  if (!p || typeof p !== 'object' || !Number.isSafeInteger(p.pricePerCallAtomic) || p.pricePerCallAtomic < 1 || p.pricePerCallAtomic > MAX_PRICE_ATOMIC) return null;
  if (typeof p.channelContract !== 'string' || !ADDRESS.test(p.channelContract)) return null;
  return Object.freeze({ pricePerCallAtomic: p.pricePerCallAtomic, channelContract: p.channelContract.toLowerCase() });
}
function listedMonthly(m) {
  if (!m || typeof m !== 'object' || !Number.isSafeInteger(m.priceAtomic) || m.priceAtomic < 1 || m.priceAtomic > 100_000_000) return null;
  const quota = m.quota === null || m.quota === undefined ? null : (Number.isSafeInteger(m.quota) && m.quota > 0 ? m.quota : undefined);
  if (quota === undefined) return null;
  return Object.freeze({ priceAtomic: m.priceAtomic, quota, periodDays: 30 });
}

export function normalizeListings(body, options) {
  const list = Array.isArray(body?.listings) ? body.listings : [];
  return list.map((item) => normalizeListing(item, options)).filter(Boolean);
}

export const marketRef = (listing, model) => `${MARKET_REF_PREFIX}${listing.id}/${model}`;
export function parseMarketRef(ref) {
  const match = typeof ref === 'string' ? /^market:([0-9a-f-]{36})\/(.+)$/u.exec(ref) : null;
  return match && MODEL.test(match[2]) ? { id: match[1], model: match[2] } : null;
}

/** Filters (all that are given must hold) and one sort. cheapest sorts by max price; fastest by declared latency, undeclared last. */
export function selectListings(listings, { filters = [], sort = null, kind = null } = {}) {
  const active = new Set(filters.filter((f) => FILTERS.includes(f)));
  let out = listings.filter((l) => (kind === null || l.kind === kind) && (!active.has('no_retention') || l.dataHandling.retention === false) && (!active.has('attested') || l.attested === true));
  const key = sort ?? (active.has('cheapest') ? 'cheapest' : active.has('fastest') ? 'fastest' : null);
  if (key === 'cheapest') out = [...out].sort((a, b) => cheaperUsdc(a, b) || a.id.localeCompare(b.id));
  if (key === 'fastest') out = [...out].sort((a, b) => (a.declaredLatencyMs ?? Infinity) - (b.declaredLatencyMs ?? Infinity) || a.id.localeCompare(b.id));
  return out;
}

// USDC maxima only; a listing without a USDC price comes last. No ordering ever compares one asset with another.
function cheaperUsdc(a, b) {
  const [x, y] = [a.maxPriceAtomic > 0 ? a.maxPriceAtomic : Infinity, b.maxPriceAtomic > 0 ? b.maxPriceAtomic : Infinity];
  return x === y ? 0 : x < y ? -1 : 1;
}

/** Picker rows next to the BYOK and local models: one per listed model. */
export function pickerRows(listings, options) {
  // Only AI listings can be a model: other kinds never reach the picker.
  return selectListings(listings, { ...options, kind: 'ai' }).filter((l) => options?.toolsOnly !== true || l.tools === true).flatMap((l) => l.modelIds.map((model) => ({
    ref: marketRef(l, model), listing: l, label: model, group: `市場 · ${l.providerName}`,
    detail: [formatPrice(l.maxPriceAtomic, l.network), l.declaredLatencyMs ? `${l.declaredLatencyMs}ms（申告）` : null,
      `${DATA_HANDLING_LABEL}: ${l.dataHandling.retention ? '保存あり' : '保存なし'}`, l.attested ? '証明つき' : null].filter(Boolean).join(' · '),
  })));
}

export function formatPrice(atomic, network) {
  const text = (atomic / 1e6).toFixed(6).replace(/0+$/, '').replace(/\.$/, '.0');
  return `上限 ${text} USDC（${network === MAINNET_NETWORK ? '本物のUSDC' : 'テスト用'}）`;
}

/* ---- disclosure: shown before first use of each endpoint ---- */
function readSeen(storage) {
  try { const v = JSON.parse(storage?.getItem(DISCLOSURE_KEY) ?? '[]'); return Array.isArray(v) ? v.filter((x) => typeof x === 'string') : []; } catch { return []; }
}
export const needsDisclosure = (storage, listingId) => !readSeen(storage).includes(listingId);
export function acknowledgeDisclosure(storage, listingId) {
  const seen = readSeen(storage);
  if (!seen.includes(listingId)) seen.push(listingId);
  try { storage?.setItem(DISCLOSURE_KEY, JSON.stringify(seen.slice(-200))); return true; } catch { return false; }
}
/** Resolves true only when the user agreed. Without a prior acknowledgement, `ask` must be answered first. */
export async function ensureDisclosure(storage, listing, ask) {
  if (!needsDisclosure(storage, listing.id)) return true;
  if ((await ask({ message: listing.kind && listing.kind !== 'ai' ? DATA_DISCLOSURE_TEXT : DISCLOSURE_TEXT, providerName: listing.providerName, baseUrl: listing.baseUrl })) !== true) return false;
  acknowledgeDisclosure(storage, listing.id);
  return true;
}

/* ---- private data ---- */
export const isPrivateContent = (content) => content?.private === true || PRIVATE_SOURCES.has(content?.source);
// Attestation verification does not exist in this slice, so this is false for every listing.
export const attestationVerified = () => false;
/** Private content goes to a market endpoint only when attestation was verified. In this slice: never. */
export function marketAllowsContent(listing, content) {
  if (!isPrivateContent(content)) return { ok: true };
  return listing?.attested === true && attestationVerified(listing) ? { ok: true } : { ok: false, code: 'market_private_blocked' };
}

/* ---- x402 quote policy (testnet only) ---- */
export function splitAmount(amountAtomic) {
  if (!Number.isSafeInteger(amountAtomic) || amountAtomic < 0) throw new Error('market_amount_invalid');
  const fee = Math.floor(amountAtomic * FEE_BPS / 10_000);
  return { feeAtomic: fee, sellerAtomic: amountAtomic - fee };
}

const fail = (code) => ({ ok: false, code });

/**
 * Judges the endpoint's 402 quote against the listing. Pure: it signs and sends nothing.
 * Refuses a non-testnet network, an amount over the listed maximum, a payee other than the listed
 * seller, an unknown scheme, and anything it cannot read. On success it returns what the wallet
 * confirmation must show (maximum charge, payee, split).
 * The payee is the seller's AiEndpointSplitterV1: x402 `exact` pays that one address and the contract splits 1% / 99% on-chain.
 * Testnet only; mainnet needs an external audit and a separate owner instruction.
 */
export function evaluateQuote(quote, listing, { mainnetEnabled = MAINNET_ENABLED } = {}) {
  const allowed = allowedNetworks(mainnetEnabled);
  const accepts = Array.isArray(quote?.accepts) ? quote.accepts : [];
  const offer = accepts.find((a) => a && typeof a === 'object' && a.scheme === 'exact' && allowed.includes(a.network)) ?? null;
  if (!offer) {
    if (accepts.some((a) => a && typeof a.network === 'string' && a.network.startsWith('eip155:') && !allowed.includes(a.network))) return fail('market_network_not_testnet');
    return fail('market_quote_unsupported');
  }
  if (offer.network !== listing.network) return fail('market_network_mismatch');
  if (typeof offer.amount !== 'string' || !/^\d{1,18}$/.test(offer.amount)) return fail('market_quote_invalid');
  const amount = Number(offer.amount);
  if (!Number.isSafeInteger(amount) || amount < 1) return fail('market_quote_invalid');
  if (amount > listing.maxPriceAtomic) return fail('market_over_listed_max');
  if (typeof offer.payTo !== 'string' || offer.payTo.toLowerCase() !== listing.payeeAddress) return fail('market_payee_mismatch');
  if (typeof offer.asset !== 'string' || !ADDRESS.test(offer.asset)) return fail('market_quote_invalid');
  return {
    ok: true,
    confirmation: {
      network: offer.network, asset: offer.asset.toLowerCase(), maxChargeAtomic: amount, payee: listing.payeeAddress, seller: listing.sellerAddress, providerName: listing.providerName, ...splitAmount(amount),
      // Mainnet moves real money: the wallet confirmation must say so in plain words.
      realMoney: offer.network === MAINNET_NETWORK, warning: offer.network === MAINNET_NETWORK ? REAL_USDC_WARNING : null,
    },
  };
}

/**
 * Evaluate, then require the user's explicit confirmation in the wallet UI. `confirm` shows the
 * confirmation object and must resolve exactly `true`. Returns the confirmed plan; signing is not done here.
 */
export async function prepareMarketPayment(quote, listing, confirm) {
  const verdict = evaluateQuote(quote, listing);
  if (!verdict.ok) return verdict;
  if ((await confirm(verdict.confirmation)) !== true) return fail('market_user_rejected');
  return { ok: true, confirmation: verdict.confirmation };
}

export const MARKET_ERRORS = Object.freeze({
  market_private_blocked: '秘密の内容は市場の窓口へ送れません。',
  market_network_not_testnet: 'テスト用ネットワーク以外では支払えません。',
  market_mainnet_disabled: '本番ネットワーク（本物の USDC）の支払いはまだ有効になっていません。',
  market_over_listed_max: '請求額が出品の上限を超えているため、支払いませんでした。',
  market_payee_mismatch: '支払い先が出品と一致しないため、支払いませんでした。',
  market_quote_invalid: '請求の内容を確認できなかったため、支払いませんでした。',
  market_quote_unsupported: '対応していない支払い方式です。',
  market_payment_rejected: '提供者が支払いを受け付けませんでした。',
  market_payment_unresolved: '支払いの結果がまだ分かりません。もう一度押しても、二重には払いません。',
  market_payment_done_no_reply: '支払いは済みましたが、返事は受け取れませんでした。',
  market_payment_taken: '前の支払いは済んでいますが、返事がありません。',
  market_not_charged: '窓口が答えられませんでした。代金はかかっていません。',
  market_paid_no_text: '支払いは済みましたが、返事に文章がありませんでした。',
  market_prepaid_unserved: '返事を受け取れませんでした。前払いの残りが減ることがあります。',
  market_channel_resting: '返事のない呼び出しが続いたため、前払いを休んでいます。10分ほど待ってください。',
  market_channel_not_confirmed: '入金をまだ確かめられません。少ししてから見直してください。',
  market_wallet_changed: 'ウォレットが変わったため、支払いませんでした。',
  market_store_unavailable: 'この端末の支払いの記録を読めないため、支払いませんでした。',
  market_over_requested_max: '請求額が指定の上限を超えているため、支払いませんでした。',
  market_token_not_allowed: 'この通貨では前払いできません。',
  market_chain_bad_response: '鎖の答えを読めませんでした。',
  market_channel_invalid: '前払いの記録が正しくありません。',
  market_voucher_refused: '前払いの署名を確かめられないため、止めました。',
  market_silent_signing_unavailable: 'このウォレットでは前払いを使えません。',
  market_not_seller: '売り手のウォレットではありません。',
  market_nothing_to_collect: '受け取る額がありません。',
  market_collect_not_confirmed: '受け取りを確認できませんでした。',
  market_splitter_mismatch: '契約が一致しません。',
  market_channel_record_missing: 'この端末に前払いの記録がないため使えません。締めて引き出せます。',
  market_listing_invalid: '出品の内容が正しくありません。',
  market_endpoint_not_allowed: 'この窓口には接続できません（https のみ）。',
  market_factory_unset: 'このネットワークの支払い先の契約がまだ置かれていません。',
  market_seller_mismatch: '請求の提供元が出品と一致しないため、支払いませんでした。',
  market_asset_mismatch: '請求の通貨が出品と一致しないため、支払いませんでした。',
  market_redirect_refused: '窓口が別の場所へ転送しようとしたため、止めました。',
  market_request_invalid: '呼び方（パス・クエリ・JSON）が正しくありません。',
  market_channel_unavailable: 'このネットワークでは前払いを使えません。',
  market_channel_closing: '前払いは締めの途中です。',
  market_channel_none: 'この提供元への前払いはありません。',
  market_close_not_requested: '先に締めを申し出てください。',
  market_challenge_running: 'まだ引き出せません。締めの猶予（24時間）が終わるまで待ってください。',
  market_deposit_cap_exceeded: '前払いの上限を超えます。',
  market_insufficient_balance: '選んだ通貨の残高が足りません。',
  market_payment_asset_unknown: '提供者が、この通貨での支払いを知らないと答えました。支払いは受け付けられていません。',
  market_payment_plan_unknown: '提供者が、この月額プランを受け付けませんでした（月額は USDC だけです）。',
  market_splitter_not_deployed: '売り手のスプリッターがまだ作られていないため、AVAX では支払いませんでした。何も送っていません。',
  market_asset_not_listed: '請求の通貨がこの出品に載っていないため、支払いませんでした。',
  market_asset_not_offered: '選んだ通貨を、この窓口は請求していません。',
  market_over_hard_cap: '請求額が1回の上限を超えているため、支払いませんでした。',
  market_channel_mismatch: '前払いの口が出品と一致しないため、止めました。',
  market_monthly_unavailable: 'この窓口は月額を出していません。',
  market_monthly_already_active: '月額はまだ有効です。',
  market_subscription_missing: '支払いは済みましたが、利用券を受け取れませんでした。',
  market_subscription_invalid: '利用券を確かめられませんでした。',
  market_tx_pending: '送信が鎖に載るのを待っています。少しして見直してください。',
  market_tx_reverted: '鎖の上で取り消されました。お金は動いていません。',
  wallet_chain_switch_required: 'ウォレットのネットワークを、この出品のネットワークに切り替えてください（設定 › ウォレット）。',
  market_subscription_too_short: '残りの期間が1日に満たない利用券は受け付けません。',
  market_gate_binding_invalid: '売り手の窓口の紐づけ（gateBinding）が正しくないため、支払いませんでした。',
  market_prepaid_not_offered: 'この出品には前払いの1回あたりの価格がないため、前払いは使えません。',
  market_channel_other_listing: 'この前払いは別の出品のために開かれています。同じ出品から足してください。',
  market_gas_insufficient: 'ガス代にあてる AVAX が足りないため、送金しませんでした。ウォレットに AVAX を入れてからもう一度お試しください。',
  market_payment_reverted: '送金が鎖の上で取り消されました。お金は動いていません。もう一度できます。',
  market_payment_expired_unserved: '支払いは済んでいますが、売り手が受け付けられる期間（24時間）を過ぎて返事が届きませんでした。自動では払い直しません。',
  market_payment_in_progress: 'この呼び出しの支払いはいま処理中です。終わるまでお待ちください。',
  market_direct_required: '本番ネットワークでは、自分のウォレットから直接送る方式（hub-direct）だけで払えます。この窓口はその方式を出していません。',
  market_direct_unavailable: 'このウォレットでは直接送金の方式を使えません。',
  market_direct_signature_invalid: '送金用の署名の形が正しくないため、止めました。',
  market_direct_signature_refused: '送金用の署名の内容が出品と一致しないため、署名しませんでした。',
  market_over_approved_price: '請求額が、前払いを開いたときに承認した1回あたりの額を超えているため、署名しませんでした。',
  wallet_fee_unavailable: '手数料（ガス代）を調べられなかったため、送金しませんでした。',
  wallet_chain_mismatch: '接続先のネットワークが違うため、止めました。',
  rpc_unreachable: 'チェーンへ接続できませんでした。',
  rpc_unavailable: 'チェーンへの接続が切れています。',
  rpc_bad_response: 'チェーンの答えを読めませんでした。',
  rpc_error: 'チェーンがエラーを返しました。',
  wallet_user_rejected: '支払いをやめました。',
});
// 切り替えの案内は出品の網で変える：本番は Avalanche、テスト網は Fuji（開発者設定でテスト網）。
const switchText = (text) => {
  const chain = /wallet_chain_switch_required:(\d{1,15})/.exec(text)?.[1];
  if (chain === '43114') return 'ウォレットのネットワークを Avalanche（本番）に切り替えてください（設定 › ウォレット）。';
  if (chain === '43113') return 'ウォレットのネットワークを Avalanche Fuji に切り替えてください（設定 › ウォレット、開発者設定でテスト網）。';
  return null;
};
export const marketErrorText = (error) => {
  const text = String(error?.message ?? error ?? '');
  const switching = switchText(text);
  if (switching) return switching;
  const code = Object.keys(MARKET_ERRORS).find((key) => text.includes(key));
  return code ? MARKET_ERRORS[code] : '市場の窓口から答えを得られませんでした。';
};
// 期限の切れた支払いが済んでいて返事がない。新しく払うかは本人が決める。
export const isPaymentTaken = (error) => String(error?.message ?? error ?? '').includes('market_payment_taken');
/** The listing fields the native call needs. No key, no prompt. */
export const nativeListing = (l) => ({ id: l.id, prepaid: l.prepaid ?? null, monthly: l.monthly ?? null, providerName: l.providerName, baseUrl: l.baseUrl, network: l.network, maxPriceAtomic: l.maxPriceAtomic, prices: l.prices ?? [], payeeAddress: l.payeeAddress, sellerAddress: l.sellerAddress });

/* ---- picker wiring ---- */
/** State for the picker: current listings, active filters, and the disclosure gate. getListings() returns normalized listings. */
export function createMarketController({ storage, getListings, ask, toolsOnly = () => false }) {
  let active = [];
  let kind = null;
  return {
    kindLabels: KIND_LABEL,
    kind: () => kind,
    setKind(next) { kind = next === null || KINDS.includes(next) ? next : kind; },
    /** The market list: every kind (or the chosen one), each with its kind label. The AI picker uses rows() and stays on kind ai. */
    listings: () => selectListings(getListings(), { filters: active, kind }).map((l) => ({ listing: l, kindLabel: KIND_LABEL[l.kind] })),
    filterLabels: FILTER_LABEL,
    filters: () => [...active],
    toggle(key) { if (FILTERS.includes(key)) active = active.includes(key) ? active.filter((k) => k !== key) : [...active, key]; },
    rows(query = "") {
      const q = String(query).trim().toLowerCase();
      return pickerRows(getListings(), { filters: active, toolsOnly: toolsOnly() }).filter((r) => !q || r.ref.toLowerCase().includes(q) || r.group.toLowerCase().includes(q));
    },
    confirmUse: (listing) => ensureDisclosure(storage, listing, ask),
  };
}

/** A small modal: the disclosure text, the provider and its host, and two buttons. Resolves true only on agree. */
export function showDisclosure(document, { message, providerName, baseUrl }) {
  return new Promise((resolve) => {
    const make = (tag, className, text) => { const n = document.createElement(tag); if (className) n.className = className; if (text !== undefined) n.textContent = text; return n; };
    const overlay = make("div", "ai-market-disclosure"); overlay.setAttribute("role", "dialog"); overlay.setAttribute("aria-modal", "true"); overlay.setAttribute("aria-label", "市場の窓口");
    let host = ""; try { host = new URL(baseUrl).host; } catch { host = ""; }
    const done = (value) => { overlay.remove(); resolve(value); };
    const agree = make("button", "", "了解して使う"), cancel = make("button", "", "やめる");
    agree.type = cancel.type = "button"; agree.onclick = () => done(true); cancel.onclick = () => done(false);
    overlay.append(make("p", "ai-market-disclosure__message", message), make("p", "meta", providerName + "（" + host + "）は他社の窓口です。内容と支払いは、この端末から直接その提供者へ送られます。"), agree, cancel);
    document.body.append(overlay); agree.focus();
  });
}
