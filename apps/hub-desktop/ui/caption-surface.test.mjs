import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';

const read = f => readFileSync(new URL(f, import.meta.url), 'utf8');
const shell = read('./desktop-shell.css');
const tokens = read('./tokens.css');
const post = read('./unified-post.css');
const composer = read('./unified-composer.mjs');

test('caption strip is painted with the rail-head surface while the right rail is open (no dark block behind the close button)', () => {
  const line = shell.split('\n').find(l => /#hub-shell\.rail-open > \.window-strip[^{]*\{/.test(l));
  assert.ok(line, 'rail-open rule for .window-strip exists');
  assert.match(line, /linear-gradient\(var\(--material-sidebar\), var\(--material-sidebar\)\), var\(--bg\)/);
  assert.doesNotMatch(line, /#[0-9a-f]{3,8}\b|rgba?\(|hsla?\(|\bwhite\b|\bblack\b/i, 'semantic tokens only');
  assert.match(line, /(:not\(#_\)){3,}/, 'wins over the transparent base rule');
});

test('base strip stays transparent when the rail is closed (the bar itself shows through)', () => {
  assert.match(shell, /#hub-shell > \.window-strip \{[^}]*background: transparent;/);
});

test('close hover colour is kept', () => {
  assert.match(shell, /window-control-close:hover \{ background: var\(--caption-close-bg\)/);
});

test('modal scrim is translucent and the composer does not override it with an opaque surface', () => {
  const m = tokens.match(/--sc-overlay: color-mix\(in srgb, var\(--bg\) (\d+)%, transparent\);/);
  assert.ok(m, '--sc-overlay is a bg mix');
  assert.ok(Number(m[1]) < 60, 'scrim alpha below 0.6');
  assert.doesNotMatch(post, /#post-compose-dialog[^{]*::backdrop/);
});

test('composer toolbar: the illustration tool has its own icon, not the image icon', () => {
  assert.match(composer, /addTool\("image", "image"/);
  assert.match(composer, /addTool\("illust", "palette"/);
});
