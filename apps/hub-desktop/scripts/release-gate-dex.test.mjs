import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { STATIC_NEEDLES, dexOnlyHosts, needles, scanBytes, sourceProblems } from "./release-gate-dex.mjs";

const script = fileURLToPath(new URL("./release-gate-dex.mjs", import.meta.url));
const cargo = readFileSync(new URL("../src-tauri/Cargo.toml", import.meta.url), "utf8");
const good = "[package]\nname = \"x\"\n\n[features]\ndefault = []\ndex = []\n\n[lib]\nname = \"y\"\n";

test("the real sources build releases without DEX", () => {
  assert.deepEqual(sourceProblems({ cargoToml: cargo, files: {} }), []);
  const run = spawnSync(process.execPath, [script, "--source"], { encoding: "utf8" });
  assert.equal(run.status, 0, run.stdout + run.stderr);
});

test("a default, an alias or a workflow flag that turns DEX on fails the gate", () => {
  assert.deepEqual(sourceProblems({ cargoToml: good, files: {} }), []);
  assert.match(sourceProblems({ cargoToml: good.replace("default = []", "default = [\"dex\"]"), files: {} }).join("\n"), /default must be \[\]/);
  assert.match(sourceProblems({ cargoToml: good.replace("dex = []", "dex = []\nrelease = [\"dex\"]"), files: {} }).join("\n"), /another feature enables dex/);
  assert.match(sourceProblems({ cargoToml: good.replace("dex = []\n", ""), files: {} }).join("\n"), /must exist/);
  for (const line of ["cargo build --release --features dex", "cargo build --release --features=ui,dex", "cargo build -F dex", "cargo build --all-features"]) {
    assert.equal(sourceProblems({ cargoToml: good, files: { "wf.yml": `run: ${line}` } }).length, 1, line);
  }
  assert.deepEqual(sourceProblems({ cargoToml: good, files: { "wf.yml": "# cargo build --features dex is for local builds\nrun: cargo build --release" } }), []);
});

test("the scan finds DEX strings in ASCII and UTF-16 and ignores a clean binary", () => {
  const list = needles();
  assert.ok(list.includes("realdex_fetch") && list.includes("https://app.across.to/api/") === dexOnlyHosts().includes("https://app.across.to/api/"));
  assert.deepEqual(scanBytes(Buffer.from("MZ....hub_open_hub....the wallet rpc https://mainnet.base.org...."), list), []);
  assert.deepEqual(scanBytes(Buffer.from("..realdex_host_refused.."), list), ["realdex_host_refused"]);
  assert.deepEqual(scanBytes(Buffer.from("aggregator-api.kyberswap.com", "utf16le"), list), ["aggregator-api.kyberswap.com"]);
});

test("the needles never include a host the wallet itself uses", () => {
  const wallet = readFileSync(new URL("../src-tauri/src/desktop_wallet.rs", import.meta.url), "utf8");
  for (const host of dexOnlyHosts()) assert.ok(!wallet.includes(host.replace(/\/+$/, "")), host);
  for (const needle of STATIC_NEEDLES) assert.ok(needle.length >= 10, needle);
  assert.ok(dexOnlyHosts().length > 10, "the RealDEX-only hosts are really listed");
});
