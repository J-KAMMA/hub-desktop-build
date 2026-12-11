import {test} from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import vm from 'node:vm';

const source = (await readFile(new URL('./app.js', import.meta.url), 'utf8')).replace(/\r\n/g, '\n');
const start = source.indexOf('function refundAtomicFromDecimal(');
const end = source.indexOf('function formatAtomicAmount(', start);
assert.ok(start >= 0 && end > start);
const context = {};
vm.runInNewContext(`${source.slice(start, end)};this.parse=refundAtomicFromDecimal;`, context);
const parse = context.parse;

test('seller refund amount is typed in the payment currency, not atomic units', () => {
  assert.equal(parse('1.5', 6), '1500000');
  assert.equal(parse('0.000001', 6), '1');
  assert.equal(parse('100', 0), '100');
  assert.equal(parse(' 2 ', 18), '2000000000000000000');
});

test('anything the seller did not clearly mean is refused', () => {
  for (const bad of ['0', '0.0', '-1', '1e6', '1.', '.5', '1,000', '0x10', '1.0000001', '', 'abc']) {
    assert.equal(parse(bad, 6), null, bad);
  }
  assert.equal(parse('1.5', 0), null);
  assert.equal(parse('1', null), null);
  assert.equal(parse('1', 37), null);
});

test('the refund field no longer asks for atomic units', () => {
  assert.ok(!source.includes('返金額（最小単位）'));
  assert.ok(source.includes('refundAtomicFromDecimal(text, decimals)'));
});
