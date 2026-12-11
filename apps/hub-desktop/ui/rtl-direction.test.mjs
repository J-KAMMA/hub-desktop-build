import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

// 2026-12-02 画面監査（ar）。配置の実測は scripts/check-desktop-rtl.mjs。ここは、直した所が戻らないための静的な見張り。
const read = (name) => readFileSync(new URL(`./${name}`, import.meta.url), 'utf8');
const strip = (css) => css.replace(/\/\*[\s\S]*?\*\//g, '');

test('rtl.css mirrors the direction icons under html[dir="rtl"] and uses no colour', () => {
  const css = strip(read('rtl.css'));
  for (const selector of ['#toolbar-back', '#toolbar-forward', '#rail-expand-toggle', '.mh-pager-btn > .mh-chevron-icon', '#view-ai .piw-crumb']) {
    assert.ok(css.includes(selector), `${selector} is mirrored`);
  }
  assert.ok(css.split('}').filter((rule) => rule.trim()).every((rule) => rule.includes('html[dir="rtl"]')), 'every rule is scoped to rtl');
  assert.match(css, /transform:\s*scaleX\(-1\)/);
  assert.doesNotMatch(css, /#[0-9a-f]{3,8}\b|rgb|hsl|\bwhite\b|\bblack\b/i);
});

test('rtl.css is linked before icon-buttons.css, which must stay the last stylesheet', () => {
  const html = read('index.html');
  const rtl = html.indexOf('href="./rtl.css"');
  assert.ok(rtl > 0);
  assert.ok(rtl < html.indexOf('href="./icon-buttons.css"'));
});

test('the shell uses logical properties for the sides that must flip (reserve for the window controls, menu glyph, toolbar)', () => {
  const shell = strip(read('desktop-shell.css'));
  assert.match(shell, /\.rail-activity-head \{[^}]*padding-inline-end:\s*max\(/);
  assert.doesNotMatch(shell, /\.rail-activity-head \{[^}]*padding-right/);
  assert.match(shell, /#rail-expand-toggle \{[^}]*padding-inline-start:\s*18px/);
  assert.match(shell, /#hub-shell \.app-toolbar \{[^}]*padding-inline-end:\s*var\(--window-controls-w\)/);
  assert.match(shell, /#toolbar-rail \{ margin-inline-end:/);
  assert.match(shell, /#hub-shell > \.window-strip \{[^}]*inset-inline-end:\s*0/);
  assert.match(shell, /\.window-controls \{[^}]*padding:\s*0;/); // Windows 11 caption buttons sit flush with the window edge
});

test('rows and menus align to the start, not to the left', () => {
  assert.doesNotMatch(strip(read('music-home.css')), /text-align:\s*left/);
  assert.match(read('styles.css'), /\.inner-nav-item\{[^}]*text-align:start/);
  assert.doesNotMatch(strip(read('profile-view.css')), /text-align:\s*left/);
});

test('the music pager scrolls toward the start of the shelf in rtl (scrollLeft runs the other way)', () => {
  const source = read('music-home.mjs');
  assert.match(source, /dir === 'rtl' \? -1 : 1/);
});
