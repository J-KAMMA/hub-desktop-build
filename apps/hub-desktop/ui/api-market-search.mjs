// APIの窓口の一覧の探し方（docs/api-market-fuji/DISCOVERY.md）：絞り込み・並べ替え・件数を1つの純粋な関数にまとめる。
// DOM も通信も持たない。listing は ai-market.mjs の normalizeListing の形（x402Verified が無ければ false 扱い）。
import { KIND_LABEL } from './ai-market.mjs';

export const SORTS = Object.freeze(['recommended', 'newest', 'price', 'speed']);
export const SORT_LABEL = Object.freeze({ recommended: 'おすすめ', newest: '新しい順', price: '安い順', speed: '速い順' });
/** 1 回あたりの上限の段（USDC）。チップを押すたびに次の段へ回り、最後は解除。 */
export const PRICE_STEPS = Object.freeze([0.01, 0.1, 1]);
export const MAINNET = 'eip155:43114';

export const DEFAULT_FIND = Object.freeze({
  kind: null, q: '', sort: 'recommended', monthly: false, prepaid: false, verified: false,
  noRetention: false, noTraining: false, attested: false, maxPrice: null, network: null,
});

/** NFKC（全角・半角をそろえる）＋小文字。 */
export const norm = (s) => String(s ?? '').normalize('NFKC').toLowerCase();
export const queryWords = (q) => norm(q).split(/\s+/u).filter(Boolean).slice(0, 8);
const time = (l) => (l.createdAt ? Date.parse(l.createdAt) || 0 : 0);
// USDC only: no ordering or filter compares one asset's price with another's. A listing without a USDC price counts as Infinity (last).
const unitPrice = (l) => (l.maxPriceAtomic > 0 ? (l.priceAtomic ?? l.maxPriceAtomic) : Infinity);
const byPrice = (a, b) => { const [x, y] = [unitPrice(a), unitPrice(b)]; return x === y ? 0 : x < y ? -1 : 1; };
export const isVerified = (l) => l.x402Verified === true;
export const isMainnet = (l) => l.network === MAINNET;

const haystack = (l) => norm([l.providerName, l.purpose ?? '', KIND_LABEL[l.kind] ?? '', ...(l.modelIds ?? [])].join(' '));

/** Every condition except the kind. Pure. */
function passes(l, f, words) {
  if (f.monthly && !l.monthly) return false;
  if (f.prepaid && !l.prepaid) return false;
  if (f.verified && !isVerified(l)) return false;
  if (f.noRetention && l.dataHandling?.retention !== false) return false;
  if (f.noTraining && l.dataHandling?.training !== false) return false;
  if (f.attested && l.attested !== true) return false;
  if (f.maxPrice != null && !(unitPrice(l) <= Math.round(f.maxPrice * 1e6))) return false;
  if (f.network != null && l.network !== f.network) return false;
  if (words.length) { const h = haystack(l); if (!words.every((w) => h.includes(w))) return false; }
  return true;
}

const flag = (b) => (b ? 1 : 0);
const byRecommended = (a, b) => flag(isVerified(b)) - flag(isVerified(a))
  || flag(b.monthly || b.prepaid) - flag(a.monthly || a.prepaid)
  || flag(b.declaredLatencyMs != null) - flag(a.declaredLatencyMs != null)
  || time(b) - time(a);
const SORT_BY = {
  recommended: byRecommended,
  newest: (a, b) => time(b) - time(a),
  price: (a, b) => byPrice(a, b) || (a.maxPriceAtomic > 0 && b.maxPriceAtomic > 0 ? a.maxPriceAtomic - b.maxPriceAtomic : 0),
  speed: (a, b) => (a.declaredLatencyMs ?? Infinity) - (b.declaredLatencyMs ?? Infinity),
};

/**
 * Filter + rank + counts. `counts.byKind` counts what the search and the chips leave, ignoring the kind itself
 * (so the kind row shows what each tap would give). `networks` lists the networks that have listings.
 */
export function searchListings(listings, find = {}) {
  const f = { ...DEFAULT_FIND, ...find };
  const words = queryWords(f.q);
  const base = listings.filter((l) => passes(l, f, words));
  const byKind = {};
  for (const l of base) byKind[l.kind] = (byKind[l.kind] ?? 0) + 1;
  const rows = (f.kind === null ? base : base.filter((l) => l.kind === f.kind));
  const cmp = SORT_BY[SORTS.includes(f.sort) ? f.sort : 'recommended'];
  rows.sort((a, b) => cmp(a, b) || a.id.localeCompare(b.id));
  return { rows: [...rows], counts: { all: base.length, byKind }, networks: [...new Set(listings.map((l) => l.network))].sort() };
}

/** Rows only (the old list's shape). The legacy option names still work. */
export const filterApiListings = (listings, find = {}) => searchListings(listings, find).rows;

/** How many of the chip filters are on (the kind and the search words do not count). */
export const activeFilterCount = (f) => ['monthly', 'prepaid', 'verified', 'noRetention', 'noTraining', 'attested'].filter((k) => f[k]).length
  + flag(f.maxPrice != null) + flag(f.network != null);

/** The next price step: 0.01 → 0.1 → 1 → off. */
export const nextPriceStep = (current) => { const i = PRICE_STEPS.indexOf(current); return i < 0 ? PRICE_STEPS[0] : (PRICE_STEPS[i + 1] ?? null); };

/** Saved values come from localStorage; keep only what is valid. */
export function sanitizeFind(raw, kinds) {
  const r = raw && typeof raw === 'object' ? raw : {};
  const out = { ...DEFAULT_FIND };
  if (kinds.includes(r.kind)) out.kind = r.kind;
  if (typeof r.q === 'string') out.q = r.q.slice(0, 80);
  if (SORTS.includes(r.sort)) out.sort = r.sort;
  for (const k of ['monthly', 'prepaid', 'verified', 'noRetention', 'noTraining', 'attested']) out[k] = r[k] === true;
  if (PRICE_STEPS.includes(r.maxPrice)) out.maxPrice = r.maxPrice;
  if (typeof r.network === 'string' && /^eip155:\d{1,10}$/.test(r.network)) out.network = r.network;
  return out;
}
