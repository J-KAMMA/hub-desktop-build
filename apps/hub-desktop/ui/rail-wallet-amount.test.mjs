import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const css = readFileSync(new URL('./rail-wallet.css', import.meta.url), 'utf8');
const rule = (re) => { const m = css.match(re); assert.ok(m, `rule present: ${re}`); return m[1]; };

// 12/08: a number must never wrap inside the amount column. 12/12: at a ~283px rail the amount and send columns took
// the width and the name column collapsed ("AV / AX", "Avalanche / C-Chain" one word per line). Policy now: the name
// column keeps a floor, the amount column shrinks and ellipsizes first, and no text breaks inside a word.
test('wallet amount column keeps numbers on one line', () => {
  assert.match(rule(/\(#_\) \.wallet-token-amount \{([^}]*)\}/), /white-space:\s*nowrap/);
  const row = rule(/\.wallet-portfolio-row \.wallet-token-amount \{([^}]*)\}/);
  assert.match(row, /min-width:\s*0/);
  assert.match(row, /overflow:\s*hidden/);
});

test('wallet portfolio row: name column has a floor, amount shrinks first, symbol and network never break', () => {
  const plain = rule(/\.wallet-portfolio-row \{ grid-template-columns: ([^;}]*);/);
  assert.match(plain, /^32px minmax\(\d+px, 1fr\) minmax\(0, auto\)$/);
  assert.match(rule(/\.wallet-portfolio-row:has\(\.wallet-portfolio-send\) \{ grid-template-columns: ([^;}]*);/), /^32px minmax\(\d+px, 1fr\) minmax\(0, auto\) 32px$/);
  for (const re of [/\.wallet-portfolio-row \.wallet-token-name strong \{([^}]*)\}/, /\.wallet-portfolio-row \.wallet-token-name \.wallet-note \{([^}]*)\}/, /\.wallet-portfolio-row \.wallet-token-amount > \* \{([^}]*)\}/]) {
    const r = rule(re);
    assert.match(r, /white-space:\s*nowrap/);
    assert.match(r, /text-overflow:\s*ellipsis/);
    assert.doesNotMatch(r, /overflow-wrap:\s*(anywhere|break-word)/);
  }
  assert.match(rule(/\.wallet-portfolio-send, \.wallet-portfolio-retry\) \{([^}]*)\}/), /width:\s*32px;\s*height:\s*32px/);
});

test('wallet portfolio row puts the full text in title attributes', () => {
  const js = readFileSync(new URL('./wallet-portfolio.mjs', import.meta.url), 'utf8');
  for (const v of ['symbolEl.title', 'chainEl.title', 'balanceEl.title']) assert.ok(js.includes(v), v);
});
