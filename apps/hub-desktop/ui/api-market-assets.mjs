// API market: which asset (USDC, JPYC, AVAX) a call pays in. The user's own fixed order and an optional choice per listing.
// The choice is never made by comparing prices: there is no conversion, no "cheapest asset" and no comparison across assets.
// Amounts stay decimal strings in each asset's own atomic units (1 JPYC is 10^18, beyond JS safe integers).
import { ASSET_IDS, ASSETS } from './ai-market.mjs';

const KEY = 'amv.assets.v1';
export const DEFAULT_ASSET_ORDER = Object.freeze([...ASSET_IDS]);

/** An order of the known asset ids. A list from before an asset existed gets the new one at the end; a list with anything
 *  unknown or repeated becomes the default order. */
export function sanitizeOrder(value) {
  if (!Array.isArray(value) || new Set(value).size !== value.length || !value.every((id) => ASSET_IDS.includes(id))) return [...DEFAULT_ASSET_ORDER];
  return [...value, ...ASSET_IDS.filter((id) => !value.includes(id))];
}

export function loadAssetPrefs(storage) {
  try {
    const raw = JSON.parse(storage?.getItem(KEY) ?? 'null');
    const chosen = {};
    for (const [id, asset] of Object.entries(raw?.chosen && typeof raw.chosen === 'object' ? raw.chosen : {})) if (ASSET_IDS.includes(asset) && /^[0-9a-f-]{36}$/.test(id)) chosen[id] = asset;
    return { order: sanitizeOrder(raw?.order), chosen };
  } catch { return { order: [...DEFAULT_ASSET_ORDER], chosen: {} }; }
}

export function saveAssetPrefs(storage, prefs) {
  try { storage?.setItem(KEY, JSON.stringify({ order: sanitizeOrder(prefs.order), chosen: prefs.chosen })); } catch { /* the prefs just are not remembered */ }
}

/** Moves `id` one place up (-1) or down (+1). */
export function moveAsset(order, id, direction) {
  const next = sanitizeOrder(order);
  const at = next.indexOf(id);
  const to = at + direction;
  if (at < 0 || to < 0 || to >= next.length) return next;
  [next[at], next[to]] = [next[to], next[at]];
  return next;
}

/** The assets a listing lists, in the user's order (the legacy USDC field counts as a USDC price). Never sorted by price. */
export function listedAssets(listing, order = DEFAULT_ASSET_ORDER) {
  const have = new Set((listing.prices ?? []).map((p) => p.asset));
  if (!have.size && listing.maxPriceAtomic > 0) have.add('usdc');
  return sanitizeOrder(order).filter((id) => have.has(id));
}

/** The listing's maximum per call in `asset` as a decimal string, or null when the asset is not listed. */
export function listedMax(listing, asset) {
  const own = (listing.prices ?? []).find((p) => p.asset === asset);
  if (own) return own.maxPriceAtomic;
  return !(listing.prices ?? []).length && asset === 'usdc' && listing.maxPriceAtomic > 0 ? String(listing.maxPriceAtomic) : null;
}

/**
 * The asset arguments of one native call. `maxAtomic` is the USDC maximum (Rust requires it; "1" when USDC is not listed, in
 * which case no USDC entry can be paid anyway), the others go in `maxAtomicByAsset`. Each maximum is the listing's own, in its own unit.
 */
export function callAssetArgs(listing, prefs) {
  const out = { maxAtomic: listedMax(listing, 'usdc') ?? '1', assetOrder: sanitizeOrder(prefs?.order) };
  const by = {};
  for (const id of ASSET_IDS) if (id !== 'usdc') { const max = listedMax(listing, id); if (max) by[id] = max; }
  if (Object.keys(by).length) out.maxAtomicByAsset = by;
  const chosen = prefs?.chosen?.[listing.id];
  if (chosen && listedMax(listing, chosen)) out.asset = chosen;
  return out;
}

export const assetSymbol = (id) => ASSETS[id]?.symbol ?? '';

/** The listing's prices as entries `{asset, priceAtomic, maxPriceAtomic}` (strings), the legacy USDC field included. */
export function listedPriceEntries(listing) {
  if ((listing.prices ?? []).length) return [...listing.prices];
  if (listing.maxPriceAtomic > 0) return [{ asset: 'usdc', priceAtomic: String(listing.priceAtomic ?? listing.maxPriceAtomic), maxPriceAtomic: String(listing.maxPriceAtomic) }];
  return [];
}
