import test from 'node:test';
import assert from 'node:assert/strict';
import { JSDOM } from 'jsdom';
import { LOCALES } from './i18n.mjs';
import { createLanguageChip, createLanguageRow, filterLocales, languageCode } from './language-chip.mjs';

function fixture(locale = 'ja') {
  const dom = new JSDOM('<!doctype html><html lang="ja"><body><div id="host"></div></body></html>', { pretendToBeVisual: true });
  const { document } = dom.window;
  globalThis.MutationObserver ??= dom.window.MutationObserver;
  const calls = [];
  let current = locale;
  const i18n = { locale: () => current, setLocale: (id) => { calls.push(id); current = id; } };
  return { dom, document, i18n, calls };
}

test('the code is the language part, upper case', () => {
  assert.equal(languageCode('ja'), 'JA');
  assert.equal(languageCode('zh-CN'), 'ZH');
  assert.equal(languageCode('pt-BR'), 'PT');
});

test('filtering matches own name, code, English and Japanese names', () => {
  assert.equal(filterLocales('').length, LOCALES.length);
  assert.deepEqual(filterLocales('korea').map(([id]) => id), ['ko']);
  assert.deepEqual(filterLocales('韓国').map(([id]) => id), ['ko']);
  assert.deepEqual(filterLocales('한국').map(([id]) => id), ['ko']);
  assert.deepEqual(filterLocales('zh').map(([id]) => id), ['zh-CN']);
  assert.deepEqual(filterLocales('ARABIC').map(([id]) => id), ['ar']);
  assert.deepEqual(filterLocales('nothing-matches'), []);
});

test('chip: one click opens a searchable list, one click on a language switches it', () => {
  const f = fixture();
  const chip = createLanguageChip({ document: f.document, i18n: f.i18n });
  f.document.querySelector('#host').append(chip.element);
  assert.equal(chip.button.textContent.trim(), 'JA');
  assert.equal(chip.button.getAttribute('aria-label'), '言語');
  assert.equal(f.document.querySelector('.lang-popover'), null, 'closed: no list in the page');
  chip.button.click();
  const panel = f.document.querySelector('.lang-popover');
  assert.ok(panel && !panel.hidden);
  assert.equal(f.document.activeElement, panel.querySelector('input'), 'the search field has the focus');
  assert.equal(panel.querySelectorAll('.lang-popover-item').length, LOCALES.length);
  assert.equal(chip.button.getAttribute('aria-expanded'), 'true');
  panel.querySelector('input').value = 'deu';
  panel.querySelector('input').dispatchEvent(new f.dom.window.Event('input'));
  assert.deepEqual([...panel.querySelectorAll('.lang-popover-item')].map((n) => n.dataset.locale), ['de']);
  panel.querySelector('.lang-popover-item').click();
  assert.deepEqual(f.calls, ['de']);
  assert.equal(chip.button.textContent.trim(), 'DE');
  assert.equal(f.document.querySelector('.lang-popover'), null, 'closed after picking');
  f.dom.window.close();
});

test('chip: Enter in the search field picks the first match and Escape closes', () => {
  const f = fixture();
  const chip = createLanguageChip({ document: f.document, i18n: f.i18n });
  f.document.querySelector('#host').append(chip.element);
  chip.open();
  const input = f.document.querySelector('.lang-popover input');
  input.value = 'fr'; input.dispatchEvent(new f.dom.window.Event('input'));
  input.dispatchEvent(new f.dom.window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  assert.deepEqual(f.calls, ['fr']);
  chip.open();
  f.document.dispatchEvent(new f.dom.window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  assert.equal(f.document.querySelector('.lang-popover'), null);
  f.dom.window.close();
});

test('the settings row is a label and the chip only: no flat list of 15 buttons, no sentence', () => {
  const f = fixture();
  const { element } = createLanguageRow({ document: f.document, i18n: f.i18n });
  f.document.querySelector('#host').append(element);
  assert.equal(element.querySelector('.setting-label').textContent, '言語');
  assert.equal(element.querySelector('.setting-desc'), null);
  assert.equal(element.querySelectorAll('button').length, 1);
  f.dom.window.close();
});
