// 画面の文言の翻訳エンジン（Web と Desktop で共有。正本は apps/hub/lib/ui-i18n/engine.mjs、
// Desktop の apps/hub-desktop/ui/i18n.mjs は scripts/sync-ui-i18n.mjs が作る写し。直接編集しない）。
// 元の文言は日本語のまま書き、表示のときに辞書で置き換える。置き換えるのは、辞書にある UI の文言と完全に一致する文字だけ。
// 利用者が書いた中身（投稿・名前・題）は訳さない。文字のノードは作り直さず nodeValue だけを書き換える（React のノードを壊さない）。
// 辞書: { exact: {日本語: 訳}, patterns: [[正規表現(文字列かRegExp), 置換, 旗?]], scoped: [[セレクタ, {日本語: 訳}]] }
export const LOCALE_KEY = 'hub.desktop.locale';
// apps/hub/lib/i18n.ts の HUB_LOCALES と同じ並び（テストで照合する）。名前は各言語での自称。
export const LOCALES = Object.freeze([
  ['ja', '日本語'], ['en', 'English'], ['ko', '한국어'], ['zh-CN', '简体中文'], ['es', 'Español'], ['pt-BR', 'Português (Brasil)'], ['fr', 'Français'],
  ['de', 'Deutsch'], ['id', 'Bahasa Indonesia'], ['hi', 'हिन्दी'], ['ar', 'العربية'], ['ru', 'Русский'], ['tr', 'Türkçe'], ['vi', 'Tiếng Việt'], ['th', 'ไทย'],
]);
export const RTL_LOCALES = Object.freeze(['ar']);
export const DEFAULT_LOCALE = 'ja';
const JAPANESE = /[぀-ヿ㐀-鿿]/;
export const ATTRS = Object.freeze(['title', 'aria-label', 'placeholder', 'alt', 'data-short-label']);
// 利用者が書いた中身の入れ物。中の文字は、UI の文言と同じ字面でも訳さない。
// 汎用の印: translate="no" / data-user-content / data-i18n-skip。後半は Desktop のクラス名。Web の入れ物は apps/hub 側が userContent で足す。
export const USER_CONTENT = [
  '[translate="no"]', '[data-user-content]', '[data-i18n-skip]', '[contenteditable="true"]', '[contenteditable=""]', 'textarea', 'pre', 'code',
  '.post-body', '.post-author', '.post-handle', '.thread-row-title', '.thread-head-row > h3', '.thread-post', '.sidebar-detail-current',
  '.community-card-name', '.community-card-desc', '.community-head-name', '.community-head-desc', '.community-row-title', '.nav-community-name',
  '.article-title', '.article-reader-body', '.browser-bookmark-row', '.sidebar-tab', '.rail-chat-message', '.message-body', '.profile-name', '.profile-bio',
  '.mh-song-title', '.mh-song-meta', '.mw-art-letter', '.piw-history-list', '.piw-title', '.piw-messages', '.card.history', '.community-card-icon', '.nav-community-face', '.community-head-icon', '.post-avatar', '.thread-tags',
].join(', ');

export const normalizeLocale = (value) => (LOCALES.some(([id]) => id === value) ? value : DEFAULT_LOCALE);
export const isRtl = (locale) => RTL_LOCALES.includes(locale);
export function loadLocale(storage, key = LOCALE_KEY) { try { return normalizeLocale(storage?.getItem(key)); } catch { return DEFAULT_LOCALE; } }
export function saveLocale(storage, locale, key = LOCALE_KEY) { try { storage?.setItem(key, normalizeLocale(locale)); return true; } catch { return false; } }

// 数の単位。{0}万・{0}億（日本語の短い数）は、その言語の短い数（13K・1,3 тыс.）に書き換える。
const COUNT_WORD = /^(\d[\d,.]*)(万|億)$/;
const UNIT_SCALE = { 万: 1e4, 億: 1e8 };
function localizeCount(text, locale) {
  const m = COUNT_WORD.exec(text);
  if (!m || !locale) return text;
  const value = Number(m[1].replaceAll(',', '')) * UNIT_SCALE[m[2]];
  if (!Number.isFinite(value)) return text;
  try { return new Intl.NumberFormat(locale, { notation: 'compact', maximumFractionDigits: 1 }).format(value); } catch { return text; }
}
// 固定の字が 2 字に満たない型は弱い（「{0}の{1}」「{0}へ」）。強い型のあと、「分類 件数」の形の前では使わない。
function isWeakSource(source) {
  let letters = 0, depth = 0, inClass = false;
  for (let i = 0; i < source.length; i += 1) {
    const ch = source[i];
    if (ch === '\\') { i += 1; if (depth === 0 && !inClass && !/[A-Za-z0-9]/.test(source[i] ?? '')) letters += /\p{L}/u.test(source[i] ?? '') ? 1 : 0; continue; }
    if (inClass) { if (ch === ']') inClass = false; continue; }
    if (ch === '[') inClass = true;
    else if (ch === '(') depth += 1;
    else if (ch === ')') depth = Math.max(0, depth - 1);
    else if (depth === 0 && /\p{L}/u.test(ch)) letters += 1;
  }
  return letters < 2;
}

