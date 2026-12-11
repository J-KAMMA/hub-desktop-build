// マーケットを「すべてのHub」にする（2026-12-12、所有者決定）。ここは読みも保存も持たない：読む関数は呼び出し側（app.js）が渡す。
// ・他のHubの商品は信用しない。Rust が白名簿で作り直した形を、ここでもう一度白名簿で作り直す（画像・リンク・未知の項目は持たない）。
// ・並びは利用者が選んだ並べ替えで1本に合わせる（Hubごとの交代や、Hub間の人気の比較はしない）。
//   新着＝出品の時刻、価格＝同じ通貨の中だけ（換算しない）、人気＝各Hub自身の順位をそのHubの中の位置（0〜1）にして合わせる。
// ・合わせ方は k 本の並びの結合：各Hubの先頭の候補がすべて揃っているときだけ最小の1件を出す（揃っていなければそのHubの次の頁を読む）。
export const SOURCE_PAGE_MAX = 100; // Commerce の1頁の上限（Rust も同じ）
export const FETCH_BUDGET = 6; // 1回の合成で、絞り込みで空になった頁を読み進める回数の上限（Hubごと）
export const DEFAULT_CURRENCY = 'JPYC';

const FULFILLMENT = new Set(['seller_shipping', 'platform_3pl', 'pickup', 'digital']);
const TOKEN = /^[A-Za-z0-9_-]{1,128}$/;
const noControl = (text, max, allowNewline = false) => typeof text === 'string' && [...text].length <= max && ![...text].some(ch => { const code = ch.codePointAt(0); return (code < 32 && !(allowNewline && code === 10)) || (code >= 127 && code <= 159); });
const money = value => (Number.isSafeInteger(value) && value >= 0 && value <= 1e12 ? value : null);

