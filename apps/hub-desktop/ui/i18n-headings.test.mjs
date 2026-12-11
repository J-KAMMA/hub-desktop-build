import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { installI18n } from './i18n.mjs';
import { keepHeadingSources } from './i18n-headings.mjs';
const { JSDOM } = createRequire(new URL('../../../package.json', import.meta.url))('jsdom');

const dictionaries = { ar: { exact: { '通知': 'الإشعارات', '設定': 'الإعدادات' } }, de: { exact: { '通知': 'Mitteilungen', '設定': 'Einstellungen' } } };
const html = '<body><nav><strong id="nav-n">通知</strong></nav><section id="view-notifications" hidden><h2 class="page-title">通知</h2></section><section id="view-settings" hidden><h2 class="page-title">設定</h2></section></body>';

// What app.js setView does: it copies the sidebar label (already translated) into the heading.
const openLikeTheApp = (document, view, label) => { document.querySelector(`#view-${view} .page-title`).textContent = label; };

test('headings the app rewrote in Arabic go back to Japanese, and are translated again for the next language', async (t) => {
  const dom = new JSDOM(html, { pretendToBeVisual: true });
  t.after(() => dom.window.close());
  const { document } = dom.window;
  const i18n = installI18n({ document, locale: 'ja', dictionaries });
  keepHeadingSources({ document, i18n });
  const title = (view) => document.querySelector(`#view-${view} .page-title`).textContent;

  i18n.setLocale('ar');
  assert.equal(document.querySelector('#nav-n').textContent, 'الإشعارات');
  openLikeTheApp(document, 'notifications', document.querySelector('#nav-n').textContent);
  openLikeTheApp(document, 'settings', 'الإعدادات');
  await new Promise((resolve) => setTimeout(resolve, 10));

  i18n.setLocale('ja');
  assert.equal(title('notifications'), '通知', 'hidden heading is Japanese again');
  assert.equal(title('settings'), '設定');

  i18n.setLocale('de');
  assert.equal(title('notifications'), 'Mitteilungen', 'and a third language translates it from the source');
  openLikeTheApp(document, 'notifications', 'Mitteilungen');
  i18n.setLocale('ar');
  assert.equal(title('notifications'), 'الإشعارات', 'a heading the app wrote in German becomes Arabic');
});

test('choosing the current language again leaves translated headings alone', (t) => {
  const dom = new JSDOM(html, { pretendToBeVisual: true });
  t.after(() => dom.window.close());
  const { document } = dom.window;
  const i18n = installI18n({ document, locale: 'ar', dictionaries });
  keepHeadingSources({ document, i18n });
  assert.equal(document.querySelector('#view-settings .page-title').textContent, 'الإعدادات');
  i18n.setLocale('ar');
  assert.equal(document.querySelector('#view-settings .page-title').textContent, 'الإعدادات');
});

test('without the helper the engine leaves an app-written heading in the old language (the audited bug)', async (t) => {
  const dom = new JSDOM(html, { pretendToBeVisual: true });
  t.after(() => dom.window.close());
  const { document } = dom.window;
  const i18n = installI18n({ document, locale: 'ar', dictionaries });
  openLikeTheApp(document, 'settings', 'الإعدادات');
  await new Promise((resolve) => setTimeout(resolve, 10));
  i18n.setLocale('ja');
  assert.equal(document.querySelector('#view-settings .page-title').textContent, 'الإعدادات');
});

test('app.js installs the helper right after the engine', () => {
  const source = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  assert.match(source, /window\.__hubI18n = hubI18n;\s*keepHeadingSources\(\{ document, i18n: hubI18n \}\);/);
});
