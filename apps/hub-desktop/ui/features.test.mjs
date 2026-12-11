// DEX (RealDEX swap and bridge) is development-only (2026-12-12, owner decision). With the capability off (a public build,
// compiled without the Cargo feature `dex`) the window renders no swap entry anywhere and never loads the RealDEX modules.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { applyFeatures, dexEnabled, features, loadFeatures, readFeatureFlags, setFeatures } from "./features.mjs";
import { DESTINATION_LINKS, linksFor } from "./destinations.mjs";

const { JSDOM } = createRequire(new URL("../../../package.json", import.meta.url))("jsdom");
const read = (name) => readFileSync(new URL(name, import.meta.url), "utf8");
const html = read("./index.html");
const app = read("./app.js");

test("the flags come from Rust and anything but an exact true leaves DEX off", async (t) => {
  t.after(() => setFeatures({ dex: false }));
  assert.equal(dexEnabled(), false, "off before Rust has answered");
  assert.deepEqual(await loadFeatures(async () => ({ dex: true })), { dex: true });
  assert.equal(dexEnabled(), true);
  for (const answer of [{ dex: "true" }, { dex: 1 }, { dex: null }, {}, null, "dex", undefined]) {
    assert.deepEqual(await loadFeatures(async () => answer), { dex: false }, JSON.stringify(answer));
  }
  // The command does not exist in a build without the feature: that is an error, not a flag.
  assert.deepEqual(await loadFeatures(async () => { throw new Error("command desktop_features not found"); }), { dex: false });
  assert.equal(features().dex, false);
  assert.equal(Object.isFrozen(readFeatureFlags({ dex: true })), true);
});

test("every swap entry of index.html is marked as a DEX entry", () => {
  const dom = new JSDOM(html);
  const { document } = dom.window;
  const swapEntries = [...document.querySelectorAll('[data-view="swap"], #view-swap, #swap-view-root')];
  assert.ok(swapEntries.length >= 3, "rail icon, sidebar row and view are in the page");
  for (const node of swapEntries) {
    if (node.id === "swap-view-root") assert.ok(node.closest('[data-feature="dex"]'), "the view root sits inside the DEX view");
    else assert.equal(node.dataset.feature, "dex", `${node.tagName}#${node.id || node.dataset.view} is not a DEX entry`);
  }
  assert.equal(document.querySelectorAll('[data-feature="dex"]').length, 3);
  dom.window.close();
});

test("with DEX off no swap entry is rendered: rail icon, sidebar row, view and links", () => {
  const dom = new JSDOM(html);
  const { document } = dom.window;
  assert.equal(applyFeatures(document, { dex: false }), 3);
  assert.equal(document.querySelectorAll('[data-view="swap"], #view-swap, #swap-view-root, [data-feature="dex"]').length, 0);
  assert.doesNotMatch(document.body.innerHTML, /スワップ|交換・ブリッジ|swap-view/);
  const railViews = [...document.querySelectorAll(".icon-rail .icon-nav-item")].map((item) => item.dataset.view);
  assert.deepEqual(railViews, ["feed", "search", "notifications", "messages", "videos", "music", "market", "browser", "ai", "me", "settings"]);
  dom.window.close();
});

test("with DEX on the page keeps all three swap entries", () => {
  const dom = new JSDOM(html);
  assert.equal(applyFeatures(dom.window.document, { dex: true }), 0);
  assert.equal(dom.window.document.querySelectorAll('[data-feature="dex"]').length, 3);
  dom.window.close();
});

test("the 自分 sidebar links drop 「スワップ」 when DEX is off and keep it when on", (t) => {
  t.after(() => setFeatures({ dex: false }));
  setFeatures({ dex: false });
  for (const destination of Object.keys(DESTINATION_LINKS)) {
    assert.ok(!linksFor(destination).some(([label, target]) => target === "swap" || label === "スワップ"), destination);
  }
  assert.ok(linksFor("me").some(([, target]) => target === "wallet" || target === "rail:wallet"), "the other links stay");
  setFeatures({ dex: true });
  assert.ok(linksFor("me").some(([, target]) => target === "swap"));
});

