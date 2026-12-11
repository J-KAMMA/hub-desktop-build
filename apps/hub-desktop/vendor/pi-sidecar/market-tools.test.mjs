import test from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtemp, writeFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { isSideEffectTool } from "./checkpoint-policy.mjs";

const bundle = join(dirname(fileURLToPath(import.meta.url)), "pi-sidecar.mjs");

// Starts the sidecar against a model that is never called and returns the tool names in its hello frame.
async function helloTools(marketEnv) {
  const cwd = await mkdtemp(join(tmpdir(), "market-tools-"));
  try {
    await writeFile(join(cwd, "models.json"), JSON.stringify({ providers: { "hub-api-fixture": {
      api: "openai-completions", baseUrl: "http://127.0.0.1:9/v1", apiKey: "local-test-marker",
      models: [{ id: "fixture", name: "fixture", reasoning: false, input: ["text"], contextWindow: 8192, maxTokens: 1024, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }],
    } } }));
    const env = { ...process.env, PI_CODING_AGENT_DIR: cwd, PI_SIDECAR_CAPS: "", PI_SIDECAR_SESSION: "1", PI_WORK_ENGINE: "thin", PI_SIDECAR_RETRY_BASE_MS: "5" };
    delete env.HUB_MARKET_TOOLS;
    if (marketEnv !== undefined) env.HUB_MARKET_TOOLS = marketEnv;
    return await new Promise((resolve, reject) => {
      const child = spawn(process.execPath, [bundle, "hub-api-fixture/fixture", "say hi"], { cwd, windowsHide: true, stdio: ["pipe", "pipe", "pipe"], env });
      const timer = setTimeout(() => { child.kill(); reject(new Error("no hello frame")); }, 20000);
      let buffer = "";
      child.stdout.on("data", (data) => {
        buffer += data;
        for (let end = buffer.indexOf("\n"); end >= 0; end = buffer.indexOf("\n")) {
          const frame = JSON.parse(buffer.slice(0, end));
          buffer = buffer.slice(end + 1);
          if (frame.type === "hello") { clearTimeout(timer); const names = frame.tools.map((tool) => tool.name); child.once("close", () => resolve(names)); child.kill(); }
        }
      });
      child.on("error", reject);
      child.stdin.write(`${JSON.stringify({ type: "session", entries: [] })}\n`);
    });
  } finally { await rm(cwd, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }).catch(() => {}); }
}

test("the market tools are declared only when the Rust host sets HUB_MARKET_TOOLS=1", async () => {
  for (const off of [undefined, "", "0", "true"]) {
    const names = await helloTools(off);
    assert.ok(!names.some((name) => name.startsWith("market_")), `${off}: ${names}`);
  }
  const on = await helloTools("1");
  for (const name of ["market_search", "market_quote", "market_call"]) assert.ok(on.includes(name), `${name} in ${on}`);
  for (const name of ["p2p_search", "p2p_quote", "p2p_buy", "p2p_list", "p2p_withdraw", "p2p_orders", "p2p_act", "p2p_deliver", "p2p_request_delivery", "p2p_incoming", "p2p_referral_link"]) assert.ok(on.includes(name), `${name} in ${on}`);
  for (const raw of ["p2p_sign", "p2p_send", "p2p_approve", "p2p_transfer"]) assert.ok(!on.includes(raw), raw);
});

test("only the paid market call is a side effect (checkpoint before it)", () => {
  assert.equal(isSideEffectTool("market_call"), true);
  assert.equal(isSideEffectTool("market_search"), false);
  assert.equal(isSideEffectTool("market_quote"), false);
});
