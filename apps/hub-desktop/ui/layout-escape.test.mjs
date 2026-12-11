import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { escapeClosesLayoutOverlay } from './layout-escape.mjs';

const base = { key: 'Escape', defaultPrevented: false, dialogOpen: false, targetInDialog: false, railOpen: false, railDocked: false, focusInRail: false, sidebarOverlayOpen: false };
const closes = (patch) => escapeClosesLayoutOverlay({ ...base, ...patch });

test('Esc on the page does not remove the docked right panel; Esc inside it does', () => {
  assert.equal(closes({ railOpen: true, railDocked: true, focusInRail: false }), false);
  assert.equal(closes({ railOpen: true, railDocked: true, focusInRail: true }), true);
});

test('floating overlays (1040 and narrower) still close on Esc from anywhere', () => {
  assert.equal(closes({ railOpen: true, railDocked: false }), true);
  assert.equal(closes({ sidebarOverlayOpen: true }), true);
  assert.equal(closes({ railOpen: true, railDocked: true, sidebarOverlayOpen: true }), true);
});

test('nothing closes without an open panel, on other keys, when handled, or while a dialog is open', () => {
  assert.equal(closes({}), false);
  assert.equal(closes({ key: 'Enter', railOpen: true, railDocked: false }), false);
  assert.equal(closes({ defaultPrevented: true, railOpen: true, railDocked: false }), false);
  assert.equal(closes({ dialogOpen: true, railOpen: true, railDocked: false }), false);
  assert.equal(closes({ targetInDialog: true, railOpen: true, railDocked: false }), false);
});

test('app.js routes the Esc handler through the helper with the docked breakpoint', () => {
  const source = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  assert.match(source, /import \{ escapeClosesLayoutOverlay \} from "\.\/layout-escape\.mjs"/);
  assert.match(source, /escapeClosesLayoutOverlay\(\{[\s\S]*?railDocked: matchMedia\("\(min-width: 1041px\)"\)\.matches[\s\S]*?focusInRail:/);
  assert.doesNotMatch(source, /event\.key === "Escape" && !event\.defaultPrevented && !document\.querySelector\("dialog\[open\]"\)/);
});
