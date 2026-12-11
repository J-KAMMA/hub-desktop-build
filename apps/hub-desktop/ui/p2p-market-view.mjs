// P2P マーケット（docs/hub-p2p-market/DESIGN.md）。マーケットの「P2P」：一覧・出品・注文の3つ。説明の文は置かず、記号と短い言葉で示す。
// 出品は売り手の根鍵で署名した端末どうしの物。買い手の端末が検証して、手数料0のエスクローへ直接払う（Rust 側：p2p_market*.rs）。
// 画面が渡すのは、題・本文・種別・金額・出品の ID と版・注文の ID・操作の名前だけ。宛先・calldata・金額の確定は Rust が決める。
// 利用者が書いた文字は、すべて textContent で出す。支払いは毎回ウォレットの確認を通る（自動承認には載らない）。
import { marketIcon } from './market-tree.mjs';
import { ACTION_ICON, KIND_LABEL, STATE_LABEL, addOrder, addressDraft, errorLabel, findEscrowId, loadOrders, removeOrder, saveOrders } from './p2p-market-orders.mjs';
import { percentText, referralBpsFromPercent } from './referral-link.mjs';

import { defaultChain } from './market-pins.mjs';

/** 新しい注文の既定のチェーン：本番網のエスクローが固定されていればそれ、なければ Fuji。 */
export const DEFAULT_CHAIN = defaultChain('goodsEscrowV1');
const TABS = [['list', '一覧', 'listings'], ['sell', '出品', 'sell'], ['orders', '注文', 'orders']];
const MAX_REFRESH = 20;

const tail = (value, n = 8) => (typeof value === 'string' && value.length > n ? `…${value.slice(-n)}` : String(value ?? ''));
const short = (value) => (typeof value === 'string' && value.length > 14 ? `${value.slice(0, 8)}…${value.slice(-4)}` : String(value ?? ''));

/**
 * host に描く。invoke は Tauri の命令。storage は localStorage（注文の控え。名前は hub.p2pMarket.orders）。
 * getActor() は自分のアクターの URL（出品に入れる）、openDm({ actor, text }) は売り手へ DM の下書きを開く、
 * guard(run) はウォレットの網の切り替え（wallet_chain_switch_required）を挟むための包み。
 */
