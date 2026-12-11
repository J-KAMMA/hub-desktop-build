// Wallet rail token-row meter. Measurement only. Loads ui/index.html with the stub bridge (ui-layout-measure.mjs),
// opens the right rail, paints portfolio rows with the production markup and reports, per rail width, window width,
// theme and language: words broken across lines (client rects per text node), overflow, and the send button size.
// Usage: node apps/hub-desktop/scripts/ui-wallet-row-measure.mjs [--shot out.png] [--json]
import { chromium } from 'playwright';
import { openPage } from './ui-layout-measure.mjs';

const args = process.argv.slice(2);
const shotIdx = args.indexOf('--shot');
const SHOT = shotIdx >= 0 ? args[shotIdx + 1] : null;
const RAILS = [240, 283, 320, 400];
const WINDOWS = [1200, 1920];
const LANGS = ['ja', 'de', 'ar'];
const THEMES = ['light', 'dark'];

const ROWS = [
  { symbol: 'AVAX', chain: 'Avalanche C-Chain', label: '0.008853', value: '¥ 41', change: '+1.2%', send: true },
  { symbol: 'USDC', chain: 'Ethereum Mainnet', label: '1,234,567.891234', value: '¥ 184,000,000', change: '-0.3%', send: false },
  { symbol: 'WAVAXLONGSYMBOL', chain: 'Arbitrum One (long network name)', label: '0.5', value: '', change: '', send: true },
];

function paint([rows, railWidth, theme]) {
  const shell = document.getElementById('hub-shell');
  document.documentElement.dataset.theme = theme;
  document.documentElement.dataset.colorScheme = theme;
  shell.style.setProperty('--desktop-rail-width', `${railWidth}px`);
  shell.classList.add('rail-open');
  for (const v of document.querySelectorAll('.rail-view')) v.hidden = v.dataset.railView !== 'wallet';
  const host = document.getElementById('rail-wallet');
  for (let e = host; e && e !== shell; e = e.parentElement) e.hidden = false;
  host.textContent = '';
  const body = document.createElement('div');
  body.className = 'rail-wallet-body';
  const list = document.createElement('div');
  list.className = 'wallet-portfolio wallet-token-list';
  const mk = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text !== undefined) e.textContent = text; return e; };
  for (const r of rows) {
    const el = mk('div', 'wallet-list-row wallet-token-row wallet-portfolio-row');
    const av = mk('span', 'wallet-token-avatar', r.symbol[0]);
    const name = mk('span', 'wallet-token-name');
    const s = mk('strong', '', r.symbol); s.title = r.symbol;
    const n = mk('span', 'wallet-note', r.chain); n.title = r.chain;
    name.append(s, n);
    const amt = mk('span', 'wallet-token-amount');
    const b = mk('span', 'wallet-note wallet-token-balance', r.label); b.title = r.label;
    amt.append(b);
    if (r.value) amt.append(mk('span', 'wallet-note wallet-token-value', r.value));
    if (r.change) amt.append(mk('span', 'wallet-note wallet-token-change', r.change));
    el.append(av, name, amt);
    if (r.send) { const btn = mk('button', 'wallet-portfolio-send', '↑'); btn.type = 'button'; el.append(btn); }
    list.append(el);
  }
  body.append(list);
  host.append(body);
  window.dispatchEvent(new Event('resize'));
}

function inspect() {
  const out = { broken: [], overflow: [], send: null, rows: 0 };
  for (const row of document.querySelectorAll('#rail-wallet .wallet-portfolio-row')) {
    out.rows++;
    const rr = row.getBoundingClientRect();
    const host = document.querySelector('#rail-wallet').getBoundingClientRect();
    if (rr.right > host.right + 1 || rr.left < host.left - 1) out.overflow.push('row');
    const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
    for (let t = walker.nextNode(); t; t = walker.nextNode()) {
      const text = t.textContent; if (!text.trim()) continue;
      // A word is broken when one whitespace-free token has its characters on more than one line.
      for (const m of text.matchAll(/\S+/g)) {
        const rg = document.createRange();
        rg.setStart(t, m.index); rg.setEnd(t, m.index + m[0].length);
        const lines = new Set([...rg.getClientRects()].filter(q => q.width > 0).map(q => Math.round(q.top / 4)));
        if (lines.size > 1) out.broken.push(m[0]);
      }
    }
    for (const el of row.querySelectorAll('.wallet-token-name > *, .wallet-token-amount > *')) {
      const cr = el.getBoundingClientRect();
      if (cr.right > rr.right + 1 || cr.left < rr.left - 1) out.overflow.push(el.className || el.tagName);
    }
    const btn = row.querySelector('.wallet-portfolio-send');
    if (btn) { const b = btn.getBoundingClientRect(); out.send = { w: Math.round(b.width), h: Math.round(b.height), inRow: b.right <= rr.right + 1 && b.left >= rr.left - 1 }; }
  }
  return out;
}

const browser = await chromium.launch({ channel: 'msedge', headless: true });
let bad = 0, runs = 0;
const rowsOut = [];
for (const lang of LANGS) for (const w of WINDOWS) {
  const page = await openPage(browser, { width: w, lang });
  for (const theme of THEMES) for (const rail of RAILS) {
    await page.evaluate(paint, [ROWS, rail, theme]);
    await page.waitForTimeout(80);
    const m = await page.evaluate(inspect);
    runs++;
    const fail = m.broken.length || m.overflow.length || !m.send || m.send.w < 32 || m.send.h < 32 || !m.send.inRow;
    if (fail) bad++;
    rowsOut.push({ lang, w, theme, rail, ...m, fail: !!fail });
    if (SHOT && lang === 'ja' && w === 1200 && theme === 'light' && rail === 283) await page.screenshot({ path: SHOT, clip: { x: w - 283 - 4, y: 40, width: 287, height: 360 } });
  }
  await page.close();
}
await browser.close();
if (args.includes('--json')) console.log(JSON.stringify(rowsOut));
else for (const r of rowsOut.filter(x => x.fail)) console.log('FAIL', r.lang, r.w, r.theme, r.rail, 'broken:', r.broken.join('|'), 'overflow:', r.overflow.join('|'), 'send:', JSON.stringify(r.send));
console.log(`${runs} runs, ${bad} failing`);
process.exit(bad ? 1 : 0);
