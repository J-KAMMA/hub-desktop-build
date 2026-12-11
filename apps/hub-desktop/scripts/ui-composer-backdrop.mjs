// Composer modal backdrop meter. Measurement only.
// Usage: node apps/hub-desktop/scripts/ui-composer-backdrop.mjs <outDir>
import {chromium} from 'playwright';
import {openPage} from './ui-layout-measure.mjs';
import {mkdir} from 'node:fs/promises';
import path from 'node:path';

const out = process.argv[2];
await mkdir(out, {recursive: true});
const browser = await chromium.launch({channel: 'msedge', headless: true});
for (const theme of ['light', 'dark']) {
  const page = await openPage(browser, {width: 1280, lang: 'ja'});
  await page.evaluate(t => { document.documentElement.dataset.theme = t; }, theme);
  const opened = await page.evaluate(() => {
    document.querySelector('#desktop-compose')?.click();
    return document.querySelector('#post-compose-dialog')?.open ? 'open' : 'no-dialog';
  });
  await page.waitForTimeout(400);
  const r = await page.evaluate(() => {
    const d = document.querySelector('#post-compose-dialog');
    const bd = getComputedStyle(d, '::backdrop');
    const tools = [...d.querySelectorAll('.uc-tools .uc-tool, .uc-foot .uc-tool')].map(b => (b.title || b.getAttribute('aria-label') || '') + ':' + (b.querySelector('svg')?.innerHTML.length ?? 0));
    return {bg: bd.backgroundColor, tools};
  });
  console.log(theme, opened, JSON.stringify(r));
  await page.screenshot({path: path.join(out, `composer-${theme}.png`)});
  await page.close();
}
await browser.close();