export function createP2pMarketView({ document, host, invoke, storage = null, getActor = async () => null, openDm = async () => {}, guard = (run) => run(), now = () => Date.now(), copy = (text) => globalThis.navigator.clipboard.writeText(text) }) {
  // referral：V2 エスクローが固定されているときだけ true（p2p_market_list の答え）。referrer は紹介リンクで開いた出品の紹介者で、メモリだけ（出品 ID ごと・1件）。
  const state = { tab: 'list', openId: null, items: [], enabled: true, referral: false, referrer: new Map(), loaded: false, busy: false, message: '', orders: loadOrders(storage), chain: new Map(), flash: null, asked: new Set() };
  // 開く出品を変えたら、ほかの出品に付けた紹介者は捨てる。
  function setOpen(id) {
    state.openId = id;
    for (const key of [...state.referrer.keys()]) if (key !== id) state.referrer.delete(key);
  }
  const attachedReferrer = (id) => (state.referral ? state.referrer.get(id) : undefined);
  const make = (tag, className, text) => { const n = document.createElement(tag); if (className) n.className = className; if (text !== undefined) n.textContent = text; return n; };
  const button = (className, text, onClick) => { const b = make('button', className, text); b.type = 'button'; b.onclick = onClick; return b; };
  const iconButton = (className, name, label, onClick) => {
    const b = make('button', className); b.type = 'button'; b.title = label; b.setAttribute('aria-label', label);
    b.append(marketIcon(document, name)); b.onclick = onClick; return b;
  };
  const withIcon = (className, name, label, onClick) => {
    const b = make('button', className); b.type = 'button'; b.title = label;
    b.append(marketIcon(document, name), make('span', 'p2m-label', label)); b.onclick = onClick; return b;
  };

  const root = make('div', 'p2m');
  const tabs = make('div', 'p2m-tabs'); tabs.setAttribute('role', 'group'); tabs.setAttribute('aria-label', 'P2P');
  const msg = make('p', 'p2m-msg'); msg.setAttribute('role', 'status'); msg.hidden = true;
  const body = make('div', 'p2m-body');
  root.append(tabs, msg, body);
  host.replaceChildren(root);

  function say(text) { state.message = text; msg.textContent = text; msg.hidden = !text; }
  function fail(error) { say(errorLabel(error)); }
  const busy = (on) => { state.busy = on; for (const b of root.querySelectorAll('button[data-act]')) b.disabled = on; };
  async function run(task) {
    if (state.busy) return undefined;
    busy(true); say('');
    try { return await task(); } catch (error) { fail(error); return undefined; } finally { busy(false); }
  }

  function drawTabs() {
    tabs.replaceChildren(...TABS.map(([key, label, icon]) => {
      const b = withIcon('p2m-tab', icon, label, () => go(key));
      b.setAttribute('aria-pressed', String(state.tab === key));
      return b;
    }));
  }

  // ---- 一覧 ----
  const priceLine = (l) => `${l.priceText} ${l.symbol ?? ''}`.trim();
  function badge(text, className = '') { return make('span', `p2m-badge ${className}`.trim(), text); }
  function empty(icon, title) {
    const box = make('div', 'p2m-empty');
    box.append(marketIcon(document, icon), make('p', 'p2m-empty-title', title));
    return box;
  }

  function card(listing) {
    const b = make('button', 'p2m-card'); b.type = 'button';
    const head = make('span', 'p2m-card-head');
    head.append(make('span', 'p2m-card-name', listing.title), badge(KIND_LABEL[listing.kind] ?? ''));
    const price = make('span', 'p2m-card-price');
    price.append(make('span', 'p2m-amount', listing.priceText), make('span', 'p2m-unit', listing.symbol ?? ''), badge('手数料 0', 'p2m-fee'));
    b.append(head, price);
    if (listing.own) b.append(badge('自分', 'p2m-own'));
    b.onclick = () => { setOpen(listing.listingId); draw(); };
    return b;
  }

  function drawList() {
    const items = state.items;
    if (!state.loaded) { body.replaceChildren(empty('listings', '読み込み中')); return; }
    if (!state.enabled) { body.replaceChildren(empty('p2p', '受け取りオフ')); return; }
    const open = items.find((l) => l.listingId === state.openId);
    if (open) { drawDetail(open); return; }
    if (!items.length) { body.replaceChildren(empty('listings', '出品なし')); return; }
    const bar = make('div', 'p2m-bar');
    bar.append(make('p', 'p2m-count', `${items.length}`), iconButton('p2m-icon', 'sort', '更新', () => void loadList(true)));
    const grid = make('ul', 'p2m-grid');
    for (const l of items) { const li = make('li', 'p2m-grid-item'); li.append(card(l)); grid.append(li); }
    body.replaceChildren(bar, grid);
  }

  function drawDetail(listing) {
    const head = make('div', 'p2m-detail-head');
    head.append(iconButton('p2m-icon', 'all', '戻る', () => { setOpen(null); draw(); }), make('h2', 'p2m-detail-title', listing.title));
    if (state.referral && listing.referralBps > 0) head.append(badge(`紹介 ${percentText(listing.referralBps)}%`, 'p2m-ref-badge'));
    const facts = make('dl', 'p2m-facts');
    const fact = (label, value) => { const row = make('div'); row.append(make('dt', '', label), make('dd', '', value)); facts.append(row); };
    fact('価格', priceLine(listing));
    fact('手数料', '0');
    fact('種別', KIND_LABEL[listing.kind] ?? '');
    fact('ネットワーク', listing.network ?? String(listing.chainId));
    fact('出品者', tail(listing.author, 10));
    fact('支払先', short(listing.payTo));
    fact('版', String(listing.revision));
    const text = make('p', 'p2m-text', listing.body);
    const actions = make('div', 'p2m-actions');
    if (listing.own) {
      actions.append(withIcon('p2m-btn', 'sell', '取り下げ', () => void withdraw(listing)));
    } else {
      actions.append(withIcon('p2m-btn p2m-primary', 'cart', '購入', () => void buy(listing)));
    }
    if (state.referral) {
      const link = withIcon('p2m-btn', 'p2p', '紹介リンクをコピー', () => void copyLink(listing));
      link.dataset.copyLink = '1';
      actions.append(link);
    }
    for (const b of actions.querySelectorAll('button')) b.dataset.act = '1';
    const attached = attachedReferrer(listing.listingId);
    const parts = [head, facts, text];
    if (attached) {
      const ref = make('p', 'p2m-referrer'); ref.title = '紹介者';
      ref.append(marketIcon(document, 'p2p'), make('code', 'p2m-referrer-value', short(attached)),
        iconButton('p2m-icon p2m-referrer-remove', 'all', '紹介者を外す', () => { state.referrer.delete(listing.listingId); draw(); }));
      parts.push(ref);
    }
    body.replaceChildren(...parts, actions);
  }

  async function copyLink(listing) {
    const result = await run(async () => {
      const made = await invoke('p2p_market_referral_link', { listingId: listing.listingId, revision: listing.revision });
      if (typeof made?.link !== 'string' || !made.link) throw new Error('p2p_listing_unavailable');
      try { await copy(made.link); } catch { throw new Error('copy_failed'); }
      return made;
    });
    if (result) say('コピーしました');
  }

  async function loadList(sync = false) {
    const result = await run(() => invoke('p2p_market_list', { sync }));
    if (!result) { state.loaded = true; draw(); return; }
    state.enabled = result.enabled !== false;
    state.items = Array.isArray(result.items) ? result.items : [];
    state.referral = result.referral === true;
    if (!state.referral) state.referrer.clear();
    state.loaded = true;
    if (state.openId && !state.items.some((l) => l.listingId === state.openId)) setOpen(null);
    draw();
  }

  async function buy(listing) {
    const referrer = attachedReferrer(listing.listingId);
    const args = { listingId: listing.listingId, revision: listing.revision, ...(referrer ? { referrer } : {}) };
    const result = await run(() => guard(() => invoke('p2p_market_buy', args)));
    if (!result) return;
    state.orders = addOrder(state.orders, {
      chainId: result.chainId, escrowId: result.escrowId, contractId: result.contractId, role: 'buyer', listingId: listing.listingId, revision: listing.revision,
      title: listing.title, priceText: listing.priceText, symbol: listing.symbol, sellerActor: listing.actor, createdAt: now(),
    });
    saveOrders(storage, state.orders);
    state.flash = String(result.escrowId).toLowerCase();
    setOpen(null);
    go('orders');
  }

  async function withdraw(listing) {
    const result = await run(() => invoke('p2p_market_withdraw', { listingId: listing.listingId }));
    if (!result) return;
    setOpen(null);
    await loadList(false);
  }

  // ---- 出品 ----
  function drawSell() {
    const form = make('form', 'p2m-form');
    const title = make('input', 'p2m-input'); title.type = 'text'; title.maxLength = 120; title.placeholder = '題'; title.setAttribute('aria-label', '題'); title.autocomplete = 'off';
    const text = make('textarea', 'p2m-input p2m-textarea'); text.maxLength = 2000; text.rows = 5; text.placeholder = '本文'; text.setAttribute('aria-label', '本文');
    const kind = make('select', 'p2m-input'); kind.setAttribute('aria-label', '種別');
    for (const [value, label] of Object.entries(KIND_LABEL)) { const o = make('option', '', label); o.value = value; kind.append(o); }
    const price = make('input', 'p2m-input p2m-price'); price.type = 'text'; price.inputMode = 'decimal'; price.placeholder = '価格 JPYC'; price.setAttribute('aria-label', '価格'); price.autocomplete = 'off';
    const submit = withIcon('p2m-btn p2m-primary', 'sell', '出品', () => {});
    submit.type = 'submit'; submit.dataset.act = '1';
    const rate = make('input', 'p2m-input p2m-rate'); rate.type = 'text'; rate.inputMode = 'decimal'; rate.placeholder = '紹介率 %'; rate.setAttribute('aria-label', '紹介率 %'); rate.autocomplete = 'off'; rate.maxLength = 6;
    const row = make('div', 'p2m-row'); row.append(kind, price, ...(state.referral ? [rate] : []), badge('手数料 0', 'p2m-fee'));
    // 署名の前に、公開されるアドレス（出品の payTo になるデバイスウォレットのアドレス）を見せる。読めなければ出品しない。
    const addr = make('p', 'p2m-addr'); addr.title = '公開されるアドレス';
    const addrValue = make('code', 'p2m-addr-value', '…');
    addr.append(marketIcon(document, 'p2p'), make('span', 'p2m-label', '公開されるアドレス'), addrValue);
    let shownAddress = '';
    invoke('wallet_status').then((status) => {
      const a = typeof status?.address === 'string' ? status.address.trim() : '';
      if (/^0x[0-9a-fA-F]{40}$/.test(a)) { shownAddress = a; addrValue.textContent = a; } else addrValue.textContent = '—';
    }).catch(() => { addrValue.textContent = '—'; });
    form.append(title, text, row, addr, submit);
    async function publish() {
      const result = await run(async () => {
        if (!shownAddress) throw new Error('p2p_bad_address');
        const referralBps = state.referral ? referralBpsFromPercent(rate.value) : 0;
        if (referralBps === null) throw new Error('p2p_bad_referral');
        const actor = await getActor();
        if (!actor) throw new Error('no_actor');
        return invoke('p2p_market_publish', { title: title.value, body: text.value, kind: kind.value, price: price.value.trim(), actor, ...(referralBps > 0 ? { referralBps } : {}) });
      });
      if (!result) return;
      title.value = ''; text.value = ''; price.value = ''; rate.value = '';
      state.tab = 'list'; await loadList(false);
    }
    form.onsubmit = (event) => { event.preventDefault(); void publish(); };
    const mine = state.items.filter((l) => l.own);
    const list = make('ul', 'p2m-grid');
    for (const l of mine) { const li = make('li', 'p2m-grid-item'); li.append(card(l)); list.append(li); }
    body.replaceChildren(form, ...(mine.length ? [list] : []));
  }

  // ---- 注文 ----
  const orderKey = (o) => `${o.chainId}:${o.escrowId}`;

  async function refreshOrder(order) {
    try {
      const view = await invoke('p2p_market_order', { chainId: order.chainId, escrowId: order.escrowId });
      state.chain.set(orderKey(order), { view });
    } catch (error) { state.chain.set(orderKey(order), { error: errorLabel(error) }); }
  }

  async function refreshOrders() {
    await Promise.all(state.orders.slice(0, MAX_REFRESH).map(refreshOrder));
    if (state.tab === 'orders') drawOrders();
  }

  async function act(order, name) {
    const result = await run(() => guard(() => invoke('p2p_market_act', { chainId: order.chainId, action: name, escrowId: order.escrowId })));
    if (!result) return;
    await refreshOrder(order);
    drawOrders();
  }

  // 買い手：入金済みの注文で「受け取りを依頼」。窓が渡すのは網と注文 ID だけ。文面・宛先・署名は Rust が決め、署名は確認ダイアログを通る。
  async function requestDelivery(order) {
    const result = await run(() => invoke('p2p_market_request_delivery', { chainId: order.chainId, escrowId: order.escrowId }));
    if (!result) return;
    state.asked.add(orderKey(order));
    say('依頼しました');
    drawOrders();
  }

  function orderRow(order) {
    const row = make('li', 'p2m-order');
    if (state.flash === order.escrowId) row.classList.add('p2m-new');
    const head = make('div', 'p2m-order-head');
    head.append(make('span', 'p2m-order-name', order.title || short(order.escrowId)), badge(order.role === 'buyer' ? '買い' : '売り'));
    const info = state.chain.get(orderKey(order));
    const line = make('div', 'p2m-order-line');
    if (order.priceText) line.append(make('span', 'p2m-amount', order.priceText), make('span', 'p2m-unit', order.symbol));
    if (info?.view) line.append(badge(STATE_LABEL[info.view.state] ?? info.view.state, 'p2m-state'));
    else if (info?.error) line.append(badge(info.error, 'p2m-state p2m-bad'));
    if (state.asked.has(orderKey(order))) line.append(badge('依頼済み', 'p2m-state p2m-asked'));
    row.append(head, line);
    const actions = make('div', 'p2m-actions');
    for (const a of info?.view?.actions ?? []) {
      const b = withIcon('p2m-btn', ACTION_ICON[a.name] ?? 'all', a.label, () => void act(order, a.name));
      b.dataset.act = '1'; b.dataset.action = a.name;
      actions.append(b);
    }
    if (order.role === 'buyer' && info?.view?.state === 'funded') {
      const ask = withIcon('p2m-btn', 'shipping', '受け取りを依頼', () => void requestDelivery(order));
      ask.dataset.act = '1'; ask.dataset.delivery = '1';
      actions.append(ask);
    }
    if (order.role === 'buyer') {
      const dm =withIcon('p2m-btn', 'orders', '住所をDM', () => void Promise.resolve().then(() => openDm({ actor: order.sellerActor, text: addressDraft(order) })).catch(fail));
      dm.dataset.dm = '1'; dm.disabled = !order.sellerActor;
      actions.append(dm);
    }
    actions.append(iconButton('p2m-icon', 'sort', '更新', () => void refreshOrder(order).then(drawOrders)));
    actions.append(iconButton('p2m-icon p2m-remove', 'listings', '控えを外す', () => { state.orders = removeOrder(state.orders, order.chainId, order.escrowId); saveOrders(storage, state.orders); state.chain.delete(orderKey(order)); drawOrders(); }));
    row.append(actions);
    return row;
  }

  // 売り手：買い手から DM で届いた注文 ID を足す（端末が2本のRPCで読み、自分が売り手の注文だけ控える）。
  function addForm() {
    const form = make('form', 'p2m-form p2m-add');
    const input = make('input', 'p2m-input'); input.type = 'text'; input.placeholder = '注文ID 0x…'; input.setAttribute('aria-label', '注文ID'); input.autocomplete = 'off'; input.maxLength = 4000;
    const add = withIcon('p2m-btn', 'purchased', '追加', () => {}); add.type = 'submit'; add.dataset.act = '1';
    async function submit() {
      const id = findEscrowId(input.value);
      if (!id) { fail('p2p_bad_id'); return; }
      const view = await run(() => invoke('p2p_market_order', { chainId: DEFAULT_CHAIN, escrowId: id }));
      if (!view) return;
      if (!view.role) { fail('p2p_not_your_order'); return; }
      state.orders = addOrder(state.orders, { chainId: DEFAULT_CHAIN, escrowId: id, role: view.role, priceText: view.amountText, symbol: view.symbol, createdAt: now() });
      saveOrders(storage, state.orders);
      state.chain.set(`${DEFAULT_CHAIN}:${id}`, { view });
      input.value = '';
      drawOrders();
    }
    form.onsubmit = (event) => { event.preventDefault(); void submit(); };
    form.append(input, add);
    return form;
  }

  function drawOrders() {
    if (state.tab !== 'orders') return;
    const list = make('ul', 'p2m-orders');
    for (const order of state.orders) list.append(orderRow(order));
    body.replaceChildren(addForm(), state.orders.length ? list : empty('orders', '注文なし'));
    for (const b of root.querySelectorAll('button[data-act]')) b.disabled = state.busy;
  }

  function draw() {
    drawTabs();
    if (state.tab === 'list') drawList();
    else if (state.tab === 'sell') drawSell();
    else drawOrders();
  }

  function go(tab) {
    state.tab = tab;
    if (tab !== 'list') setOpen(null);
    say('');
    draw();
    if (tab === 'orders') void refreshOrders();
    if (tab === 'sell' && !state.loaded) void loadList(false);
    if (tab === 'list') void loadList(!state.loaded);
  }

  return {
    state, element: root,
    show(tab = 'list') { go(tab); },
    // 紹介リンクから出品を開く。紹介者はメモリだけに置き、別の出品を開く・閉じると捨てる。
    async openListing({ listingId, revision, referrer } = {}) {
      if (typeof listingId !== 'string' || !listingId) return;
      state.tab = 'list'; say('');
      setOpen(listingId);
      if (typeof referrer === 'string' && referrer) state.referrer.set(listingId, referrer);
      draw();
      await loadList(true);
    },
    render: draw,
    reloadOrders() { state.orders = loadOrders(storage); if (state.tab === 'orders') drawOrders(); },
  };
}
