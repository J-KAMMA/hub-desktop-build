// Release gate: DEX (RealDEX swap and bridge) is development-only (2026-12-12, owner decision) and must not be in a public
// release of Hub Desktop.
//
//   node apps/hub-desktop/scripts/release-gate-dex.mjs --source
//       Fails when the Cargo feature `dex` could be on in a release build: it must be off by default, no other feature may
//       include it, and the release workflow / release scripts must not turn it on.
//   node apps/hub-desktop/scripts/release-gate-dex.mjs [path-to-exe]
//       Fails when the binary contains any DEX string (command names, error codes, the RealDEX host list, asset names).
//       Default: apps/hub-desktop/src-tauri/target/release/hub-local-runner.exe.
//   node apps/hub-desktop/scripts/release-gate-dex.mjs --expect-dex <exe>
//       The positive control: passes only when the DEX strings ARE found (a local `--features dex` build), so the scan
//       is known to see what it is looking for.
import { readFileSync, readdirSync, existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const desktop = resolve(here, "..");
const repo = resolve(desktop, "../..");

/** Strings that appear in a binary only when the DEX code or assets are in it. */
export const STATIC_NEEDLES = [
  "realdex_fetch", "realdex_host_refused", "realdex_response_too_large",
  "aggregator-api.kyberswap.com", "app.across.to/api/", "iris-api.circle.com",
  "realdex-hosts.json", "realdex.mjs", "rail-swap.mjs", "swap-view.mjs", "realdex-tokens.mjs",
];

const trimSlash = (value) => value.replace(/\/+$/, "");

/**
 * The RealDEX host list entries (ui/realdex-hosts.json) that nothing else in the Rust sources uses. Hosts the wallet or the
 * agent chain check legitimately use stay out, so a public build is not failed for its own RPC list.
 */
export function dexOnlyHosts(root = desktop) {
  const file = join(root, "ui/realdex-hosts.json");
  if (!existsSync(file)) return [];
  const hosts = JSON.parse(readFileSync(file, "utf8"));
  const sources = readdirSync(join(root, "src-tauri/src"), { recursive: true })
    .map(String)
    .filter((name) => name.endsWith(".rs") && !/(^|[\\/])realdex_fetch\.rs$/.test(name))
    .map((name) => readFileSync(join(root, "src-tauri/src", name), "utf8"))
    .join("\n");
  return [...(hosts.rpc ?? []), ...(hosts.get ?? [])].filter((host) => !sources.includes(trimSlash(host)));
}

export function needles(root = desktop) {
  return [...new Set([...STATIC_NEEDLES, ...dexOnlyHosts(root)])];
}

export function scanBytes(bytes, list = needles()) {
  return list.filter((needle) => bytes.includes(Buffer.from(needle, "latin1")) || bytes.includes(Buffer.from(needle, "utf16le")));
}

/** Problems that would let a release be built with DEX. Empty when the sources are clean. */
export function sourceProblems({ cargoToml, files }) {
  const problems = [];
  const features = cargoToml.match(/^\[features\]\s*\n([\s\S]*?)(?=^\[|(?![\s\S]))/m)?.[1] ?? "";
  const lines = features.split(/\r?\n/).map((line) => line.replace(/#.*$/, "").trim()).filter(Boolean);
  const entry = (name) => lines.find((line) => new RegExp(`^${name}\\s*=`).test(line));
  if (!/^default\s*=\s*\[\s*\]$/.test(entry("default") ?? "")) problems.push("Cargo.toml: [features] default must be []");
  if (!/^dex\s*=\s*\[\s*\]$/.test(entry("dex") ?? "")) problems.push("Cargo.toml: feature dex must exist and be empty");
  for (const line of lines) {
    if (!/^(default|dex)\s*=/.test(line) && /dex/.test(line)) problems.push(`Cargo.toml: another feature enables dex (${line})`);
  }
  for (const [name, text] of Object.entries(files)) {
    const code = text.split(/\r?\n/).filter((line) => !/^\s*(#|\/\/)/.test(line)).join("\n");
    if (/--all-features/.test(code)) problems.push(`${name}: --all-features would turn DEX on`);
    if (/(--features|-F)[ =]+["']?[^\n"']*\bdex\b/.test(code)) problems.push(`${name}: builds with the dex feature`);
    if (/CARGO_FEATURE_DEX|\$\{?env:CARGO_FEATURES|HUB_DEX/.test(code)) problems.push(`${name}: sets a DEX feature through the environment`);
  }
  return problems;
}

function main(argv) {
  if (argv.includes("--source")) {
    const read = (path) => readFileSync(join(repo, path), "utf8");
    const files = {};
    for (const path of [".github/workflows/hub-desktop-build.yml", "package.json", "apps/hub-desktop/scripts/release-config.mjs"]) {
      if (existsSync(join(repo, path))) files[path] = read(path);
    }
    const problems = sourceProblems({ cargoToml: read("apps/hub-desktop/src-tauri/Cargo.toml"), files });
    const workflow = files[".github/workflows/hub-desktop-build.yml"] ?? "";
    if (!workflow.includes("release-gate-dex.mjs")) problems.push("hub-desktop-build.yml: the binary scan step is missing");
    for (const problem of problems) console.error(`release gate (DEX): ${problem}`);
    console.log(problems.length ? "release gate (DEX): FAILED" : "release gate (DEX): sources build without the dex feature");
    return problems.length ? 1 : 0;
  }
  const expectDex = argv.includes("--expect-dex");
  const file = resolve(argv.find((arg) => !arg.startsWith("--")) ?? join(desktop, "src-tauri/target/release/hub-local-runner.exe"));
  const list = needles();
  const bytes = readFileSync(file);
  const found = scanBytes(bytes, list);
  if (expectDex) {
    const missing = STATIC_NEEDLES.filter((needle) => !found.includes(needle) && ["realdex_fetch", "realdex_host_refused", "aggregator-api.kyberswap.com"].includes(needle));
    console.log(`${file} (${bytes.length} bytes): ${found.length} DEX strings found${missing.length ? `, MISSING ${missing.join(", ")}` : ""}`);
    return missing.length ? 1 : 0;
  }
  console.log(`${file} (${bytes.length} bytes): ${found.length ? "FOUND " + found.join(", ") : `none of ${list.length} DEX strings present`}`);
  return found.length ? 1 : 0;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) process.exit(main(process.argv.slice(2)));
