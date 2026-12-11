#!/usr/bin/env node
// Local end-to-end harness: Hub Desktop's cross-Hub checkout (remote_hub_checkout.rs) against a local standard Commerce
// (self-hosted address-intake mode) on a local anvil chain (chain id 43113). Nothing leaves this machine.
//
//   node apps/hub-desktop/scripts/cross-hub-e2e.mjs            full run (digital + shipped), stops everything it started
//   node apps/hub-desktop/scripts/cross-hub-e2e.mjs --keep     leave anvil and the workers up (prints their PIDs)
//   CROSS_HUB_E2E_DIR=<dir> ...                                 work directory (default: <tmp>/jkamma-cross-hub-e2e, wiped each run)
//
// What it does: starts anvil, deploys the pinned Hub contracts from the Hardhat build (HubMarketplacePaymentV4 + SBT,
// HubGoodsEscrowV2, the settlement registry) and a mock JPYC at the Fuji JPYC address, starts the marketplace authorizer and
// Commerce workers with `wrangler dev` (fresh --persist-to under the work directory), seeds a seller, two products and the
// marketplace registry row, then runs the ignored Rust test `cross_hub_e2e` with the addresses in environment variables.
// Never touches apps/commerce/.wrangler, any .dev.vars, port 3020, or a remote resource.
import { spawn, spawnSync } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { appendFileSync, cpSync, mkdirSync, readFileSync, readdirSync, rmSync, rmdirSync, statfsSync, symlinkSync, writeFileSync } from "node:fs";
import net from "node:net";
import os from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { encodeDeployData, encodeFunctionData, getAddress, keccak256, parseAbi, toBytes } from "viem";
import { privateKeyToAccount } from "viem/accounts";

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, "..", "..", "..");
const keep = process.argv.includes("--keep");
const until = (process.argv.find((a) => a.startsWith("--until=")) ?? "").slice(8);

const WORK = resolve(process.env.CROSS_HUB_E2E_DIR ?? join(os.tmpdir(), "jkamma-cross-hub-e2e"));
const PERSIST = join(WORK, "persist");
const LOGS = join(WORK, "logs");
const PORTS = { anvil: 18545, commerce: 18787, authorizer: 18788, inspector: 19229, inspector2: 19230 };
const ORIGIN = `http://127.0.0.1:${PORTS.commerce}`;
const RPC_A = `http://127.0.0.1:${PORTS.anvil}`;
const RPC_B = `http://localhost:${PORTS.anvil}`; // a second spelling, so two "different hosts" exist for the dual-RPC checks
const CHAIN_ID = 43113;
// The Fuji JPYC address that Hub Desktop allowlists (remote_hub_checkout.rs ASSETS) and Commerce is configured with.
const JPYC = "0xd0a8511c75715e633f5f2cebf2556bd305322bd4";
const CARGO_TARGET = process.env.CROSS_HUB_E2E_CARGO_TARGET ?? "C:\\jkamma-platform\\.cargo-target-shared";
const FOUNDRY =join(process.env.USERPROFILE ?? os.homedir(), ".foundry", "bin");
const WRANGLER = join(repo, "node_modules", "wrangler", "bin", "wrangler.js");

// anvil's well-known development accounts (public test keys, worthless outside this run).
const ANVIL_KEYS = [
  "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80",
  "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d",
  "0x5de4111afa1a4b94908f83103eb1f1706367c2e68ca870fc3fb9a804cdab365a",
  "0x7c852118294e51e653712a81e05800f419141751be58f605c371e15141b007a6",
  "0x47e179ec197488593b187f80a00eb0da91f1b9d0b13f8733639f19c30a34926a",
];
const acct = ANVIL_KEYS.map((k) => privateKeyToAccount(k));
const ROLE = {
  deployer: acct[0].address.toLowerCase(),
  authorizer: acct[1].address.toLowerCase(), // signs the marketplace/escrow authorizations
  seller: acct[2].address.toLowerCase(), // payoutWallet of both products
  feeRecipient: acct[3].address.toLowerCase(),
  buyer: acct[4].address.toLowerCase(), // the Desktop wallet
};

