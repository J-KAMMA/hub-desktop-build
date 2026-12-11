// 定期購入（Hub market）の3つの画面：出品者の切り替え・購入ボタンと最終確認・自分の一覧と解約。
// 文章は特定商取引法12条の6の最終確認だけ。ほかはアイコンと短いラベル。生の色は書かない（market-subscription.css）。
// Commerce は deps.request で直接呼ぶ（Hub のサーバーは額・トークン・支払元・定期購入IDを受け取らない）。
// ウォレットは deps の3つだけ：account() / sendContract({chainId,to,data,summary}) / signMessage(summary, message)。
// このファイルは invoke も open_external も commerce_* も持たない。Fuji（43113）と、固定値が埋まったときの C-Chain（43114）。
import { FUJI_CHAIN_ID, MAINNET_CHAIN_ID, chainsFor, pinnedContract } from './market-pins.mjs';

export const BASE = '/shopping/api/commerce/api/v1/market-subscriptions';
export const CHAIN_IDS = chainsFor('subscription', 'goodsEscrowV1');
/** その契約の定期購入がどのチェーンか。本番網の固定値と同じならそれ、違えば Fuji。 */
const chainOf = address => (typeof address === 'string' && CHAIN_IDS.includes(MAINNET_CHAIN_ID) && pinnedContract(MAINNET_CHAIN_ID, 'subscription', address) ? MAINNET_CHAIN_ID : FUJI_CHAIN_ID);export const MIN_DAYS = 30;
export const MAX_DAYS = 366;
/** 解約までずっと：許可の額は uint256 の最大値。相手は定期購入の契約だけ。 */
export const APPROVE_MAX = (2n ** 256n - 1n).toString();
export const paths = {
  offerByProduct: id => `${BASE}/offers/by-product/${encodeURIComponent(id)}`,
  offers: `${BASE}/offers`,
  offersMine: `${BASE}/offers/mine`,
  prepare: id => `${BASE}/offers/${encodeURIComponent(id)}/prepare`,
  confirm: id => `${BASE}/subscriptions/${encodeURIComponent(id)}/confirm`,
  list: `${BASE}/subscriptions/list`,
  notices: `${BASE}/notices`,
};
/** Hub の通知の受け口。本文は空。Hub は額・トークン・支払元・IDを受け取らない。 */
export const NOTICE_PATH = '/api/client/market-subscription-notice';

const ADDRESS = /^0x[0-9a-fA-F]{40}$/u;
const BYTES32 = /^0x[0-9a-fA-F]{64}$/u;
const HEX = /^0x(?:[0-9a-fA-F]{2})*$/u;
const UINT = /^(0|[1-9][0-9]*)$/u;
const KINDS = ['goods', 'digital', 'membership'];
const STATUSES = ['active', 'cancelled', 'stopped', 'lapsed', 'pending'];
const KIND_ICON = { goods: { icon: '📦', label: '物' }, digital: { icon: '⬇', label: 'デジタル' }, membership: { icon: '★', label: 'メンバーシップ' } };
export const STATUS_LABEL = { active: '有効', pending: '確認中', cancelled: '解約済み', stopped: '停止', lapsed: '期限切れ' };

const isObj = v => typeof v === 'object' && v !== null && !Array.isArray(v);
const str = v => typeof v === 'string' && v.length > 0;
const int = v => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;
const addr = v => typeof v === 'string' && ADDRESS.test(v);
const uint = v => typeof v === 'string' && UINT.test(v);

/** 公開オファー。読めない・許可外のチェーン・固定値と違う契約なら null。 */
export function parseOffer(body) {
  if (!isObj(body) || !isObj(body.offer)) return null;
  const o = body.offer, t = o.token;
  if (!isObj(t)) return null;
  const ok = str(o.id) && str(o.productId) && str(o.title) && KINDS.includes(o.kind) && int(o.periodDays) && o.periodDays >= MIN_DAYS && o.periodDays <= MAX_DAYS
    && int(o.quantityPerCycle) && o.quantityPerCycle >= 1 && str(t.symbol) && addr(t.address) && uint(o.amountAtomic) && o.amountAtomic !== '0' && str(o.displayAmount)
    && CHAIN_IDS.includes(o.chainId) && addr(o.contractAddress) && pinnedContract(o.chainId, 'subscription', o.contractAddress) && o.approveAtomic === APPROVE_MAX;
  return ok ? { ...o, feeBaseAtomic: uint(o.feeBaseAtomic) ? o.feeBaseAtomic : null, token: { symbol: t.symbol, decimals: t.decimals, address: t.address } } : null;
}

