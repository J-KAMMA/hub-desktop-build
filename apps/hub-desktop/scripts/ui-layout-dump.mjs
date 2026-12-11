// Debug helper: dump rects and computed layout at one width/lang. Env: BROWSER=1 opens the browser view, RAIL=1 opens the right panel.
import {chromium} from 'playwright';
import {openPage} from './ui-layout-measure.mjs';
const [width = 900, lang = 'ja', ...sels] = process.argv.slice(2);
const browser = await chromium.launch({channel: 'msedge', headless: true});
const page = await openPage(browser, {width: Number(width), lang});
if (process.env.STRIP) await page.evaluate(() => { document.querySelector('#hub-shell > .window-strip')?.removeAttribute('hidden'); });
if (process.env.RAIL) { await page.evaluate(() => document.querySelector('#toolbar-rail').click()); await page.waitForTimeout(400); }
if (process.env.BROWSER) { await page.evaluate(() => document.querySelector('[data-view="browser"]')?.click()); await page.waitForTimeout(600); }
const list = sels.length ? sels : ['.app-toolbar', '.toolbar-navigation', '#toolbar-hub', '.toolbar-location', '#toolbar-search-form', '#toolbar-rail', '.window-strip'];
const rows = await page.evaluate(l => l.map(s => { const e = document.querySelector(s); if (!e) return s + ' -'; const r = e.getBoundingClientRect(); const c = getComputedStyle(e); return `${s} L${Math.round(r.left)} R${Math.round(r.right)} T${Math.round(r.top)} W${Math.round(r.width)} ${c.display} ${c.position} ${c.visibility}`; }), list);
console.log(rows.join('\n'));
await browser.close();
