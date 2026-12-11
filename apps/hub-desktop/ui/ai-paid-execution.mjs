// The jkamma AI Worker's paid commands (ai_catalog, ai_call, ai_pay_and_call) stay closed. In them jkamma would be the seller,
// which needs the 特商法 seller display, a final confirmation screen and the owner's 「出す」 first
// (docs/hub-harness-market/DESIGN.md section 8, owner decision 2 of 2026-11-30).
//
// This replaces the blanket AI_PAID_EXECUTION switch of 2026-10-15: the market commands and the harness commands are allowed by
// the 2026-11-26 rule and are not governed by this constant. With it false: the "AI ツール" card in the AI view is hidden, the
// three native commands below are refused by the UI invoke guard, and therefore the wallet network-switch prompt can never be
// raised for a jkamma AI Worker payment. Free and local AI (Pi work, local models) is unaffected.
export const JKAMMA_AI_WORKER_SALES = false;

// Tauri commands that exist only for paid AI execution.
export const PAID_AI_COMMANDS = Object.freeze(["ai_catalog", "ai_call", "ai_pay_and_call"]);

export function isPaidAiCommand(name) {
  return PAID_AI_COMMANDS.includes(name);
}

// AI market (2026-11-04, owner-approved): the one exception to the refusal above. A market endpoint is
// called directly from this device and paid through the wallet confirmation (x402, testnet only).
// This command is not in PAID_AI_COMMANDS, so the guard does not refuse it; every command above stays
// refused. Nothing here re-enables the jkamma AI Worker (ai_catalog, ai_call, ai_pay_and_call).
export const MARKET_AI_COMMANDS = Object.freeze(["ai_market_call"]);

export function isMarketAiCommand(name) {
  return MARKET_AI_COMMANDS.includes(name);
}