/**
 * 辞書から、1つの文言を訳す関数を作る。訳が無ければ null。前後の空白はそのまま残す。空の訳は無いものとして扱う。
 * locale（任意）: 「2.2万」を、その言語の短い数へ直すのに使う。
 * 型に当たったら、捕獲した部分が辞書の完全な項目なら、それも訳す（「{0}をすべて再生」の {0} が「人気」など）。
 */
export function createTranslator({ exact = {}, patterns = [], scoped = [] } = {}, { locale = null } = {}) {
  const table = new Map(Object.entries(exact).filter(([, value]) => typeof value === 'string' && value.trim() !== ''));
  const compiled = patterns.map(([source, replacement, flags]) => {
    const text = source instanceof RegExp ? source.source : source;
    return [source instanceof RegExp ? source : new RegExp(source, flags ?? ''), replacement, isWeakSource(text)];
  });
  const applyPattern = (pattern, replacement, core) => core.replace(pattern, (...args) => {
    const rest = args.slice(1);
    const groupCount = rest.findIndex((x) => typeof x === 'number');
    const groups = rest.slice(0, groupCount).map((g) => (typeof g !== 'string' ? '' : table.has(g) ? table.get(g) : localizeCount(g, locale)));
    return replacement.replace(/\$(\$|[1-9])/g, (_, d) => (d === '$' ? '$' : (groups[Number(d) - 1] ?? '')));
  });
  const counted = (core) => {
    // 「分類 件数」（雑談 13 / ポップ 1.3万）の形：前の言葉が辞書にあれば、数だけそのまま（万・億はその言語の短い数へ）。
    const m = core.match(/^(.+?) (\d[\d,.]*(?:万|億)?)$/);
    return m && table.has(m[1]) ? table.get(m[1]) + ' ' + localizeCount(m[2], locale) : null;
  };
  // scoped: [[セレクタ, { 日本語: 訳 }]]。同じ日本語でも置き場で訳が変わる文言（共有＝Share / Shared）。要素がそのセレクタの中にあるときだけ使う。
  return (text, element = null) => {
    if (typeof text !== 'string' || !JAPANESE.test(text)) return null;
    const core = text.trim();
    if (!core) return null;
    const lead = text.slice(0, text.indexOf(core)), tail = text.slice(text.indexOf(core) + core.length);
    if (element?.closest) for (const [selector, entries] of scoped) if (Object.hasOwn(entries, core) && element.closest(selector)) return lead + entries[core] + tail;
    if (table.has(core)) return lead + table.get(core) + tail;
    let weak = null;
    for (const [pattern, replacement, isWeak] of compiled) {
      if (!pattern.test(core)) continue;
      if (isWeak) { weak ??= [pattern, replacement]; continue; }
      return lead + applyPattern(pattern, replacement, core) + tail;
    }
    const withCount = counted(core);
    if (withCount !== null) return lead + withCount + tail;
    return weak ? lead + applyPattern(weak[0], weak[1], core) + tail : null;
  };
}

/**
 * 文書に訳を当て続ける。locale が ja のあいだは何もしない。
 * dictionaries: { en: { exact, patterns, scoped } }。無い言語は loadDictionary(locale) → Promise<辞書> で読む（遅延読み込み）。
 * root: 走査と監視の根（既定は <html>。Web は <body>）。userContent: 訳さない入れ物のセレクタ。
 * canTouch(要素): false の要素はまだ触らず数えるだけ（Web は React の水和が済むまで待つ。refresh() が残数を返す）。
 * 戻り値: { locale(), setLocale(), ready, refresh(), source(node), sourceAttr(), missing(), dispose() }。ready は最初の1周が済んだら解決する。
 */
