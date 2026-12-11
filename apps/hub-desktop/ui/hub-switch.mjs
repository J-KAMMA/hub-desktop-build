// 上の帯の「接続するHub」ボタン（2026-12-07、言語の切り替えがあった場所）。
// いまの表示元（主なHub・追加したHub・すべて）を名前で示し、押すと一覧で切り替える。末尾は「Hubを追加」。
// 言語は 設定 > 外観 の先頭に同じ切り替えがある。

const HUB_ICON = '<svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="3"/><circle cx="5" cy="6" r="2"/><circle cx="19" cy="6" r="2"/><circle cx="12" cy="20" r="2"/><path d="M6.6 7.3 9.6 10M17.4 7.3 14.4 10M12 15v3"/></svg>';
const CHECK = '<svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="m5 12 5 5 9-10"/></svg>';
// P2P：端末どうしの直接のやり取り（Hubを介さない）。Hubの記号とは別の、2つの端末を結ぶ記号。
const P2P_ICON = '<svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="8" width="5" height="8" rx="1.5"/><rect x="16" y="8" width="5" height="8" rx="1.5"/><path d="M8 10h8M16 14H8"/></svg>';
const PLUS ='<svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>';

export const hubHost = (origin) => { try { return new URL(origin).host; } catch { return ''; } };

/** ボタンに出す名前。すべてを選んでいて追加したHubがあるときは「主なHub +N」。 */
export function hubSwitchLabel({ base = '', sources = [], selected = 'all' } = {}) {
  const extra = sources.length;
  if (selected && selected !== 'all') return { text: hubHost(selected) || 'Hub', extra: 0 };
  return { text: hubHost(base) || 'Hub', extra };
}

/** 一覧の行。追加したHubが無ければ「すべて」は出さない。 */
export function hubSwitchRows({ base = '', sources = [], selected = 'all' } = {}) {
  const rows = [];
  if (sources.length) rows.push({ value: 'all', text: 'すべてのHub', current: selected === 'all' });
  if (base) rows.push({ value: base, text: hubHost(base), current: selected === base || (!sources.length && selected === 'all'), primary: true });
  for (const origin of sources) rows.push({ value: origin, text: hubHost(origin), current: selected === origin });
  return rows;
}

/**
 * @param {{ document: Document, network: { hubs(): {base:string,sources:string[],selected:string}, selectFeedHub(v:string): boolean, onHubs(fn:()=>void): ()=>void, manage(): void }, onPicked?: () => void }} options
 */
