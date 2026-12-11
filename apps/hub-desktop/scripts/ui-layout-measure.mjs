// Hub Desktop layout meter. Measurement only; never edits UI.
// Loads ui/index.html with a stubbed Tauri bridge and reports, per width and language,
// toolbar hit-testing, dead scroll, browser top bar overlap and layout shift.
// Usage: node apps/hub-desktop/scripts/ui-layout-measure.mjs [--widths 720,900] [--langs ja,de,ar] [--json]
import {chromium} from 'playwright';
import {readFile} from 'node:fs/promises';
import {fileURLToPath} from 'node:url';
import path from 'node:path';

const here = path.dirname(fileURLToPath(import.meta.url));
const ui = process.env.UI_DIR ? path.resolve(process.env.UI_DIR) : path.resolve(here, '../ui');
const origin = 'http://127.0.0.1:9879';
const args = process.argv.slice(2);
const opt = (name, dflt) => (args.includes(name) ? args[args.indexOf(name) + 1] : dflt);
const WIDTHS = opt('--widths', '720,900,1040,1280,1920,2560').split(',').map(Number);
const LANGS = opt('--langs', 'ja,de,ar').split(',');
const HEIGHT = 800;

function installMock() {
  window.__TAURI__ = {event: {listen: async () => () => {}}, core: {invoke: async (name, a = {}) => {
    if (['desktop_account_status', 'poll_desktop_account'].includes(name)) return {state: 'registered', deviceId: 'd', keyThumbprint: 'a'.repeat(43)};
    if (name === 'hub_origin') return 'https://synthetic.invalid';
    if (name === 'desktop_build_mode') return 'development';
    if (name === 'hub_social_stream') return {version: 1, filter: a.filter, scope: a.scope, viewerId: 'v', signedIn: true, items: [], hasMore: false, nextCursor: null, failures: []};
    if (['dev_history', 'dev_agents', 'list_games', 'pi_work_list'].includes(name)) return [];
    return null;
  }}};
}

export async function openPage(browser, {width, lang}) {
  const page = await browser.newPage({viewport: {width, height: HEIGHT}});
  await page.route('**/*', async route => {
    const url = new URL(route.request().url());
    if (url.origin !== origin) { await route.abort(); return; }
    const p = url.pathname === '/' ? 'index.html' : url.pathname.slice(1);
    try {
      const body = await readFile(path.join(ui, p));
      await route.fulfill({body, contentType: /\.(mjs|js)$/.test(p) ? 'text/javascript' : p.endsWith('.css') ? 'text/css' : p.endsWith('.svg') ? 'image/svg+xml' : p.endsWith('.json') ? 'application/json' : 'text/html'});
    } catch { await route.fulfill({status: 404, body: ''}); }
  });
  await page.addInitScript(installMock);
  await page.addInitScript(() => {
    window.__cls = {total: 0, nodes: {}};
    try {
      new PerformanceObserver(list => {
        for (const e of list.getEntries()) {
          if (e.hadRecentInput) continue;
          window.__cls.total += e.value;
          for (const s of e.sources || []) { const n = s.node; const k = n && n.nodeType === 1 ? (n.id ? '#' + n.id : n.tagName.toLowerCase() + '.' + String(n.className).split(' ')[0]) : '?'; window.__cls.nodes[k] = (window.__cls.nodes[k] || 0) + e.value; }
        }
      }).observe({type: 'layout-shift', buffered: true});
    } catch {}
  });
  await page.addInitScript(l => { try { localStorage.setItem('hub.desktop.locale', l); } catch {} }, lang);
  await page.goto(origin);
  await page.waitForTimeout(1500);
  // The real window has no OS caption: show the app-drawn window controls like the installed build does.
  await page.evaluate(() => { document.querySelector('#hub-shell > .window-strip')?.removeAttribute('hidden'); window.dispatchEvent(new Event('resize')); });
  await page.waitForTimeout(300);
  return page;
}

const hit = (page, sel) => page.evaluate(s => {
  const el = document.querySelector(s);
  if (!el) return {missing: true};
  const r = el.getBoundingClientRect();
  if (!r.width || !r.height) return {hidden: true};
  const pts = [[0.5, 0.5], [0.15, 0.5], [0.85, 0.5]].map(([fx, fy]) => {
    const top = document.elementFromPoint(r.left + r.width * fx, r.top + r.height * fy);
    return top === el || el.contains(top);
  });
  return {x: Math.round(r.left), w: Math.round(r.width), centreHit: pts[0], allHit: pts.every(Boolean)};
}, sel);

