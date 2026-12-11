import { test } from 'node:test';
import assert from 'node:assert/strict';
import { hasReferralLink, parseReferralLink, percentText, referralBpsFromPercent } from './referral-link.mjs';

const ID = '0123456789abcdef0123456789abcdef';
const ADDR = `0x${'ab'.repeat(20)}`;

test('parseReferralLink reads a well-formed P2P listing link', () => {
  assert.deepEqual(parseReferralLink(`https://hub.example/p2p/listing/${ID}?rev=3#ref=${ADDR}`), { listingId: ID, revision: 3, referrer: ADDR });
  assert.equal(parseReferralLink(`https://hub.example/p2p/listing/${ID}#ref=${ADDR}`).revision, 1);
  assert.equal(parseReferralLink(`  https://hub.example/p2p/listing/${ID}?rev=2#ref=${ADDR.toUpperCase().replace('0X', '0x')}  `).revision, 2);
});

test('parseReferralLink rejects any bad part', () => {
  const bad = [
    null, undefined, 42, '', 'not a url',
    `https://hub.example/p2p/listing/${ID.toUpperCase()}#ref=${ADDR}`,
    `https://hub.example/p2p/listing/${ID.slice(1)}#ref=${ADDR}`,
    `https://hub.example/p2p/listing/${ID}?rev=0#ref=${ADDR}`,
    `https://hub.example/p2p/listing/${ID}?rev=-1#ref=${ADDR}`,
    `https://hub.example/p2p/listing/${ID}?rev=1.5#ref=${ADDR}`,
    `https://hub.example/p2p/listing/${ID}?rev=x#ref=${ADDR}`,
    `https://hub.example/p2p/listing/${ID}`,
    `https://hub.example/p2p/listing/${ID}#ref=0x${'ab'.repeat(19)}`,
    `https://hub.example/p2p/listing/${ID}#ref=0x${'ab'.repeat(21)}`,
    `https://hub.example/p2p/listing/${ID}#ref=0x${'zz'.repeat(20)}`,
    `https://hub.example/p2p/listing/${ID}#ref=0x${'00'.repeat(20)}`,
    `https://hub.example/market/products/abc#ref=${ADDR}`,
    `javascript:alert(1)//p2p/listing/${ID}#ref=${ADDR}`,
    `ftp://hub.example/p2p/listing/${ID}#ref=${ADDR}`,
  ];
  for (const text of bad) assert.equal(parseReferralLink(text), null, String(text));
});

test('hasReferralLink finds #ref=0x + 40 hex in either link format', () => {
  assert.equal(hasReferralLink(`見て https://hub.example/market/products/abc#ref=${ADDR} です`), true);
  assert.equal(hasReferralLink(`https://hub.example/p2p/listing/${ID}?rev=1#ref=${ADDR.toUpperCase().replace('0X', '0x')}`), true);
  for (const text of ['', null, undefined, '#ref=0x12', `#ref=0x${'ab'.repeat(19)}`, `ref=${ADDR}`, `#ref=${ADDR}ab`, `#ref=0X${'ab'.repeat(20)}`]) assert.equal(hasReferralLink(text), false, String(text));
});

test('referralBpsFromPercent accepts 0..100 with at most two decimals', () => {
  assert.equal(referralBpsFromPercent(''), 0);
  assert.equal(referralBpsFromPercent('  '), 0);
  assert.equal(referralBpsFromPercent(undefined), 0);
  assert.equal(referralBpsFromPercent('0'), 0);
  assert.equal(referralBpsFromPercent('12.5'), 1250);
  assert.equal(referralBpsFromPercent('0.01'), 1);
  assert.equal(referralBpsFromPercent('7'), 700);
  assert.equal(referralBpsFromPercent('100'), 10000);
  assert.equal(referralBpsFromPercent('100.00'), 10000);
  for (const bad of ['100.01', '101', '-1', '1.234', 'abc', '1e2', '1,5', '.5', '5.', '1000']) assert.equal(referralBpsFromPercent(bad), null, bad);
});

test('percentText prints bps back as a short percent', () => {
  assert.equal(percentText(0), '0');
  assert.equal(percentText(1250), '12.5');
  assert.equal(percentText(1), '0.01');
  assert.equal(percentText(10000), '100');
  assert.equal(percentText(705), '7.05');
  assert.equal(percentText(-1), '');
  assert.equal(percentText(10001), '');
  assert.equal(percentText(1.5), '');
});
