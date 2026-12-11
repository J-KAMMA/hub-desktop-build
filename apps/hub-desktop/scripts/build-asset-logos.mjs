// Builds the wallet logo bundle: ui/logos/*.webp, ui/wallet-logos-data.mjs and ui/logos/SOURCES.md.
// Run: node apps/hub-desktop/scripts/build-asset-logos.mjs --work <empty scratch dir>
// Needs `sharp` (resolved from the repo's node_modules, or NODE_PATH). Network access is only used here, never at runtime.
//
// Sources, in order: (1) logoURI of the vendored Uniswap default token list for tokens, (2) trustwallet/assets on GitHub
// (blockchains/<chain>/info/logo.png for chains and native coins, assets/<EIP-55 address>/logo.png for tokens),
// (3) for a few older, issuer-verified rows only, the CC0 spothq/cryptocurrency-icons set.
// Nothing is drawn, invented, or borrowed by symbol: an asset without a source keeps its letter avatar.
// Every raster is re-encoded to 64x64 WebP through sharp, which drops any embedded content.
import { createHash } from 'node:crypto';
import { createRequire } from 'node:module';
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const require = createRequire(import.meta.url);
const sharp = require('sharp');

const OUT_DIR = new URL('../ui/logos/', import.meta.url);
const DATA_OUT = new URL('../ui/wallet-logos-data.mjs', import.meta.url);
const LIST = new URL('./vendor/uniswap-default-token-list/uniswap-default.tokenlist.json', import.meta.url);
const TOKENS = new URL('../ui/realdex-tokens.mjs', import.meta.url);

const arg = (name) => { const i = process.argv.indexOf(name); return i > 0 ? process.argv[i + 1] : null; };
const WORK = arg('--work');
if (!WORK) throw new Error('usage: --work <new empty scratch directory>');
const RAW = join(WORK, 'raw');
mkdirSync(RAW, { recursive: true });

const UA = 'asset-logo-fetch/1.0';
const TW = 'https://raw.githubusercontent.com/trustwallet/assets/master';
const SPOT = 'https://raw.githubusercontent.com/spothq/cryptocurrency-icons/master/svg/color';

// ---- hand-written chain / native table (trustwallet blockchain folder per mainnet) ----------------------------
// `null` folder: trustwallet has no logo for the chain, so it stays a letter avatar.
const CHAIN_SOURCES = [
  // [chain ids (testnets included, sharing the mainnet logo), logo key, trustwallet folder, display name]
  [[1], 'ethereum', 'ethereum', 'Ethereum'],
  [[10], 'optimism', 'optimism', 'OP Mainnet'],
  [[56], 'bnb', 'smartchain', 'BNB Chain'],
  [[100], 'gnosis', 'xdai', 'Gnosis'],
  [[137, 80002], 'polygon', 'polygon', 'Polygon, Polygon Amoy'],
  [[143], 'monad', 'monad', 'Monad'],
  [[146], 'sonic', 'sonic', 'Sonic'],
  [[324], 'zksync', 'zksync', 'zkSync Era'],
  [[999], 'hyperevm', 'hyperevm', 'HyperEVM'],
  [[1329], 'sei', 'sei', 'Sei'],
  [[5000], 'mantle', 'mantle', 'Mantle'],
  [[8453, 84532], 'base', 'base', 'Base, Base Sepolia'],
  [[8217, 1001], 'kaia', 'klaytn', 'Kaia, Kaia Kairos'],
  [[42161], 'arbitrum', 'arbitrum', 'Arbitrum One'],
  [[42220], 'celo', 'celo', 'Celo'],
  [[43114, 43113], 'avalanche', 'avalanchec', 'Avalanche C-Chain, Avalanche Fuji'],
  [[59144], 'linea', 'linea', 'Linea'],
  [[534352], 'scroll', 'scroll', 'Scroll'],
];
// Chains with no source anywhere in the allowed order.
const CHAINS_WITHOUT = [
  [130, 'Unichain'], [480, 'World Chain'], [7777777, 'Zora'], [57073, 'Ink'], [80094, 'Berachain'],
];
// Native coins: symbol -> logo key above (the coin's logo is the chain's own mark), or a separate folder.
const NATIVES = [
  ['ETH', 'ethereum'], ['AVAX', 'avalanche'], ['POL', 'polygon'], ['BNB', 'bnb'], ['CELO', 'celo'], ['xDAI', 'gnosis'],
  ['MON', 'monad'], ['KAIA', 'kaia'], ['HYPE', 'hyperevm'], ['S', 'sonic'], ['MNT', 'mantle'], ['SEI', 'sei'],
];
const EXTRA_NATIVE_SOURCES = [
  ['SOL', 'solana', 'solana', 'Solana'],
  ['BTC', 'bitcoin', 'bitcoin', 'Bitcoin'],
];
const NATIVES_WITHOUT = ['BERA'];

