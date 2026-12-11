// The pinned reference bytecode cannot drift from the contract sources or the build without a test failing.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { PINNED, buildInfoAvailable, computePin, eip712Of, pinPath, serialize, sourceSha256, sourceText } from "./pin-hub-contract-code.mjs";

const pin = JSON.parse(readFileSync(pinPath, "utf8"));

test("every pinned contract still has the source it was pinned from", () => {
  assert.deepEqual(Object.keys(pin.contracts).sort(), [...PINNED].sort());
  for (const name of PINNED) {
    const text = sourceText(name);
    assert.equal(pin.contracts[name].sourceSha256, sourceSha256(text), `${name}.sol changed: rebuild and re-pin`);
    assert.deepEqual(pin.contracts[name].eip712, eip712Of(text));
  }
});

test("the masked code, its hash and the immutable offsets are consistent", () => {
  for (const [name, c] of Object.entries(pin.contracts)) {
    const code = Buffer.from(c.maskedCode.slice(2), "hex");
    assert.equal(code.length, c.codeLength, name);
    assert.equal(createHash("sha256").update(code).digest("hex"), c.maskedCodeSha256, name);
    for (const [label, offsets] of Object.entries(c.immutables)) {
      assert.ok(offsets.length > 0, `${name}.${label}`);
      for (const at of offsets) assert.ok(code.subarray(at, at + 32).every((b) => b === 0), `${name}.${label}@${at} not masked`);
    }
  }
  assert.ok(pin.contracts.HubMarketplacePaymentV4.immutables.feeRecipient);
  assert.ok(pin.contracts.HubMarketplacePaymentV4.immutables.sbt);
  assert.ok(pin.contracts.HubPurchaseCommitmentSBT.immutables.payment);
  assert.ok(pin.contracts.HubGoodsEscrowV2.immutables.token);
});

test("the pin equals a fresh computation from the Hardhat build", { skip: !buildInfoAvailable() && "no Hardhat build-info in this checkout" }, () => {
  assert.equal(readFileSync(pinPath, "utf8").replace(/\r\n/g, "\n"), serialize(computePin()));
});
