// 紹介リンクを含む投稿の「広告」表示（docs/hub-referrals/DESIGN.md）。判定は referral-link.mjs の hasReferralLink だけ。
// 書く側：リンクが入ったら本文の先頭へ「広告」を1度だけ足し、小さな印を出す。消す側は触らない（本人の文字）。
// 読む側：本文にリンクがあれば、印の有無にかかわらず印を出し、リンクには sponsored 等の rel を付ける。
import { hasReferralLink } from './referral-link.mjs';

export const AD_LABEL = '広告';
export const AD_REL = 'sponsored nofollow ugc noopener noreferrer';
const MARKED = /^[\s【\[（(]*広告/;

export const isAd = (text) => hasReferralLink(text);

/** 紹介リンクがあって先頭に「広告」が無いときだけ足す。カーソル位置も同じ幅だけ送る。 */
export function applyAdMarker(text, start = 0, end = start) {
  const value = typeof text === 'string' ? text : '';
  if (!hasReferralLink(value) || MARKED.test(value)) return { text: value, start, end, changed: false };
  const marker = `${AD_LABEL}\n`;
  return { text: marker + value, start: start + marker.length, end: end + marker.length, changed: true };
}

export function adBadge(document) {
  const b = document.createElement('span');
  b.className = 'hub-ad-badge'; b.textContent = AD_LABEL; b.hidden = true;
  return b;
}

/**
 * 書き込み欄に付ける。input のたびに印を出し入れし、必要なら先頭へ「広告」を足す。
 * 戻りの sync() は、入力欄の値が外から変わったとき（下書きの復元など）に印だけ合わせる。
 */
export function bindAdLabel({ document, field, badge = adBadge(document) }) {
  const sync = () => { badge.hidden = !hasReferralLink(field.value); };
  const onInput = () => {
    const next = applyAdMarker(field.value, field.selectionStart ?? 0, field.selectionEnd ?? 0);
    if (next.changed) {
      field.value = next.text;
      try { field.setSelectionRange(next.start, next.end); } catch { /* 選択を持たない入力 */ }
    }
    sync();
  };
  field.addEventListener('input', onInput);
  sync();
  return { badge, sync, onInput };
}

/** 読む側：投稿本文が紹介リンクを含むときだけ印を返す（無ければ null）。 */
export function adBadgeFor(document, body) {
  if (!hasReferralLink(body)) return null;
  const b = adBadge(document); b.hidden = false;
  return b;
}

/** 読む側：投稿の中のリンクに広告向けの rel を付ける。 */
export function markSponsoredLinks(root) {
  for (const a of root.querySelectorAll('a[href]')) a.setAttribute('rel', AD_REL);
}