// Older issuer-verified rows (Circle, Tether, Aave address book, ...): kept, with the CC0 spothq file as last resort.
const OLD_ROWS = [
  [1, '0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48', 'usdc'], [43114, '0xB97EF9Ef8734C71904D8002F8b6Bc66Dd9c48a6E', 'usdc'],
  [137, '0x3c499c542cEF5E3811e1192ce70d8cC03d5c3359', 'usdc'], [8453, '0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913', 'usdc'],
  [42161, '0xaf88d065e77c8cC2239327C5EDb3A432268e5831', 'usdc'], [10, '0x0b2C639c533813f4Aa9D7837CAf62653d097Ff85', 'usdc'],
  [59144, '0x176211869cA2b568f2A7D4EE941E073a821EE1ff', 'usdc'], [130, '0x078D782b760474a361dDA0AF3839290b0EF57AD6', 'usdc'],
  [480, '0x79A02482A880bCe3F13E09da970dC34dB4cD24D1', 'usdc'], [42220, '0xcebA9300f2b948710d2653dD7B07f33A8B32118C', 'usdc'],
  [143, '0x754704Bc059F8C67012fEd69BC8A327a5aafb603', 'usdc'], [57073, '0x2D270e6886d130D724215A266106e6832161EAEd', 'usdc'],
  [1, '0xdAC17F958D2ee523a2206206994597C13D831ec7', 'usdt'], [43114, '0x9702230A8Ea53601f5cD2dc00fDBc13d4dF4A8c7', 'usdt'],
  [42220, '0x48065fbBE25f71C9282ddf5e1cD6D6A887483D5e', 'usdt'],
  [1, '0x6B175474E89094C44Da98b954EedeAC495271d0F', 'dai'], [1, '0x2260FAC5E5542a773Aa44fBCfeDf7C193bc2C599', 'wbtc'],
  [1, '0x514910771AF9Ca656af840dff83E8264EcF986CA', 'link'], [1, '0x7Fc66500c84A76Ad7e9c93437bFc5Ac33E2DDaE9', 'aave'],
  [1, '0xD533a949740bb3306d119CC777fa900bA034cd52', 'crv'], [1, '0x9f8F72aA9304c8B593d555F12eF6589cC3A579A2', 'mkr'],
  [1, '0xC011a73ee8576Fb46F5E1c5751cA3B9Fe0af2a6F', 'snx'], [1, '0xba100000625a3754423978a60c9317c58a424e3D', 'bal'],
  [1, '0x1f9840a85d5aF5bf1D1762F925BDADdC4201F984', 'uni'], [1, '0x111111111117dC0aa78b770fA6A738034120C302', '1inch'],
  [1, '0xc944E90C64B2c07662A292be6244BDf05Cda44a7', 'grt'], [1, '0x0000000000085d4780B73119b644AE5ecd22b376', 'tusd'],
  [100, '0x9C58BAcC331c9aa871AFD802DB6379a98e80CEdb', 'gno'], [100, '0xe91D153E0b41518A2Ce8Dd3D7944Fa863463a97d', 'dai'],
];

// ---- keccak-256 (EIP-55 checksum for the trustwallet path); no dependency -----------------------------------
const M = (1n << 64n) - 1n;
const RC = [0x0000000000000001n, 0x0000000000008082n, 0x800000000000808an, 0x8000000080008000n, 0x000000000000808bn, 0x0000000080000001n,
  0x8000000080008081n, 0x8000000000008009n, 0x000000000000008an, 0x0000000000000088n, 0x0000000080008009n, 0x000000008000000an,
  0x000000008000808bn, 0x800000000000008bn, 0x8000000000008089n, 0x8000000000008003n, 0x8000000000008002n, 0x8000000000000080n,
  0x000000000000800an, 0x800000008000000an, 0x8000000080008081n, 0x8000000000008080n, 0x0000000080000001n, 0x8000000080008008n];
