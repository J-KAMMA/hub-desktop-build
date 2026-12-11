// 紹介リンク（docs/hub-referrals/DESIGN.md）の純粋な部品。保存も通信もしない。
// P2P 出品: <origin>/p2p/listing/<32桁の小文字16進>?rev=<版>#ref=<0x+40桁>
// マーケット商品: <origin>/market/products/<id>#ref=<0x+40桁>（hasReferralLink だけが見る）
const ADDRESS = /^0x[0-9a-fA-F]{40}$/;
const LISTING_PATH = /^\/p2p\/listing\/([0-9a-f]{32})\/?$/;
const REF_IN_TEXT = /#ref=0x[0-9a-fA-F]{40}(?![0-9a-fA-F])/;
const PERCENT = /^(\d{1,3})(?:\.(\d{1,2}))?$/;

export function parseReferralLink(text) {
  if (typeof text !== 'string') return null;
  let url;
  try { url = new URL(text.trim()); } catch { return null; }
  if (url.protocol !== 'https:' && url.protocol !== 'http:') return null;
  const path = LISTING_PATH.exec(url.pathname);
  if (!path) return null;
  const rev = url.searchParams.get('rev');
  let revision = 1;
  if (rev !== null) {
    if (!/^[0-9]{1,9}$/.test(rev)) return null;
    revision = Number(rev);
    if (revision < 1) return null;
  }
  const ref = new URLSearchParams(url.hash.replace(/^#/, '')).get('ref');
  if (!ref || !ADDRESS.test(ref) || /^0x0{40}$/i.test(ref)) return null;
  return { listingId: path[1], revision, referrer: ref };
}

export const hasReferralLink = (text) => typeof text === 'string' && REF_IN_TEXT.test(text);

export function referralBpsFromPercent(text) {
  const raw = String(text ?? '').trim();
  if (raw === '') return 0;
  const m = PERCENT.exec(raw);
  if (!m) return null;
  const bps = Number(m[1]) * 100 + Number((m[2] ?? '').padEnd(2, '0') || 0);
  return bps <= 10000 ? bps : null;
}

export function percentText(bps) {
  const n = Number(bps);
  if (!Number.isInteger(n) || n < 0 || n > 10000) return '';
  const frac = String(n % 100).padStart(2, '0').replace(/0+$/, '');
  return `${Math.floor(n / 100)}${frac ? `.${frac}` : ''}`;
}
