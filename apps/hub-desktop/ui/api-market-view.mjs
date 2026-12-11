// APIの窓口（API market, docs/hub-ai-market/DESIGN.md §2・§5）の一覧と詳細。一覧は docs/api-market-fuji/DISCOVERY.md の形：
// 上から検索・種類のチップ・絞り込みのチップ・件数と並べ替え・カードの格子。カードを押すと詳細。説明の文は置かない。
// 探し方（絞り込み・並べ替え・件数）は api-market-search.mjs の純粋な関数。
// この部品は app.js から呼ばれるまで何もしない（差し込み方は docs/hub-ui-reference/patch-notes-api-market.md）。
// 鍵もプロンプトも扱わない。速さとデータの扱いは提供者の申告として示し、使う前に上限額を見せる。
// 載せられない種類は Hub の登録で断られ、normalizeListing も知らない種類を落とすので、ここには出ない。
import { marketIcon } from './market-tree.mjs';
import { ASSETS, DATA_HANDLING_LABEL, KINDS, KIND_LABEL, NETWORK_LABEL, assetAmountText, assetPriceText, isPaymentTaken, marketErrorText, splitAmount } from './ai-market.mjs';
import { callAssetArgs, listedAssets, listedPriceEntries, loadAssetPrefs, moveAsset, saveAssetPrefs } from './api-market-assets.mjs';
import { DEFAULT_FIND, MAINNET, SORTS, SORT_LABEL, activeFilterCount, isMainnet, isVerified, nextPriceStep, sanitizeFind, searchListings } from './api-market-search.mjs';

export { SORTS, SORT_LABEL, filterApiListings } from './api-market-search.mjs';

export const amount = (atomic) => (atomic / 1e6).toFixed(6).replace(/0+$/, '').replace(/\.$/, '.0');
// 本番（eip155:43114）は本物の USDC。それ以外の網はテスト用。
export const priceText = (atomic, network) => (network === 'eip155:43114' ? `${amount(atomic)} USDC` : `${amount(atomic)} USDC（テスト用）`);
const latencyText = (ms) => (ms ? `${ms.toLocaleString('ja-JP')} ms` : '未申告');

/**
 * Mounts the list into `host`. getListings() returns normalized listings (ai-market.mjs). market is the AI picker's
 * controller (its confirmUse shows the one-time disclosure). onUse(listing, model) is called only after the user agreed,
 * and only for kind ai. openExternal(url) opens a link outside the app.
 */