export function createHubSwitch({ document, network, onPicked = () => {}, onP2p = null, p2pActive = () => false }) {
  const wrap = document.createElement('span');
  wrap.className = 'hub-switch-wrap';
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'hub-switch';
  button.setAttribute('aria-haspopup', 'menu');
  button.setAttribute('aria-expanded', 'false');
  const icon = document.createElement('span');
  icon.className = 'hub-switch-icon';
  icon.innerHTML = HUB_ICON;
  const name = document.createElement('span');
  name.className = 'hub-switch-name';
  name.setAttribute('translate', 'no');
  const count = document.createElement('span');
  count.className = 'hub-switch-count';
  button.append(icon, name, count);
  wrap.append(button);

  const panel = document.createElement('div');
  panel.className = 'hub-switch-menu';
  panel.setAttribute('role', 'menu');
  panel.setAttribute('aria-label', '接続するHub');
  panel.hidden = true;

  function paint() {
    const state = network.hubs();
    const label = hubSwitchLabel(state);
    name.textContent = label.text;
    count.textContent = label.extra ? `+${label.extra}` : '';
    count.hidden = !label.extra;
    const title = `接続するHub: ${label.text}${label.extra ? ` ほか${label.extra}` : ''}`;
    button.setAttribute('aria-label', title);
    button.title = title;
    if (!panel.hidden) paintMenu();
  }
  function paintMenu() {
    const items = hubSwitchRows(network.hubs()).map((row) => {
      const item = document.createElement('button');
      item.type = 'button';
      item.className = 'hub-switch-item';
      item.setAttribute('role', 'menuitemradio');
      item.setAttribute('aria-checked', String(row.current));
      item.dataset.value = row.value;
      const mark = document.createElement('span');
      mark.className = 'hub-switch-check';
      if (row.current) mark.innerHTML = CHECK;
      const text = document.createElement('span');
      text.textContent = row.text;
      if (row.value !== 'all') text.setAttribute('translate', 'no');
      item.append(mark, text);
      item.addEventListener('click', () => { network.selectFeedHub(row.value); close({ restoreFocus: true }); onPicked(row.value); });
      return item;
    });
    // P2P は接続先のHubではなく「場」の選び方。押すとマーケットのP2Pを開く（Hubの絞り込みは変えない）。
    const p2p = onP2p ? document.createElement('button') : null;
    if (p2p) {
      const active = Boolean(p2pActive());
      p2p.type = 'button';
      p2p.className = 'hub-switch-item hub-switch-p2p';
      p2p.setAttribute('role', 'menuitemradio');
      p2p.setAttribute('aria-checked', String(active));
      p2p.setAttribute('aria-label', 'P2P（端末どうしの直接取引）');
      const mark = document.createElement('span');
      mark.className = 'hub-switch-check';
      mark.innerHTML = active ? CHECK : P2P_ICON;
      const label = document.createElement('span');
      label.textContent = 'P2P';
      p2p.append(mark, label);
      p2p.addEventListener('click', () => { close({ restoreFocus: true }); onP2p(); });
    }
    const add = document.createElement('button');
    add.type = 'button';
    add.className = 'hub-switch-item hub-switch-add';
    add.setAttribute('role', 'menuitem');
    const plus = document.createElement('span');
    plus.className = 'hub-switch-check';
    plus.innerHTML = PLUS;
    const addText = document.createElement('span');
    addText.textContent = 'Hubを追加';
    add.append(plus, addText);
    add.addEventListener('click', () => { close(); network.manage(); });
    panel.replaceChildren(...items, ...(p2p ? [p2p] : []), add);
  }
  function place() {
    const r = button.getBoundingClientRect();
    const width = 240;
    const rtl = document.documentElement.dir === 'rtl';
    const left = rtl ? r.right - width : r.left;
    panel.style.left = `${Math.max(8, Math.min(left, document.documentElement.clientWidth - width - 8))}px`;
    panel.style.top = `${Math.round(r.bottom + 4)}px`;
    panel.style.maxHeight = `${Math.max(160, document.documentElement.clientHeight - r.bottom - 16)}px`;
  }
  function open() {
    if (!panel.hidden) return;
    paintMenu();
    document.body.append(panel);
    panel.hidden = false;
    place();
    button.setAttribute('aria-expanded', 'true');
    (panel.querySelector('[aria-checked="true"]') ?? panel.querySelector('.hub-switch-item'))?.focus();
    document.addEventListener('pointerdown', outside, true);
    document.addEventListener('keydown', onKey, true);
  }
  function close({ restoreFocus = false } = {}) {
    if (panel.hidden) return;
    panel.hidden = true;
    panel.remove();
    button.setAttribute('aria-expanded', 'false');
    document.removeEventListener('pointerdown', outside, true);
    document.removeEventListener('keydown', onKey, true);
    if (restoreFocus) button.focus();
  }
  function outside(event) { if (!wrap.contains(event.target) && !panel.contains(event.target)) close(); }
  function onKey(event) {
    if (event.key === 'Escape') { event.stopPropagation(); close({ restoreFocus: true }); return; }
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
    const items = [...panel.querySelectorAll('.hub-switch-item')];
    const at = items.indexOf(document.activeElement);
    event.preventDefault();
    items[event.key === 'ArrowDown' ? Math.min(at + 1, items.length - 1) : Math.max(at - 1, 0)]?.focus();
  }
  button.addEventListener('click', () => { if (panel.hidden) open(); else close(); });
  const off = network.onHubs(paint);
  paint();
  return { element: wrap, button, open, close, refresh: paint, dispose: () => { off(); close(); } };
}
