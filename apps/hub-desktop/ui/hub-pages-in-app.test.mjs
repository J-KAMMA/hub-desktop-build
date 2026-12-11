import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

// 2026-12-12 (owner-approved): Hub web pages open in the app's own browser, in a tab of the separate Hub
// profile, not in the OS default browser. These tests pin the call sites that used to hand Hub pages to
// `open_external`.
const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8').replace(/\r\n/g, '\n');
const app = read('./app.js');
const lib = read('../src-tauri/src/lib.rs');

test('openHubPage goes through browser_open_hub, and the open request enters the browser as a Hub tab', () => {
  assert.match(app, /function openHubPage\(url\) \{ return invoke\("browser_open_hub", \{ url \}\); \}/);
  assert.match(app, /event\.payload\?\.hub === true && typeof url === "string"\) return void enterBrowser\(url, \{\}, \{ hub: true \}\)/);
  assert.match(app, /async function enterBrowser\(url, history = \{\}, \{ hub = false \} = \{\}\) \{\n  const external=!hub&&/);
});

test('no Hub page, approval, shared link or blocked Hub address reaches open_external', () => {
  const lines = app.split('\n').filter((line) => line.includes('open_external'));
  for (const line of lines) {
    for (const hubMarker of ['hub_origin', 'hubOrigin', 'approvalUrl', 'blockedUrl', '/posts/', '/market/', 'draftEditorPath']) {
      assert.ok(!line.includes(hubMarker), `open_external next to ${hubMarker}: ${line.trim().slice(0, 160)}`);
    }
  }
  // Shared references: a Hub (this or another) opens a Hub tab; a modifier-click on another site goes outside.
  assert.match(app, /invoke\(target\.origin===origin\?'browser_open_hub':'open_external',\{url:target\.href\}\)/);
  assert.match(app, /if\(target\.origin!==origin\) return await invoke\('browser_open_hub',\{url:target\.href\}\);/);
  // Post-body links: a Hub address opens a Hub tab; only a modifier-click on another site goes outside.
  assert.match(app, /if\(hubHost\)return void openHubPage\(href\)\.catch\(\(\)=>undefined\);/);
  assert.doesNotMatch(app, /if\(hubHost\)return void invoke\("open_external"/);
  // What is left are links to other sites (seller terms, carrier tracking, remote posts, sources, OpenAPI,
  // music links) and explicit modifier-clicks or 「既定のブラウザで開く」 on non-Hub links.
  assert.ok(lines.length <= 13, `unexpected new open_external uses: ${lines.length}`);
  for (const call of ['openHubWebPath', 'openStoreGame']) {
    const start = app.indexOf(`async function ${call}(`);
    assert.ok(start >= 0, call);
    const body = app.slice(start, app.indexOf('\n}\n', start));
    assert.ok(body.includes('openHubPage(') && !body.includes('open_external'), call);
  }
});

test('the rail context menu offers a Hub tab for Hub links and the OS browser only for other sites', () => {
  const start = app.indexOf('const hub = (() => { try { const url = new URL(link);');
  const block = app.slice(start, app.indexOf('"-",', start));
  assert.match(block, /hub \? openHubPage\(link\)/);
  assert.match(block, /if \(!hub\) items\.push\(\{ label: "既定のブラウザで開く"/);
});

test('device-link approval and the other-Hub link open a Hub tab, not a separate window or the OS browser', () => {
  for (const name of ['async fn open_account_approval(', 'async fn remote_hub_account_connect(']) {
    const start = lib.indexOf(name);
    assert.ok(start >= 0, name);
    const body = lib.slice(start, lib.indexOf('\n}\n', start));
    assert.ok(body.includes('browser_window::open_hub_page(&app, &url)'), name);
    assert.ok(!body.includes('WebviewWindowBuilder') && !body.includes('open_external'), name);
  }
  assert.ok(lib.includes('browser_window::browser_open_hub,'), 'command registered');
});
