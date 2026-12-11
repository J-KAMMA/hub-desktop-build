// The window buttons follow the Windows 11 caption buttons (owner 2026-12-06).
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';

const read = (f) => readFileSync(new URL(`./${f}`, import.meta.url), 'utf8');
const html = read('index.html');
const app = read('app.js');
const shell = read('desktop-shell.css').replace(/\/\*[\s\S]*?\*\//g, '');
const block = (selector) => new RegExp(`${selector.replace(/[.*+?^${}()|[\]\\>]/g, '\\$&')}\\s*\\{([^}]*)\\}`).exec(shell)?.[1] ?? '';
const BASE = '#hub-shell > .window-strip .window-controls > .window-control';

test('three buttons with Windows 11 glyphs and Japanese labels', () => {
  const strip = /<div class="window-strip"[^>]*>([\s\S]*?)<\/div>\s*<\/div>/.exec(html)[1];
  const expect = { 'window-minimize': ['最小化', 'E921'], 'window-maximize': ['最大化', 'E922'], 'window-close': ['閉じる', 'E8BB'] };
  for (const [id, [label, glyph]] of Object.entries(expect)) {
    const button = new RegExp(`<button id="${id}"[^>]*>([\\s\\S]*?)</button>`).exec(strip);
    assert.ok(button, id);
    assert.match(button[0], new RegExp(`aria-label="${label}" title="${label}"`));
    assert.match(button[1], new RegExp(`class="caption-glyph"[^>]*>&#x${glyph};<`));
    assert.doesNotMatch(button[1], /<svg/);
  }
  assert.match(strip, /id="window-close" class="window-control window-control-close"/);
});

test('shape: 46px wide, full strip height, flush, square, no gap', () => {
  assert.match(shell, /--caption-btn-w:\s*46px/);
  const b = block(BASE);
  assert.match(b, /width:\s*var\(--caption-btn-w\)/);
  assert.match(b, /height:\s*100%/);
  assert.match(b, /border-radius:\s*0/);
  assert.match(b, /padding:\s*0/);
  const group = block('#hub-shell .window-strip .window-controls');
  assert.match(group, /gap:\s*0/);
  assert.match(group, /padding:\s*0/);
  assert.match(group, /margin:\s*0/);
  assert.match(block('#hub-shell > .window-strip .window-controls > .window-control .caption-glyph'), /font:\s*10px\/1 "Segoe Fluent Icons", "Segoe MDL2 Assets"/);
});

test('shared icon-button rules no longer touch the window controls', () => {
  assert.doesNotMatch(read('icon-buttons.css'), /window-control/);
  assert.doesNotMatch(read('styles.css'), /\.window-control/);
});

test('colours are semantic tokens: hover/pressed, caption-close red, muted when inactive', () => {
  assert.match(block(`${BASE}:hover`), /background:\s*var\(--interactive\)/);
  assert.match(block(`${BASE}:active`), /background:\s*var\(--interactive-hover\)/);
  assert.match(block(`${BASE}.window-control-close:hover`), /background:\s*var\(--caption-close-bg\);\s*color:\s*var\(--caption-close-fg\)/);
  assert.match(block(`${BASE}.window-control-close:active`), /color-mix\(in srgb, var\(--caption-close-bg\)[^;]*var\(--caption-close-fg\)\)/);
  assert.match(shell, /\.window-strip\.window-inactive[^{]*\{\s*color:\s*var\(--muted\)/);
  const caption = shell.split('\n').filter((line) => /window-control|window-strip\.window-inactive/.test(line)).join('\n');
  assert.doesNotMatch(caption, /#[0-9a-f]{3,8}\b|rgba?\(|hsla?\(|\bwhite\b|\bblack\b/i);
});

test('maximize switches to the restore glyph and label; close keeps closing the window', () => {
  assert.match(app, /maximized \? "元に戻す" : "最大化"/);
  assert.match(app, /textContent = maximized \? "\\uE923" : "\\uE922"/);
  assert.match(app, /mainWindow\.onResized\(updateMaximize\)/);
  assert.match(app, /#window-close"\)\.onclick = \(\) => void mainWindow\.close\(\)/);
  assert.match(app, /window\.addEventListener\("blur", markActive\)/);
});

test('double-click, right-click and Alt+Space reach the window menu', () => {
  assert.match(app, /event\.detail === 2 \? mainWindow\.toggleMaximize\(\)/);
  assert.match(app, /event\.altKey && event\.code === "Space"/);
  assert.match(app, /addEventListener\("contextmenu"/);
  assert.match(app, /invoke\("window_system_menu"/);
  // The empty top bar is the main drag area, so it must open the menu too.
  assert.match(app, /const dragZones = "[^"]*.app-toolbar[^"]*"/);
  const rust = readFileSync(new URL('../src-tauri/src/system_menu.rs', import.meta.url), 'utf8');
  assert.match(rust, /GetSystemMenu/);
  assert.match(rust, /WM_SYSCOMMAND/);
  assert.match(readFileSync(new URL('../src-tauri/src/lib.rs', import.meta.url), 'utf8'), /system_menu::window_system_menu,/);
});