export function parsePrepare(body) {
  if (!isObj(body) || !isObj(body.terms) || !isObj(body.authorization) || !isObj(body.escrowAuth)) return null;
  const t = body.terms, a = body.authorization, e = body.escrowAuth;
  const ok = str(body.subscriptionId) && str(body.subscriptionToken) && addr(body.contractAddress) && CHAIN_IDS.includes(body.chainId) && pinnedContract(body.chainId, 'subscription', body.contractAddress) && addr(body.tokenAddress)
    && body.approveAtomic === APPROVE_MAX && int(body.firstDue) && addr(t.token) && addr(t.payee) && uint(t.amount) && uint(t.feeBaseAmount) && int(t.period) && (t.mode === 0 || t.mode === 1)
    && typeof t.ref === 'string' && BYTES32.test(t.ref) && uint(a.nonce) && int(a.deadline) && typeof a.signature === 'string' && HEX.test(a.signature)
    && int(e.deadline) && typeof e.signature === 'string' && HEX.test(e.signature);
  return ok ? { ...body } : null;
}

/** 最小単位の整数を、小数点以下を削って表示用にする。 */
export function formatAtomic(atomic, decimals) {
  if (!uint(atomic) || !Number.isInteger(decimals) || decimals < 0 || decimals > 36) return atomic;
  const big = BigInt(atomic), unit = 10n ** BigInt(decimals);
  const fraction = (big % unit).toString().padStart(decimals, '0').replace(/0+$/u, '');
  return fraction ? `${big / unit}.${fraction}` : (big / unit).toString();
}

function parseOrderLinks(value) {
  if (!Array.isArray(value)) return [];
  return value.filter(o => isObj(o) && typeof o.orderId === 'string' && /^[0-9a-f-]{36}$/u.test(o.orderId) && str(o.orderToken) && int(o.pullCount))
    .map(o => ({ orderId: o.orderId, orderToken: o.orderToken, pullCount: o.pullCount, paidAt: int(o.paidAt) ? o.paidAt : null }));
}

/** 通知の判定（Commerce の /notices の返事）。真偽だけを読む。 */
export const parseNoticeFlags = body => ({ charge: isObj(body) && body.charge === true });

export function parseList(body) {
  if (!isObj(body) || !Array.isArray(body.subscriptions)) return [];
  return body.subscriptions.filter(r => isObj(r) && str(r.id) && KINDS.includes(r.kind) && STATUSES.includes(r.status) && int(r.periodDays)).map(r => ({
    id: r.id, title: typeof r.title === 'string' ? r.title : '', kind: r.kind, status: r.status, periodDays: r.periodDays,
    displayAmount: typeof r.displayAmount === 'string' ? r.displayAmount : '', tokenSymbol: typeof r.tokenSymbol === 'string' ? r.tokenSymbol : '',
    nextDueAt: int(r.nextDueAt) ? r.nextDueAt : null, noticeScheduled: r.noticeScheduled === true,
    contractAddress: addr(r.contractAddress) ? r.contractAddress : '', onchainId: uint(r.onchainId) ? r.onchainId : null,
    tokenAddress: addr(r.tokenAddress) ? r.tokenAddress : '', orders: parseOrderLinks(r.orders),
    fulfillmentGrantId: typeof r.fulfillmentGrantId === 'string' && /^[A-Za-z0-9_-]{8,80}$/.test(r.fulfillmentGrantId) ? r.fulfillmentGrantId : null,
  }));
}

/** 一覧の本人確認。ウォレットの personal_sign（EIP-191）で署名する文。 */
export const listMessage = (payer, issuedAt, nonce) => `JKAMMA subscriptions\n${String(payer).toLowerCase()}\n${issuedAt}\n${nonce}`;

/** 特定商取引法12条の6の最終確認。総額は期間ごとに「解約するまで毎期」と書き、固定の合計は作らない。 */
export function legalLines(offer) {
  const price = `${offer.displayAmount} ${offer.token.symbol}`;
  const allowance = [['allowance', '許可', '解約までずっと']];
  return [
    ['quantity', '1回あたりの数量', String(offer.quantityPerCycle)],
    ['price', '1回あたりの価格', price],
    ['period', '期間', `${offer.periodDays}日ごと`],
    ['total', '解約するまでの合計', `解約するまで毎期 ${price}`],
    ...allowance,
    ['cancel', '解約方法', 'マイページの定期購入一覧から、いつでも解約'],
  ].map(([key, label, value]) => ({ key, label, value }));
}