/** 追加Hubの出どころ（https、または端末内の http。パスなし）。通らなければ ''。 */
export function cleanOrigin(value) {
  try {
    const url = new URL(String(value));
    const local = ['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname);
    if (!(url.protocol === 'https:' || (local && url.protocol === 'http:')) || url.username || url.password || url.pathname !== '/' || url.search || url.hash) return '';
    return url.origin;
  } catch { return ''; }
}

/** 他のHubの商品1件 → 札の元の形（白名簿）。通らなければ null。画像・リンクは持たない。 */
export function validateRemoteItem(origin, item) {
  const from = cleanOrigin(origin);
  if (!from || !item || typeof item !== 'object') return null;
  if (typeof item.id !== 'string' || !TOKEN.test(item.id)) return null;
  const title = typeof item.title === 'string' ? item.title.trim() : '';
  if (!title || !noControl(title, 240)) return null;
  if (!FULFILLMENT.has(item.fulfillmentType)) return null;
  const price = money(item.priceJpyc);
  if (price === null) return null;
  if (typeof item.createdAt !== 'string' || !item.createdAt || !noControl(item.createdAt, 40)) return null;
  const out = { id: item.id, title, fulfillmentType: item.fulfillmentType, priceJpyc: price, createdAt: item.createdAt, hubOrigin: from };
  const stock = money(item.stockQuantity); if (stock !== null) out.stockQuantity = stock;
  const shipping = money(item.shippingJpyc); if (shipping !== null) out.shippingJpyc = shipping;
  if (typeof item.description === 'string' && noControl(item.description, 2000, true)) out.description = item.description;
  const tax = item.taxIncluded;
  if (tax && typeof tax === 'object' && tax.status === 'determined' && money(tax.priceJpyc) !== null) {
    out.taxIncluded = { status: 'determined', priceJpyc: tax.priceJpyc };
    if (money(tax.shippingJpyc) !== null) out.taxIncluded.shippingJpyc = tax.shippingJpyc;
  }
  const name = typeof item.seller?.publicName === 'string' ? item.seller.publicName.trim() : '';
  if (name && noControl(name, 120)) out.seller = { publicName: name };
  return out;
}

/** 他のHubの商品の詳細ページ（そのHub自身のページ）。https か端末内の出どころだけ。 */
export function remoteProductHref(origin, id) {
  const from = cleanOrigin(origin);
  return from && TOKEN.test(String(id)) ? `${from}/market/products/${id}` : '';
}

// ---- 並べ方 ----
const timeOf = item => { const time = Date.parse(item.raw?.createdAt ?? ''); return Number.isFinite(time) ? time : Number.NEGATIVE_INFINITY; };
const identity = item => `${item.origin ?? ''}\n${item.id}`;
const byIdentity = (a, b) => (identity(a) < identity(b) ? -1 : identity(a) > identity(b) ? 1 : 0);
export const currencyOf = item => item.raw?.currency ?? DEFAULT_CURRENCY;

/** 並べ替えの比較関数。item は { id, origin, raw, pct }。負なら a が先。 */
export function comparator(sort, { displayCurrency = DEFAULT_CURRENCY } = {}) {
  const recency = (a, b) => (timeOf(b) - timeOf(a) || 0);
  if (sort === 'price_asc' || sort === 'price_desc') {
    const sign = sort === 'price_asc' ? 1 : -1;
    return (a, b) => {
      const ca = currencyOf(a), cb = currencyOf(b);
      if (ca !== cb) {
        if (ca === displayCurrency) return -1;
        if (cb === displayCurrency) return 1;
        return ca < cb ? -1 : 1; // 表示の通貨以外はコード順に束ねる（換算しない）
      }
      return sign * (a.raw.priceJpyc - b.raw.priceJpyc) || byIdentity(a, b);
    };
  }
  if (sort === 'popular') return (a, b) => (a.pct - b.pct) || recency(a, b) || byIdentity(a, b);
  return (a, b) => recency(a, b) || byIdentity(a, b);
}

/** 在庫あり・送料無料は、他のHubでは受け取ってから同じ規則（サーバー側と同じ）で絞る。順序は変えない。 */
export function localFilter(items, { inStock = false, freeShipping = false } = {}) {
  return items.filter(raw => (!inStock || raw.stockQuantity === undefined || raw.stockQuantity > 0) && (!freeShipping || (raw.shippingJpyc ?? 0) === 0));
}

/**
 * @param {{
 *  sources: () => Array<{ origin: string }>,   // 'origin' が '' のものが主なHub
 *  read: (source, params: object) => Promise<{ items: object[], nextCursor: string|null, hasMore?: boolean }>,
 *  normalize: (raw: object, origin: string) => object|null,  // 札の形へ（market-model の normalizeProduct）
 *  pageSize?: number,
 * }} options
 */
export function createMarketMerger({ sources, read, normalize, pageSize = 24 }) {
  let params = null, sort = 'new', list = [];
  const keyOf = source => source.origin || '';
  const failedOf = () => list.filter(entry => entry.failed).map(entry => entry.source.origin);

  function enqueue(entry, page) {
    const rows = (page?.items ?? []);
    const first = entry.fetched === 0;
    const hasMore = page?.hasMore ?? Boolean(page?.nextCursor);
    // 人気の位置：初回の頁が最後なら件数で、続きがあれば固定の 100 で割る（頁をまたいでも単調で、Hubごとに決まる）。
    if (first) entry.denominator = hasMore ? SOURCE_PAGE_MAX : Math.max(rows.length, 1);
    for (const raw of rows) {
      const item = normalize(raw, entry.source.origin);
      if (item) { item.pct = (entry.rank) / entry.denominator; entry.buffer.push(item); }
      entry.rank++;
    }
    entry.fetched += rows.length || 1;
    entry.cursor = hasMore ? (page?.nextCursor ?? null) : null;
    entry.more = Boolean(entry.cursor);
  }

  async function fill(entry) {
    for (let round = 0; round < FETCH_BUDGET && !entry.buffer.length && entry.more && !entry.failed; round++) {
      try { enqueue(entry, await read(entry.source, { ...params, before: entry.cursor })); } catch { entry.failed = true; entry.buffer = []; entry.more = false; }
    }
  }

  async function drain() {
    const compare = comparator(sort);
    const out = [];
    while (out.length < pageSize) {
      const live = list.filter(entry => !entry.failed);
      await Promise.all(live.filter(entry => !entry.buffer.length && entry.more).map(fill));
      const heads = list.filter(entry => !entry.failed && entry.buffer.length);
      if (!heads.length) break;
      // 読み足しても空のまま続きがあるHub（絞り込みで空の頁が続いた）があるときは、順序を保証できないので出さない。
      if (list.some(entry => !entry.failed && !entry.buffer.length && entry.more)) break;
      const best = heads.reduce((min, entry) => (compare(entry.buffer[0], min.buffer[0]) < 0 ? entry : min));
      out.push(best.buffer.shift());
    }
    const hasMore = list.some(entry => !entry.failed && (entry.buffer.length || entry.more));
    return { items: out, hasMore, nextCursor: hasMore ? 'merged' : null, failures: failedOf() };
  }

  return {
    /** 先頭から。条件（query/sort/kind/shipTo…）が変わったら必ずこれ。失敗したHubは印だけ返し、他は止めない。 */
    async start(next) {
      params = { ...next }; delete params.before; sort = next.sort ?? 'new';
      list = sources().map(source => ({ source: { origin: keyOf(source) }, buffer: [], cursor: null, more: true, failed: false, fetched: 0, rank: 0, denominator: SOURCE_PAGE_MAX }));
      return drain();
    },
    /** 続き。start の条件のまま。 */
    async more() { return params ? drain() : { items: [], hasMore: false, nextCursor: null, failures: [] }; },
    failures: failedOf,
  };
}
