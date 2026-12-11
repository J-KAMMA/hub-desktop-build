import test from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtemp, writeFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { isSideEffectTool } from "./checkpoint-policy.mjs";
import { createHarnessTools, HARNESS_TOOL_NAMES } from "./harness-tools.mjs";

const bundle = join(dirname(fileURLToPath(import.meta.url)), "pi-sidecar.mjs");
const fakeHubTool = (name, description, parameters) => ({ name, description, parameters });
// typebox is only resolvable inside the bundle; a descriptor-building stand-in is enough to read the declared shapes.
const Type = {
  Literal: (const_) => ({ const: const_ }), Union: (anyOf) => ({ anyOf }), String: (o = {}) => ({ type: "string", ...o }),
  Integer: (o = {}) => ({ type: "integer", ...o }), Optional: (x) => x, Object: (properties) => ({ type: "object", properties }),
  Array: (items, o = {}) => ({ type: "array", items, ...o }),
};
const names = (tools) => tools.map((tool) => tool.name);

test("hub_todo, hub_feed and hub_draft are always declared; hub_browser only with the http capability", () => {
  assert.deepEqual(names(createHarnessTools({ hubTool: fakeHubTool, Type, caps: new Set() })), ["hub_todo", "hub_feed", "hub_draft"]);
  assert.deepEqual(names(createHarnessTools({ hubTool: fakeHubTool, Type, caps: new Set(["exec"]) })), ["hub_todo", "hub_feed", "hub_draft"]);
  assert.deepEqual(names(createHarnessTools({ hubTool: fakeHubTool, Type, caps: new Set(["http"]) })), ["hub_todo", "hub_feed", "hub_draft", "hub_browser"]);
  assert.deepEqual([...HARNESS_TOOL_NAMES].sort(), ["hub_browser", "hub_draft", "hub_feed", "hub_todo"]);
});

test("hub_read stays the workspace file read: the Hub-read tool has its own name", () => {
  assert.ok(!HARNESS_TOOL_NAMES.includes("hub_read"));
});

test("the browser tool offers no way around Rust: its actions are the closed set", () => {
  const tool = createHarnessTools({ hubTool: fakeHubTool, Type, caps: new Set(["http"]) }).find((t) => t.name === "hub_browser");
  const actions = tool.parameters.properties.action.anyOf.map((member) => member.const).sort();
  assert.deepEqual(actions, ["back", "click", "open", "read", "type"]);
  assert.deepEqual(Object.keys(tool.parameters.properties).sort(), ["action", "target", "text", "url"]);
});

test("drafts are posts or articles only (never mail or DMs) and plans are bounded", () => {
  const tools = createHarnessTools({ hubTool: fakeHubTool, Type, caps: new Set() });
  const draft = tools.find((t) => t.name === "hub_draft");
  assert.deepEqual(draft.parameters.properties.kind.anyOf.map((m) => m.const).sort(), ["article", "post"]);
  const todo = tools.find((t) => t.name === "hub_todo");
  assert.equal(todo.parameters.properties.items.maxItems, 30);
  assert.deepEqual(todo.parameters.properties.items.items.properties.status.anyOf.map((m) => m.const), ["pending", "in_progress", "done"]);
});

test("only the browser and the draft are side effects (checkpoint before them)", () => {
  assert.equal(isSideEffectTool("hub_browser"), true);
  assert.equal(isSideEffectTool("hub_draft"), true);
  assert.equal(isSideEffectTool("hub_todo"), false);
  assert.equal(isSideEffectTool("hub_feed"), false);
});

// Starts the real bundle against a model that is never called and returns the tool names in its hello frame.
async function helloTools({ caps, engine }) {
  const cwd = await mkdtemp(join(tmpdir(), "harness-tools-"));
  try {
    await writeFile(join(cwd, "models.json"), JSON.stringify({ providers: { "hub-api-fixture": {
      api: "openai-completions", baseUrl: "http://127.0.0.1:9/v1", apiKey: "local-test-marker",
      models: [{ id: "fixture", name: "fixture", reasoning: false, input: ["text"], contextWindow: 8192, maxTokens: 1024, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }],
    } } }));
    const env = { ...process.env, PI_CODING_AGENT_DIR: cwd, PI_SIDECAR_CAPS: caps, PI_SIDECAR_SESSION: "1", PI_WORK_ENGINE: engine, PI_SIDECAR_RETRY_BASE_MS: "5" };
    delete env.HUB_MARKET_TOOLS;
    return await new Promise((resolve, reject) => {
      const child = spawn(process.execPath, [bundle, "hub-api-fixture/fixture", "say hi"], { cwd, windowsHide: true, stdio: ["pipe", "pipe", "pipe"], env });
      const timer = setTimeout(() => { child.kill(); reject(new Error("no hello frame")); }, 20000);
      let buffer = "";
      child.stdout.on("data", (data) => {
        buffer += data;
        for (let end = buffer.indexOf("\n"); end >= 0; end = buffer.indexOf("\n")) {
          const frame = JSON.parse(buffer.slice(0, end));
          buffer = buffer.slice(end + 1);
          if (frame.type === "hello") { clearTimeout(timer); const found = frame.tools.map((tool) => tool.name); child.once("close", () => resolve(found)); child.kill(); }
        }
      });
      child.on("error", reject);
      child.stdin.write(`${JSON.stringify({ type: "session", entries: [] })}\n`);
    });
  } finally { await rm(cwd, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }).catch(() => {}); }
}

test("the thin sidecar advertises the harness tools to the model; browser only with http", async () => {
  const without = await helloTools({ caps: "", engine: "thin" });
  for (const name of ["hub_todo", "hub_feed", "hub_draft"]) assert.ok(without.includes(name), `${name} in ${without}`);
  assert.ok(!without.includes("hub_browser"), `${without}`);
  const withHttp = await helloTools({ caps: "http", engine: "thin" });
  for (const name of HARNESS_TOOL_NAMES) assert.ok(withHttp.includes(name), `${name} in ${withHttp}`);
  assert.ok(withHttp.includes("read") && withHttp.includes("edit"), "Pi's native file tools are still there");
});
