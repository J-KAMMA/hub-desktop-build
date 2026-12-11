import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
const read=name=>readFileSync(new URL(name,import.meta.url),'utf8');
const html=read('./index.html'),tabs=read('./browser-vertical-tabs.css'),bar=read('./browser-bookmark-bar.css');

test('the bookmark bar is a row of the page column, not of the sidebar',()=>{
  const view=html.slice(html.indexOf('id="view-browser"'),html.indexOf('</section>',html.indexOf('id="view-browser"')));
  assert.match(view,/id="browser-bookmark-bar"/);
  assert.doesNotMatch(html.slice(html.indexOf('<aside'),html.indexOf('</aside>')),/browser-bookmark-bar/);
  assert.doesNotMatch(bar,/position\s*:\s*(absolute|fixed)/);
});
test('the overlaid tab column opens at the same top as the narrow strip, over the bookmark bar (2026-11-21)',()=>{
  assert.doesNotMatch(tabs,/has\(#browser-bookmark-bar[^{]*\.sidebar\s*\{[^}]*margin-top/, 'opening must not push the column below the bar');
  assert.doesNotMatch(tabs,/\.browser-tabs-peek-open[^{]*#sidebar-resizer\s*\{[^}]*--tap-compact/);
  assert.match(tabs,/\.browser-tabs-peek-open #sidebar-tabs \{ padding:var\(--space-2\) var\(--space-1\)/, 'same top and left inset as the narrow strip');
  assert.match(bar,/\.browser-bookmark-row \{[^}]*height:calc\(var\(--tap-compact\) \+ 4px\)/);
  const shell=read('./desktop-shell.css');
  assert.doesNotMatch(shell,/tap-compact\) - 5px/, 'the opened column is not shortened by the bar row either');
  assert.match(shell,/\.browser-tabs-peek:not\(\.browser-tabs-overlay-unavailable\) \.sidebar:not\(#_\):not\(#_\) \{\s*margin-top: 0;\s*height: calc\(100vh - var\(--toolbar-height\)\);/);
});