const started = []; // { name, pid }
const log = (...a) => console.log("[e2e]", ...a);
const fail = (m) => { throw new Error(m); };

function freeGb() { const s = statfsSync(WORK.slice(0, 3)); return (Number(s.bavail) * Number(s.bsize)) / 1024 ** 3; }

function killAll() {
  for (const { name, pid } of started.reverse()) {
    const r = spawnSync("taskkill", ["/PID", String(pid), "/T", "/F"], { encoding: "utf8" });
    log(`stopped ${name} pid ${pid}${r.status === 0 ? "" : " (already gone)"}`);
  }
  started.length = 0;
}

function launch(name, command, args, opts = {}) {
  const out = join(LOGS, `${name}.log`);
  writeFileSync(out, "");
  const child = spawn(command, args, { cwd: opts.cwd ?? repo, env: { ...process.env, ...(opts.env ?? {}) }, windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
  child.stdout.on("data", (d) => appendFileSync(out, d));
  child.stderr.on("data", (d) => appendFileSync(out, d));
  child.on("error", (e) => appendFileSync(out, `spawn error: ${e}\n`));
  started.push({ name, pid: child.pid });
  log(`started ${name} pid ${child.pid}`);
  return { child, out };
}

function runSync(name, command, args, opts = {}) {
  const r = spawnSync(command, args, { cwd: opts.cwd ?? repo, env: { ...process.env, ...(opts.env ?? {}) }, encoding: "utf8", windowsHide: true, maxBuffer: 64 * 1024 * 1024 });
  writeFileSync(join(LOGS, `${name}.log`), `${r.stdout ?? ""}\n${r.stderr ?? ""}`);
  return r;
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until_(fn, what, ms = 60000) {
  const end = Date.now() + ms;
  for (;;) {
    try { const v = await fn(); if (v) return v; } catch { /* retry */ }
    if (Date.now() > end) fail(`timed out waiting for ${what}`);
    await sleep(500);
  }
}

async function rpc(method, params = []) {
  const r = await fetch(RPC_A, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }) });
  const b = await r.json();
  if (b.error) fail(`${method}: ${b.error.message}`);
  return b.result;
}

async function send(from, to, data) {
  const hash = await rpc("eth_sendTransaction", [{ from, ...(to ? { to } : {}), data }]);
  const receipt = await rpc("eth_getTransactionReceipt", [hash]);
  if (!receipt || receipt.status !== "0x1") fail(`transaction ${hash} failed`);
  return receipt;
}

// ------------------------------------------------------------------ contracts

function buildArtifacts() {
  const dir = join(repo, "apps", "smart-wallet-contracts", "artifacts", "build-info");
  const file = readdirSync(dir).find((f) => f.endsWith(".output.json")) ?? fail("no Hardhat build-info (run the contracts build)");
  const output = JSON.parse(readFileSync(join(dir, file), "utf8")).output;
  return (key, name) => {
    const c = output.contracts?.[key]?.[name] ?? fail(`artifact missing: ${key}:${name}`);
    return { abi: c.abi, bytecode: `0x${c.evm.bytecode.object}` };
  };
}

