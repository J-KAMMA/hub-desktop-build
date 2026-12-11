// QR コード（外の部品なし）。バイトモード・誤り訂正 M・版 1〜15（〜412バイト）。複数ブロックと版情報に対応。
// 文字列は端末の外へ出さずにここで描く。実装は QR コード規格の標準手順（Reed-Solomon は GF(256)、原始多項式 0x11D）。
// 試験は参照実装（qrcode）と同じ版・同じマスクで行列が一致することを確かめる。

// 誤り訂正 M の表（添字は版。0 は未使用）。
const DATA_CODEWORDS = [0, 16, 28, 44, 64, 86, 108, 124, 154, 182, 216, 254, 290, 334, 365, 415];
const EC_PER_BLOCK = [0, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24];
const BLOCKS = [0, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10];
const ALIGNMENT = [null, [], [6, 18], [6, 22], [6, 26], [6, 30], [6, 34], [6, 22, 38], [6, 24, 42], [6, 26, 46], [6, 28, 50], [6, 30, 54], [6, 32, 58], [6, 34, 62], [6, 26, 46, 66], [6, 26, 48, 70]];
const REMAINDER_BITS = [0, 0, 7, 7, 7, 7, 7, 0, 0, 0, 0, 0, 0, 0, 3, 3];
export const MAX_VERSION = 15;
const EXP = new Uint8Array(512);
const LOG = new Uint8Array(256);
{
  let x = 1;
  for (let i = 0; i < 255; i += 1) {
    EXP[i] = x;
    LOG[x] = i;
    x <<= 1;
    if (x & 0x100) x ^= 0x11d;
  }
  for (let i = 255; i < 512; i += 1) EXP[i] = EXP[i - 255];
}
const mul = (a, b) => (a === 0 || b === 0 ? 0 : EXP[LOG[a] + LOG[b]]);

function reedSolomon(data, ecLen) {
  let generator = [1];
  for (let i = 0; i < ecLen; i += 1) {
    const next = new Array(generator.length + 1).fill(0);
    generator.forEach((coef, j) => { next[j] ^= coef; next[j + 1] ^= mul(coef, EXP[i]); });
    generator = next;
  }
  const remainder = new Array(ecLen).fill(0);
  for (const byte of data) {
    const factor = byte ^ remainder.shift();
    remainder.push(0);
    for (let i = 0; i < ecLen; i += 1) remainder[i] ^= mul(generator[i + 1], factor);
  }
  return remainder;
}

// 見出し：モード 4 ビット＋文字数（版 1〜9 は 8 ビット、10 以上は 16 ビット）。
const countBits = (version) => (version < 10 ? 8 : 16);
const capacity = (version) => DATA_CODEWORDS[version] - (version < 10 ? 2 : 3);
export const MAX_BYTES = capacity(MAX_VERSION);
export function chooseVersion(byteLength) {
  for (let version = 1; version <= MAX_VERSION; version += 1) if (byteLength <= capacity(version)) return version;
  return 0;
}

function codewords(bytes, version) {
  const bits = [];
  const put = (value, count) => { for (let i = count - 1; i >= 0; i -= 1) bits.push((value >>> i) & 1); };
  put(0b0100, 4);
  put(bytes.length, countBits(version));
  for (const byte of bytes) put(byte, 8);
  const room = DATA_CODEWORDS[version] * 8;
  put(0, Math.min(4, room - bits.length));
  while (bits.length % 8) bits.push(0);
  const data = [];
  for (let i = 0; i < bits.length; i += 8) data.push(parseInt(bits.slice(i, i + 8).join(""), 2));
  for (let pad = 0; data.length < DATA_CODEWORDS[version]; pad += 1) data.push(pad % 2 === 0 ? 0xec : 0x11);
  // ブロックに分け、それぞれに誤り訂正を付けて、データ→訂正の順に 1 バイトずつ交互に並べる。
  const count = BLOCKS[version], total = DATA_CODEWORDS[version];
  const short = Math.floor(total / count), longCount = total % count;
  const blocks = [];
  let at = 0;
  for (let b = 0; b < count; b += 1) {
    const length = short + (b >= count - longCount ? 1 : 0);
    const part = data.slice(at, at + length); at += length;
    blocks.push({ data: part, ec: reedSolomon(part, EC_PER_BLOCK[version]) });
  }
  const out = [];
  for (let i = 0; i < short + 1; i += 1) for (const block of blocks) if (i < block.data.length) out.push(block.data[i]);
  for (let i = 0; i < EC_PER_BLOCK[version]; i += 1) for (const block of blocks) out.push(block.ec[i]);
  return out;
}

