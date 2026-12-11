import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { ASSETS, MAX_PRICE_ATOMIC, assetAmountText, assetPriceText, marketErrorText, nativeListing, normalizeListing, selectListings } from './ai-market.mjs';
import { DEFAULT_ASSET_ORDER, callAssetArgs, listedAssets, listedMax, listedPriceEntries, loadAssetPrefs, moveAsset, sanitizeOrder, saveAssetPrefs } from './api-market-assets.mjs';
import { searchListings, DEFAULT_FIND } from './api-market-search.mjs';

const ID = '11111111-1111-4111-8111-111111111111';
const raw = (over = {}) => ({
  type: 'api.endpoint', kind: 'data', id: ID, providerName: 'P', baseUrl: 'https://api.example.com', network: 'eip155:43113',
  maxPriceAtomic: 2_500, priceAtomic: 2_500, sellerAddress: `0x${'1'.repeat(40)}`, payeeAddress: `0x${'2'.repeat(40)}`,
  dataHandling: { retention: false, training: false, processingRegion: 'jp' }, ...over,
});
const JPYC_MAX = '15000000000000000000000';

test('amounts are exact in their own unit: 6 and 18 decimals, caps, no float', () => {
  assert.equal(assetAmountText('500000000000000000', 'jpyc'), '0.5');
  assert.equal(assetAmountText('125000000000000', 'avax'), '0.000125');
  assert.equal(assetAmountText(JPYC_MAX, 'jpyc'), '15000');
  assert.equal(assetAmountText('1', 'jpyc'), '0.000000000000000001');
  assert.equal(assetAmountText(10_000, 'usdc'), '0.01');
  assert.equal(assetPriceText('20000000000000000000', 'jpyc'), '20 JPYC');
  assert.throws(() => assetAmountText('1.5', 'usdc'));
  assert.throws(() => assetAmountText('1', 'doge'));
  assert.deepEqual(Object.fromEntries(Object.entries(ASSETS).map(([k, v]) => [k, v.cap])), { usdc: 100_000_000n, jpyc: 15_000n * 10n ** 18n, avax: 10n * 10n ** 18n, eurc: 100_000_000n });
  assert.equal(assetPriceText('2500000', 'eurc'), '2.5 EURC');
  assert.equal(assetPriceText('100000001', 'eurc').length > 0, true);
  assert.equal(MAX_PRICE_ATOMIC, 100_000_000);
});

test('a listing carries per-asset prices as exact strings; bad ones are dropped, a JPYC-only listing is kept', () => {
  const l = normalizeListing(raw({ maxPriceAtomic: 0, prices: [
    { asset: 'jpyc', priceAtomic: '500000000000000000', maxPriceAtomic: JPYC_MAX },
    { asset: 'jpyc', priceAtomic: '1', maxPriceAtomic: '1' },                                   // duplicate
    { asset: 'avax', priceAtomic: '1e18', maxPriceAtomic: '1000000000000000000' },              // exponent notation
    { asset: 'doge', priceAtomic: '1', maxPriceAtomic: '1' },                                   // unknown asset
    { asset: 'avax', priceAtomic: 5, maxPriceAtomic: '10' },                                    // a number, not a string
    { asset: 'usdc', priceAtomic: '1', maxPriceAtomic: '100000001' },                           // over the USDC cap
  ] }));
  assert.ok(l);
  assert.deepEqual(l.prices.map((p) => p.asset), ['jpyc']);
  assert.equal(l.prices[0].maxPriceAtomic, JPYC_MAX, 'a value beyond JS safe integers survives exactly');
  // no priced asset at all: dropped
  assert.equal(normalizeListing(raw({ maxPriceAtomic: 0, prices: [] })), null);
  assert.equal(normalizeListing(raw({ maxPriceAtomic: 0, prices: [{ asset: 'jpyc', priceAtomic: '2', maxPriceAtomic: '1' }] })), null, 'price above max');
  // the native call gets the prices
  assert.deepEqual(nativeListing(l).prices, l.prices);
});

test('the call arguments carry each maximum in its own unit and never convert', () => {
  const l = normalizeListing(raw({ prices: [
    { asset: 'usdc', priceAtomic: '2500', maxPriceAtomic: '2500' },
    { asset: 'jpyc', priceAtomic: '500000000000000000', maxPriceAtomic: JPYC_MAX },
    { asset: 'avax', priceAtomic: '125000000000000', maxPriceAtomic: '1000000000000000000' },
  ] }));
  const args = callAssetArgs(l, { order: ['avax', 'jpyc', 'usdc'], chosen: { [ID]: 'jpyc' } });
  assert.equal(args.maxAtomic, '2500');
  assert.deepEqual(args.maxAtomicByAsset, { jpyc: JPYC_MAX, avax: '1000000000000000000' });
  assert.deepEqual(args.assetOrder, ['avax', 'jpyc', 'usdc', 'eurc']);
  assert.equal(args.asset, 'jpyc');
  // a choice of an asset the listing does not list is dropped; no choice means none is sent
  assert.equal(callAssetArgs(l, { order: DEFAULT_ASSET_ORDER, chosen: {} }).asset, undefined);
  const usdcOnly = normalizeListing(raw());
  assert.equal(callAssetArgs(usdcOnly, { order: DEFAULT_ASSET_ORDER, chosen: { [ID]: 'avax' } }).asset, undefined);
  assert.equal(callAssetArgs(usdcOnly, { order: DEFAULT_ASSET_ORDER, chosen: {} }).maxAtomicByAsset, undefined);
  // a listing without USDC sends "1" for the required USDC field (no USDC entry can be paid then)
  const jpycOnly = normalizeListing(raw({ maxPriceAtomic: 0, prices: [{ asset: 'jpyc', priceAtomic: '1', maxPriceAtomic: '2' }] }));
  assert.equal(callAssetArgs(jpycOnly, { order: DEFAULT_ASSET_ORDER, chosen: {} }).maxAtomic, '1');
  assert.equal(listedMax(jpycOnly, 'usdc'), null);
  assert.deepEqual(listedPriceEntries(usdcOnly), [{ asset: 'usdc', priceAtomic: '2500', maxPriceAtomic: '2500' }]);
});

