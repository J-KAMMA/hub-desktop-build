// UI language chip (2026-12-03). One control, same look in the top strip and at the top of settings > display:
// a globe and the current code (JA, EN...). It opens a searchable list. Two clicks from any screen: chip, language.
// The language names stay in their own language and are never translated (translate="no").
import { LOCALES } from './i18n.mjs';
import { ENGLISH_NAMES, JA_NAMES, LANGUAGE_KEYWORDS } from './language-names.data.mjs';

export const languageCode = (id) => String(id).split('-')[0].toUpperCase();

/** Locales whose name, code, English name or Japanese name contains the query (case-insensitive). Empty query: all. */
export function filterLocales(query, locales = LOCALES) {
  const q = String(query ?? '').trim().toLowerCase();
  if (!q) return [...locales];
  return locales.filter(([id, name]) => [id, name, ENGLISH_NAMES[id] ?? '', JA_NAMES[id] ?? ''].some((part) => part.toLowerCase().includes(q)));
}

const GLOBE = '<svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 5h8M7 3v2M4.5 5c.6 3 2.6 5.4 5.5 7M9.5 5c-.6 3-2.6 5.4-5.5 7"/><path d="m12.5 20 4-9 4 9M14 17h5"/></svg>';

/**
 * @param {{ document: Document, i18n: { locale(): string, setLocale(id: string): unknown }, variant?: 'toolbar' | 'row' }} options
 * @returns {{ element: HTMLElement, button: HTMLButtonElement, open(): void, close(): void, refresh(): void }}
 */
export function createLanguageChip({ document, i18n, variant = 'toolbar' }) {
  const wrap = document.createElement('span');
  wrap.className = `lang-chip-wrap lang-chip-wrap--${variant}`;
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'lang-chip';
  button.setAttribute('aria-haspopup', 'listbox');
  button.setAttribute('aria-expanded', 'false');
  button.setAttribute('aria-label', '言語');
  button.title = '言語';
  const glyph = document.createElement('span');
  glyph.className = 'lang-chip-icon';
  glyph.innerHTML = GLOBE;
  const code = document.createElement('span');
  code.className = 'lang-chip-code';
  code.setAttribute('translate', 'no');
  button.append(glyph, code);

  const panel = document.createElement('div');
  panel.className = 'lang-popover';
  panel.hidden = true;
  const search = document.createElement('input');
  search.type = 'search';
  search.className = 'lang-popover-search';
  search.placeholder = '検索';
  search.setAttribute('aria-label', '言語');
  search.autocomplete = 'off';
  search.spellcheck = false;
  search.maxLength = 40;
  const list = document.createElement('div');
  list.className = 'lang-popover-list';
  list.setAttribute('role', 'listbox');
  list.setAttribute('aria-label', '言語');
  panel.append(search, list);
  wrap.append(button);

  const paintCode = () => { code.textContent = languageCode(i18n.locale()); };
  function paintList() {
    const current = i18n.locale();
    const rows = filterLocales(search.value);
    list.replaceChildren(...rows.map(([id, name]) => {
      const item = document.createElement('button');
      item.type = 'button';
      item.className = 'lang-popover-item';
      item.setAttribute('role', 'option');
      item.setAttribute('aria-selected', String(id === current));
      item.setAttribute('translate', 'no');
      item.dataset.locale = id;
      item.lang = id;
      item.textContent = name;
      item.addEventListener('click', () => { pick(id); });
      return item;
    }));
  }
  function place() {
    const r = button.getBoundingClientRect();
    const width = 220;
    const rtl = document.documentElement.dir === 'rtl';
    const left = rtl ? r.right - width : r.left;
    panel.style.left = `${Math.max(8, Math.min(left, document.documentElement.clientWidth - width - 8))}px`;
    panel.style.top = `${Math.round(r.bottom + 4)}px`;
    panel.style.maxHeight = `${Math.max(160, document.documentElement.clientHeight - r.bottom - 16)}px`;
  }
  function open() {
    if (!panel.hidden) return;
    search.value = '';
    paintList();
    document.body.append(panel);
    panel.hidden = false;
    place();
    button.setAttribute('aria-expanded', 'true');
    search.focus();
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
  function pick(id) { void i18n.setLocale(id); paintCode(); close({ restoreFocus: true }); }
  function outside(event) { if (!wrap.contains(event.target) && !panel.contains(event.target)) close(); }
  function onKey(event) {
    if (event.key === 'Escape') { event.stopPropagation(); close({ restoreFocus: true }); }
  }
  search.addEventListener('input', paintList);
  search.addEventListener('keydown', (event) => {
    if (event.key === 'Enter') { event.preventDefault(); const first = list.querySelector('.lang-popover-item'); if (first) pick(first.dataset.locale); }
    else if (event.key === 'ArrowDown') { event.preventDefault(); list.querySelector('.lang-popover-item')?.focus(); }
  });
  list.addEventListener('keydown', (event) => {
    const items = [...list.querySelectorAll('.lang-popover-item')];
    const at = items.indexOf(document.activeElement);
    if (event.key === 'ArrowDown') { event.preventDefault(); items[Math.min(at + 1, items.length - 1)]?.focus(); }
    else if (event.key === 'ArrowUp') { event.preventDefault(); if (at <= 0) search.focus(); else items[at - 1].focus(); }
  });
  button.addEventListener('click', () => { if (panel.hidden) open(); else close(); });
  paintCode();
  new MutationObserver(paintCode).observe(document.documentElement, { attributes: true, attributeFilter: ['lang'] });
  return { element: wrap, button, open, close, refresh: paintCode };
}

/** Settings > display, first row: the chip with its label. No explanatory sentence. */
export function createLanguageRow({ document, i18n }) {
  const row = document.createElement('div');
  row.className = 'setting-row appearance-group language-setting';
  row.dataset.setting = '言語';
  row.dataset.keywords = LANGUAGE_KEYWORDS + ' ' + LOCALES.map(([, name]) => name).join(' ');
  const text = document.createElement('span');
  text.className = 'setting-text';
  const label = document.createElement('span');
  label.className = 'setting-label';
  label.textContent = '言語';
  text.append(label);
  const control = document.createElement('span');
  control.className = 'setting-control';
  const chip = createLanguageChip({ document, i18n, variant: 'row' });
  control.append(chip.element);
  row.append(text, control);
  return { element: row, chip };
}