// ---- ABI（手で組む。subscribe は動的な bytes を2つ持つ）。
const SELECTOR = { subscribe: '0xdfc31ffb', cancel: '0x40e58ee5', approve: '0x095ea7b3' };
const word = hex => hex.replace(/^0x/u, '').toLowerCase().padStart(64, '0');
const num = v => BigInt(v).toString(16).padStart(64, '0');
function bytesTail(sig) {
  const body = sig.replace(/^0x/u, '').toLowerCase();
  const len = body.length / 2;
  return num(len) + body.padEnd(Math.ceil(len / 32) * 64, '0');
}

export function subscribeData(p) {
  const t = p.terms;
  const authTail = num(p.authorization.nonce) + num(p.authorization.deadline) + num(96) + bytesTail(p.authorization.signature);
  const escrowTail = num(p.escrowAuth.deadline) + num(64) + bytesTail(p.escrowAuth.signature);
  const head = word(t.token) + word(t.payee) + num(t.amount) + num(t.feeBaseAmount) + num(t.period) + num(t.mode) + word(t.ref);
  const authOffset = 10 * 32;
  const escrowOffset = authOffset + authTail.length / 2;
  return SELECTOR.subscribe + head + num(authOffset) + num(p.firstDue) + num(escrowOffset) + authTail + escrowTail;
}
export const cancelData = onchainId => { if (!uint(onchainId)) throw new Error('invalid_id'); return SELECTOR.cancel + num(onchainId); };
export const approveData = (spender, atomic) => { if (!addr(spender) || !uint(atomic)) throw new Error('invalid_approve'); return SELECTOR.approve + word(spender) + num(atomic); };

const wait = ms => new Promise(resolve => setTimeout(resolve, ms));

/**
 * deps: request(method, path, body, { seller }) -> { ok, status, body } / account() -> '0x…' /
 *       sendContract({ chainId, to, data, summary }) -> txHash / signMessage(summary, message) -> signature /
 *       onSubscribed() / pollMs / pollLimit
 */