const ROT = [[0, 36, 3, 41, 18], [1, 44, 10, 45, 2], [62, 6, 43, 15, 61], [28, 55, 25, 21, 56], [27, 20, 39, 8, 14]];
const rotl = (x, n) => (n === 0 ? x : ((x << BigInt(n)) | (x >> BigInt(64 - n))) & M);
function keccak256(bytes) {
  const rate = 136;
  const padded = new Uint8Array(Math.ceil((bytes.length + 1) / rate) * rate);
  padded.set(bytes); padded[bytes.length] ^= 0x01; padded[padded.length - 1] ^= 0x80;
  const s = new Array(25).fill(0n);
  for (let off = 0; off < padded.length; off += rate) {
    for (let i = 0; i < rate / 8; i++) { let v = 0n; for (let b = 7; b >= 0; b--) v = (v << 8n) | BigInt(padded[off + i * 8 + b]); s[i] ^= v; }
    for (let r = 0; r < 24; r++) {
      const C = [0, 1, 2, 3, 4].map((x) => s[x] ^ s[x + 5] ^ s[x + 10] ^ s[x + 15] ^ s[x + 20]);
      for (let x = 0; x < 5; x++) { const D = C[(x + 4) % 5] ^ rotl(C[(x + 1) % 5], 1); for (let y = 0; y < 5; y++) s[x + 5 * y] ^= D; }
      const B = new Array(25).fill(0n);
      for (let x = 0; x < 5; x++) for (let y = 0; y < 5; y++) B[y + 5 * ((2 * x + 3 * y) % 5)] = rotl(s[x + 5 * y], ROT[x][y]);
      for (let x = 0; x < 5; x++) for (let y = 0; y < 5; y++) s[x + 5 * y] = B[x + 5 * y] ^ (~B[(x + 1) % 5 + 5 * y] & M & B[(x + 2) % 5 + 5 * y]);
      s[0] ^= RC[r];
    }
  }
  const out = new Uint8Array(32);
  for (let i = 0; i < 4; i++) for (let b = 0; b < 8; b++) out[i * 8 + b] = Number((s[i] >> BigInt(8 * b)) & 0xffn);
  return out;
}
const hex = (u8) => Buffer.from(u8).toString('hex');
if (hex(keccak256(new Uint8Array(0))) !== 'c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470') throw new Error('keccak self-test failed');
function checksum(address) {
  const a = address.toLowerCase().replace(/^0x/, '');
  const h = hex(keccak256(new TextEncoder().encode(a)));
  return `0x${[...a].map((c, i) => (parseInt(h[i], 16) >= 8 ? c.toUpperCase() : c)).join('')}`;
}

// ---- download pool: at most 4 requests in flight, back off on 429/5xx ---------------------------------------
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let active = 0; const waiting = [];
const slot = async () => { if (active >= 4) await new Promise((r) => waiting.push(r)); active++; };
const release = () => { active--; waiting.shift()?.(); };
const MAX_BYTES = 3 * 1024 * 1024;
async function fetchRaw(url) {
  if (!url.startsWith('https://')) return null;
  const cache = join(RAW, createHash('sha1').update(url).digest('hex'));
  if (existsSync(cache)) return readFileSync(cache);
  if (existsSync(`${cache}.miss`)) return null;
  for (let attempt = 0; attempt < 5; attempt++) {
    await slot();
    let res;
    try {
      res = await fetch(url, { headers: { 'User-Agent': UA, Accept: 'image/*' }, signal: AbortSignal.timeout(25000) });
      if (res.status === 429 || res.status >= 500) {
        const wait = Number(res.headers.get('retry-after')) * 1000 || 2000 * 2 ** attempt;
        await res.arrayBuffer().catch(() => {});
        release(); await sleep(Math.min(wait, 60000)); continue;
      }
      if (!res.ok) { release(); writeFileSync(`${cache}.miss`, String(res.status)); return null; }
      const buf = Buffer.from(await res.arrayBuffer());
      release();
      if (buf.length > MAX_BYTES || buf.length === 0) { writeFileSync(`${cache}.miss`, 'size'); return null; }
      writeFileSync(cache, buf);
      return buf;
    } catch { release(); await sleep(1000 * 2 ** attempt); }
  }
  return null;
}