export function installI18n({ document, storage = null, dictionaries = {}, locale = loadLocale(storage), loadDictionary = null, localeKey = LOCALE_KEY, root = null, userContent = USER_CONTENT, canTouch = null }) {
  const view = document.defaultView;
  const scope = root ?? document.documentElement;
  const dicts = { ...dictionaries };
  let current = normalizeLocale(locale);
  let translate = null;
  const textSource = new WeakMap(), textShown = new WeakMap(); // 文字のノード → 元の日本語／当てた訳
  const attrSource = new WeakMap(), attrShown = new WeakMap(); // 要素 → { 属性: 値 }
  const touchedText = new Set(), touchedElements = new Set();
  const missing = new Set();
  let deferred = 0;
  const skipped = (element) => Boolean(element?.closest?.(userContent));

  const applyText = (node) => {
    if (!translate) return;
    const value = node.nodeValue;
    if (textShown.get(node) === value) return; // 自分が当てた訳
    const parent = node.parentElement;
    if (!parent || parent.tagName === 'SCRIPT' || parent.tagName === 'STYLE' || parent.tagName === 'NOSCRIPT' || skipped(parent)) return;
    if (canTouch && !canTouch(parent)) { if (JAPANESE.test(value)) deferred += 1; return; }
    const next = translate(value, parent);
    if (next === null) { if (JAPANESE.test(value)) missing.add(value.trim()); textSource.delete(node); textShown.delete(node); return; }
    textSource.set(node, value); textShown.set(node, next); touchedText.add(new view.WeakRef(node));
    node.nodeValue = next;
  };
  const applyAttrs = (element) => {
    if (!translate || !element.hasAttribute) return;
    for (const name of ATTRS) {
      if (!element.hasAttribute(name)) continue;
      const value = element.getAttribute(name);
      if (attrShown.get(element)?.[name] === value) continue;
      if (skipped(element)) continue;
      if (canTouch && !canTouch(element)) { if (JAPANESE.test(value)) deferred += 1; continue; }
      const next = translate(value, element);
      if (next === null) { if (JAPANESE.test(value)) missing.add(value.trim()); continue; }
      // CSS が日本語の aria-label で要素を選ぶ所のために、元の値を data-ja-label に残す。
      if (name === 'aria-label') element.setAttribute('data-ja-label', value);
      attrSource.set(element, { ...attrSource.get(element), [name]: value });
      attrShown.set(element, { ...attrShown.get(element), [name]: next });
      touchedElements.add(new view.WeakRef(element));
      element.setAttribute(name, next);
    }
  };
  // <title> は body の外にあるので別に扱う。「タイムライン | Hub」のように " | " で区切った各部分を辞書で訳す。
  let titleSource = null, titleShown = null;
  const applyTitle = () => {
    if (!translate) return;
    const value = document.title;
    if (titleShown !== null && value === titleShown) return;
    const next = value.split(' | ').map((part) => translate(part, null) ?? part).join(' | ');
    if (next === value) return;
    titleSource = value; titleShown = next;
    document.title = next;
  };
  const restoreTitle = () => {
    if (titleShown !== null && document.title === titleShown) document.title = titleSource;
    titleSource = null; titleShown = null;
  };
  const prune = () => {
    if (touchedText.size + touchedElements.size < 4000) return;
    for (const ref of touchedText) if (!ref.deref()?.isConnected) touchedText.delete(ref);
    for (const ref of touchedElements) if (!ref.deref()?.isConnected) touchedElements.delete(ref);
  };
  const walk = (start) => {
    if (!translate || !start) return;
    prune();
    if (start.nodeType === 3) { applyText(start); return; }
    if (start.nodeType !== 1) return;
    applyAttrs(start);
    const walker = document.createTreeWalker(start, 0x1 | 0x4);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) { if (node.nodeType === 3) applyText(node); else applyAttrs(node); }
  };
  const restore = () => {
    restoreTitle();
    for (const ref of touchedText) { const node = ref.deref(); if (node && textSource.has(node) && textShown.get(node) === node.nodeValue) node.nodeValue = textSource.get(node); if (node) { textSource.delete(node); textShown.delete(node); } }
    for (const ref of touchedElements) {
      const element = ref.deref(); if (!element) continue;
      const source = attrSource.get(element) ?? {}, shown = attrShown.get(element) ?? {};
      for (const name of Object.keys(source)) if (element.getAttribute(name) === shown[name]) element.setAttribute(name, source[name]);
      element.removeAttribute('data-ja-label');
      attrSource.delete(element); attrShown.delete(element);
    }
    touchedText.clear(); touchedElements.clear();
  };
  const observer = view.MutationObserver ? new view.MutationObserver((records) => {
    if (!translate) return;
    for (const record of records) {
      if (record.type === 'characterData') applyText(record.target);
      else if (record.type === 'attributes') applyAttrs(record.target);
      else for (const node of record.addedNodes) walk(node);
    }
  }) : null;
  observer?.observe(scope, { subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: [...ATTRS] });
  // 画面遷移で Next が <title> を書き換えたときも訳す。
  const titleObserver = view.MutationObserver && document.head ? new view.MutationObserver(() => applyTitle()) : null;
  titleObserver?.observe(document.head, { subtree: true, childList: true, characterData: true });

  const stamp = () => { const html = document.documentElement; html.setAttribute('lang', current); html.setAttribute('dir', isRtl(current) ? 'rtl' : 'ltr'); };
  const needsLoad = (value) => value !== DEFAULT_LOCALE && !dicts[value] && Boolean(loadDictionary);
  const apply = () => { translate = current === DEFAULT_LOCALE ? null : createTranslator(dicts[current], { locale: current }); missing.clear(); stamp(); walk(scope); applyTitle(); };
  // 辞書が揃っていれば同期で、無ければ読み込んでから当てる。読み込み中に言語が変わったら古い方は捨てる。
  const activate = (value) => {
    if (!needsLoad(value)) { apply(); return Promise.resolve(current); }
    stamp();
    return Promise.resolve().then(() => loadDictionary(value)).catch(() => ({})).then((dictionary) => { dicts[value] = dictionary ?? {}; if (current === value) apply(); return current; });
  };
  const ready = activate(current);
  return {
    locale: () => current,
    ready,
    /** 画面全体をもう一度走査する。まだ触れなかった（canTouch が false だった）文言の数を返す。 */
    refresh() { deferred = 0; walk(scope); return deferred; },
    /** 辞書が読み込み済みなら同期で切り替えて現在の言語を返す。読み込みが要るときは完了で解決する Promise を返す（待たなくてもよい）。 */
    setLocale(next) {
      const value = normalizeLocale(next);
      if (value === current) return current;
      restore();
      translate = null;
      current = value;
      saveLocale(storage, current, localeKey);
      const pending = needsLoad(value);
      const done = activate(value);
      return pending ? done : current;
    },
    /** 画面の文字で判断している所のために、要素の元の日本語を返す。 */
    source(node) {
      if (!node) return '';
      if (node.nodeType === 3) return textSource.get(node) ?? node.nodeValue;
      let out = '';
      const walker = document.createTreeWalker(node, 0x4);
      for (let text = walker.nextNode(); text; text = walker.nextNode()) out += textSource.get(text) ?? text.nodeValue;
      return out;
    },
    sourceAttr: (element, name) => attrSource.get(element)?.[name] ?? element?.getAttribute?.(name) ?? null,
    /** 訳が無くて日本語のまま出た文言（辞書を足すときの材料）。 */
    missing: () => [...missing],
    dispose() { observer?.disconnect(); titleObserver?.disconnect(); restore(); },
  };
}

