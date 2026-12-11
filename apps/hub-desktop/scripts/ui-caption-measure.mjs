// Caption-button surface meter. Measurement only; never edits UI.
// Samples the rendered pixel under each window caption button and the top bar just left of them.
// Usage: node apps/hub-desktop/scripts/ui-caption-measure.mjs [--widths 1920,1280] [--shots dir] [--json]
import {chromium} from 'playwright';
import {openPage} from './ui-layout-measure.mjs';
import {mkdir} from 'node:fs/promises';
import path from 'node:path';

const args = process.argv.slice(2);
const opt = (n, d) => (args.includes(n) ? args[args.indexOf(n) + 1] : d);
const WIDTHS = opt('--widths', '1920,1280').split(',').map(Number);
const SHOTS = opt('--shots', '');

const THEMES = ['light', 'dark'];
const TEMPLATES = [null, 'paper', 'charcoal', 'noir', 'ivory'];
const MATERIALS = [null, 'mica'];
const VIEWS = ['rail-closed', 'rail-open', 'browser', 'browser-rail-open'];

async function pixel(page, x, y) {
  const png = (await page.screenshot({clip: {x, y, width: 1, height: 1}})).toString('base64');
  return page.evaluate(async b64 => {
    const img = new Image(); img.src = 'data:image/png;base64,' + b64; await img.decode();
    const c = document.createElement('canvas'); c.width = 1; c.height = 1;
    const g = c.getContext('2d'); g.drawImage(img, 0, 0);
    return [...g.getImageData(0, 0, 1, 1).data].slice(0, 3);
  }, png);
}

export async function sample(page) {
  const pts = await page.evaluate(() => {
    const strip = document.querySelector('#hub-shell > .window-strip');
    const bs = [...strip.querySelectorAll('.window-control')].map(b => b.getBoundingClientRect());
    const first = bs[0];
    return {buttons: bs.map(r => [Math.round(r.left + 4), Math.round(r.top + 4)]), bar: [Math.round(first.left - 8), Math.round(first.top + 4)]};
  });
  const out = {bar: await pixel(page, ...pts.bar)};
  out.buttons = [];
  for (const p of pts.buttons) out.buttons.push(await pixel(page, ...p));
  return out;
}

const same = (a, b, tol = 2) => a.every((v, i) => Math.abs(v - b[i]) <= tol);

async function setup(page, {theme, template, material, view, inactive}) {
  await page.evaluate(({theme, template, material, view, inactive}) => {
    const h = document.documentElement;
    h.dataset.theme = theme;
    if (template) h.dataset.template = template; else delete h.dataset.template;
    if (material) h.dataset.material = material; else delete h.dataset.material;
    document.querySelector('#hub-shell > .window-strip')?.classList.toggle('window-inactive', inactive);
    const shell = document.getElementById('hub-shell');
    const wantBrowser = view.startsWith('browser');
    const wantRail = view.endsWith('rail-open');
    if (wantBrowser && !shell.classList.contains('browser-active')) document.querySelector('[data-view="browser"]')?.click();
    if (wantRail !== shell.classList.contains('rail-open')) [...document.querySelectorAll('.rail-mark')].at(-1)?.click();
  }, {theme, template, material, view, inactive});
  await page.mouse.move(5, 400);
  await page.waitForTimeout(350);
}

if (process.argv[1]?.endsWith('ui-caption-measure.mjs')) {
  const browser = await chromium.launch({channel: 'msedge', headless: true});
  const rows = [];
  let bad = 0;
  for (const width of WIDTHS) {
    for (const view of VIEWS) {
      const page = await openPage(browser, {width, lang: 'ja'});
      for (const theme of THEMES) for (const template of TEMPLATES) for (const material of MATERIALS) for (const inactive of [false, true]) {
        if (inactive && (template || material)) continue;
        await setup(page, {theme, template, material, view, inactive});
        const s = await sample(page);
        const ok = s.buttons.every(b => same(b, s.bar));
        if (!ok) bad++;
        rows.push({width, view, theme, template, material, inactive, ok, ...s});
        if (SHOTS && !template && !material && !inactive && theme === 'dark' && width === 1920) {
          await mkdir(SHOTS, {recursive: true});
          await page.screenshot({path: path.join(SHOTS, `${opt('--tag', 'shot')}-${view}-${theme}.png`), clip: {x: width - 360, y: 0, width: 360, height: 110}});
        }
      }
      await page.close();
    }
  }
  await browser.close();
  if (args.includes('--json')) console.log(JSON.stringify(rows));
  else {
    for (const r of rows) if (!r.ok || args.includes('--all')) console.log(r.ok ? 'ok ' : 'BAD', r.width, r.view, r.theme, r.template ?? '-', r.material ?? '-', r.inactive ? 'inactive' : '', 'bar', r.bar.join(','), 'btn', r.buttons.map(b => b.join(',')).join(' | '));
    console.log(`${rows.length} states, ${bad} mismatched`);
  }
  process.exitCode = bad ? 1 : 0;
}
