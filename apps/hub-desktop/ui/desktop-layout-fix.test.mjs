import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';

// 2026-12-10 UI audit (docs/ui-audit-2026-12-10/desktop.md), findings 1, 2, 3, 6 and 8. The measured proof (elementFromPoint at the toggle's
// centre, dead scroll, overlaps, at 720/900/1040/1280/1920/2560 in ja/de/ar) is scripts/ui-layout-measure.mjs; these keep the causes from returning.
const read = (name) => readFileSync(new URL(`./${name}`, import.meta.url), 'utf8');
const strip = (css) => css.replace(/\/\*[\s\S]*?\*\//g, '');
const css = strip(read('desktop-layout-fix.css'));
const rule = (selector) => {
  const start = css.indexOf(selector);
  assert.ok(start >= 0, `${selector} is styled`);
  return css.slice(css.indexOf('{', start) + 1, css.indexOf('}', start));
};

test('the layout-fix stylesheet is linked after the shell sheets and before icon-buttons.css (which stays last)', () => {
  const html = read('index.html');
  const fix = html.indexOf('href="./desktop-layout-fix.css"');
  assert.ok(fix > html.indexOf('href="./desktop-shell.css"'));
  assert.ok(fix > html.indexOf('href="./browser-finish.css"'));
  assert.ok(fix < html.indexOf('href="./icon-buttons.css"'));
});

test('finding 2: no window-size boundary leaves exactly the minimum window width (720) on the narrow rules', () => {
  const offenders = [];
  for (const name of readdirSync(new URL('.', import.meta.url)).filter((file) => file.endsWith('.css'))) {
    strip(read(name)).split('\n').forEach((line, index) => {
      if (line.includes('@container')) return; // container queries measure the panel, not the window
      if (/\(\s*min-width:\s*721px\s*\)/.test(line) || /\(\s*max-width:\s*720px\s*\)/.test(line)) offenders.push(`${name}:${index + 1}`);
    });
  }
  assert.deepEqual(offenders, []);
  for (const name of ['app.js', 'browser-workspace.mjs']) assert.doesNotMatch(read(name), /\(\s*(min-width:\s*721px|max-width:\s*720px)\s*\)/, name);
  // Both sides of the boundary exist: desktop from 720, the phone-sized rules up to 719.
  assert.match(read('styles.css'), /@media\(min-width:720px\) and \(max-width:1040px\)/);
  assert.match(read('styles.css'), /@media\(max-width:719px\)/);
});

test('finding 1: the centred bar starts after the leading group (menu, back/forward, Hub, right-panel toggle) and ends before the trailing group', () => {
  const root = rule('#hub-shell {');
  assert.match(root, /--omni-w-eff:\s*max\(120px, min\(var\(--omni-w\), calc\(100vw - var\(--omni-lead, \d+px\) - var\(--omni-trail\)\)\)\)/);
  assert.match(root, /--omni-start:\s*clamp\(var\(--omni-lead, \d+px\), calc\(50% - var\(--omni-w-eff\) \/ 2\), calc\(100vw - var\(--omni-trail\) - var\(--omni-w-eff\)\)\)/);
  const bar = rule('#hub-shell .app-toolbar #toolbar-search-form:not(#_):not(#_),');
  assert.match(bar, /inset-inline-start:\s*var\(--omni-start\)/, 'logical, so right-to-left mirrors');
  assert.match(bar, /transform:\s*none/);
  assert.match(bar, /width:\s*var\(--omni-w-eff\)/);
  assert.match(css, /#hub-shell\.browser-active #view-browser #browser-form:not\(#_\):not\(#_\)/, 'the address bar uses the same start and width');
  assert.match(css, /--omni-trail:\s*calc\(var\(--window-controls-w\) \+ 156px \+ 24px\)/, 'the browser view keeps the room of its button group');
  // The toggle sits before the page name so its box is part of the leading group (no loop with the page name's max-width).
  assert.match(css, /#toolbar-rail:not\(#_\) \{ order: 2; \}/);
  assert.match(css, /\.toolbar-location:not\(#_\):not\(#_\):not\(#_\) \{ order: 3; \}/);
});

test('finding 1: app.js measures the leading group from the real boxes and re-measures when it resizes', () => {
  const source = read('app.js');
  assert.match(source, /querySelector\("\.toolbar-navigation"\), header\.querySelector\("#toolbar-hub"\), header\.querySelector\("#toolbar-rail"\)\]\.map\(box\)/);
  assert.match(source, /setProperty\("--omni-lead"/);
  assert.match(source, /new ResizeObserver\(\(\) => placeBrowserStrip\(\)\)/);
  // native-column.test.mjs runs the slice from `const desktopShell` to `async function travelToolbar`; its first ResizeObserver must stay the column one.
  const slice = source.slice(source.indexOf('const desktopShell = document.querySelector(".app-shell");'), source.indexOf('async function travelToolbar(direction)'));
  assert.doesNotMatch(slice.slice(0, slice.indexOf('const columnKeys')), /new ResizeObserver/);
});

test('finding 1: in right-to-left the browser buttons sit on the window-controls side, not under the address bar', () => {
  assert.match(css, /\[dir="rtl"\] #hub-shell\.browser-active:not\(\.rail-open\) #view-browser \.browser-strip:not\(#_\):not\(#_\):not\(#_\) \{ left: calc\(var\(--window-controls-w\) \+ var\(--space-2\)\); \}/);
});

test('finding 3: below 1041 wide the Hub name in the browser view shrinks to its icon (kept for assistive tech), so the address bar never sits under it', () => {
  const name = css.indexOf('#hub-shell.browser-active .toolbar-hub .hub-switch .hub-switch-name');
  const block = css.slice(css.lastIndexOf('@media (max-width: 1040px)', name), css.indexOf('\n}', name));
  assert.match(block, /#hub-shell\.browser-active \.toolbar-hub \.hub-switch \.hub-switch-name/);
  assert.match(block, /clip-path:\s*inset\(50%\)/);
  assert.doesNotMatch(block, /display:\s*none/);
});

test('finding 6: the leading group has one width on a normal page and in the browser view, so the Hub name does not jump', () => {
  assert.match(rule('#hub-shell .app-toolbar .toolbar-navigation:not(#_)'), /min-width:\s*200px/);
});

test('finding 6: lists that fill after a read reserve their final footprint', () => {
  assert.match(rule('#hub-shell #rail-wallet .rail-wallet-panels:not(#_)'), /min-height:\s*\d+px/);
  assert.match(rule('#hub-shell #view-notifications #notifications-list:not(#_)'), /min-height:\s*\d+px/);
  assert.match(rule('#hub-shell #view-me .me-links:not(#_)'), /min-height:\s*\d+px/);
});

test('finding 8: the column handles have a hit area of at least 8px and a visible keyboard ring; the rule uses semantic tokens only', () => {
  const width = /width:\s*(\d+)px/.exec(rule('#hub-shell .column-resizer[role="separator"][aria-orientation="vertical"]:not(#_):not(#_):not(#_)'));
  assert.ok(width && Number(width[1]) >= 8, 'hit area');
  const ring = rule('#hub-shell .column-resizer:not(#_):not(#_):not(#_):focus-visible');
  assert.match(ring, /outline:\s*var\(--focus-ring-width\) solid var\(--focus-ring\)/);
  assert.doesNotMatch(css, /#[0-9a-f]{3,8}\b|rgb|hsl|\bwhite\b(?!-)|\bblack\b/i, 'no raw colour');
  // shadcn-base.css is the rule that made the separator 1px wide; this sheet has to come after it.
  assert.match(read('shadcn-base.css'), /\[role="separator"\]\[aria-orientation="vertical"\]:not\(#_\) \{ width: 1px;/);
  assert.ok(read('index.html').indexOf('desktop-layout-fix.css') > read('index.html').indexOf('shadcn-base.css'));
});

test('finding 8: arrow keys already resize the handles (keyboard resize exists)', () => {
  assert.match(read('app.js'), /handle\.addEventListener\("keydown"[\s\S]{0,300}ArrowRight/);
});

// Round 2 (docs/ui-audit-2026-12-10/desktop.md, "Re-measure"), N1 and N3. Measured by scripts/ui-layout-measure.mjs: #browser-url 288 / 380 / 520 / 518 / 898 wide at 720 / 900 / 1040 / 1280 / 1920.
test('N1/N3: the browser view gives the address bar priority', () => {
  assert.match(rule('#hub-shell.browser-active .app-toolbar #toolbar-search-form:not(#_):not(#_):not(#_)'), /display:\s*none/, 'the hidden search form no longer keeps a box under the address bar');
  const narrow = css.slice(css.lastIndexOf('@media (max-width: 1040px)'), css.indexOf('@media (max-width: 800px)'));
  assert.match(narrow, /#toolbar-hub:not\(#_\):not\(#_\):not\(#_\) \{ display: none; \}/);
  assert.match(narrow, /#browser-downloads[\s\S]*#browser-protection[\s\S]*display:\s*none/);
  assert.match(narrow, /--omni-trail:\s*calc\(var\(--window-controls-w\) \+ 2 \* 36px/, 'the trailing room matches the two buttons that stay');
  const tiny = css.slice(css.indexOf('@media (max-width: 800px)'));
  assert.match(tiny, /#browser-fav[\s\S]*#browser-ai[\s\S]*display:\s*none/);
  assert.match(tiny, /--omni-trail:\s*calc\(var\(--window-controls-w\) \+ 36px/);
  assert.match(tiny, /\.toolbar-navigation:not\(#_\):not\(#_\) \{ min-width: 0; \}/);
  // What was hidden stays reachable: downloads and site permissions are in the browser menu, the right-panel toggle is hidden in the browser view anyway.
  assert.match(read('browser-panels.mjs'), /button\('ダウンロード', showDownloads\), button\('サイト権限', showPermissions\)/);
  assert.match(read('styles.css'), /\.app-shell\.browser-active #toolbar-rail\{display:none\}/);
});

test('item 3: the DOM column handle is deliberately pointer-events:none under the native splitter, and keeps focus, ring and keyboard', () => {
  const app = read('app.js');
  const at = app.indexOf('.style.pointerEvents = payload[name] ?');
  assert.ok(at > 0);
  assert.match(app.slice(at - 900, at), /native_shell_resize\.rs/, 'the audit note points at the native handle');
  assert.match(read('index.html'), /id="rail-resizer" class="column-resizer" role="separator" tabindex="0"/);
  assert.match(read('index.html'), /id="sidebar-resizer" class="column-resizer" role="separator" tabindex="0"/);
  assert.match(app, /handle\.addEventListener\("keydown"[\s\S]{0,700}Home[\s\S]{0,60}End/);
  assert.match(app, /if \(document\.activeElement === handle \|\| /, 'the native splitter steps aside while the DOM handle has focus');
});