// Release gate: the media P2P dev hooks and debug-only log strings must not be in a --release binary.
// Run: node apps/hub-desktop/scripts/scan-release-dev-hooks.mjs [path-to-exe]
// (default: apps/hub-desktop/src-tauri/target/release/hub-local-runner.exe). Exits 1 when any needle is found.
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const file = resolve(process.argv[2] ?? join(here, "../src-tauri/target/release/hub-local-runner.exe"));
const needles = [
  "HUB_DEV_LOOPBACK_PORT", "HUB_DEV_MEDIA_FOLLOW_DECLARED", "HUB_DEV_P2P_CORRUPT_PIECE",
  "media_swarm play none", "media_swarm play:", "media_swarm shutdown", "peers-path ok", "not handled by the swarm path",
];
const bytes = readFileSync(file);
const found = needles.filter((n) => bytes.includes(Buffer.from(n, "latin1")) || bytes.includes(Buffer.from(n, "utf16le")));
console.log(`${file} (${bytes.length} bytes): ${found.length ? "FOUND " + found.join(", ") : "none of " + needles.length + " needles present"}`);
process.exit(found.length ? 1 : 0);