async function measure(page) {
  const out = {};
  out.rail = await hit(page, '#toolbar-rail');
  out.dead = await page.evaluate(() => document.documentElement.scrollHeight - innerHeight);
  out.vscroll = await page.evaluate(() => innerWidth - document.documentElement.clientWidth);
  out.toolbarOverlap = await page.evaluate(() => {
    const ids = ['#toolbar-hub', '#toolbar-search-form', '#toolbar-rail', '#toolbar-sidebar'];
    const rs = ids.map(i => [i, document.querySelector(i)?.getBoundingClientRect()]).filter(([, r]) => r && r.width);
    const hits = [];
    for (let i = 0; i < rs.length; i++) for (let j = i + 1; j < rs.length; j++) {
      const w = Math.min(rs[i][1].right, rs[j][1].right) - Math.max(rs[i][1].left, rs[j][1].left);
      const h = Math.min(rs[i][1].bottom, rs[j][1].bottom) - Math.max(rs[i][1].top, rs[j][1].top);
      if (w > 1 && h > 1) hits.push(rs[i][0] + '&' + rs[j][0] + ':' + Math.round(w) + 'px');
    }
    return hits;
  });
  return out;
}

const clsReset = page => page.evaluate(() => { window.__cls.total = 0; window.__cls.nodes = {}; });
const clsRead = page => page.evaluate(() => ({total: Math.round(window.__cls.total * 1000) / 1000, nodes: window.__cls.nodes}));

async function browserBar(page) {
  await clsReset(page);
  await page.evaluate(() => { document.querySelector('[data-view="browser"]')?.click(); });
  await page.waitForTimeout(500);
  page.__enterCls = await clsRead(page);
  return page.evaluate(() => {
    const q = s => document.querySelector(s);
    const rect = s => { const r = q(s)?.getBoundingClientRect(); return r && r.width ? r : null; };
    const url = rect('#browser-url'), hub = rect('#view-browser .hub-switch, .toolbar-hub .hub-switch, #toolbar-hub');
    const ids = ['#browser-scheme', '#browser-url', '#toolbar-hub', '#toolbar-rail', '#browser-protection', '#browser-fav', '#browser-ai'];
    const rs = ids.map(i => [i, rect(i)]).filter(([, r]) => r);
    const hits = [];
    for (let i = 0; i < rs.length; i++) for (let j = i + 1; j < rs.length; j++) {
      const w = Math.min(rs[i][1].right, rs[j][1].right) - Math.max(rs[i][1].left, rs[j][1].left);
      const h = Math.min(rs[i][1].bottom, rs[j][1].bottom) - Math.max(rs[i][1].top, rs[j][1].top);
      if (w > 1 && h > 1) hits.push(rs[i][0] + '&' + rs[j][0] + ':' + Math.round(w));
    }
    return {active: document.getElementById('hub-shell')?.classList.contains('browser-active'), urlW: url ? Math.round(url.width) : null, hubW: hub ? Math.round(hub.width) : null, overlaps: hits};
  }).then(r => ({...r, cls: page.__enterCls}));
}

async function railBrowser(page) {
  // Browser view first, then the wallet mark of the right column (the last mark) opens the docked panel beside it.
  await page.evaluate(() => { document.querySelector('[data-view="browser"]')?.click(); });
  await page.waitForTimeout(500);
  await page.evaluate(() => { const marks = [...document.querySelectorAll('.rail-mark')]; marks.at(-1)?.click(); });
  await page.waitForTimeout(600);
  const m = await browserBar(page);
  const rail = await page.evaluate(() => document.getElementById('hub-shell').classList.contains('rail-open'));
  return {...m, rail};
}

if (import.meta.url === new URL(process.argv[1], 'file:///').href || process.argv[1]?.endsWith('ui-layout-measure.mjs')) {
  const browser = await chromium.launch({channel: 'msedge', headless: true});
  const rows = [];
  for (const lang of LANGS) for (const width of WIDTHS) {
    const page = await openPage(browser, {width, lang});
    const m = await measure(page);
    m.browser = await browserBar(page);
    rows.push({lang, width, ...m});
    await page.close();
    if (width >= 1041) {
      const p2 = await openPage(browser, {width, lang});
      rows[rows.length - 1].railBrowser = await railBrowser(p2);
      await p2.close();
    }
  }
  await browser.close();
  if (args.includes('--json')) console.log(JSON.stringify(rows, null, 1));
  else for (const r of rows) console.log(`${r.lang} ${String(r.width).padStart(4)} rail:${r.rail.hidden ? 'hidden' : r.rail.missing ? 'missing' : (r.rail.centreHit ? 'HIT' : 'COVERED') + '/' + (r.rail.allHit ? 'all' : 'part')} dead:${r.dead} vbar:${r.vscroll} tb:${r.toolbarOverlap.join(',') || '-'} | browser active:${r.browser.active} url:${r.browser.urlW} hub:${r.browser.hubW} ov:${r.browser.overlaps.join(',') || '-'} CLS:${r.browser.cls.total} [${Object.entries(r.browser.cls.nodes).map(([k, v]) => k + '=' + v.toFixed(2)).join(' ')}]${r.railBrowser ? ` | railOpen:${r.railBrowser.rail} url:${r.railBrowser.urlW} ov:${r.railBrowser.overlaps.join(',') || '-'}` : ''}`);
}