async function deployContracts() {
  const art = buildArtifacts();
  const deploy = async (key, name, args) => {
    const { abi, bytecode } = art(key, name);
    const receipt = await send(ROLE.deployer, null, encodeDeployData({ abi, bytecode, args }));
    log(`deployed ${name} at ${receipt.contractAddress}`);
    return { address: receipt.contractAddress.toLowerCase(), txHash: receipt.transactionHash, abi };
  };

  // Mock JPYC: deploy once, then place the same runtime code and storage at the Fuji JPYC address Desktop allowlists.
  const mock = await deploy("project/contracts/test/MockJpycEip3009.sol", "MockJpycEip3009", []);
  await rpc("anvil_setCode", [JPYC, await rpc("eth_getCode", [mock.address, "latest"])]);
  for (let slot = 0; slot < 12; slot += 1) {
    const hex = `0x${slot.toString(16)}`;
    const value = await rpc("eth_getStorageAt", [mock.address, hex, "latest"]);
    await rpc("anvil_setStorageAt", [JPYC, hex, value]);
  }
  const erc20 = parseAbi(["function symbol() view returns (string)", "function decimals() view returns (uint8)", "function mint(address to, uint256 amount)", "function balanceOf(address) view returns (uint256)"]);
  const symbol = await rpc("eth_call", [{ to: JPYC, data: encodeFunctionData({ abi: erc20, functionName: "symbol" }) }, "latest"]);
  if (!symbol.includes("4a505943")) fail("mock JPYC symbol not copied");
  await send(ROLE.deployer, JPYC, encodeFunctionData({ abi: erc20, functionName: "mint", args: [ROLE.buyer, 5_000_000n * 10n ** 18n] }));

  const registry = await deploy("project/contracts/HubSettlementRegistryV1.sol", "HubSettlementRegistryV1", [ROLE.deployer]);
  const v4 = await deploy("project/contracts/HubMarketplacePaymentV4.sol", "HubMarketplacePaymentV4", [ROLE.feeRecipient, ROLE.authorizer, registry.address, [JPYC]]);
  await send(ROLE.deployer, registry.address, encodeFunctionData({ abi: registry.abi, functionName: "setSettlementContract", args: [v4.address, true] }));
  const sbtRaw = await rpc("eth_call", [{ to: v4.address, data: encodeFunctionData({ abi: v4.abi, functionName: "sbt" }) }, "latest"]);
  const sbt = `0x${sbtRaw.slice(26)}`.toLowerCase();
  const escrow = await deploy("project/contracts/HubGoodsEscrowV2.sol", "HubGoodsEscrowV2", [JPYC, ROLE.feeRecipient, ROLE.authorizer]);
  const v4Code = await rpc("eth_getCode", [v4.address, "latest"]);
  return { registry: registry.address, v4: v4.address, v4Tx: v4.txHash, v4CodeHash: keccak256(v4Code), sbt, escrow: escrow.address, abi: { v4: v4.abi, escrow: escrow.abi } };
}

// ------------------------------------------------------------------ workers

function readJsonc(path) {
  const text = readFileSync(path, "utf8");
  let out = "";
  for (let i = 0; i < text.length; i += 1) {
    const c = text[i];
    if (c === '"') { let j = i + 1; while (text[j] !== '"') j += text[j] === "\\" ? 2 : 1; out += text.slice(i, j + 1); i = j; }
    else if (c === "/" && text[i + 1] === "/") { while (i < text.length && text[i] !== "\n") i += 1; out += "\n"; }
    else if (c === "/" && text[i + 1] === "*") { i = text.indexOf("*/", i) + 1; }
    else out += c;
  }
  return JSON.parse(out.replace(/,(\s*[}\]])/g, "$1"));
}

const LINK = join(WORK, "node_modules");

function dropLink() { try { rmdirSync(LINK); } catch { /* none */ } } // never created now; kept for older work directories

function commerceMain() { return join(repo, "apps", "commerce", "src", "index.ts"); }