/** 設定の「表示」に置く言語の行。選ぶとすぐ切り替わり、保存する。言語の名前そのものは訳さない。 */
export function createLanguageSetting({ document, i18n }) {
  const row = document.createElement('div');
  row.className = 'setting-row appearance-group language-setting';
  row.dataset.setting = '言語';
  row.dataset.keywords = '言語 language english 英語 日本語 japanese ' + LOCALES.map(([, name]) => name).join(' ');
  const text = document.createElement('span');
  text.className = 'setting-text';
  const label = document.createElement('span'); label.className = 'setting-label'; label.textContent = '言語';
  const desc = document.createElement('span'); desc.className = 'setting-desc'; desc.textContent = '画面の文言の言語です。投稿や名前など、書かれた中身は変わりません。';
  text.append(label, desc);
  const control = document.createElement('span');
  control.className = 'setting-control segmented language-options';
  control.setAttribute('role', 'radiogroup');
  control.setAttribute('aria-label', '言語');
  const buttons = new Map();
  const sync = () => { for (const [id, button] of buttons) { const on = i18n.locale() === id; button.setAttribute('aria-checked', String(on)); button.classList.toggle('on', on); } };
  for (const [id, name] of LOCALES) {
    const button = document.createElement('button');
    button.type = 'button';
    button.setAttribute('role', 'radio');
    button.setAttribute('translate', 'no');
    button.dataset.locale = id;
    button.lang = id;
    button.textContent = name;
    button.addEventListener('click', () => { i18n.setLocale(id); sync(); });
    buttons.set(id, button);
    control.append(button);
  }
  sync();
  row.append(text, control);
  return row;
}
