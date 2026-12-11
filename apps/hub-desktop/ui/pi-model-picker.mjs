const modelId = value => typeof value === 'string' && value.length > 0 && value.length <= 512 && !/[\s\u0000-\u001f\u007f-\u009f<>"'`\\]/u.test(value);
const record = value => !!value && typeof value === 'object' && !Array.isArray(value);
function catalog(value) {
  if (!record(value) || !Array.isArray(value.models) || value.models.length > 4096 || value.models.some(model => !modelId(model))
    || value.default !== undefined && !modelId(value.default)
    || value.ready !== undefined && (!Array.isArray(value.ready) || value.ready.length > 4096 || value.ready.some(model => !modelId(model)))) throw Error('invalid_models');
  const models = [...new Set(value.models)], ready = value.ready === undefined ? null : new Set(value.ready), locations = new Map();
  if (ready && [...ready].some(model => !models.includes(model))) throw Error('invalid_models');
  if (value.locations !== undefined && value.locations !== null) {
    if (!record(value.locations) || Object.keys(value.locations).length > 4096) throw Error('invalid_models');
    for (const [model, location] of Object.entries(value.locations)) {
      if (!modelId(model) || !['local', 'api', 'cli'].includes(location)) throw Error('invalid_models');
      locations.set(model, location);
    }
  }
  // 任意：モデルごとの向く作業の一言（hints）。無い・壊れているときは出さないだけで、一覧は止めない。
  const hints = new Map();
  if (record(value.hints)) for (const [model, hint] of Object.entries(value.hints).slice(0, 4096)) if (modelId(model) && typeof hint === 'string') {
    const clean = hint.replace(/[\u0000-\u001f\u007f-\u009f]/gu, ' ').replace(/\s+/g, ' ').trim();
    if (clean) hints.set(model, [...clean].length > 60 ? `${[...clean].slice(0, 59).join('')}…` : clean);
  }
  const defaultSource = ['env', 'byok', 'local', 'fallback'].includes(value.defaultSource) ? value.defaultSource : null;
  return { models, ready, locations, hints, defaultSource, defaultModel: value.default ?? null };
}

// Popover wiring shared by the model and permission chips: click toggles, an outside press or Escape closes.
// モデル名は最後の名前だけを見せる（OpenCode・OpenRouter の「経路/提供元/モデル」でも短く出す）。全文は title に置く。
export const shortModelName = (model) => String(model ?? '').split('/').filter(Boolean).pop() ?? '';
const routeOf = (model) => String(model ?? '').split('/').slice(0, -1).join('/');

export function bindPopover(document, { trigger, panel, onOpen, canOpen = () => true }) {
  const set = open => {
    if (open === !panel.hidden || open && !canOpen()) return;
    panel.hidden = !open; trigger.setAttribute('aria-expanded', String(open));
    if (open) onOpen?.();
  };
  const toggle = () => set(panel.hidden);
  const outside = event => { if (!panel.hidden && !panel.contains(event.target) && !trigger.contains(event.target)) set(false); };
  const escape = event => { if (event.key === 'Escape' && !panel.hidden) { set(false); trigger.focus(); } };
  trigger.addEventListener('click', toggle); document.addEventListener('pointerdown', outside, true); document.addEventListener('keydown', escape);
  return { open: () => set(true), close: () => set(false), isOpen: () => !panel.hidden,
    destroy() { trigger.removeEventListener('click', toggle); document.removeEventListener('pointerdown', outside, true); document.removeEventListener('keydown', escape); } };
}

/**
 * 権限の窓の「詳しい設定」（検証・複数回の試行・接続・検索）を、開いた状態で見せるべきか。
 * どれかを既定から変えてあるとき、または検証の注意が出ているときは、畳んだまま隠さない。
 */
export function advancedInUse(root) {
  const q = selector => root.querySelector(selector);
  const text = selector => (q(selector)?.value ?? '').trim() !== '';
  const toggled = selector => { const node = q(selector); return !!node && node.checked !== node.defaultChecked; };
  const moved = selector => { const node = q(selector); return !!node && node.selectedIndex > 0; };
  const warning = q('#pi-work-verify-warning');
  return text('#pi-work-verify-program') || text('#pi-work-verify-args') || moved('#pi-work-best-of') || moved('#pi-work-connection')
    || toggled('#pi-work-best-of-confirm') || toggled('#pi-work-fast-check') || toggled('#pi-work-hubpedia-ask') || toggled('#pi-work-web-search')
    || (!!warning && !warning.hidden);
}

const SOURCE_LABELS = { env: '環境設定', byok: '自分の接続', local: 'この端末', fallback: '予備' };
const providerOf = model => model.includes('/') ? model.slice(0, model.indexOf('/')) : 'その他';

export function createPiModelPicker(document, { input, list, refreshButton, status, invoke, ui = null, groupOf = () => null, privacyOf = () => null, market = null, isCurrent = () => true, getContext = () => ({ engine: 'pi', key: 'pi' }) }) {
  let pending = null, destroyed = false, generation = 0, shown = null, showAll = false;
  // 最近選んだモデル（3件まで）。一覧の頭に出して、毎回探さなくて済むようにする。覚えられない環境では出ないだけ。
  const RECENT_KEY = 'hub.ai.recent-models';
  const store = () => { try { return document.defaultView?.localStorage ?? null; } catch { return null; } };
  const recents = () => { try { const value = JSON.parse(store()?.getItem(RECENT_KEY) ?? '[]'); return Array.isArray(value) ? value.filter(modelId).slice(0, 3) : []; } catch { return []; } };
  const remember = model => { if (!modelId(model)) return; try { store()?.setItem(RECENT_KEY, JSON.stringify([model, ...recents().filter(other => other !== model)].slice(0, 3))); } catch { /* 覚えない */ } };
  const popover = ui ? bindPopover(document, { trigger: ui.chip, panel: ui.popover, onOpen: () => { ui.search.value = ''; showAll = false; renderOptions(); ui.search.focus(); } }) : null;
  const syncChip = () => { if (!ui) return; const full = input.value.trim() || shown?.defaultModel || ''; const name = shortModelName(full), clipped = [...name].length > 14 ? `${[...name].slice(0, 13).join('')}…` : name; ui.chipLabel.textContent = full ? clipped : '既定'; ui.chipLabel.title = full; ui.chip.title = full && !input.value.trim() ? ['既定', full, shown?.defaultSource ? SOURCE_LABELS[shown.defaultSource] : '', shown?.hints?.get(full) ?? ''].filter(Boolean).join(' · ') : ''; };
  const pick = model => {
    input.value = model; input.dispatchEvent(new document.defaultView.Event('input', { bubbles: true })); remember(model);
    syncChip(); renderOptions(); popover.close(); ui.chip.focus();
  };
  // AI market (docs/hub-ai-market/DESIGN.md): listed endpoints next to the BYOK and local models, with filters.
  // Picking one first shows the disclosure; nothing is selected unless the user agrees.
  function marketNodes(query) {
    const rows = market.rows(query), active = market.filters();
    const wrap = document.createElement("div"); wrap.className = "piw-model-group"; wrap.setAttribute("role", "group"); wrap.setAttribute("aria-label", "市場");
    const heading = document.createElement("p"); heading.className = "piw-model-group-name"; heading.textContent = "市場（他社の窓口）";
    const bar = document.createElement("div"); bar.className = "piw-model-filters";
    for (const [key, label] of Object.entries(market.filterLabels)) {
      const button = document.createElement("button"); button.type = "button"; button.className = "piw-model-filter"; button.textContent = label;
      button.setAttribute("aria-pressed", String(active.includes(key))); button.dataset.filter = key;
      button.onclick = () => { market.toggle(key); renderOptions(); }; bar.append(button);
    }
    wrap.append(heading, bar);
    for (const entry of rows) {
      const node = document.createElement("button"); node.type = "button"; node.className = "piw-model-option"; node.setAttribute("role", "option");
      node.setAttribute("aria-selected", String(input.value.trim() === entry.ref)); node.dataset.model = entry.ref; node.title = entry.ref;
      const name = document.createElement("span"); name.textContent = entry.label; const small = document.createElement("small"); small.textContent = entry.group + " · " + entry.detail;
      node.append(name, small);
      node.onclick = async () => { if (await market.confirmUse(entry.listing) === true) pick(entry.ref); };
      wrap.append(node);
    }
    return [wrap];
  }
  function renderOptions() {
    if (!ui) return;
    const query = ui.search.value.trim().toLowerCase(), groups = new Map(), nodes = [];
    const row = (model, label, detail) => {
      const node = document.createElement('button'); node.type = 'button'; node.className = 'piw-model-option'; node.setAttribute('role', 'option');
      node.setAttribute('aria-selected', String(input.value.trim() === model)); node.dataset.model = model; node.title = model || label;
      const name = document.createElement('span'); name.textContent = label; node.append(name);
      if (detail) { const small = document.createElement('small'); small.textContent = detail; node.append(small); node.title = `${model || label}\n${detail}`; }
      const hint = shown?.hints?.get(model || shown?.defaultModel);
      if (hint) { const line = document.createElement('small'); line.className = 'piw-model-hint'; line.textContent = hint; node.append(line); node.title = `${node.title}\n${hint}`; }
      node.onclick = () => pick(model); return node;
    };
    // 何も打っていない間は、いま使えるモデルだけを並べる（実機で 1633件中 使えるのは 141件。残りは認証が要り、選んでも動かない）。
    // 名前を打てば全部から探す。認証が要るものは、下の1行で開いたときだけ並べる。
    const selected = input.value.trim();
    const usable = model => shown.ready === null || shown.ready.has(model) || model === selected;
    const whereOf = model => { const place = shown.locations.get(model); return place === 'local' ? 'ローカル' : place === 'api' ? 'API' : place === 'cli' ? 'CLI' : '場所未確認'; };
    const stateOf = model => shown.ready === null ? '認証状態未確認' : shown.ready.has(model) ? '' : '要認証';
    const group = (name, children) => {
      const node = document.createElement('div'); node.className = 'piw-model-group'; node.setAttribute('role', 'group'); node.setAttribute('aria-label', name);
      const heading = document.createElement('p'); heading.className = 'piw-model-group-name'; heading.textContent = name; node.append(heading, ...children); return node;
    };
    let hidden = 0;
    if (!query) {
      nodes.push(row('', shown?.defaultModel ? `既定（${shown.defaultModel}）` : '既定のモデル', ''));
      const recent = recents().filter(model => shown?.ordered.includes(model) && usable(model));
      if (recent.length) nodes.push(group('最近使った', recent.map(model => row(model, shortModelName(model), [routeOf(model), whereOf(model), stateOf(model)].filter(Boolean).join(' · ')))));
    }
    for (const model of shown?.ordered ?? []) if (!query || model.toLowerCase().includes(query)) {
      if (!query && !showAll && !usable(model)) { hidden += 1; continue; }
      const key = groupOf(model) ?? providerOf(model); if (!groups.has(key)) groups.set(key, []);
      groups.get(key).push({ model, privacy: privacyOf(model) || '' });
    }
    for (const [name, entries] of groups) {
      // 同じ提供元の行はデータの扱いの説明が同じなので、行ごとに繰り返さず、見出しの下に1回だけ出す。
      const shared = entries[0].privacy && entries.every(entry => entry.privacy === entries[0].privacy) ? entries[0].privacy : '';
      const rows = entries.map(({ model, privacy }) => row(model, model.endsWith('/default') ? '既定' : shortModelName(model),
        [whereOf(model), stateOf(model), shared ? '' : privacy].filter(Boolean).join(' · ')));
      const node = group(name, rows);
      if (shared) { const note = document.createElement('p'); note.className = 'piw-model-group-note'; note.textContent = shared; note.title = shared; node.firstChild.after(note); }
      nodes.push(node);
    }
    if (!query && (hidden || showAll) && shown?.ready !== null) {
      const more = document.createElement('button'); more.type = 'button'; more.className = 'piw-model-more';
      more.textContent = showAll ? '使えるモデルだけ表示' : `認証が要るモデルも表示（${hidden}件）`;
      more.onclick = () => { showAll = !showAll; renderOptions(); };
      nodes.push(more);
    }
    if (market) nodes.push(...marketNodes(query));
    if (query && !groups.size && !market?.rows(query).length) { const none = document.createElement('p'); none.className = 'meta'; none.textContent = '該当するモデルはありません'; nodes.push(none); }
    ui.options.replaceChildren(...nodes);
  }
  if (ui) { ui.search.addEventListener('input', renderOptions); input.addEventListener('input', syncChip); syncChip(); }
  const initialPlaceholder = input.placeholder, initialTitle = input.title;
  const context = () => {
    const value = getContext();
    if (!record(value) || !['pi', 'dsh'].includes(value.engine) || typeof value.key !== 'string' || value.key.length > 512 || /[\u0000-\u001f\u007f-\u009f]/u.test(value.key)) throw Error('invalid_context');
    return { engine: value.engine, key: value.key };
  };
  const sameContext = captured => { try { const next = context(); return next.engine === captured.engine && next.key === captured.key; } catch { return false; } };
  status.setAttribute('role', 'status'); status.setAttribute('aria-live', 'polite');
  function otherEngine() {
    generation++; list.replaceChildren(); input.placeholder = initialPlaceholder; input.title = initialTitle;
    refreshButton.disabled = true; status.textContent = 'この実行のモデルは自由入力で指定してください。Piのモデル候補は表示しません。';
  }
  function apply(body) {
    const ordered = [...body.models].sort((left, right) => Number(right === body.defaultModel) - Number(left === body.defaultModel) || Number(body.ready?.has(right)) - Number(body.ready?.has(left)) || left.localeCompare(right));
    const option = (model, manual = false) => {
      const node = document.createElement('option'); node.value = model;
      const place = body.locations.get(model), location = place === 'local' ? 'ローカル' : place === 'api' ? 'API' : place === 'cli' ? 'CLI' : '場所未確認';
      const availability = manual || body.ready === null ? '認証状態未確認' : body.ready.has(model) ? '利用可能' : '要認証';
      node.label = `${model} · ${location} · ${availability}`; node.textContent = node.label; return node;
    };
    const nodes = ordered.map(model => option(model));
    // Datalist replacement never assigns input.value: current typing and resumed models survive.
    if (modelId(input.value) && !body.models.includes(input.value)) nodes.push(option(input.value, true));
    list.replaceChildren(...nodes);
    shown = { ordered, locations: body.locations, ready: body.ready, hints: body.hints, defaultSource: body.defaultSource, defaultModel: body.defaultModel }; syncChip(); renderOptions();
    input.placeholder = body.defaultModel ? `既定: ${body.defaultModel}` : initialPlaceholder;
    input.title = body.defaultModel ? `空欄なら ${body.defaultModel} を使用` : '空欄なら既定のモデルを使用';
    status.textContent = `${body.models.length}件のモデル${body.ready === null ? ' · 認証状態未確認' : ` · 利用可能 ${body.ready.size}件`}${body.defaultModel ? ` · 既定: ${body.defaultModel}` : ''}${body.models.length ? '' : ' · モデル名は自由入力できます。'}`;
  }
  function refresh(force = true) {
    if (destroyed || !isCurrent()) return Promise.resolve();
    let captured;
    try { captured = context(); } catch { status.textContent = 'モデルの実行環境を確認できません。'; return Promise.resolve(); }
    if (captured.engine !== 'pi') { otherEngine(); return Promise.resolve(); }
    if (pending) return pending;
    const turn = ++generation;
    refreshButton.disabled = true; status.textContent = 'モデルを再検出しています…'; list.setAttribute('aria-busy', 'true');
    pending = Promise.resolve().then(() => !destroyed && isCurrent() && sameContext(captured) ? invoke('pi_work_models', { refresh: force === true }) : undefined).then(value => {
      if (destroyed || turn !== generation || !isCurrent() || !sameContext(captured)) return;
      apply(catalog(value));
    }).catch(() => {
      if (!destroyed && turn === generation && isCurrent() && sameContext(captured)) status.textContent = 'モデルを再検出できませんでした。一覧と入力を保持しています。更新して再試行してください。';
    }).finally(() => {
      pending = null;
      if (destroyed) return;
      list.setAttribute('aria-busy', 'false');
      let next;
      try { next = context(); } catch { list.replaceChildren(); status.textContent = 'モデルの実行環境を確認できません。'; refreshButton.disabled = false; return; }
      if (next.engine !== 'pi') { otherEngine(); return; }
      refreshButton.disabled = false;
      if (turn !== generation || !isCurrent() || !sameContext(captured)) {
        list.replaceChildren(); input.placeholder = initialPlaceholder; input.title = initialTitle; status.textContent = 'モデル一覧を再検出してください。';
      }
    });
    return pending;
  }
  const clicked = () => { void refresh(true); };
  refreshButton.addEventListener('click', clicked);
  const ready = refresh(false);
  return { refresh, ready, sync: syncChip, destroy() { if (destroyed) return; destroyed = true; popover?.destroy(); generation++; refreshButton.removeEventListener('click', clicked); list.setAttribute('aria-busy', 'false'); refreshButton.disabled = false; } };
}
