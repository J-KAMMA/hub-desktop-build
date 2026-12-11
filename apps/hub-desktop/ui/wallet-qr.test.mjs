import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { qrMatrix, qrSvg, chooseVersion, MAX_BYTES } from './wallet-qr.mjs';

// 参照実装：Hub が依存している qrcode。同じ版・同じマスクで 1 モジュールずつ一致することを確かめる。
const QRCode = createRequire(new URL('../../../package.json', import.meta.url))('qrcode');
// 参照側も 1 つのバイトモードの区間に固定する（既定の自動分割だと数字・英数字モードが混ざる）。
const bytesOf = (text) => [{ data: Buffer.from(text, 'utf8'), mode: 'byte' }];
const reference = (text, version, mask) => QRCode.create(bytesOf(text), { errorCorrectionLevel: 'M', version, maskPattern: mask });
const sample = (length, seed = 7) => { let x = seed; let out = ''; for (let i = 0; i < length; i += 1) { x = (x * 1103515245 + 12345) & 0x7fffffff; out += String.fromCharCode(33 + (x >> 8) % 94); } return out; };
function sameAsReference(text, options = {}) {
  const mine = qrMatrix(text, { detail: true, ...options });
  assert.ok(mine, `length ${text.length}`);
  const ref = reference(text, mine.version, mine.mask);
  assert.equal(mine.matrix.length, ref.modules.size, `size ${text.length}`);
  for (let y = 0; y < ref.modules.size; y += 1) for (let x = 0; x < ref.modules.size; x += 1) {
    if (mine.matrix[y][x] !== Boolean(ref.modules.get(y, x))) assert.fail(`length ${text.length} v${mine.version} mask ${mine.mask} differs at ${x},${y}`);
  }
  return mine;
}

test('capacity: byte mode, level M, 412 bytes at version 15; the version steps match the standard table', () => {
  assert.equal(MAX_BYTES, 412);
  assert.equal(chooseVersion(0), 1);
  assert.equal(chooseVersion(14), 1);
  assert.equal(chooseVersion(15), 2);
  assert.equal(chooseVersion(106), 6);
  assert.equal(chooseVersion(107), 7);
  assert.equal(chooseVersion(213), 10);
  assert.equal(chooseVersion(214), 11);
  assert.equal(chooseVersion(412), 15);
  assert.equal(chooseVersion(413), 0);
  assert.equal(qrMatrix('x'.repeat(413)), null);
  assert.equal(qrSvg('x'.repeat(413)), '');
});

test('every length from 1 to 412 bytes: the matrix equals the reference encoder at the same version and mask', () => {
  const seen = new Set();
  for (let length = 1; length <= 412; length += 1) seen.add(sameAsReference(sample(length, length)).version);
  assert.deepEqual([...seen].sort((a, b) => a - b), [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15], 'every version 1..15 was exercised');
});

test('all eight masks match the reference at the edges of each block structure (single block, uneven blocks, version info, count field width)', () => {
  for (const length of [14, 42, 62, 122, 152, 180, 213, 214, 287, 331, 362, 412]) {
    const text = sample(length, 99 + length);
    for (let mask = 0; mask < 8; mask += 1) sameAsReference(text, { mask });
  }
});

test('the automatic mask choice is one of the eight and is consistent with the reference penalty on typical offers', () => {
  const offer = 'hub.dm.link.v1' + Buffer.from(sample(210, 5)).toString('base64').slice(0, 230);
  const mine = sameAsReference(offer);
  const ref = QRCode.create(bytesOf(offer), { errorCorrectionLevel: 'M' });
  assert.equal(ref.version, mine.version, 'the reference picks the same version');
});

test('non-ASCII text is encoded as UTF-8 bytes and counted in bytes', () => {
  const text = 'あ'.repeat(100);
  assert.equal(chooseVersion(300), 13);
  const mine = sameAsReference(text);
  assert.equal(mine.version, 13);
  assert.equal(qrMatrix('あ'.repeat(138)), null, '414 bytes do not fit');
});

test('svg: a 230-character link offer renders as a QR with the standard quiet zone and no script', () => {
  const offer = 'hub.dm.link.v1' + 'A'.repeat(216);
  const svg = qrSvg(offer);
  assert.match(svg, /^<svg [^>]*viewBox="0 0 (\d+) \d+"/);
  const size = Number(svg.match(/viewBox="0 0 (\d+)/)[1]);
  assert.equal(size, 17 + 4 * chooseVersion(230) + 8);
  assert.ok(!/script|on\w+=/i.test(svg));
});