function makeConfigs(chain, secrets) {
  const base = readJsonc(join(repo, "apps", "commerce", "wrangler.jsonc"));
  const rpcs = JSON.stringify({ [CHAIN_ID]: [RPC_A, RPC_B] });
  const commerce = {
    name: "jkamma-commerce",
    main: commerceMain(),
    compatibility_date: base.compatibility_date,
    compatibility_flags: base.compatibility_flags,
    vars: {
      ...base.vars,
      COMMERCE_ENVIRONMENT: "development",
      TESTNET_PAYMENTS_ONLY: "true",
      MAINNET_PAYMENTS_APPROVED: "false",
      PAYMENTS_ENABLED: "true",
      CHAIN_ID: String(CHAIN_ID),
      MIN_CONFIRMATIONS: "1",
      STORAGE_PLAN_ENABLED: "false",
      STORAGE_AUTOPAY_ENABLED: "false",
      MARKET_SUB_ENABLED: "false",
      PRODUCTION_ROLLOUT_MODE: "canary",
      PRODUCTION_GENERAL_RELEASE_APPROVED: "false",
      GOODS_ESCROW_CONTRACTS_JSON: "{}",
      GOODS_ESCROW_ALLOW_MAINNET: "false",
      GOODS_ESCROW_V2_CONTRACTS_JSON: JSON.stringify({ [CHAIN_ID]: { address: chain.escrow, token: JPYC, feeRecipient: ROLE.feeRecipient } }),
      MARKETPLACE_PAYMENT_V4_CONTRACTS_JSON: JSON.stringify({ [CHAIN_ID]: { address: chain.v4 } }),
      MARKETPLACE_RPC_URLS_JSON: rpcs,
      AUTHORIZED_REFUND_CONTRACTS_JSON: "{}",
      FUJI_TEST_TOKEN_CONTRACT: JPYC,
      FUJI_TEST_TOKEN_SYMBOL: "JPYC",
      FUJI_TEST_TOKEN_DECIMALS: "18",
      FUJI_TEST_TOKEN_JPY_RATE_MICROS: "1000000",
      COMMERCE_ADDRESS_INTAKE_MODE: "self_hosted",
      COMMERCE_SHIPPING_ADDRESS_KEY: secrets.addressKey,
      COMMERCE_CHECKOUT_SECRET: secrets.checkout,
      MARKETPLACE_AUTHORIZER_CALLER_SECRET: secrets.caller,
      COMMERCE_PRODUCT_ORIGIN: ORIGIN,
      COMMERCE_ALLOWED_ORIGINS: ORIGIN,
      GAS_SPONSORSHIP_ENABLED: "false",
    },
    d1_databases: [{ binding: "COMMERCE_DB", database_name: "commerce-db", database_id: "00000000-0000-4000-8000-00000000e2e0", migrations_dir: join(repo, "apps", "commerce", "migrations") }],
    services: [{ binding: "MARKETPLACE_AUTHORIZER", service: "jkamma-marketplace-authorizer" }],
    r2_buckets: [{ binding: "COMMERCE_MEDIA_QUARANTINE", bucket_name: "e2e-quarantine" }, { binding: "COMMERCE_MEDIA_CLEAN", bucket_name: "e2e-clean" }],
  };
  const authorizer = {
    name: "jkamma-marketplace-authorizer",
    main: join(repo, "apps", "marketplace-authorizer", "src", "index.ts"),
    compatibility_date: "2026-07-28",
    vars: {
      CHAIN_ID: String(CHAIN_ID),
      MARKETPLACE_CONTRACT_ADDRESS: "0x0000000000000000000000000000000000000000",
      MARKETPLACE_CONTRACTS_JSON: "{}",
      MARKETPLACE_ASSETS_JSON: JSON.stringify({ [CHAIN_ID]: [getAddress(JPYC)] }),
      REFUNDABLE_PAYMENT_CONTRACTS_JSON: "{}",
      MARKETPLACE_V4_CONTRACTS_JSON: JSON.stringify({ [CHAIN_ID]: { address: chain.v4 } }),
      GOODS_ESCROW_CONTRACTS_JSON: "{}",
      GOODS_ESCROW_V2_CONTRACTS_JSON: JSON.stringify({ [CHAIN_ID]: { address: chain.escrow, token: JPYC } }),
      PHYSICAL_ESCROW_CONTRACT_ADDRESS: "0x0000000000000000000000000000000000000000",
      WORK_ESCROW_CONTRACT_ADDRESS: "0x0000000000000000000000000000000000000000",
      COMMERCE_CALLER_SECRET: secrets.caller,
      MARKETPLACE_AUTHORIZER_PRIVATE_KEY: ANVIL_KEYS[1],
      GOODS_ESCROW_AUTHORIZER_PRIVATE_KEY: ANVIL_KEYS[1],
      PHYSICAL_ESCROW_AUTHORIZER_PRIVATE_KEY: ANVIL_KEYS[1],
      WORK_ESCROW_AUTHORIZER_PRIVATE_KEY: ANVIL_KEYS[1],
    },
  };
  const commercePath = join(WORK, "commerce.wrangler.jsonc");
  const authorizerPath = join(WORK, "authorizer.wrangler.jsonc");
  writeFileSync(commercePath, JSON.stringify(commerce, null, 2));
  writeFileSync(authorizerPath, JSON.stringify(authorizer, null, 2));
  return { commercePath, authorizerPath };
}

