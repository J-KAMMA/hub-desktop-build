// 商品レビューの表示（2026-12-03）。読むだけ：星の行と一覧。書く・編集・通報はWebでする
// （Commerce の「レビューしてよい」証明はブラウザが Commerce から直接取る。この窓は注文トークンを持たない）。
// deps：loadReviews(productId, sort) … { summary, reviews, viewer } か null / openWeb(path)
import { button, el } from './market-dom.mjs';

export const starsText = rating => {
  const full = Math.max(0, Math.min(5, Math.round(Number(rating) || 0)));
  return '★'.repeat(full) + '☆'.repeat(5 - full);
};

/** 「★★★★☆ 4.2（12件）」。0件は null（何も出さない）。 */
export function renderStars(document, summary) {
  if (!summary || !(summary.count > 0)) return null;
  const row = el(document, 'p', 'mk-stars');
  row.setAttribute('aria-label', `5段階中${summary.average}、${summary.count}件`);
  const marks = el(document, 'span', 'mk-stars-marks', starsText(summary.average));
  marks.setAttribute('aria-hidden', 'true');
  row.append(marks, el(document, 'strong', 'mk-num', Number(summary.average).toFixed(1)), el(document, 'span', 'mk-stars-count', `（${summary.count}件）`));
  return row;
}

export function renderReview(document, review) {
  const item = el(document, 'li', 'mk-review');
  const meta = el(document, 'div', 'mk-review-meta');
  const stars = el(document, 'span', 'mk-stars-marks', starsText(review.rating));
  stars.setAttribute('aria-label', `5段階中${review.rating}`);
  meta.append(stars);
  if (review.provided) meta.append(el(document, 'span', 'mk-review-label', '提供'));
  meta.append(el(document, 'span', 'mk-review-author', review.author?.displayName ?? ''), el(document, 'time', 'mk-review-date', String(review.createdAt ?? '').slice(0, 10)));
  item.append(meta);
  if (review.body) item.append(el(document, 'p', 'mk-review-body', review.body));
  if (review.reply?.body) {
    const reply = el(document, 'p', 'mk-review-reply');
    reply.append(el(document, 'strong', '', '販売者'), document.createTextNode(` ${review.reply.body}`));
    item.append(reply);
  }
  if (review.helpful > 0) item.append(el(document, 'span', 'mk-review-helpful', `参考になった ${review.helpful}`));
  return item;
}

/**
 * host に星の行と一覧を出す。load(productId) で読み、clear() で空にする。
 * onSummary(summary) は題の下の星の行を呼び出し側が置くために使う。
 */
export function createReviewsView({ document, host, deps, onSummary }) {
  let sort = 'newest', productId = null, token = 0;

  async function load(id) {
    productId = id;
    const mine = ++token;
    host.replaceChildren();
    onSummary?.(null);
    if (!id || typeof deps.loadReviews !== 'function') return;
    let data = null;
    try { data = await deps.loadReviews(id, sort); } catch { data = null; }
    if (mine !== token || !data || !Array.isArray(data.reviews)) return;
    onSummary?.(data.summary);
    const section = el(document, 'section', 'mk-reviews');
    section.setAttribute('aria-label', 'レビュー');
    const head = el(document, 'div', 'mk-reviews-head');
    head.append(el(document, 'h4', 'mk-section-title', 'レビュー'));
    const stars = renderStars(document, data.summary);
    if (stars) head.append(stars);
    if (data.summary?.count > 1) {
      const select = document.createElement('select');
      select.className = 'mk-review-sort';
      select.setAttribute('aria-label', '並び順');
      for (const [value, label] of [['newest', '新しい順'], ['helpful', '参考になった順']]) {
        const option = el(document, 'option', '', label);
        option.value = value;
        select.append(option);
      }
      select.value = sort;
      select.addEventListener('change', () => { sort = select.value; void load(productId); });
      head.append(select);
    }
    head.append(button(document, 'Webでレビューを書く ↗', 'mk-btn mk-btn-compact', () => deps.openWeb?.(`/market/products/${encodeURIComponent(id)}`)));
    section.append(head);
    if (data.reviews.length) {
      const list = el(document, 'ul', 'mk-review-list');
      list.append(...data.reviews.map(review => renderReview(document, review)));
      section.append(list);
    }
    host.replaceChildren(section);
  }

  return { load, clear() { token += 1; productId = null; host.replaceChildren(); onSummary?.(null); } };
}
