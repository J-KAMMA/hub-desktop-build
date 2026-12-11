import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { createReviewsView, renderReview, renderStars, starsText } from './market-reviews.mjs';
import { createMarketProductPage } from './market-product.mjs';
import { normalizeProduct } from './market-model.mjs';

const dom = () => new JSDOM('<div id="host"></div>', { url: 'http://localhost' }).window.document;
const tick = () => new Promise(resolve => setTimeout(resolve, 0));

const review = (id, extra = {}) => ({ id, rating: 4, body: 'よかった', provided: false, createdAt: '2026-12-01T00:00:00.000Z', author: { handle: 'a', displayName: 'あさひ' }, helpful: 0, reply: null, ...extra });
const data = (reviews, summary = { average: 4.2, count: reviews.length }) => ({ summary, reviews, viewer: null });

test('starsText rounds and clamps', () => {
  assert.equal(starsText(4.2), '★★★★☆');
  assert.equal(starsText(4.6), '★★★★★');
  assert.equal(starsText(0), '☆☆☆☆☆');
  assert.equal(starsText(9), '★★★★★');
});

test('stars row: nothing for zero reviews, else average and count', () => {
  const document = dom();
  assert.equal(renderStars(document, { average: 0, count: 0 }), null);
  assert.equal(renderStars(document, null), null);
  const row = renderStars(document, { average: 4.25, count: 12 });
  assert.match(row.textContent, /4\.3/);
  assert.match(row.textContent, /12件/);
});

test('review: 提供 label only when disclosed, seller reply shown, no raw HTML', () => {
  const document = dom();
  const plain = renderReview(document, review('r1'));
  assert.equal(plain.querySelector('.mk-review-label'), null);
  const provided = renderReview(document, review('r2', { provided: true, body: '<img src=x onerror=alert(1)>', reply: { body: '返信です' }, helpful: 3 }));
  assert.equal(provided.querySelector('.mk-review-label').textContent, '提供');
  assert.equal(provided.querySelector('img'), null);
  assert.match(provided.textContent, /返信です/);
  assert.match(provided.textContent, /参考になった 3/);
});

test('view: loads, shows list, sort control only with 2+ reviews, writes go to the Web', async () => {
  const document = dom();
  const host = document.querySelector('#host');
  const calls = [], opened = [], summaries = [];
  const view = createReviewsView({
    document, host, onSummary: s => summaries.push(s),
    deps: { loadReviews: async (id, sort) => { calls.push([id, sort]); return data([review('r1'), review('r2')]); }, openWeb: path => opened.push(path) },
  });
  await view.load('p1');
  assert.deepEqual(calls, [['p1', 'newest']]);
  assert.equal(host.querySelectorAll('.mk-review').length, 2);
  assert.ok(host.querySelector('.mk-review-sort'));
  assert.equal(summaries.at(-1).count, 2);
  host.querySelector('.mk-btn').click();
  assert.deepEqual(opened, ['/market/products/p1']);
  const select = host.querySelector('.mk-review-sort');
  select.value = 'helpful';
  select.dispatchEvent(new document.defaultView.Event('change'));
  await tick();
  assert.deepEqual(calls.at(-1), ['p1', 'helpful']);
});

test('view: failure or missing loader renders nothing', async () => {
  const document = dom();
  const host = document.querySelector('#host');
  await createReviewsView({ document, host, deps: {} }).load('p1');
  assert.equal(host.childElementCount, 0);
  await createReviewsView({ document, host, deps: { loadReviews: async () => { throw new Error('x'); } } }).load('p1');
  assert.equal(host.childElementCount, 0);
  await createReviewsView({ document, host, deps: { loadReviews: async () => null } }).load('p1');
  assert.equal(host.childElementCount, 0);
});

test('view: a stale response never overwrites a newer one', async () => {
  const document = dom();
  const host = document.querySelector('#host');
  let release;
  const slow = new Promise(resolve => { release = resolve; });
  const view = createReviewsView({ document, host, deps: { loadReviews: id => (id === 'old' ? slow : Promise.resolve(data([review('new1')]))) } });
  const first = view.load('old');
  await view.load('new');
  release(data([review('old1'), review('old2')]));
  await first;
  assert.equal(host.querySelectorAll('.mk-review').length, 1);
});

test('product page: stars under the title and the list below, goods only', async () => {
  const document = dom();
  const host = document.querySelector('#host');
  const page = createMarketProductPage({
    document, host,
    deps: { asset: () => {}, loadReviews: async () => data([review('r1'), review('r2')], { average: 4.5, count: 2 }), openWeb: () => {} },
  });
  const item = normalizeProduct({ id: 'g1', title: '麻のストール', priceJpyc: 1200, shippingJpyc: 300, stockQuantity: 4, fulfillmentType: 'seller_shipping', seller: { id: 's1', publicName: '工房' } });
  page.show(item, {});
  await tick();
  const info = host.querySelector('.mk-info');
  const children = [...info.children].map(node => node.className.split(' ')[0]);
  assert.ok(children.indexOf('mk-stars-host') > children.indexOf('mk-title'));
  assert.match(info.querySelector('.mk-stars').textContent, /4\.5/);
  assert.equal(host.querySelectorAll('.mk-review').length, 2);
});

test('no network, no storage, no colour literals in the reviews view', () => {
  for (const name of ['market-reviews.mjs']) {
    const source = readFileSync(new URL(name, import.meta.url), 'utf8');
    assert.doesNotMatch(source, /\binvoke\b|fetch\(|open_external|localStorage|innerHTML/);
  }
  const css = readFileSync(new URL('market-ui.css', import.meta.url), 'utf8');
  const block = css.slice(css.indexOf('商品レビュー（2026-12-03）'));
  assert.doesNotMatch(block, /#[0-9a-fA-F]{3,8}\b|rgb\(|hsl\(|:\s*(white|black)\b/);
});