const wranglerEnv = { WRANGLER_SEND_METRICS: "false", WRANGLER_LOG_PATH: join(LOGS, "wrangler-internal"), WRANGLER_HIDE_BANNER: "true", CI: "1", FORCE_COLOR: "0" };

function d1(configPath, args) {
  return runSync(`d1-${Date.now()}`, process.execPath, [WRANGLER, "d1", ...args, "-c", configPath, "--persist-to", PERSIST], { env: wranglerEnv });
}

// ------------------------------------------------------------------ main

async function main() {
  dropLink();
  rmSync(WORK, { recursive: true, force: true });
  mkdirSync(LOGS, { recursive: true });
  mkdirSync(PERSIST, { recursive: true });
  const free = freeGb();
  log(`work dir ${WORK}; free ${free.toFixed(1)} GB`);
  if (free < 20) fail(`less than 20 GB free on the work drive (${free.toFixed(1)} GB)`);

  // Compile the Rust test first, so nothing waits on the compiler while the chain and workers are up.
  if (!process.argv.some((a) => a.startsWith("--run=")) && !until) {
    const build = spawnSync("cargo", ["test", "--lib", "--no-run"], { cwd: join(repo, "apps", "hub-desktop", "src-tauri"), stdio: "inherit", windowsHide: true,
      env: { ...process.env, CARGO_TARGET_DIR: CARGO_TARGET, CARGO_BUILD_JOBS: "2" } });
    if (build.status !== 0) fail("cargo test --no-run failed");
  }

  // anvil
  const anvil = launch("anvil", join(FOUNDRY, "anvil.exe"), ["--chain-id", String(CHAIN_ID), "--port", String(PORTS.anvil), "--host", "127.0.0.1", "--silent"]);
  await until_(async () => (await rpc("eth_chainId")) === `0x${CHAIN_ID.toString(16)}`, "anvil");
  const accounts = (await rpc("eth_accounts")).map((a) => a.toLowerCase());
  for (const [i, a] of acct.entries()) if (accounts[i] !== a.address.toLowerCase()) fail("anvil accounts differ from the well-known dev accounts");
  const chain = await deployContracts();
  writeFileSync(join(WORK, "chain.json"), JSON.stringify({ ...chain, abi: undefined, roles: ROLE }, null, 2));
  if (until === "chain") return;

  const secrets = { addressKey: randomBytes(32).toString("base64"), checkout: randomBytes(32).toString("hex"), caller: randomBytes(32).toString("hex") };
  const { commercePath, authorizerPath } = makeConfigs(chain, secrets);
  const migrate = d1(commercePath, ["migrations", "apply", "commerce-db", "--local"]);
  log(`migrations exit ${migrate.status}`);
  if (migrate.status !== 0) fail(`migrations failed, see ${join(LOGS, "d1-*.log")}\n${(migrate.stdout + migrate.stderr).slice(-2000)}`);
  if (until === "migrations") return;

  // Seed: one verified seller (Japan), a digital product with a JPYC token price, a shipped product, the JP tax rule,
  // the marketplace registry row, and a seller session for reading the seller order view.
  const ids = { seller: "11111111-1111-4111-8111-1111111111e2", digital: "22222222-2222-4222-8222-2222222222e2", shipped: "33333333-3333-4333-8333-3333333333e2" };
  const sellerToken = randomBytes(32).toString("hex");
  const now = new Date().toISOString();
  const seed = `
INSERT INTO CommerceSeller (id,publicName,payoutWallet,identitySubject,legalDisplayUrl,verificationStatus,status,createdAt,updatedAt,residenceCountry)
VALUES ('${ids.seller}','E2E Store','${ROLE.seller}','e2e:seller:1','https://example.invalid/e2e','verified','active','${now}','${now}','JP');
INSERT INTO CommerceProduct (id,sellerId,title,description,priceJpyc,fulfillmentType,status,createdAt,updatedAt,gasPayerPolicy)
VALUES ('${ids.digital}','${ids.seller}','E2E digital item','Digital item paid in JPYC through the marketplace contract.',1200,'digital','active','${now}','${now}','buyer');
INSERT INTO CommerceProductTokenPrice (productId,chainId,tokenAddress,symbol,decimals,amountAtomic,createdAt,updatedAt)
VALUES ('${ids.digital}',${CHAIN_ID},'${JPYC}','JPYC',18,'${1200n * 10n ** 18n}','${now}','${now}');
INSERT INTO CommerceProduct (id,sellerId,title,description,priceJpyc,fulfillmentType,stockQuantity,shippingJpyc,status,createdAt,updatedAt,gasPayerPolicy,shipsToJson)
VALUES ('${ids.shipped}','${ids.seller}','E2E shipped item','Shipped item paid in JPYC through the goods escrow.',3000,'seller_shipping',5,500,'active','${now}','${now}','buyer','["JP"]');
INSERT INTO CommerceTaxRule (id,countryCode,rateBps,customerType,effectiveFrom,effectiveTo,version,sourceUrl,createdAt,productCategory,reviewStatus,reviewedAt,sourceCheckedAt)
VALUES ('44444444-4444-4444-8444-4444444444e2','JP',1000,'consumer','2026-01-01T00:00:00.000Z',NULL,'e2e-jp-2026','https://www.nta.go.jp/','${now}','standard','reviewed','${now}','${now}');
INSERT INTO CommerceMarketplacePaymentContract (id,networkKey,chainId,contractAddress,contractVersion,deploymentTransactionHash,runtimeCodeHash,feeRecipient,feeBps,reviewDigest,status,activatedAt,retiredAt,createdAt,updatedAt,sbtAddress)
VALUES ('e2e-marketplace-v4-${CHAIN_ID}','eip155:${CHAIN_ID}',${CHAIN_ID},'${chain.v4}',4,'${chain.v4Tx}','${chain.v4CodeHash}','${ROLE.feeRecipient}',100,'jkamma-marketplace-v4:local-anvil-e2e','active','${now}',NULL,'${now}','${now}','${chain.sbt}');
INSERT INTO CommerceSellerSession (id,sellerId,tokenHash,expiresAt,revokedAt,createdAt,lastUsedAt)
VALUES ('55555555-5555-4555-8555-5555555555e2','${ids.seller}','${createHash("sha256").update(sellerToken).digest("hex")}','${new Date(Date.now() + 86_400_000).toISOString()}',NULL,'${now}','${now}');
`;
  const seedFile = join(WORK, "seed.sql");
  writeFileSync(seedFile, seed);
  const seeded = d1(commercePath, ["execute", "commerce-db", "--local", "--file", seedFile]);
  if (seeded.status !== 0) fail(`seed failed\n${(seeded.stdout + seeded.stderr).slice(-2000)}`);
  if (until === "seed") return;

  // Workers: Commerce (primary) and the marketplace authorizer (its service binding), one `wrangler dev` session.
  const dev = launch("wrangler-dev", process.execPath, [WRANGLER, "dev", "-c", commercePath, "-c", authorizerPath, "--local", "--persist-to", PERSIST,
    "--ip", "127.0.0.1", "--port", String(PORTS.commerce), "--inspector-port", String(PORTS.inspector), "--test-scheduled", "--log-level", "info"], { env: wranglerEnv });
  await until_(async () => (await fetch(`${ORIGIN}/shopping/api/commerce/api/v1/payment/networks`)).ok, "Commerce worker", 120000);
  log("Commerce is up");
  if (until === "workers") { await sleep(1000); return; }

  const resultFile = join(WORK, "result.json");
  const testEnv = {
    E2E_ORIGIN: ORIGIN, E2E_RPC_A: RPC_A, E2E_RPC_B: RPC_B, E2E_CHAIN_ID: String(CHAIN_ID), E2E_TOKEN: JPYC,
    E2E_BUYER: ROLE.buyer, E2E_SELLER: ROLE.seller, E2E_FEE_RECIPIENT: ROLE.feeRecipient,
    E2E_V4: chain.v4, E2E_SBT: chain.sbt, E2E_ESCROW: chain.escrow,
    E2E_DIGITAL_ID: ids.digital, E2E_SHIPPED_ID: ids.shipped, E2E_SELLER_SESSION: sellerToken, E2E_RESULT: resultFile,
  };
  const runScript = (process.argv.find((a) => a.startsWith("--run=")) ?? "").slice(6);
  let status;
  if (runScript) {
    status = spawnSync(process.execPath, [resolve(runScript)], { stdio: "inherit", env: { ...process.env, ...testEnv } }).status;
  } else {
    status = spawnSync("cargo", ["test", "--lib", "--", "--ignored", "cross_hub_e2e", "--nocapture", "--test-threads=1"], {
      cwd: join(repo, "apps", "hub-desktop", "src-tauri"), stdio: "inherit", windowsHide: true,
      env: { ...process.env, ...testEnv, CARGO_TARGET_DIR: CARGO_TARGET, CARGO_BUILD_JOBS: "2" },
    }).status;
  }
  log(`test exit ${status}`);
  if (status !== 0) fail("the Rust end-to-end test failed");
  if (runScript) return; // a development probe: no result file to check

  // After the test: the typed address is only ciphertext in Commerce's database, and appears in no worker log.
  const result = JSON.parse(readFileSync(resultFile, "utf8"));
  const row = d1(commercePath, ["execute", "commerce-db", "--local", "--json", "--command", `SELECT orderId, length(ciphertext) AS n, ciphertext FROM CommerceSelfHostedShippingAddress WHERE orderId='${result.shipped.orderId}'`]);
  const parsed = JSON.parse(row.stdout.slice(row.stdout.indexOf("[")));
  const found = parsed[0]?.results ?? [];
  if (found.length !== 1) fail("no encrypted address row for the shipped order");
  if (found[0].ciphertext.includes(result.marker) || Buffer.from(found[0].ciphertext, "base64").includes(Buffer.from(result.marker))) fail("address marker readable in the stored row");
  log(`address row: ciphertext only (${found[0].n} chars), owner ${found[0].orderId}`);
  await sleep(500);
  const hits = [];
  const scan = (dir) => { for (const e of readdirSync(dir, { withFileTypes: true })) { const p = join(dir, e.name); if (e.isDirectory()) scan(p); else if (readFileSync(p, "latin1").includes(result.marker)) hits.push(p); } };
  scan(LOGS);
  if (hits.length) fail(`the address marker appears in log output: ${hits.join(", ")}`);
  log("address marker is in no log output");
  log("PASS: digital and shipped cross-Hub purchases completed end to end");
}

let code = 0;
try { await main(); } catch (e) { console.error("[e2e] FAILED:", e.message); code = 1; }
finally { if (!keep || code) killAll(); else log("left running:", JSON.stringify(started)); if (!keep) dropLink(); }
process.exit(code);