function formatBits(mask) {
  const data = (0b00 << 3) | mask; // 誤り訂正 M = 00
  let rem = data;
  for (let i = 0; i < 10; i += 1) rem = (rem << 1) ^ ((rem >>> 9) * 0x537);
  return ((data << 10) | rem) ^ 0x5412;
}

const MASKS = [
  (x, y) => (x + y) % 2 === 0,
  (x, y) => y % 2 === 0,
  (x) => x % 3 === 0,
  (x, y) => (x + y) % 3 === 0,
  (x, y) => (Math.floor(y / 2) + Math.floor(x / 3)) % 2 === 0,
  (x, y) => ((x * y) % 2) + ((x * y) % 3) === 0,
  (x, y) => (((x * y) % 2) + ((x * y) % 3)) % 2 === 0,
  (x, y) => (((x + y) % 2) + ((x * y) % 3)) % 2 === 0,
];

function build(version, words, mask) {
  const size = 17 + 4 * version;
  const dark = Array.from({ length: size }, () => new Array(size).fill(false));
  const reserved = Array.from({ length: size }, () => new Array(size).fill(false));
  const setFunction = (x, y, value) => { dark[y][x] = value; reserved[y][x] = true; };
  for (let i = 0; i < size; i += 1) { setFunction(6, i, i % 2 === 0); setFunction(i, 6, i % 2 === 0); }
  const finder = (cx, cy) => {
    for (let dy = -4; dy <= 4; dy += 1) for (let dx = -4; dx <= 4; dx += 1) {
      const x = cx + dx, y = cy + dy;
      if (x < 0 || y < 0 || x >= size || y >= size) continue;
      const distance = Math.max(Math.abs(dx), Math.abs(dy));
      setFunction(x, y, distance !== 2 && distance !== 4);
    }
  };
  finder(3, 3); finder(size - 4, 3); finder(3, size - 4);
  const centers = ALIGNMENT[version];
  for (const cy of centers) for (const cx of centers) {
    if ((cx === 6 && cy === 6) || (cx === 6 && cy === size - 7) || (cx === size - 7 && cy === 6)) continue;
    for (let dy = -2; dy <= 2; dy += 1) for (let dx = -2; dx <= 2; dx += 1) setFunction(cx + dx, cy + dy, Math.max(Math.abs(dx), Math.abs(dy)) !== 1);
  }
  const bitAt = (bits, i) => ((bits >>> i) & 1) !== 0;
  const writeFormat = (bits) => {
    for (let i = 0; i <= 5; i += 1) setFunction(8, i, bitAt(bits, i));
    setFunction(8, 7, bitAt(bits, 6));
    setFunction(8, 8, bitAt(bits, 7));
    setFunction(7, 8, bitAt(bits, 8));
    for (let i = 9; i < 15; i += 1) setFunction(14 - i, 8, bitAt(bits, i));
    for (let i = 0; i < 8; i += 1) setFunction(size - 1 - i, 8, bitAt(bits, i));
    for (let i = 8; i < 15; i += 1) setFunction(8, size - 15 + i, bitAt(bits, i));
    setFunction(8, size - 8, true);
  };
  writeFormat(0);
  if (version >= 7) {
    // 版情報（BCH 18,6）：右上と左下に 6×3。
    let rem = version;
    for (let i = 0; i < 12; i += 1) rem = (rem << 1) ^ ((rem >>> 11) * 0x1f25);
    const info = (version << 12) | rem;
    for (let i = 0; i < 18; i += 1) {
      const on = ((info >>> i) & 1) !== 0, a = size - 11 + (i % 3), b = Math.floor(i / 3);
      setFunction(a, b, on); setFunction(b, a, on);
    }
  }
  // データ：右下から2列ずつ、上下に往復する。6列目（タイミング）は飛ばす。
  let bit = 0;
  const total = words.length * 8 + REMAINDER_BITS[version];
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let vertical = 0; vertical < size; vertical += 1) {
      for (let j = 0; j < 2; j += 1) {
        const x = right - j;
        const upward = ((right + 1) & 2) === 0;
        const y = upward ? size - 1 - vertical : vertical;
        if (reserved[y][x] || bit >= total) continue;
        dark[y][x] = ((words[bit >>> 3] >>> (7 - (bit & 7))) & 1) !== 0;
        bit += 1;
      }
    }
  }
  for (let y = 0; y < size; y += 1) for (let x = 0; x < size; x += 1) if (!reserved[y][x] && MASKS[mask](x, y)) dark[y][x] = !dark[y][x];
  writeFormat(formatBits(mask));
  return dark;
}