test('the order is the user\'s: listed assets follow it, never the prices', () => {
  const l = normalizeListing(raw({ prices: [
    { asset: 'usdc', priceAtomic: '9000000', maxPriceAtomic: '9000000' },
    { asset: 'jpyc', priceAtomic: '1', maxPriceAtomic: '1' },
    { asset: 'avax', priceAtomic: '1', maxPriceAtomic: '1' },
  ] }));
  assert.deepEqual(listedAssets(l), ['usdc', 'jpyc', 'avax']);
  assert.deepEqual(listedAssets(l, ['avax', 'usdc', 'jpyc', 'eurc']), ['avax', 'usdc', 'jpyc']);
  assert.deepEqual(moveAsset(['usdc', 'jpyc', 'avax', 'eurc'], 'avax', -1), ['usdc', 'avax', 'jpyc', 'eurc']);
  assert.deepEqual(moveAsset(['usdc', 'jpyc', 'avax', 'eurc'], 'usdc', -1), ['usdc', 'jpyc', 'avax', 'eurc']);
  assert.deepEqual(sanitizeOrder(['usdc', 'usdc', 'avax']), DEFAULT_ASSET_ORDER);
  assert.deepEqual(sanitizeOrder(['x', 'y', 'z']), DEFAULT_ASSET_ORDER);
  // an order saved before EURC existed keeps its order and gets EURC last
  assert.deepEqual(sanitizeOrder(['avax', 'jpyc', 'usdc']), ['avax', 'jpyc', 'usdc', 'eurc']);
});

test('the settings are remembered and a damaged store falls back to the defaults', () => {
  const mem = new Map();
  const storage = { getItem: (k) => mem.get(k) ?? null, setItem: (k, v) => mem.set(k, v) };
  saveAssetPrefs(storage, { order: ['jpyc', 'avax', 'usdc', 'eurc'], chosen: { [ID]: 'avax' } });
  assert.deepEqual(loadAssetPrefs(storage), { order: ['jpyc', 'avax', 'usdc', 'eurc'], chosen: { [ID]: 'avax' } });
  mem.set('amv.assets.v1', '{broken');
  assert.deepEqual(loadAssetPrefs(storage), { order: [...DEFAULT_ASSET_ORDER], chosen: {} });
  assert.deepEqual(loadAssetPrefs(null), { order: [...DEFAULT_ASSET_ORDER], chosen: {} });
});

test('no sort or price filter compares one asset with another', () => {
  const usdc = (id, max) => normalizeListing(raw({ id, maxPriceAtomic: max, priceAtomic: max }));
  const a = usdc('11111111-1111-4111-8111-111111111111', 5_000_000);
  const b = usdc('22222222-2222-4222-8222-222222222222', 1_000);
  // a JPYC-only listing has no USDC price: it never lands "cheapest", it comes last
  const j = normalizeListing(raw({ id: '33333333-3333-4333-8333-333333333333', maxPriceAtomic: 0, prices: [{ asset: 'jpyc', priceAtomic: '1', maxPriceAtomic: '1' }] }));
  assert.deepEqual(selectListings([j, a, b], { sort: 'cheapest' }).map((l) => l.id), [b.id, a.id, j.id]);
  assert.deepEqual(searchListings([j, a, b], { ...DEFAULT_FIND, sort: "price" }).rows.map((l) => l.id), [b.id, a.id, j.id]);
  assert.deepEqual(searchListings([j, a, b], { ...DEFAULT_FIND, maxPrice: 1 }).rows.map((l) => l.id), [b.id]);
});

test('the new refusals have their own plain texts, and no UI text converts or compares assets', () => {
  for (const code of ['market_payment_asset_unknown', 'market_payment_plan_unknown', 'market_asset_not_listed', 'market_asset_not_offered', 'market_over_hard_cap', 'market_splitter_not_deployed']) {
    assert.notEqual(marketErrorText(code), '市場の窓口から答えを得られませんでした。', code);
  }
  for (const file of ['ai-market.mjs', 'api-market-assets.mjs', 'api-market-view.mjs', 'api-market-search.mjs']) {
    const source = readFileSync(new URL(file, import.meta.url), 'utf8');
    for (const banned of ['≈', 'USD換算', '円換算', 'exchangeRate', 'toUsd']) assert.ok(!source.includes(banned), `${banned} in ${file}`);
  }
});