test("app.js asks Rust before building anything, and the swap screen mounts only with DEX", () => {
  const ask = app.indexOf("await loadFeatures(rawInvoke)");
  assert.ok(ask > 0, "features are read through the raw invoke");
  assert.ok(ask < app.indexOf("const invoke = guardWalletChain("), "before the guarded invoke exists");
  assert.ok(app.indexOf("applyFeatures(document, buildFeatures)") > ask);
  assert.match(app, /function mountSwapScreen\(\) \{\s*if \(!buildFeatures\.dex\) return;/);
  assert.doesNotMatch(app, /window\.buildFeatures|globalThis\.buildFeatures/, "the flag is a module value, not a window setting");
});

// Files that exist only for DEX. A public build does not even ship them (src-tauri/build.rs stages ui/ without them).
const prefixes = JSON.parse(readFileSync(new URL("../src-tauri/build.rs", import.meta.url), "utf8").match(/DEX_FILE_PREFIXES: \[&str; \d+\] = (\[[^\]]*\])/)[1]);
const DEX_FILES = readdirSync(new URL(".", import.meta.url)).filter((name) => prefixes.some((prefix) => name.startsWith(prefix)) && !name.endsWith(".test.mjs"));

test("the DEX files are known, and nothing outside them imports them statically", () => {
  for (const name of ["realdex.mjs", "realdex-hosts.mjs", "realdex-hosts.json", "realdex-tokens.mjs", "rail-swap.mjs", "rail-swap-chart.mjs", "rail-swap-tokens.mjs", "swap-view.mjs"]) {
    assert.ok(DEX_FILES.includes(name), name);
  }
  const staticImports = (text) => [...text.matchAll(/(?:^|\n)\s*(?:import|export)\b[^'";]*?\bfrom\s*["'](\.[^"']+)["']|(?:^|\n)\s*import\s*["'](\.[^"']+)["']/g)].map((m) => (m[1] ?? m[2]).replace(/^\.\//, ""));
  const seen = new Set();
  const walk = (name, chain) => {
    if (seen.has(name) || !name.endsWith(".mjs") && !name.endsWith(".js")) return;
    seen.add(name);
    assert.ok(!DEX_FILES.includes(name), `${chain.join(" -> ")} -> ${name} statically imports a DEX file`);
    let text;
    try { text = read(`./${name}`); } catch { return; }
    for (const next of staticImports(text)) walk(next, [...chain, name]);
  };
  walk("app.js", []);
  assert.ok(seen.size > 200, "the walk really covered the app");
});

test("only the gated modules import a DEX file dynamically", () => {
  const holders = readdirSync(new URL(".", import.meta.url))
    .filter((name) => /\.(mjs|js)$/.test(name) && !name.endsWith(".test.mjs") && !DEX_FILES.includes(name) && !name.startsWith("swap-nav"))
    .filter((name) => DEX_FILES.some((dex) => read("./" + name).includes("import(\"./" + dex + "\")")));
  assert.deepEqual(holders.sort(), ["app.js", "rail-wallet.mjs", "wallet-portfolio.mjs"]);
});

test("the three code paths that load DEX modules are dynamic and gated on the flag", () => {
  const wallet = read("./rail-wallet.mjs");
  assert.match(wallet, /const dexOn = dexEnabled\(\);/);
  assert.match(wallet, /if \(!dexOn \|\| swapSheet\.childElementCount/);
  assert.match(wallet, /import\("\.\/rail-swap\.mjs"\)/);
  assert.match(wallet, /\.\.\.\(dexOn \? \[\["swap", "スワップ", swapSheet\]\] : \[\]\)/);
  const portfolio = read("./wallet-portfolio.mjs");
  assert.match(portfolio, /const defaultLoadPrice = async[^\n]*\n[^\n]*\n\s*if \(!dexEnabled\(\)\) return null;/);
  assert.match(portfolio, /const defaultLoadChange = async[^\n]*\n\s*if \(!dexEnabled\(\)\) return null;/);
});