function penalty(dark) {
  const size = dark.length;
  let score = 0;
  const line = (get) => {
    let run = 1;
    for (let i = 1; i < size; i += 1) {
      if (get(i) === get(i - 1)) run += 1; else { if (run >= 5) score += 3 + (run - 5); run = 1; }
    }
    if (run >= 5) score += 3 + (run - 5);
    const text = Array.from({ length: size }, (_, i) => (get(i) ? "1" : "0")).join("");
    for (const pattern of ["10111010000", "00001011101"]) {
      for (let at = text.indexOf(pattern); at !== -1; at = text.indexOf(pattern, at + 1)) score += 40;
    }
  };
  for (let a = 0; a < size; a += 1) { line((i) => dark[a][i]); line((i) => dark[i][a]); }
  for (let y = 0; y < size - 1; y += 1) for (let x = 0; x < size - 1; x += 1) {
    if (dark[y][x] === dark[y][x + 1] && dark[y][x] === dark[y + 1][x] && dark[y][x] === dark[y + 1][x + 1]) score += 3;
  }
  const count = dark.flat().filter(Boolean).length;
  score += (Math.ceil(Math.abs(count * 20 - size * size * 10) / (size * size)) - 1) * 10;
  return score;
}

/** 行列（真偽の二次元配列）。`options.mask` は試験用の固定。入りきらないときは null。 */
export function qrMatrix(text, options = {}) {
  const bytes = [...new TextEncoder().encode(String(text))];
  const version = options.version ?? chooseVersion(bytes.length);
  if (!version || version > MAX_VERSION || bytes.length > capacity(version)) return null;
  const words = codewords(bytes, version);
  let best = null;
  for (let mask = 0; mask < 8; mask += 1) {
    if (options.mask !== undefined && options.mask !== mask) continue;
    const matrix = build(version, words, mask);
    const score = penalty(matrix);
    if (!best || score < best.score) best = { matrix, score, mask, version };
  }
  return options.detail ? best : best.matrix;
}

/** SVG の文字列。色は currentColor、背景は付けない（外側の枠が決める）。静かな余白は4モジュール。 */
export function qrSvg(text, { scale = 4 } = {}) {
  const matrix = qrMatrix(text);
  if (!matrix) return "";
  const quiet = 4;
  const size = matrix.length + quiet * 2;
  let path = "";
  matrix.forEach((row, y) => row.forEach((on, x) => { if (on) path += `M${x + quiet} ${y + quiet}h1v1h-1z`; }));
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${size} ${size}" width="${size * scale}" height="${size * scale}" shape-rendering="crispEdges" role="img" aria-label="QR"><path fill="currentColor" d="${path}"/></svg>`;
}
