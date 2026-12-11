import { test } from 'node:test';
import assert from 'node:assert/strict';
import { activeFilterCount, filterApiListings, nextPriceStep, norm, sanitizeFind, searchListings } from './api-market-search.mjs';
import { KINDS } from './ai-market.mjs';

const L = (n, over = {}) => ({
  id: `id-${n}`, kind: 'ai', providerName: `Prov ${n}`, purpose: `用途${n}`, modelIds: [`m${n}`], network: 'eip155:43113',
  priceAtomic: 1000 * n, maxPriceAtomic: 10_000 * n, declaredLatencyMs: null, dataHandling: { retention: true, training: true, processingRegion: '日本' },
  attested: false, prepaid: null, monthly: null, createdAt: `2026-11-0${n}T00:00:00.000Z`, ...over,
});
const ids = (rows) => rows.map((l) => l.id.slice(3));

test('NFKC and case: full-width and half-width match, every whitespace-separated term must match', () => {
  assert.equal(norm('ＡＢＣ　ｘ'), 'abc x');
  const rows = [L(1, { providerName: 'DeepL', kind: 'translation', purpose: '日英翻訳', modelIds: [] }), L(2, { providerName: 'Wx', kind: 'weather', purpose: '天気', modelIds: [] }), L(3, { providerName: 'GPT', modelIds: ['gpt-4o'] })];
  assert.deepEqual(ids(searchListings(rows, { q: 'ＤＥＥＰＬ' }).rows), ['1']);
  assert.deepEqual(ids(searchListings(rows, { q: 'deepl 翻訳' }).rows), ['1'], 'provider + kind label (AND)');
  assert.deepEqual(ids(searchListings(rows, { q: 'deepl 天気' }).rows), []);
  assert.deepEqual(ids(searchListings(rows, { q: 'ＧＰＴ-4Ｏ' }).rows), ['3'], 'model ids');
  assert.deepEqual(ids(searchListings(rows, { q: '　天気　' }).rows), ['2'], 'purpose, ideographic spaces');
  assert.deepEqual(ids(searchListings(rows, { q: '翻訳' }).rows), ['1'], 'kind label');
});

test('chips: monthly, prepaid, verified (missing = false), data handling, price ceiling, network', () => {
  const rows = [
    L(1, { monthly: { priceAtomic: 5_000_000, quota: null }, x402Verified: true }),
    L(2, { prepaid: { pricePerCallAtomic: 2000 }, dataHandling: { retention: false, training: false, processingRegion: 'EU' } }),
    L(3, { network: 'eip155:43114', priceAtomic: null, maxPriceAtomic: 500_000 }),
  ];
  assert.deepEqual(ids(searchListings(rows, { monthly: true }).rows), ['1']);
  assert.deepEqual(ids(searchListings(rows, { prepaid: true }).rows), ['2']);
  assert.deepEqual(ids(searchListings(rows, { verified: true }).rows), ['1']);
  assert.deepEqual(ids(searchListings(rows, { noRetention: true }).rows), ['2']);
  assert.deepEqual(ids(searchListings(rows, { noTraining: true }).rows), ['2']);
  assert.deepEqual(ids(searchListings(rows, { maxPrice: 0.01, sort: 'price' }).rows), ['1', '2']);
  assert.deepEqual(ids(searchListings(rows, { maxPrice: 1, sort: 'price' }).rows), ['1', '2', '3'], 'no per-call price falls back to the maximum');
  assert.deepEqual(ids(searchListings(rows, { maxPrice: 0.1 }).rows).sort(), ['1', '2']);
  assert.deepEqual(ids(searchListings(rows, { network: 'eip155:43114' }).rows), ['3']);
  assert.deepEqual(searchListings(rows).networks, ['eip155:43113', 'eip155:43114']);
  assert.deepEqual(filterApiListings(rows, { attested: true }), []);
});

test('おすすめ: verified, then monthly/prepaid, then declared latency, then newest; other sorts', () => {
  const rows = [
    L(1), L(2, { declaredLatencyMs: 500 }), L(3, { prepaid: { pricePerCallAtomic: 1 } }), L(4, { x402Verified: true }), L(5, { declaredLatencyMs: 900, createdAt: '2026-11-09T00:00:00.000Z' }),
  ];
  assert.deepEqual(ids(searchListings(rows).rows), ['4', '3', '5', '2', '1']);
  assert.deepEqual(ids(searchListings(rows, { sort: 'newest' }).rows), ['5', '4', '3', '2', '1']);
  assert.deepEqual(ids(searchListings(rows, { sort: 'price' }).rows), ['1', '2', '3', '4', '5']);
  assert.deepEqual(ids(searchListings(rows, { sort: 'speed' }).rows), ['2', '5', '1', '3', '4']);
  assert.deepEqual(ids(searchListings(rows, { sort: 'bogus' }).rows), ['4', '3', '5', '2', '1'], 'unknown sort = おすすめ');
});

test('counts: per kind, ignoring the selected kind but honouring search and chips', () => {
  const rows = [L(1), L(2, { kind: 'translation' }), L(3, { kind: 'translation', x402Verified: true }), L(4, { kind: 'weather' })];
  const all = searchListings(rows);
  assert.deepEqual(all.counts, { all: 4, byKind: { ai: 1, translation: 2, weather: 1 } });
  const picked = searchListings(rows, { kind: 'weather' });
  assert.equal(picked.rows.length, 1);
  assert.deepEqual(picked.counts.byKind, { ai: 1, translation: 2, weather: 1 });
  assert.deepEqual(searchListings(rows, { verified: true }).counts, { all: 1, byKind: { translation: 1 } });
});

test('helpers: price step cycle, active chip count, saved values are sanitized', () => {
  assert.deepEqual([null, 0.01, 0.1, 1].map(nextPriceStep), [0.01, 0.1, 1, null]);
  assert.equal(activeFilterCount({ monthly: true, noTraining: true, maxPrice: 0.1, network: null, kind: 'ai', q: 'x' }), 3);
  assert.deepEqual(sanitizeFind({ kind: 'ai', q: 'x', sort: 'price', monthly: true, maxPrice: 0.1, network: 'eip155:43113' }, KINDS),
    { kind: 'ai', q: 'x', sort: 'price', monthly: true, prepaid: false, verified: false, noRetention: false, noTraining: false, attested: false, maxPrice: 0.1, network: 'eip155:43113' });
  assert.equal(sanitizeFind({ kind: 'zzz', sort: 'zzz', maxPrice: 7, network: '<x>', monthly: 'yes' }, KINDS).kind, null);
  assert.equal(sanitizeFind(null, KINDS).sort, 'recommended');
});