export function createMarketSubscription({ document, deps }) {
  const make = (tag, className, text) => { const n = document.createElement(tag); if (className) n.className = className; if (text !== undefined) n.textContent = text; return n; };
  const button = (className, text, onClick) => { const b = make('button', className, text); b.type = 'button'; b.addEventListener('click', onClick); return b; };
  const pollMs = deps.pollMs ?? 4000, pollLimit = deps.pollLimit ?? 45;
  const offerCache = new Map(); // 商品ページの描き直しで読み直さない

  /** 出品者：商品ごとの切り替え。出品者のセッションがある呼び出し（deps.request の seller）だけ。 */
  function renderSellerToggle(host, { productId, kind: defaultKind }) {
    let kind = KINDS.includes(defaultKind) ? defaultKind : 'goods';
    const box = make('div', 'msub-toggle');
    const kindBox = make('span', 'msub-kinds'); kindBox.setAttribute('role', 'group'); kindBox.setAttribute('aria-label', '種類');
    const kindButtons = KINDS.map(k => {
      const b = button('mk-btn mk-btn-compact msub-kind', KIND_ICON[k].icon, () => { kind = k; syncKind(); });
      b.setAttribute('aria-label', KIND_ICON[k].label); b.dataset.kind = k; return b;
    });
    kindBox.append(...kindButtons);
    const music = document.createElement('input'); music.type = 'text'; music.maxLength = 128; music.placeholder = '♪'; music.setAttribute('aria-label', 'Music'); music.hidden = true;
    function syncKind() { for (const b of kindButtons) b.setAttribute('aria-pressed', String(b.dataset.kind === kind)); music.hidden = kind !== 'membership'; }
    const icon = make('span', 'msub-icon', '↻'); icon.setAttribute('aria-hidden', 'true');
    const check = document.createElement('input'); check.type = 'checkbox'; check.setAttribute('aria-label', '定期購入');
    const days = document.createElement('input'); days.type = 'number'; days.min = String(MIN_DAYS); days.max = String(MAX_DAYS); days.value = String(MIN_DAYS); days.setAttribute('aria-label', '期間（日）');
    const mark = make('span', 'msub-mark'); mark.setAttribute('role', 'status');
    box.append(icon, kindBox, music, check, make('span', '', '定期購入'), days, make('span', '', '日'), mark);
    host.replaceChildren(box);
    syncKind();
    const valid = () => { const n = Number(days.value); return Number.isInteger(n) && n >= MIN_DAYS && n <= MAX_DAYS; };
    async function save(enabled) {
      if (!valid()) { check.checked = !enabled; return; }
      check.disabled = true; mark.textContent = '';
      try {
        const r = await deps.request('PUT', paths.offers, { productId, kind, periodDays: Number(days.value), enabled, ...(kind === 'membership' && music.value.trim() ? { musicCreatorId: music.value.trim() } : {}) }, { seller: true });
        if (!r.ok) throw new Error('put');
        mark.textContent = '✓';
      } catch { check.checked = !enabled; mark.textContent = '⚠'; mark.classList.add('msub-fail'); }
      check.disabled = false;
    }
    check.addEventListener('change', () => void save(check.checked));
    days.addEventListener('change', () => { if (check.checked) void save(true); });
    const loaded = (async () => {
      try {
        const r = await deps.request('GET', paths.offersMine, null, { seller: true });
        const mine = r.ok && Array.isArray(r.body?.offers) ? r.body.offers.find(o => o?.productId === productId) : null;
        if (mine) {
          check.checked = mine.enabled === true; if (int(mine.periodDays)) days.value = String(mine.periodDays);
          if (KINDS.includes(mine.kind)) kind = mine.kind;
          if (typeof mine.musicCreatorId === 'string') music.value = mine.musicCreatorId;
          syncKind();
        }
      } catch { /* 読めなくても切り替えは使える */ }
    })();
    return { box, loaded };
  }

  /** 購入者：購入ボタン。オファーが無ければ何も出さない。押すと最終確認、申し込むで approve → subscribe → confirm。 */
  function renderSubscribeButton(host, { productId }) {
    const box = make('div', 'msub-buy');
    host.replaceChildren(box);
    let offer = null, gone = false, prepared = null;
    function draw(phase) {
      if (!offer) { box.replaceChildren(); return; }
      if (phase === 'closed' || phase === 'failed') {
        const open = button('mk-btn mk-btn-primary msub-open', '', () => void prepare());
        open.append(make('span', 'msub-icon', '↻'), make('span', '', '定期購入'));
        box.replaceChildren(open);
        if (phase === 'failed') { const f = make('p', 'msub-mark msub-fail', '⚠'); f.setAttribute('role', 'status'); box.append(f); }
      } else if (phase === 'confirm' || phase === 'working') {
        const sheet = make('section', 'msub-sheet'); sheet.setAttribute('aria-label', '定期購入の最終確認');
        const dl = make('dl', 'msub-legal');
        for (const line of legalLines(offer)) { const row = make('div', 'msub-legal-row'); row.append(make('dt', '', line.label), make('dd', '', line.value)); dl.append(row); }
        const actions = make('div', 'msub-actions');
        const go = button('mk-btn mk-btn-primary', phase === 'working' ? '…' : '申し込む', () => void run());
        const close = button('mk-btn', '✕', () => draw('closed')); close.setAttribute('aria-label', '閉じる');
        go.disabled = close.disabled = phase === 'working';
        actions.append(go, close);
        sheet.append(dl, actions);
        box.replaceChildren(sheet);
      } else if (phase === 'preparing') {
        const m = make('p', 'msub-mark', '…'); m.setAttribute('role', 'status'); box.replaceChildren(m);
      } else if (phase === 'done') {
        const m = make('p', 'msub-mark', '✓'); m.setAttribute('role', 'status'); box.replaceChildren(m);
      } else {
        const m = make('p', 'msub-mark', '…'); m.setAttribute('role', 'status'); box.replaceChildren(m);
      }
    }
    /** 準備：条件に署名してもらい、許可額の合計を確認画面に出す。 */
    async function prepare() {
      draw('preparing');
      try {
        const payer = await deps.account();
        if (!addr(payer)) throw new Error('no_account');
        let pr = await deps.request('POST', paths.prepare(offer.id), { payerAddress: payer }, {});
        if (pr.status === 400 && pr.body?.error === 'fulfillment_required' && deps.identityRecurring) {
          // 物の定期購入：配送先は Identity で確認し、不透明な grant だけを Commerce に渡す（住所の本文は誰も受け取らない）。
          const picked = await deps.identityRecurring('pick', { productId: offer.productId, fulfillmentMode: 'seller_shipping' });
          const made = await deps.identityRecurring('create', { quoteId: picked?.quoteId, buyerAccountId: picked?.buyerAccountId, fulfillmentMode: 'seller_shipping' });
          if (!made?.grantId) throw new Error('grant');
          pr = await deps.request('POST', paths.prepare(offer.id), { payerAddress: payer, fulfillmentGrantId: made.grantId }, {});
        }
        const p = pr.ok ? parsePrepare(pr.body) : null;
        if (!p || p.chainId !== offer.chainId) throw new Error('prepare');
        prepared = { payer, p };
        draw('confirm');
      } catch { if (!gone) draw('failed'); }
    }
    async function run() {
      draw('working');
      try {
        const { payer, p } = prepared;
        // 許可は解約までずっと（最大値）。相手はこの定期購入の契約だけ。
        if (p.contractAddress.toLowerCase() !== offer.contractAddress.toLowerCase()) throw new Error('approve_target');
        await deps.sendContract({ chainId: p.chainId, to: p.tokenAddress, data: approveData(p.contractAddress, p.approveAtomic), summary: `定期購入の許可（解約までずっと・${offer.displayAmount} ${offer.token.symbol} / ${offer.periodDays}日）` })
          .then(async approveHash => { await deps.waitForTx?.(p.chainId, approveHash); });
        const hash = await deps.sendContract({ chainId: p.chainId, to: p.contractAddress, data: subscribeData(p), summary: `定期購入の申込み（${offer.displayAmount} ${offer.token.symbol} / ${offer.periodDays}日）` });
        for (let i = 0; i < pollLimit; i += 1) {
          if (gone) return;
          const r = await deps.request('POST', paths.confirm(p.subscriptionId), { subscriptionToken: p.subscriptionToken, transactionHash: hash, payerAddress: payer }, {});
          if (r.status === 422 || r.body?.verification === 'rejected') throw new Error('rejected');
          if (r.ok && r.status !== 202 && r.body?.status === 'active') { draw('done'); deps.onSubscribed?.(); return; }
          await wait(pollMs);
        }
        draw('pending');
      } catch { if (!gone) draw('failed'); }
    }
    const loaded = (async () => {
      try {
        if (offerCache.has(productId)) offer = offerCache.get(productId);
        else {
          const r = await deps.request('GET', paths.offerByProduct(productId), null, {});
          offer = r.ok ? parseOffer(r.body) : null;
          if (r.ok) offerCache.set(productId, offer);
        }
      } catch { offer = null; }
      draw('closed');
    })();
    return { box, loaded, dispose() { gone = true; } };
  }

  /** 自分の一覧と解約。読み込みはウォレット署名のチャレンジで本人確認する。 */
  function renderList(host) {
    const box = make('section', 'msub-list');
    host.replaceChildren(box);
    let payer = null, rows = null, busy = false, failed = false, cancelling = null, addressChanged = null;
    function draw() {
      const nodes = [];
      if (rows === null) {
        // 注文の絞り込みと同じチップ：ひとつだけ浮いた主ボタンにしない。
        const b = button('mk-chip msub-entry', '', () => void load());
        b.append(make('span', 'msub-icon', '↻'), make('span', '', busy ? '…' : '定期購入'));
        b.disabled = busy;
        nodes.push(b);
      } else {
        const ul = make('ul', 'msub-rows');
        for (const row of rows) {
          const li = make('li', 'msub-row');
          const main = make('div', 'msub-row-main');
          main.append(make('strong', '', row.title), make('span', 'msub-meta', `${row.displayAmount} ${row.tokenSymbol} / ${row.periodDays}日${row.noticeScheduled ? ' ・ ✉' : ''}`));
          li.append(main, make('span', 'msub-badge', STATUS_LABEL[row.status]));
          if (row.status === 'active' && row.fulfillmentGrantId && deps.identityRecurring) {
            const a = button('mk-btn mk-btn-compact msub-address', cancelling === row.id ? '…' : addressChanged === row.id ? '✓' : '⌂', () => void changeAddress(row));
            a.setAttribute('aria-label', '配送先を変える'); a.disabled = cancelling !== null; li.append(a);
          }
          if (row.orders.length) {
            const links = make('span', 'msub-orders');
            for (const o of row.orders.slice(0, 6)) {
              const l = button('mk-btn mk-btn-compact msub-order', `📦 ${o.pullCount}`, () => deps.openOrder?.(o.orderId, o.orderToken));
              l.setAttribute('aria-label', `${o.pullCount}回目の注文`); links.append(l);
            }
            li.append(links);
          }
          if (row.status === 'active' && row.onchainId && row.contractAddress) {
            const c = button('mk-btn mk-btn-compact msub-cancel', cancelling === row.id ? '…' : '解約', () => void cancel(row));
            c.disabled = cancelling !== null;
            li.append(c);
          }
          if (row.status === 'active' && row.tokenAddress && row.contractAddress) {
            const v = button('mk-btn mk-btn-compact msub-revoke', cancelling === row.id ? '…' : '許可を取り消す', () => void revoke(row));
            v.setAttribute('aria-label', '許可を取り消す'); v.disabled = cancelling !== null; li.append(v);
          }
          ul.append(li);
        }
        nodes.push(ul);
      }
      if (failed) { const f = make('p', 'msub-mark msub-fail', '⚠'); f.setAttribute('role', 'status'); nodes.push(f); }
      box.replaceChildren(...nodes);
    }
    async function load() {
      busy = true; failed = false; draw();
      try {
        payer = await deps.account();
        if (!addr(payer)) throw new Error('no_account');
        const issuedAt = Math.floor((deps.now?.() ?? Date.now()) / 1000);
        const nonce = deps.nonce?.() ?? Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, '0')).join('');
        const signature = await deps.signMessage('定期購入の一覧を開く', listMessage(payer, issuedAt, nonce));
        const r = await deps.request('POST', paths.list, { payerAddress: payer, issuedAt, nonce, signature }, {});
        if (!r.ok) throw new Error('list');
        rows = parseList(r.body);
        if (rows.some(row => row.status === 'active')) void relayNotice();
      } catch { failed = true; }
      busy = false; draw();
    }
    /** 引き落とし予定の知らせ：Commerce の判定が真のときだけ、本文の無い呼び出しを Hub に送る。 */
    async function relayNotice() {
      try {
        const issuedAt = Math.floor((deps.now?.() ?? Date.now()) / 1000);
        const nonce = deps.nonce?.() ?? Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, '0')).join('');
        const signature = await deps.signMessage('定期購入の知らせを確かめる', listMessage(payer, issuedAt, nonce));
        const r = await deps.request('POST', paths.notices, { payerAddress: payer, issuedAt, nonce, signature }, {});
        const flags = parseNoticeFlags(r.ok ? r.body : null);
        if (flags.charge) await deps.relayNotice?.();
      } catch { /* 知らせが出せなくても一覧は使える */ }
    }
    /** 次の回の注文から別の配送先にする。 */
    async function changeAddress(row) {
      cancelling = row.id; failed = false; addressChanged = null; draw();
      try {
        const picked = await deps.identityRecurring('pick', { fulfillmentMode: 'seller_shipping' });
        await deps.identityRecurring('address', { grantId: row.fulfillmentGrantId, buyerAccountId: picked?.buyerAccountId, addressId: picked?.addressId });
        addressChanged = row.id;
      } catch { failed = true; }
      cancelling = null; draw();
    }
    /** 許可の取り消し（approve 0）。解約の隣に置く。 */
    async function revoke(row) {
      cancelling = row.id; failed = false; draw();
      try {
        const chainId = chainOf(row.contractAddress);
        const hash = await deps.sendContract({ chainId, to: row.tokenAddress, data: approveData(row.contractAddress, '0'), summary: `定期購入の許可を取り消す（${row.title}）` });
        await deps.waitForTx?.(chainId, hash);
      } catch { failed = true; }
      cancelling = null; draw();
    }
    async function cancel(row) {
      cancelling = row.id; failed = false; draw();
      try {
        await deps.sendContract({ chainId: chainOf(row.contractAddress), to: row.contractAddress, data: cancelData(row.onchainId), summary: `定期購入の解約（${row.title}）` });
        rows = rows.map(r => (r.id === row.id ? { ...r, status: 'cancelled', nextDueAt: null, noticeScheduled: false } : r));
      } catch { failed = true; }
      cancelling = null; draw();
    }
    draw();
    return { box, load };
  }

  return { renderSellerToggle, renderSubscribeButton, renderList };
}