// Re-encode to 64x64 WebP. SVGs are rasterised only if they pull in nothing external or active.
async function toWebp(buf) {
  try {
    const head = buf.subarray(0, 512).toString('utf8').toLowerCase();
    const isSvg = head.includes('<svg') || head.includes('<?xml');
    if (isSvg) {
      const text = buf.toString('utf8');
      if (/<script|foreignObject|\son\w+\s*=|<image|<style|(?:xlink:)?href\s*=\s*["'](?!#|data:)|url\(\s*["']?\s*(?:https?:)?\/\//i.test(text)) return null;
    }
    const img = sharp(buf, { density: isSvg ? 288 : 72, limitInputPixels: 64 * 1024 * 1024, animated: false, failOn: 'error' });
    const meta = await img.metadata();
    if (!meta.width || !meta.height) return null;
    return await img.resize(64, 64, { fit: 'contain', background: { r: 0, g: 0, b: 0, alpha: 0 } }).webp({ quality: 82, alphaQuality: 90 }).toBuffer();
  } catch { return null; }
}
async function resolve(candidates) {
  for (const url of candidates) {
    const raw = await fetchRaw(url);
    if (!raw) continue;
    const webp = await toWebp(raw);
    if (webp) return { url, webp };
  }
  return null;
}
async function pool(items, fn) {
  const results = new Array(items.length);
  let next = 0;
  await Promise.all(Array.from({ length: 4 }, async () => { while (next < items.length) { const i = next++; results[i] = await fn(items[i], i); } }));
  return results;
}

// ---- build -----------------------------------------------------------------------------------------------------
const files = new Map(); // filename -> { origin, uses: string[] }
const put = (name, webp, origin, use) => {
  const entry = files.get(name);
  if (entry) { entry.uses.push(use); return; }
  writeFileSync(new URL(name, OUT_DIR), webp);
  files.set(name, { origin, uses: [use] });
};

// clear the previous bundle (old svgs, old webps) but keep nothing else
mkdirSync(OUT_DIR, { recursive: true });
for (const f of readdirSync(OUT_DIR)) if (/\.(svg|webp)$/.test(f) || f === 'LICENSE.md') rmSync(new URL(f, OUT_DIR));

const chainMap = {}; const nativeMap = {}; const keyFile = new Map(); const noImage = [];
const chainSources = [...CHAIN_SOURCES, ...EXTRA_NATIVE_SOURCES.map(([, key, folder, name]) => [[], key, folder, name])];
await pool(chainSources, async ([ids, key, folder, name]) => {
  const r = await resolve([`${TW}/blockchains/${folder}/info/logo.png`]);
  if (!r) { noImage.push(`chain/coin ${name}`); return; }
  keyFile.set(key, { name: `c-${key}.webp`, r, name_: name, ids });
});
for (const [key, { name, r, name_, ids }] of [...keyFile].sort()) {
  put(name, r.webp, r.url, `chain/coin ${name_}`);
  for (const id of ids) chainMap[id] = name;
}
for (const [symbol, key] of [...NATIVES, ...EXTRA_NATIVE_SOURCES.map(([s, k]) => [s, k])]) {
  const k = keyFile.get(key);
  if (k) { nativeMap[symbol] = k.name; files.get(k.name).uses.push(`native ${symbol}`); } else noImage.push(`native ${symbol}`);
}
for (const [id, name] of CHAINS_WITHOUT) noImage.push(`chain ${name} (${id}): no official or trustwallet logo found`);
for (const s of NATIVES_WITHOUT) noImage.push(`native ${s}: no source`);

const list = JSON.parse(readFileSync(LIST, 'utf8'));
const uni = new Map(list.tokens.map((t) => [`${t.chainId}:${String(t.address).toLowerCase()}`, t.logoURI]));
const tokenData = (await import(TOKENS.href)).default.tokens;
const wanted = new Map();
for (const t of tokenData) wanted.set(`${t.chainId}:${t.address.toLowerCase()}`, { chainId: t.chainId, address: t.address, symbol: t.symbol, spot: null });
const twFolder = { 1: 'ethereum', 10: 'optimism', 56: 'smartchain', 100: 'xdai', 137: 'polygon', 143: 'monad', 146: 'sonic', 324: 'zksync', 999: 'hyperevm', 5000: 'mantle', 8453: 'base', 42161: 'arbitrum', 42220: 'celo', 43114: 'avalanchec', 59144: 'linea', 534352: 'scroll' };
for (const [chainId, address, spot] of OLD_ROWS) {
  const k = `${chainId}:${address.toLowerCase()}`;
  const cur = wanted.get(k);
  if (cur) cur.spot = `${SPOT}/${spot}.svg`;
  else wanted.set(k, { chainId, address, symbol: spot.toUpperCase(), spot: `${SPOT}/${spot}.svg` });
}
const tokenMap = {};
const rows = [...wanted.values()];
await pool(rows, async (t) => {
  const candidates = [];
  const u = uni.get(`${t.chainId}:${t.address.toLowerCase()}`);
  if (typeof u === 'string' && u.startsWith('https://')) candidates.push(u);
  if (twFolder[t.chainId]) candidates.push(`${TW}/blockchains/${twFolder[t.chainId]}/assets/${checksum(t.address)}/logo.png`);
  if (t.spot) candidates.push(t.spot);
  t.found = await resolve(candidates);
});
for (const t of rows.sort((a, b) => a.chainId - b.chainId || a.address.toLowerCase().localeCompare(b.address.toLowerCase()))) {
  const key = `${t.chainId}:${t.address.toLowerCase()}`;
  if (!t.found) { noImage.push(`token ${t.symbol.replace(/[^\x20-\x7e]/g, '?')} (${t.chainId}:${t.address.toLowerCase()})`); continue; }
  const name = `t-${createHash('sha256').update(t.found.webp).digest('hex').slice(0, 14)}.webp`;
  put(name, t.found.webp, t.found.url, `${t.symbol}@${t.chainId}`);
  tokenMap[key] = name;
}

const js = (o) => JSON.stringify(o, null, 1);
writeFileSync(DATA_OUT, `// Generated by scripts/build-asset-logos.mjs. Do not edit. Maps chains, native coins and tokens to files in ./logos.\n`
  + `// Tokens are keyed by "<chainId>:<lowercased address>" only, never by symbol.\n`
  + `export const CHAIN_FILES = ${js(chainMap)};\nexport const NATIVE_FILES = ${js(nativeMap)};\nexport const TOKEN_FILES = ${js(tokenMap)};\n`);

const esc = (s) => s.replace(/\|/g, '\\|');
const lines = [...files].sort(([a], [b]) => a.localeCompare(b)).map(([name, { origin, uses }]) => {
  const u = [...new Set(uses)];
  const shown = u.slice(0, 6).join(', ') + (u.length > 6 ? `, +${u.length - 6} more` : '');
  return `| ${name} | ${origin} | ${esc(shown)} |`;
});
writeFileSync(new URL('SOURCES.md', OUT_DIR), `# Bundled wallet logos

Third-party trademarks, used only to identify the asset; not covered by the AGPL; owner decision 2026-12-08.
Each logo stands for the network or token it is named for, and nothing else. This replaces the earlier licence-only policy (2026-12-05), which refused brand logos. Nothing here claims affiliation with, or endorsement by, any project.

How the files were made: \`scripts/build-asset-logos.mjs\` downloads each source into a scratch directory, decodes it and re-encodes it through sharp to a 64x64 WebP (this drops any embedded content). SVG sources are rasterised, and rejected when they contain script, on*= attributes, foreignObject, href, image, style or remote URLs. Nothing is fetched at runtime (CSP img-src 'self').
Source order: official project brand kit or site (not machine-fetchable: the brand pages of Base, Arbitrum, OP, Unichain, Celo, Monad and others returned 403, rendered only in a script-driven page, or have no downloadable files, so none was used); the logoURI of the vendored Uniswap default token list for tokens; trustwallet/assets on GitHub (\`blockchains/<chain>/info/logo.png\`, \`assets/<EIP-55 address>/logo.png\`); for a few address-verified older rows, CC0 spothq/cryptocurrency-icons.
Lookups: \`../wallet-logos.mjs\` (chain id, native symbol, or chain id + lowercased contract address; never by symbol for tokens). Testnets share their mainnet's logo.
Where several tokens carry the identical image, one file is shared; the origin shown is the first source that produced it.

Files: ${files.size}. Chains with an image: ${Object.keys(chainMap).length}. Native coins: ${Object.keys(nativeMap).length}. Tokens: ${Object.keys(tokenMap).length} of ${rows.length}.

| File | Origin | Used for |
| --- | --- | --- |
${lines.join('\n')}

## No image (letter avatar kept)

No logo could be obtained from any allowed source, so none was bundled and none was drawn.

${noImage.sort().map((s) => `- ${s}`).join('\n')}
`);

const total = readdirSync(OUT_DIR).reduce((n, f) => n + statSync(new URL(f, OUT_DIR)).size, 0);
console.log(JSON.stringify({ files: files.size, chains: Object.keys(chainMap).length, natives: Object.keys(nativeMap).length, tokens: Object.keys(tokenMap).length, tokenRows: rows.length, noImage: noImage.length, bytes: total }));
