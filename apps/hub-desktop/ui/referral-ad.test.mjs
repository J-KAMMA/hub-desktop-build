import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';
import { AD_REL, adBadgeFor, applyAdMarker, bindAdLabel, markSponsoredLinks } from './referral-ad.mjs';
import { createPostRow } from './post-row.mjs';
import { createUnifiedComposer } from './unified-composer.mjs';

const ADDR = `0x${'ab'.repeat(20)}`;
const LINK = `https://hub.example/market/products/abc#ref=${ADDR}`;
const dom = () => new JSDOM('<div id="host"></div>', { url: 'http://localhost' }).window;

test('applyAdMarker adds the marker once, only with a link, and shifts the cursor', () => {
  const a = applyAdMarker(`見て ${LINK}`, 3, 3);
  assert.equal(a.changed, true);
  assert.ok(a.text.startsWith('広告\n見て'));
  assert.equal(a.start, 3 + '広告\n'.length);
  assert.equal(applyAdMarker(a.text).changed, false, 'never duplicated');
  assert.equal(applyAdMarker(`広告 ${LINK}`).changed, false);
  assert.equal(applyAdMarker(`【広告】${LINK}`).changed, false);
  assert.equal(applyAdMarker('ただの文').changed, false);
  assert.equal(applyAdMarker('ただの文').text, 'ただの文');
});

test('bindAdLabel shows the badge live and keeps user text when the link is deleted', () => {
  const w = dom();
  const field = w.document.createElement('textarea');
  w.document.body.append(field);
  const { badge } = bindAdLabel({ document: w.document, field });
  assert.equal(badge.hidden, true);
  assert.equal(badge.textContent, '広告');
  field.value = `これ ${LINK}`; field.setSelectionRange(field.value.length, field.value.length);
  field.dispatchEvent(new w.Event('input', { bubbles: true }));
  assert.equal(badge.hidden, false);
  assert.ok(field.value.startsWith('広告\n'));
  assert.equal(field.value.split('広告').length, 2);
  field.dispatchEvent(new w.Event('input', { bubbles: true }));
  assert.equal(field.value.split('広告').length, 2, 'still one marker after more input');
  field.value = '広告\nこれ';
  field.dispatchEvent(new w.Event('input', { bubbles: true }));
  assert.equal(badge.hidden, true);
  assert.equal(field.value, '広告\nこれ', 'the marker stays as the user\'s own text');
  field.value = 'リンクなし';
  field.dispatchEvent(new w.Event('input', { bubbles: true }));
  assert.equal(field.value, 'リンクなし', 'no marker without a link');
});

test('the unified composer shows 広告 next to the composer and inserts the marker', () => {
  const w = dom();
  const composer = createUnifiedComposer(w.document, { icon: (name) => `<svg data-i="${name}"></svg>`, place: 'timeline', invoke: async () => ({ post: { id: 'p1', status: 'published' } }), randomId: () => 'id1x' });
  const el = composer.root;
  w.document.body.append(el);
  const body = composer.body;
  const badge = [...el.querySelectorAll('.hub-ad-badge')][0];
  assert.ok(badge && badge.hidden === true);
  body.value = `買って ${LINK}`;
  body.dispatchEvent(new w.Event('input', { bubbles: true }));
  assert.equal(badge.hidden, false);
  assert.ok(body.value.startsWith('広告\n'));
  body.value = '普通の投稿';
  body.dispatchEvent(new w.Event('input', { bubbles: true }));
  assert.equal(badge.hidden, true);
  assert.equal(body.value, '普通の投稿');
});

test('post rows show 広告 for any body with a referral link, with or without the marker text', () => {
  const w = dom();
  const row = (body) => createPostRow(w.document, { authorName: 'a', time: '', body, images: [], extra: [], actions: [] });
  for (const body of [`見て ${LINK}`, `広告 ${LINK}`]) {
    const node = row(body);
    assert.equal(node.querySelectorAll('.hub-ad-badge').length, 1, body);
    assert.equal(node.querySelector('.hub-ad-badge').textContent, '広告');
  }
  assert.equal(row('ふつう').querySelector('.hub-ad-badge'), null);
});

test('adBadgeFor and markSponsoredLinks', () => {
  const w = dom();
  assert.equal(adBadgeFor(w.document, 'x'), null);
  const badge = adBadgeFor(w.document, LINK);
  assert.equal(badge.hidden, false);
  assert.equal(badge.textContent, '広告');
  const p = w.document.createElement('p');
  p.innerHTML = '<a href="https://x.example/">x</a><a href="https://y.example/" rel="noopener">y</a>';
  markSponsoredLinks(p);
  assert.deepEqual([...p.querySelectorAll('a')].map((a) => a.getAttribute('rel')), [AD_REL, AD_REL]);
  assert.equal(AD_REL, 'sponsored nofollow ugc noopener noreferrer');
});

test('the ad badge style uses semantic tokens only and every renderer imports the shared check', () => {
  const css = readFileSync(new URL('./referral-ad.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(css), false);
  assert.equal(/\b(?:rgb|rgba|hsl|hsla)\(/.test(css), false);
  assert.equal(/:\s*(?:white|black)\b/.test(css), false);
  for (const file of ['./unified-composer.mjs', './community-post-composer.mjs', './article-composer.mjs', './node-post-composer.mjs', './illust-composer.mjs', './post-row.mjs', './unified-row.mjs']) {
    assert.ok(/referral-ad\.mjs/.test(readFileSync(new URL(file, import.meta.url), 'utf8')), file);
  }
});