export function createApiMarketView({ document, host, getListings, market = null, onUse = () => {}, openExternal = () => {}, request = null, plans = null, mine = null, onPage = () => {} }) {
  const state = { page: 'list', openId: null };
  const make = (tag, className, text) => { const n = document.createElement(tag); if (className) n.className = className; if (text !== undefined) n.textContent = text; return n; };
  const button = (className, text, onClick) => { const b = make('button', className, text); b.type = 'button'; b.onclick = onClick; return b; };
  const pressed = (b, on) => { b.setAttribute('aria-pressed', String(Boolean(on))); return b; };

  // ---- 一覧（docs/api-market-fuji/DISCOVERY.md）：検索・種類のチップ・絞り込みのチップ・件数と並べ替え・カード。説明の文は置かない。
  const STORE_KEY = 'amv.find.v1';
  const FIND_KEYS = ['kind', 'q', 'sort', 'monthly', 'prepaid', 'verified', 'noRetention', 'noTraining', 'attested', 'maxPrice', 'network'];
  const win = document.defaultView;
  const storage = () => { try { return win?.localStorage ?? null; } catch { return null; } };
  function loadFind() {
    try { const raw = storage()?.getItem(STORE_KEY); return raw ? sanitizeFind(JSON.parse(raw), KINDS) : { ...DEFAULT_FIND }; } catch { return { ...DEFAULT_FIND }; }
  }
  function saveFind() {
    try { storage()?.setItem(STORE_KEY, JSON.stringify(Object.fromEntries(FIND_KEYS.map((k) => [k, state[k]])))); } catch { /* 保存できなくても動く */ }
  }

  Object.assign(state, loadFind());
  let find = null; // { body, count, select, timer } while the list is on screen
  function change(patch) { Object.assign(state, patch); saveFind(); drawFind(); }
  const clearAll = () => change({ ...DEFAULT_FIND, sort: state.sort });
  const clearChips = () => change({ monthly: false, prepaid: false, verified: false, noRetention: false, noTraining: false, attested: false, maxPrice: null, network: null });

  function pick(label, on, onClick, count) {
    const b = pressed(button('amv-pick', '', onClick), on);
    b.append(document.createTextNode(label));
    if (count !== undefined) { b.append(document.createTextNode(' ')); b.append(make('span', 'amv-pick-n amv-num', String(count))); }
    return b;
  }
  const netClass = (n) => (n === MAINNET ? '本番' : 'テスト網');
  function netLabel(n, all) {
    const base = netClass(n);
    const clash = all.filter((x) => netClass(x) === base).length > 1;
    return clash ? `${base} ${(NETWORK_LABEL[n] ?? n).split('（')[0]}` : base;
  }

  function kindRow(counts) {
    const row = make('div', 'amv-rail'); row.setAttribute('role', 'group'); row.setAttribute('aria-label', '種類');
    row.append(pick('すべて', state.kind === null, () => change({ kind: null })));
    for (const k of KINDS) {
      const n = counts.byKind[k] ?? 0;
      if (n > 0 || state.kind === k) row.append(pick(KIND_LABEL[k], state.kind === k, () => change({ kind: k }), n));
    }
    return row;
  }
  function chipRow(networks) {
    const row = make('div', 'amv-rail'); row.setAttribute('role', 'group'); row.setAttribute('aria-label', '絞り込み');
    const toggle = (key, label) => pick(label, state[key], () => change({ [key]: !state[key] }));
    row.append(toggle('monthly', '月額あり'), toggle('prepaid', '前払いあり'), toggle('verified', '支払い確認済み'), toggle('noRetention', '保存しない'), toggle('noTraining', '学習に使わない'));
    row.append(pick(state.maxPrice == null ? '〜 価格' : `〜${state.maxPrice}`, state.maxPrice != null, () => change({ maxPrice: nextPriceStep(state.maxPrice) })));
    if (networks.length > 1) {
      const at = networks.indexOf(state.network);
      row.append(pick(state.network == null ? 'ネットワーク' : netLabel(state.network, networks), state.network != null, () => change({ network: networks[at + 1] ?? null })));
    }
    if (activeFilterCount(state) > 0) row.append(button('amv-link amv-clear', 'クリア', clearChips));
    return row;
  }

  // 資産（USDC・JPYC・AVAX）ごとの価格。一覧のカードは、本人が決めた順で最初に載っている資産の価格を出す（価格の比較はしない）。
  let assetPrefs = loadAssetPrefs(storage());
  const firstPrice = (l) => { const first = listedAssets(l, assetPrefs.order)[0]; return listedPriceEntries(l).find((p) => p.asset === first) ?? null; };
  const cardPrice = (l) => { const p = firstPrice(l); return p ? assetAmountText(p.priceAtomic, p.asset) : '—'; };
  const cardUnit = (l) => { const p = firstPrice(l); return p ? `${ASSETS[p.asset].symbol} / 回` : ''; };
  function card(l) {
    const item = make('li', 'amv-grid-item');
    const b = button('amv-card', '', () => open(l.id));
    const head = make('span', 'amv-card-head');
    head.append(make('strong', 'amv-card-name', l.providerName), make('span', 'amv-kind', KIND_LABEL[l.kind]));
    const purpose = l.purpose || (l.kind === 'ai' ? l.modelIds.slice(0, 3).join(', ') : '');
    const price = make('span', 'amv-card-price');
    price.append(make('span', 'amv-card-amount amv-num', cardPrice(l)), make('span', 'amv-card-unit', cardUnit(l)));
    const tags = make('span', 'amv-card-tags');
    if (l.monthly) tags.append(make('span', 'amv-tag', `月額 ${amount(l.monthly.priceAtomic)}`));
    if (l.prepaid) tags.append(make('span', 'amv-tag', '前払い'));
    if (isVerified(l)) tags.append(make('span', 'amv-tag amv-tag-ok', '支払い確認済み'));
    if (!isMainnet(l)) tags.append(make('span', 'amv-tag', 'テスト網'));
    b.append(head, make('span', 'amv-card-purpose', purpose), price, tags);
    item.append(b);
    return item;
  }

  function drawFind() {
    if (!find) return;
    const all = getListings();
    const { rows, counts, networks } = searchListings(all, state);
    find.count.textContent = `${rows.length} 件`;
    find.select.value = SORTS.includes(state.sort) ? state.sort : 'recommended';
    const nodes = [kindRow(counts), chipRow(networks)];
    if (!rows.length) {
      const empty = make('div', 'amv-empty');
      empty.append(marketIcon(document, 'api'), make('p', 'amv-empty-title', '見つかりません'), button('amv-btn', 'クリア', clearAll));
      nodes.push(empty);
    } else {
      const grid = make('ul', 'amv-grid');
      for (const l of rows) grid.append(card(l));
      nodes.push(grid);
    }
    find.rails.replaceChildren(nodes[0], nodes[1]);
    find.grid.replaceChildren(...nodes.slice(2));
  }

  function listView() {
    const wrap = make('div', 'amv-find');
    const search = make('input', 'amv-search'); search.type = 'search'; search.placeholder = 'API を探す'; search.value = state.q; search.maxLength = 80;
    search.setAttribute('aria-label', 'API を探す'); search.autocomplete = 'off';
    const bar = make('div', 'amv-bar');
    const count = make('p', 'amv-count', ''); count.setAttribute('role', 'status');
    const select = make('select', 'amv-sort-select'); select.setAttribute('aria-label', '並べ替え');
    for (const key of SORTS) { const o = make('option', '', SORT_LABEL[key]); o.value = key; select.append(o); }
    select.onchange = () => change({ sort: select.value });
    bar.append(count, select);
    const rails = make('div', 'amv-rails');
    const grid = make('section', 'amv-results'); grid.setAttribute('aria-label', '窓口の一覧');
    find = { count, select, rails, grid, timer: null };
    const apply = () => { clearTimeout(find?.timer); if (find) find.timer = null; if (state.q !== search.value) { state.q = search.value; saveFind(); } drawFind(); };
    const later = () => { clearTimeout(find.timer); find.timer = setTimeout(apply, 150); };
    search.addEventListener('input', later);
    search.addEventListener('search', later);
    search.addEventListener('keydown', (e) => { if (e.key === 'Enter') apply(); });
    wrap.append(search, rails, bar, grid);
    drawFind();
    return wrap;
  }

  function fact(dl, term, value) { const d = make('div'); d.append(make('dt', '', term)); const dd = make('dd'); if (typeof value === 'string') dd.textContent = value; else dd.append(value); d.append(dd); dl.append(d); }
  function fold(title, ...children) { const d = make('details', 'amv-fold'); d.append(make('summary', 'amv-fold-title', title), ...children); return d; }
  const usdc = (atomic) => `${amount(atomic)}`;

  // 料金ページの形（2026-11-22 所有者「もっと直感的に・アメリカっぽく」）：上に料金のカード、真ん中に「試す」、細部は折りたたむ。
  function detail(l) {
    const split = splitAmount(l.maxPriceAtomic);
    const wrap = make('div', 'amv-detail amv-detail-v2');

    const head = make('header', 'amv-hero');
    const back = button('amv-back', '', () => { state.openId = null; render(); }); back.setAttribute('aria-label', '一覧へ戻る'); back.title = '一覧へ戻る';
    back.append(make('span', 'amv-back-glyph', '←'));
    const titleRow = make('div', 'amv-hero-title');
    titleRow.append(make('h2', 'amv-detail-title', l.providerName), make('span', 'amv-chip', KIND_LABEL[l.kind]), make('span', 'amv-chip amv-chip-net', NETWORK_LABEL[l.network] ?? 'テスト網'));
    head.append(back, titleRow, make('p', 'amv-hero-sub', l.purpose || (l.kind === 'ai' ? l.modelIds.join(', ') : '')));

    // ---- 料金のカード
    const plansRow = make('section', 'amv-plan-grid'); plansRow.setAttribute('aria-label', '料金');
    const status = make('p', 'amv-plan-status'); status.setAttribute('role', 'status');
    const card = (name, price, unit, lines, action, extraClass = '') => {
      const c = make('article', `amv-plan-card ${extraClass}`.trim());
      const p = make('p', 'amv-plan-price'); p.append(make('span', 'amv-plan-amount', price), make('span', 'amv-plan-unit', unit));
      c.append(make('h3', 'amv-plan-name', name), p);
      const ul = make('ul', 'amv-plan-points'); for (const t of lines.filter(Boolean)) ul.append(make('li', '', t)); c.append(ul);
      if (action) c.append(action);
      return c;
    };
    let perCallAction = null;
    if (l.kind === 'ai' && market) {
      const model = l.modelIds[0];
      perCallAction = button('amv-btn amv-btn-primary amv-plan-cta', `AI 画面で ${model} を使う`, async () => {
        if (await market.confirmUse(l) === true) onUse(l, model); else status.textContent = '使うのをやめました。';
      });
    } else if (l.kind !== 'ai' && market && request) {
      perCallAction = button('amv-btn amv-plan-cta', '試す ↓', () => wrap.querySelector('.amv-call-path')?.focus());
    }
    const unit = firstPrice(l);
    plansRow.append(card('都度払い', unit ? assetAmountText(unit.priceAtomic, unit.asset) : '—', unit ? `${ASSETS[unit.asset].symbol} / 回` : '',
      [unit ? `上限 ${assetPriceText(unit.maxPriceAtomic, unit.asset)}${l.network === 'eip155:43114' ? '' : '（テスト用）'}` : null, '毎回ウォレットで確認'], perCallAction));
    if (l.prepaid) plansRow.append(card('前払い', usdc(l.prepaid.pricePerCallAtomic), 'USDC / 回', ['先に入金', '以後は確認なし', '残りは戻る'], null, 'amv-plan-prepaid'));
    if (l.monthly) plansRow.append(card('月額', usdc(l.monthly.priceAtomic), 'USDC / 30 日',
      [l.monthly.quota ? `${l.monthly.quota.toLocaleString('ja-JP')} 回まで` : '回数の上限なし', '月1回だけ確認'], null, 'amv-plan-monthly amv-plan-featured'));
    if (plans && market && (l.prepaid || l.monthly)) void fillPlans(l, plansRow, status, wrap);

    // ---- 試す（AI 以外）
    const main = make('div', 'amv-detail-main');
    if (l.kind !== 'ai' && market && request) main.append(callForm(l));

    // ---- 細部（折りたたみ）
    const pricing = make('dl', 'amv-facts');
    // 通貨ごとの価格は、それぞれの単位のまま並べる。換算も比較もしない。
    for (const p of listedPriceEntries(l)) fact(pricing, `1回あたり（${ASSETS[p.asset].symbol}）`, `${assetPriceText(p.priceAtomic, p.asset)}（上限 ${assetPriceText(p.maxPriceAtomic, p.asset)}）`);
    if (listedPriceEntries(l).some((p) => p.asset === 'usdc')) fact(pricing, '上限額の内訳（USDC）', `提供元 ${priceText(split.sellerAtomic, l.network)} ／ Hub 手数料 1%（${priceText(split.feeAtomic, l.network)}）`);
    fact(pricing, '支払い先（スプリッター）', make('code', '', l.payeeAddress));
    fact(pricing, 'ネットワーク', NETWORK_LABEL[l.network] ?? 'テスト用ネットワーク');
    const data = make('dl', 'amv-facts');
    fact(data, '保存', l.dataHandling.retention ? 'あり' : 'なし');
    fact(data, '学習への利用', l.dataHandling.training ? 'あり' : 'なし');
    fact(data, '処理する国・地域', l.dataHandling.processingRegion);
    fact(data, '秘密計算の証明', 'なし（未対応のため、秘密の内容は送られません）');
    const endpoint = make('dl', 'amv-facts');
    fact(endpoint, 'URL', make('code', '', l.baseUrl));
    if (l.kind === 'ai') fact(endpoint, 'モデル', l.modelIds.join(', '));
    fact(endpoint, `速さ（${DATA_HANDLING_LABEL}）`, latencyText(l.declaredLatencyMs));
    if (l.openapiUrl) fact(endpoint, 'API の説明書', button('amv-link', 'OpenAPI を開く ↗', () => openExternal(l.openapiUrl)));
    main.append(
      fold('料金の内訳', pricing),
      fold(`データの扱い（${DATA_HANDLING_LABEL}）`, data, make('p', 'amv-note', 'これは提供者の申告で、jkamma は確認していません。')),
      fold('窓口', endpoint),
    );
    wrap.append(head, plansRow, status, main);
    return wrap;
  }

  // AI 以外の窓口を1回呼ぶ。開示に同意 → 支払いは Rust 側（月額 → 前払い → 1回ごと）→ 結果をそのまま見せる。
  // 払う通貨。2つ以上載っている出品だけに出す。押した通貨がこの出品の選び、何も押さなければ本人の順（上から）で最初に払える通貨。
  // 順は並べ替えボタンで変える。価格で決めることはない。
  function assetControls(l) {
    const listed = listedAssets(l, assetPrefs.order);
    if (listed.length < 2) return null;
    const row = make('div', 'amv-asset-row'); row.setAttribute('role', 'group'); row.setAttribute('aria-label', '払う通貨');
    const draw = () => {
      row.replaceChildren();
      listed.forEach((id, at) => {
        const chip = pressed(button('amv-chip amv-asset-chip', ASSETS[id].symbol, () => {
          if (assetPrefs.chosen[l.id] === id) delete assetPrefs.chosen[l.id]; else assetPrefs.chosen[l.id] = id;
          saveAssetPrefs(storage(), assetPrefs); draw();
        }), assetPrefs.chosen[l.id] === id);
        chip.title = `${ASSETS[id].symbol}で払う`;
        const up = button('amv-link amv-asset-move', '↑', () => { assetPrefs.order = moveAsset(assetPrefs.order, id, -1); saveAssetPrefs(storage(), assetPrefs); draw(); });
        up.setAttribute('aria-label', `${ASSETS[id].symbol}を前へ`); up.disabled = at === 0;
        row.append(chip, up);
      });
    };
    draw();
    return row;
  }

  function callForm(l) {
    const form = make('form', 'amv-call amv-play'); form.setAttribute('aria-label', '試す');
    const top = make('div', 'amv-play-head'); top.append(make('h3', 'amv-play-title', '試す'), make('span', 'amv-play-host', (() => { try { return new URL(l.baseUrl).host; } catch { return ''; } })()));
    const method = make('select', 'amv-call-method'); method.setAttribute('aria-label', '呼び方');
    for (const m of ['GET', 'POST']) { const o = make('option', '', m); o.value = m; method.append(o); }
    const path = make('input', 'amv-call-path'); path.value = '/'; path.setAttribute('aria-label', 'パス'); path.spellcheck = false;
    const query = make('input', 'amv-call-query'); query.placeholder = 'key=value&…'; query.setAttribute('aria-label', 'クエリ'); query.spellcheck = false;
    const body = make('textarea', 'amv-call-body'); body.placeholder = '{ "JSON": "POST のとき" }'; body.setAttribute('aria-label', '送る JSON'); body.rows = 3; body.hidden = true;
    method.addEventListener('change', () => { body.hidden = method.value !== 'POST'; });
    const go = make('button', 'amv-btn amv-btn-primary amv-send', '送信 →'); go.type = 'submit';
    const row = make('div', 'amv-call-row'); row.append(method, path, go);
    const assetRow = assetControls(l);
    const result = make('div', 'amv-result'); result.hidden = true;
    const pill = make('span', 'amv-pill'); const paidLine = make('span', 'amv-result-paid');
    const resultHead = make('div', 'amv-result-head'); resultHead.append(pill, paidLine);
    const out = make('pre', 'amv-call-out');
    result.append(resultHead, out);
    const status = make('p', 'amv-use-text'); status.setAttribute('role', 'status');
    const again = button('amv-link', '新しく払う', null); again.hidden = true;
    form.append(top, ...(assetRow ? [assetRow] : []), row, query, body, status, again, result);
    form.addEventListener('submit', async (event) => {
      event.preventDefault();
      again.hidden = true;
      let jsonBody = null;
      if (method.value === 'POST' && body.value.trim()) { try { jsonBody = JSON.parse(body.value); } catch { status.textContent = 'JSON の形が正しくありません。'; return; } }
      const params = Object.fromEntries(new URLSearchParams(query.value.trim()));
      if (await market.confirmUse(l) !== true) { status.textContent = '使うのをやめました。'; return; }
      await send({ method: method.value, path: path.value.trim() || '/', query: Object.keys(params).length ? params : null, jsonBody, ...callAssetArgs(l, assetPrefs) });
    });
    async function send(call) {
      go.disabled = true; again.hidden = true; status.textContent = '送信中…'; result.hidden = true;
      try {
        const res = await request(l, call);
        const paidAsset = ASSETS[res?.paidAsset] ? res.paidAsset : 'usdc';
        const paidText = (atomic) => (paidAsset === 'usdc' ? priceText(Number(atomic ?? 0), l.network) : assetPriceText(String(atomic ?? 0).replace(/[^0-9]/g, '') || '0', paidAsset));
        const paid = /^[1-9]\d*$/.test(String(res?.paidAtomic ?? '')) ? 1 : 0;
        const code = Number(res?.status ?? 0);
        pill.textContent = String(code || '?'); pill.dataset.tone = code >= 200 && code < 300 ? 'ok' : 'bad';
        paidLine.textContent = res?.paymentMode === 'monthly' ? '月額で' : res?.paymentMode === 'channel' ? `前払いから ${paidText(res?.paidAtomic)}（残り ${priceText(Number(res?.remainingAtomic ?? 0), l.network)}）` : paid > 0 ? `${paidText(res?.paidAtomic)} を支払いました` : '支払いなし';
        out.textContent = (typeof res?.body === 'string' ? res.body : '') + (res?.truncated ? '\n…（長いので途中まで）' : '');
        result.hidden = false; status.textContent = '';
      } catch (error) {
        status.textContent = marketErrorText(error);
        again.hidden = !isPaymentTaken(error); again.onclick = () => send({ ...call, payAgain: true });
      } finally { go.disabled = false; }
    }
    return form;
  }

  // 前払い・月額のカードに、持っている状態とボタンを入れる。押すのはウォレットの確認1回だけ。
  async function fillPlans(l, grid, status, wrap) {
    const act = async (run, done) => { for (const b of grid.querySelectorAll('button, input')) b.disabled = true; status.textContent = 'ウォレットで確かめてください…'; try { await run(); status.textContent = done; } catch (error) { status.textContent = marketErrorText(error); } finally { await refresh(); } };
    let taken = false;
    async function refresh() {
      let held = null; try { held = await plans.status(l); } catch { held = null; }
      const monthlyCard = grid.querySelector('.amv-plan-monthly');
      if (monthlyCard) {
        monthlyCard.querySelector('.amv-plan-action')?.remove();
        const box = make('div', 'amv-plan-action');
        const m = held?.monthly;
        if (m?.active) {
          box.append(make('span', 'amv-badge amv-badge-on', `使用中 · ${new Date(m.expiresAt * 1000).toLocaleDateString('ja-JP')} まで`));
        } else {
          const start = async (payAgain) => {
            if (await market.confirmUse(l) !== true) return;
            const path = wrap.querySelector('.amv-call-path')?.value.trim() || '/';
            await act(async () => {
              try { taken = false; await plans.subscribe(l, path, payAgain); } catch (error) { taken = isPaymentTaken(error); throw error; }
            }, '月額を始めました。以後の呼び出しは確認なしで通ります。');
          };
          box.append(button('amv-btn amv-btn-primary amv-plan-cta', '月額を始める', () => start(false)));
          if (taken) box.append(button('amv-link', '新しく払う', () => start(true)));
        }
        monthlyCard.append(box);
      }
      const prepaidCard = grid.querySelector('.amv-plan-prepaid');
      if (prepaidCard) {
        prepaidCard.querySelector('.amv-plan-action')?.remove();
        const box = make('div', 'amv-plan-action');
        const c = held?.channel;
        const open = c && c.status === 'open';
        if (open || c?.status === 'closing') box.append(make('span', `amv-badge ${open ? 'amv-badge-on' : ''}`.trim(), `${!open ? '締めの途中' : c.usable === false ? '預け入れ' : '残高'} ${priceText(Number(c.remainingAtomic ?? c.depositAtomic), l.network)}`));
        if (open && c.usable === false) box.append(make('span', 'amv-plan-unit', 'この端末では使えません'));
        if (!c || c.status === 'none' || c.status === 'closed' || (open && c.usable !== false)) {
          const smallest = open ? 1 : l.prepaid.pricePerCallAtomic * 10; // 窓口の既定の最低入金は 10 回分。足すときは額を問わない
          const amountInput = make('input', 'amv-plan-amount-input'); amountInput.type = 'number'; amountInput.min = String(Math.max(0.01, smallest / 1e6)); amountInput.step = '0.01';
          amountInput.value = String(Math.max(1, (l.prepaid.pricePerCallAtomic * 100) / 1e6)); amountInput.setAttribute('aria-label', '入金する額（USDC）');
          const go = button('amv-btn amv-btn-primary amv-plan-cta', open ? '入金を足す' : '入金する', async () => {
            const atomic = Math.round(Number(amountInput.value) * 1e6);
            if (!Number.isSafeInteger(atomic) || atomic < smallest) { status.textContent = `${priceText(smallest, l.network)} 以上にしてください。`; return; }
            if (await market.confirmUse(l) !== true) return;
            await act(() => plans.open(l, String(atomic)), '入金しました。以後の呼び出しは確認なしで、ここから引きます。');
          });
          const row = make('div', 'amv-plan-row'); row.append(amountInput, make('span', 'amv-plan-unit', 'USDC'), go); box.append(row);
        }
        if (open) box.append(button('amv-link', '締めを申し出る', () => act(() => plans.requestClose(l), '締めを申し出ました。24 時間たつと、使い残しを引き出せます。')));
        if (c?.status === 'closing') {
          const ready = Number(c.withdrawableAt ?? 0) * 1000 <= Date.now();
          const out = button('amv-link', ready ? '使い残しを引き出す' : `${new Date(Number(c.withdrawableAt) * 1000).toLocaleString('ja-JP')} から引き出せます`, () => act(() => plans.withdraw(l), '使い残しを引き出しました。'));
          out.disabled = !ready; box.append(out);
        }
        prepaidCard.append(box);
      }
    }
    await refresh();
  }

  // ---- 購入済み・売上（2026-11-22 所有者「マイと言うより購入済み」）：字は短いラベルと数字とボタンだけ。
  const MINE_PAGES = new Set(['purchased', 'sales']);
  const MINE_ERRORS = { market_not_seller: '売り手のウォレットではありません', market_nothing_to_collect: '受け取る額がありません', market_collect_not_confirmed: '確認できませんでした', market_splitter_mismatch: '契約が一致しません' };
  const mineErrorText = (error) => { const text = String(error?.message ?? error ?? ''); const key = Object.keys(MINE_ERRORS).find((k) => text.includes(k)); return key ? MINE_ERRORS[key] : marketErrorText(error); };
  const mineState = { data: null, loading: false, error: '', status: '', busy: false, key: null };
  let mineRoot = null;
  let mineSeq = 0;
  const dayText = (seconds) => new Date(Number(seconds) * 1000).toLocaleDateString('ja-JP', { month: 'numeric', day: 'numeric' });
  const mineKey = () => getListings().map((l) => l.id).join(',');

  async function loadMine() {
    const seq = ++mineSeq;
    mineState.key = mineKey(); mineState.loading = true; mineState.error = '';
    drawMine();
    try {
      const listings = getListings();
      const data = listings.length && mine ? await mine.load(listings) : { using: [], selling: [] };
      if (seq === mineSeq) mineState.data = data;
    } catch (error) {
      if (seq === mineSeq) mineState.error = mineErrorText(error);
    } finally {
      if (seq === mineSeq) { mineState.loading = false; drawMine(); }
    }
  }

  function mineFacts(parts) {
    const p = make('p', 'amv-mine-facts');
    for (const [text, strong] of parts) p.append(make('span', strong ? 'amv-num amv-mine-figure' : 'amv-num', text));
    return p;
  }
  function usingCard(u) {
    const li = make('li', 'amv-mine-card');
    const badges = make('span', 'amv-mine-badges');
    const parts = [];
    if (u.monthly?.active) { badges.append(make('span', 'amv-badge amv-badge-on', '月額')); parts.push([`〜 ${dayText(u.monthly.expiresAt)}`, true]); }
    if (u.channel) {
      badges.append(make('span', `amv-badge${u.channel.status === 'open' ? ' amv-badge-on' : ''}`, u.channel.status === 'open' ? '前払い' : '前払い・締め中'));
      if (u.channel.usable === false) parts.push([`預け入れ ${amount(Number(u.channel.depositAtomic))} USDC`, true], ['この端末では使えません', false]);
      else parts.push([`残高 ${amount(Number(u.channel.remainingAtomic ?? u.channel.depositAtomic))} USDC`, true]);
    }
    if (!u.monthly?.active && !u.channel) badges.append(make('span', 'amv-badge', '都度'));
    if (u.channelError) parts.push(['残高を読めません', false]);
    const spent = Number(u.spentThisMonthAtomic);
    if (spent > 0) parts.push([`今月 ${amount(spent)} USDC`, false]);
    const known = getListings().some((l) => l.id === u.listingId);
    const go = button('amv-btn', '開く', () => open(u.listingId)); go.disabled = !known;
    li.append(make('strong', 'amv-mine-name', u.providerName), badges, mineFacts(parts), go);
    return li;
  }
  function sellingCard(s) {
    const li = make('li', 'amv-mine-card');
    const readable = s.balanceAtomic !== null && s.balanceAtomic !== undefined && !s.error;
    const balance = readable ? Number(s.balanceAtomic) : 0;
    // JPYC と AVAX は、それぞれの単位のまま並べる（合計も換算もしない）。
    const others = (Array.isArray(s.balances) ? s.balances : []).filter((b) => ASSETS[b?.asset] && /^\d{1,30}$/.test(String(b.atomic ?? '')) && BigInt(b.atomic) > 0n);
    const go = button('amv-btn amv-btn-primary', '受け取る', () => collect(s));
    go.disabled = mineState.busy || !readable || (balance <= 0 && others.length === 0);
    const facts = readable ? [...(balance > 0 || others.length === 0 ? [[`受け取れる ${amount(balance)} USDC`, true]] : []), ...others.map((b) => [`受け取れる ${assetPriceText(b.atomic, b.asset)}`, true])] : [['読めません', false]];
    li.append(make('strong', 'amv-mine-name', s.providerName), make('span', 'amv-badge', NETWORK_LABEL[s.network] ?? 'テスト網'),
      mineFacts(facts), go);
    return li;
  }
  async function collect(entry) {
    const listing = getListings().find((l) => entry.listingIds?.includes(l.id));
    if (!listing || !mine || mineState.busy) return;
    mineState.busy = true; mineState.status = 'ウォレットで確認…'; drawMine();
    try {
      const res = await mine.collect(listing);
      const got = (Array.isArray(res?.assets) ? res.assets : []).filter((a) => ASSETS[a?.asset] && /^\d{1,30}$/.test(String(a.sellerAtomic ?? '')) && BigInt(a.sellerAtomic) > 0n).map((a) => assetPriceText(a.sellerAtomic, a.asset));
      mineState.status = `受け取りました ${got.length ? got.join('、') : `${amount(Number(res?.sellerAtomic ?? 0))} USDC`}`;
    } catch (error) {
      mineState.status = mineErrorText(error);
    }
    mineState.busy = false;
    await loadMine();
  }
  function mineSection(title, icon, items, build) {
    const section = make('section', 'amv-mine-section'); section.setAttribute('aria-label', title);
    const head = make('h3', 'amv-mine-title', title);
    if (items.length) head.append(make('span', 'amv-mine-count amv-num', String(items.length)));
    section.append(head);
    if (!items.length) {
      const empty = make('div', 'amv-mine-empty'); empty.append(marketIcon(document, icon), make('span', '', mineState.loading ? '…' : 'まだありません'));
      section.append(empty);
    } else {
      const list = make('ul', 'amv-mine-grid'); for (const item of items) list.append(build(item)); section.append(list);
    }
    return section;
  }
  function drawMine() {
    if (!mineRoot || !MINE_PAGES.has(state.page)) return;
    const data = mineState.data ?? { using: [], selling: [] };
    const head = make('header', 'amv-mine-head-row');
    const refresh = button('amv-back', '', () => void loadMine()); refresh.setAttribute('aria-label', '更新'); refresh.title = '更新'; refresh.disabled = mineState.loading || mineState.busy;
    refresh.append(make('span', 'amv-back-glyph', '↻'));
    head.append(make('h2', 'amv-detail-title', state.page === 'sales' ? '売上' : '購入済み'), refresh);
    const status = make('p', 'amv-plan-status', mineState.error || mineState.status); status.setAttribute('role', 'status');
    const section = state.page === 'sales' ? mineSection('売上', 'selling', data.selling ?? [], sellingCard) : mineSection('購入済み', 'purchased', data.using ?? [], usingCard);
    mineRoot.replaceChildren(head, section, status);
  }
  function renderMine() {
    const root = make('div', 'amv amv-mine');
    mineRoot = make('div', 'amv-mine-body');
    root.append(mineRoot);
    host.replaceChildren(root);
    if (mineState.key !== mineKey()) void loadMine(); else drawMine();
  }

  function open(id) { state.page = 'list'; state.openId = id; render(); }

  function render() {
    host.dataset.page = state.page;
    onPage(state.page);
    if (MINE_PAGES.has(state.page) && mine) { renderMine(); return; }
    mineRoot = null;
    const l = state.openId ? getListings().find((x) => x.id === state.openId) : null;
    if (state.openId && !l) state.openId = null;
    const root = make('div', 'amv');
    if (find) { clearTimeout(find.timer); find = null; }
    if (l) root.append(detail(l));
    else {
      root.append(listView());
    }
    host.replaceChildren(root);
  }

  const showMine = (page = 'purchased') => { state.page = page === 'sales' ? 'sales' : 'purchased'; mineState.key = null; render(); };
  const showList = () => { state.page = 'list'; render(); };
  return { render, open, showMine, showList, state: () => ({ ...state }) };
}
