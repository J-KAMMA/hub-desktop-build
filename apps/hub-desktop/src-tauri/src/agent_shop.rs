//! Hub marketplace tools for a harness run: `shop_search`, `shop_quote`, `shop_buy` (AGENTS.md, "Agent purchases" and "Any chain
//! and token for agent purchases", owner-approved 2026-12-07). One implementation, reached by the native Pi tools
//! (`pi_sidecar.rs`) and the Hub MCP tools, shaped like `agent_market_pay`.
//!
//! * `shop_search` and `shop_quote` read the public Commerce catalog. They never order and never pay, and they never return
//!   the wallet's auto-approve limits (only a yes/no).
//! * `shop_buy` is the one paying tool. Its order: arguments, run-budget reservation, the product (digital or service only),
//!   the order (Commerce's quote), the checks of `verify_purchase` and of the chain (`TokenCheck`), then the wallet (silent only
//!   inside the device budget of that token with the agent switch on, otherwise the native OS prompt), then the signatures.
//!   Any failure before signing releases the reservation.
//!
//! The price is the seller's own figure per token (`tokenPrices` of the product): the device never converts between tokens and
//! the agent never swaps. A silent signature needs every one of: the agent switch is on and the payment fits the device budget
//! of that token (in the token's own units), the payment goes to the pinned `HubMarketplacePaymentV2` of its chain through
//! `payErc20` (or `payNative` for the chain's coin), the amount is exactly the seller's figure times the quantity, the approval
//! (ERC-20) is exactly that amount to that contract, the payer is this wallet and the seller is the order's payee, the item is
//! digital or a service, and two or more public RPC hosts agree on the token's symbol and decimals (equal to Commerce's entry)
//! and show that a transfer of it is exact (`agent_chain_check`). Anything else prompts.
//!
//! Nothing here logs. No wallet address, signature, calldata or order token reaches a log or the run ledger.

use serde_json::{json, Map, Value};

use crate::agent_chain_check::{read_native_facts, read_token_facts, transfer_verdict, ChainReader, RpcReader, Verdict};
use crate::purchase_checkout::{self, Expect, Market, Placed};
use crate::run_budget::{Hold, Path2, RunBudget};

/// The release gate of the agent shop tools (same style as `HARNESS_MARKET_RELEASED`).
pub const AGENT_SHOP_RELEASED: bool = true; // 2026-12-07 owner: agent purchases approved

/// Are the tools offered? A test build always is; a release build follows the constant and the market gate.
pub fn released() -> bool {
    (AGENT_SHOP_RELEASED && crate::agent_market_pay::HARNESS_MARKET_RELEASED) || cfg!(test)
}

/// The names of the tools, in the order they are registered.
pub const TOOL_NAMES: [&str; 3] = ["shop_search", "shop_quote", "shop_buy"];

const MAX_QUERY_CHARS: usize = 200;
const MAX_LIMIT: u64 = 20;
const DEFAULT_LIMIT: usize = 10;

// ------------------------------------------------------------------ pinned contracts

/// An unset pin. A chain with this contract is not deployed: its purchases always prompt (fail closed).
const ZERO_ADDRESS: &str = "0x0000000000000000000000000000000000000000";

/// HubMarketplacePaymentV2 per mainnet. Each line is written ONLY by
/// apps/smart-wallet-contracts/scripts/apply-marketplace-mainnet-address.mjs --chain <id> from that chain's deployment record. Never edit by hand.
const MAINNET_CONTRACTS: &[(u64, &str)] = &[
    (43114, ZERO_ADDRESS),
    (8453, ZERO_ADDRESS),
    (42161, ZERO_ADDRESS),
    (1, ZERO_ADDRESS),
    (137, ZERO_ADDRESS),
    (56, ZERO_ADDRESS),
    (10, ZERO_ADDRESS),
    (130, ZERO_ADDRESS),
    (480, ZERO_ADDRESS),
    (42220, ZERO_ADDRESS),
    (7777777, ZERO_ADDRESS),
    (324, ZERO_ADDRESS),
    (143, ZERO_ADDRESS),
    (59144, ZERO_ADDRESS),
    (57073, ZERO_ADDRESS),
    (100, ZERO_ADDRESS),
    (999, ZERO_ADDRESS),
];

/// `HubMarketplacePaymentV2` on Base Sepolia (the testnet) as deployed for the marketplace authorizer
/// (`apps/marketplace-authorizer/wrangler.jsonc`, `MARKETPLACE_CONTRACTS_JSON`;
/// deployments/base-sepolia/HubMarketplacePaymentV2-operations-wallet-v3.json). Not part of the mainnet table above.
const BASE_SEPOLIA_CHAIN_ID: u64 = 84_532;
const BASE_SEPOLIA_CONTRACT: &str = "0x3bbe1bfd1cbf43c28a92812d3d3533d7a432659c";

/// The pinned payment contract of a chain, if one is deployed there. Addresses are constants of this build: they are never
/// taken from a quote, from Commerce or from Hub. Tokens are not pinned: any ERC-20 a seller prices may be bought, subject to
/// the exactness checks below.
fn contract_in(mainnet: &'static [(u64, &'static str)], chain_id: u64) -> Option<&'static str> {
    if chain_id == BASE_SEPOLIA_CHAIN_ID {
        return Some(BASE_SEPOLIA_CONTRACT);
    }
    mainnet.iter().find(|(id, contract)| *id == chain_id && *contract != ZERO_ADDRESS).map(|(_, contract)| *contract)
}

const PAY_ERC20_SIGNATURE: &str = "payErc20((bytes32,address,address,address,uint256,uint256,uint256,uint48),bytes)";
const PAY_NATIVE_SIGNATURE: &str = "payNative((bytes32,address,address,address,uint256,uint256,uint256,uint48),bytes)";
const APPROVE_SELECTOR: [u8; 4] = [0x09, 0x5e, 0xa7, 0xb3];
/// selector + 8 static tuple words + bytes offset + length + 3 words of a 65-byte signature.
const PAY_LEN: usize = 4 + 32 * 13;

fn selector_of(signature: &str) -> [u8; 4] {
    use sha3::{Digest, Keccak256};
    let hash = Keccak256::digest(signature.as_bytes());
    [hash[0], hash[1], hash[2], hash[3]]
}

fn pay_erc20_selector() -> [u8; 4] {
    selector_of(PAY_ERC20_SIGNATURE)
}

fn pay_native_selector() -> [u8; 4] {
    selector_of(PAY_NATIVE_SIGNATURE)
}

/// The item kinds a silent purchase may be for. Commerce's `fulfillmentType` is `digital` for digital goods; `service` is
/// accepted for a future service kind. `pickup`, `seller_shipping` and `platform_3pl` are physical and always prompt.
fn silent_kind(kind: &str) -> bool {
    matches!(kind, "digital" | "service")
}

// ------------------------------------------------------------------ the seller's price per token

/// One entry of a product's `tokenPrices`: the seller's own final per-unit figure in that token.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PriceEntry {
    chain_id: u64,
    token: String,
    symbol: String,
    decimals: u8,
    amount: u128,
}

fn price_entry(raw: &Value) -> Option<PriceEntry> {
    let symbol = raw.get("symbol").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 12 && s.bytes().all(|b| b.is_ascii_graphic()))?;
    Some(PriceEntry {
        chain_id: raw.get("chainId").and_then(Value::as_u64).filter(|c| *c > 0 && *c <= 9_007_199_254_740_991)?,
        token: address(raw.get("tokenAddress"))?,
        symbol: symbol.to_owned(),
        decimals: raw.get("decimals").and_then(Value::as_u64).filter(|d| *d <= 36)? as u8,
        amount: atomic_text(raw.get("amountAtomic")).filter(|a| *a > 0)?,
    })
}

/// Every valid entry of the product's `tokenPrices`. An invalid entry is dropped (it never prices anything).
fn price_entries(product: &Value) -> Vec<PriceEntry> {
    product.get("tokenPrices").and_then(Value::as_array).map(|list| list.iter().filter_map(price_entry).collect()).unwrap_or_default()
}

fn price_in(product: &Value, chain_id: u64, token: &str) -> Option<PriceEntry> {
    price_entries(product).into_iter().find(|e| e.chain_id == chain_id && e.token == token)
}

// ------------------------------------------------------------------ the checked purchase

/// A purchase that passed every check of `verify_purchase`. It can only be built there; the wallet's silent path
/// (`desktop_wallet::send_agent_purchase`) accepts nothing else.
#[derive(Debug, Clone)]
pub struct VerifiedPurchase {
    chain_id: u64,
    contract: String,
    /// The token's address, or the zero address for the chain's native coin.
    token: String,
    symbol: String,
    decimals: u8,
    atomic: u128,
    payer: String,
    /// (to, value hex, data): for an ERC-20 the exact approval then the payment, value 0 for both; for the native coin the one
    /// payment carrying the amount as its value.
    calls: Vec<(String, String, String)>,
}

impl VerifiedPurchase {
    pub fn chain_id(&self) -> u64 {
        self.chain_id
    }
    pub fn contract(&self) -> &str {
        &self.contract
    }
    pub fn token(&self) -> &str {
        &self.token
    }
    pub fn is_native(&self) -> bool {
        self.token == ZERO_ADDRESS
    }
    pub fn symbol(&self) -> &str {
        &self.symbol
    }
    pub fn decimals(&self) -> u8 {
        self.decimals
    }
    pub fn atomic(&self) -> u128 {
        self.atomic
    }
    pub fn payer(&self) -> &str {
        &self.payer
    }
    pub fn calls(&self) -> &[(String, String, String)] {
        &self.calls
    }
}

fn hex_bytes(text: &str) -> Option<Vec<u8>> {
    let body = text.strip_prefix("0x")?;
    if body.len() % 2 != 0 || body.len() > 4096 {
        return None;
    }
    (0..body.len()).step_by(2).map(|i| u8::from_str_radix(body.get(i..i + 2)?, 16).ok()).collect()
}

fn address(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    (text.len() == 42 && text.starts_with("0x") && text[2..].bytes().all(|b| b.is_ascii_hexdigit())).then(|| text.to_ascii_lowercase())
}

fn atomic_text(value: Option<&Value>) -> Option<u128> {
    let text = value?.as_str()?;
    (!text.is_empty() && text.len() <= 39 && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.parse().ok()).flatten()
}

fn word(data: &[u8], index: usize) -> &[u8] {
    &data[4 + index * 32..36 + index * 32]
}

/// An ABI address word: 12 zero bytes, then the address.
fn word_address(word: &[u8]) -> Option<String> {
    word[..12].iter().all(|b| *b == 0).then(|| format!("0x{}", word[12..].iter().map(|b| format!("{b:02x}")).collect::<String>()))
}

/// An ABI uint256 word that fits in u128 (larger is refused, never truncated).
fn word_uint(word: &[u8]) -> Option<u128> {
    word[..16].iter().all(|b| *b == 0).then(|| word[16..].iter().fold(0u128, |acc, b| (acc << 8) | u128::from(*b)))
}

/// Every check of an agent purchase against Commerce's order and the seller's product. `Ok` means the purchase may be signed
/// without a prompt if the chain check, the device budget and the agent switch allow it; `Err` names the first check that
/// failed, and the purchase prompts. `order` is Commerce's order (the quote), `product` Commerce's product (the seller's own
/// prices), `wallet` this device's address, `now` unix seconds.
pub fn verify_purchase(order: &Value, product: &Value, wallet: &str, now: u64) -> Result<VerifiedPurchase, &'static str> {
    verify_purchase_in(MAINNET_CONTRACTS, order, product, wallet, now)
}

fn verify_purchase_in(table: &'static [(u64, &'static str)], order: &Value, product: &Value, wallet: &str, now: u64) -> Result<VerifiedPurchase, &'static str> {
    let chain_id = order.get("chainId").and_then(Value::as_u64).ok_or("chain_not_deployed")?;
    let pinned = contract_in(table, chain_id).ok_or("chain_not_deployed")?;
    let kind = order.get("fulfillmentType").and_then(Value::as_str).unwrap_or("");
    if !silent_kind(kind) || !order.get("escrow").is_none_or(Value::is_null) {
        return Err("item_not_digital");
    }
    if !order.get("refundablePayment").is_none_or(Value::is_null) {
        return Err("contract_not_pinned");
    }
    // The asset: an ERC-20 by its address, or the chain's coin (the zero address).
    let native = match order.get("assetKind").and_then(Value::as_str) {
        Some("erc20") => false,
        Some("native") => true,
        _ => return Err("asset_kind_unsupported"),
    };
    let token = if native {
        match order.get("tokenContract") {
            None | Some(Value::Null) => ZERO_ADDRESS.to_owned(),
            other => address(other).filter(|a| a == ZERO_ADDRESS).ok_or("token_mismatch")?,
        }
    } else {
        address(order.get("tokenContract")).filter(|a| a != ZERO_ADDRESS).ok_or("token_mismatch")?
    };
    // The seller's own figure for exactly this token on this chain, times the quantity. Nothing is converted.
    let entry = price_in(product, chain_id, &token).ok_or("no_price_in_token")?;
    if order.get("currency").and_then(Value::as_str) != Some(entry.symbol.as_str()) {
        return Err("token_symbol_mismatch");
    }
    let quantity = order.get("quantity").and_then(Value::as_u64).filter(|q| (1..=20).contains(q)).ok_or("price_mismatch")?;
    let expected = entry.amount.checked_mul(u128::from(quantity)).ok_or("price_mismatch")?;
    let amount = atomic_text(order.get("amountAtomic")).filter(|a| *a > 0).ok_or("price_mismatch")?;
    if amount != expected {
        return Err("price_mismatch");
    }
    let wanted_value = if native { amount.to_string() } else { "0".to_owned() };
    if order.get("valueAtomic").and_then(Value::as_str) != Some(wanted_value.as_str()) {
        return Err("value_mismatch");
    }
    let payment = order.get("payment").ok_or("contract_not_pinned")?;
    let contract = address(payment.get("contractAddress")).ok_or("contract_not_pinned")?;
    if contract != pinned || address(order.get("paymentDestination")).is_some_and(|d| d != contract) {
        return Err("contract_not_pinned");
    }
    if order.get("gasPayer").and_then(Value::as_str) != Some("buyer") {
        return Err("gas_not_buyer");
    }
    let wallet = wallet.to_ascii_lowercase();
    if address(order.get("buyerWallet")).as_deref() != Some(wallet.as_str()) {
        return Err("payer_mismatch");
    }
    let seller = address(order.get("payoutWallet")).ok_or("seller_mismatch")?;
    if seller == wallet || seller == contract {
        return Err("seller_mismatch");
    }

    let mut calls = Vec::with_capacity(2);
    if native {
        // No approval exists for the chain's coin; a quote that carries one is not the payment this device understands.
        if !payment.get("approval").is_none_or(Value::is_null) {
            return Err("approval_mismatch");
        }
    } else {
        // The approval: approve(pinned contract, exactly the quoted amount) on the priced token.
        let approval = payment.get("approval").ok_or("approval_mismatch")?;
        let approval_to = address(approval.get("tokenContract")).ok_or("approval_mismatch")?;
        let approval_text = approval.get("data").and_then(Value::as_str).ok_or("approval_mismatch")?.to_ascii_lowercase();
        let approval_data = hex_bytes(&approval_text).ok_or("approval_mismatch")?;
        if approval_to != token
            || approval_data.len() != 68
            || approval_data[..4] != APPROVE_SELECTOR
            || word_address(word(&approval_data, 0)).as_deref() != Some(contract.as_str())
            || word_uint(word(&approval_data, 1)) != Some(amount)
        {
            return Err("approval_mismatch");
        }
        calls.push((token.clone(), "0x0".to_owned(), approval_text));
    }

    // The payment: payErc20 / payNative(authorization, signature) with this wallet, the order's seller, the asset and the exact amount.
    let pay_text = order.get("transferData").and_then(Value::as_str).ok_or("selector_mismatch")?.to_ascii_lowercase();
    let pay = hex_bytes(&pay_text).ok_or("selector_mismatch")?;
    let selector = if native { pay_native_selector() } else { pay_erc20_selector() };
    if pay.len() < 4 || pay[..4] != selector {
        return Err("selector_mismatch");
    }
    if pay.len() != PAY_LEN || word_uint(word(&pay, 8)) != Some(0x120) || word_uint(word(&pay, 9)) != Some(65) || pay[4 + 32 * 10 + 65..].iter().any(|b| *b != 0) {
        return Err("selector_mismatch");
    }
    if word(&pay, 0).iter().all(|b| *b == 0) {
        return Err("selector_mismatch");
    }
    if word_address(word(&pay, 1)).as_deref() != Some(wallet.as_str()) {
        return Err("payer_mismatch");
    }
    if word_address(word(&pay, 2)).as_deref() != Some(seller.as_str()) {
        return Err("seller_mismatch");
    }
    if word_address(word(&pay, 3)).as_deref() != Some(token.as_str()) {
        return Err("token_mismatch");
    }
    let gross = word_uint(word(&pay, 4));
    let fee_base = word_uint(word(&pay, 5));
    if gross != Some(amount) || !fee_base.is_some_and(|f| f > 0 && f <= amount) {
        return Err("amount_mismatch");
    }
    let deadline = word_uint(word(&pay, 7)).ok_or("expired")?;
    if deadline <= u128::from(now) {
        return Err("expired");
    }
    calls.push((contract.clone(), if native { format!("0x{amount:x}") } else { "0x0".to_owned() }, pay_text));
    Ok(VerifiedPurchase { chain_id, contract, token, symbol: entry.symbol, decimals: entry.decimals, atomic: amount, payer: wallet, calls })
}

/// The calls of an order as Commerce gives them, for the prompted path (each one is shown in the native dialog).
/// Returns (to, value hex, data) in order. Refuses shapes the shop screen also refuses.
fn prompt_calls(order: &Value) -> Result<Vec<(String, String, String)>, String> {
    let payment = order.get("payment").ok_or("shop_checkout_required")?;
    let contract = address(payment.get("contractAddress")).ok_or("shop_checkout_required")?;
    let data = order.get("transferData").and_then(Value::as_str).filter(|d| hex_bytes(d).is_some_and(|b| b.len() >= 4)).ok_or("shop_checkout_required")?;
    let amount = atomic_text(order.get("amountAtomic")).filter(|a| *a > 0).ok_or("shop_checkout_required")?;
    if order.get("gasPayer").and_then(Value::as_str) != Some("buyer") {
        return Err("shop_checkout_required".into());
    }
    match order.get("assetKind").and_then(Value::as_str) {
        Some("erc20") => {
            let approval = payment.get("approval").ok_or("shop_checkout_required")?;
            let to = address(approval.get("tokenContract")).ok_or("shop_checkout_required")?;
            let approve = approval.get("data").and_then(Value::as_str).filter(|d| hex_bytes(d).is_some()).ok_or("shop_checkout_required")?;
            Ok(vec![(to, "0x0".into(), approve.to_owned()), (contract, "0x0".into(), data.to_owned())])
        }
        Some("native") => Ok(vec![(contract, format!("0x{amount:x}"), data.to_owned())]),
        _ => Err("shop_checkout_required".into()),
    }
}

// ------------------------------------------------------------------ the chain check

/// The on-chain half of the checks (`agent_chain_check`): the token's facts and the exactness of its transfers on two or more
/// public RPC hosts that agree. Behind a trait so tests script the chain.
#[allow(async_fn_in_trait)]
pub trait TokenCheck {
    /// `Ok` only when the purchase's token is what Commerce's entry says it is and a transfer of it is exact. The error is the
    /// stable reason the purchase prompts.
    async fn check(&self, purchase: &VerifiedPurchase) -> Result<(), &'static str>;
}

/// The real check over a `ChainReader`.
pub struct ChainCheck<R: ChainReader>(pub R);

impl<R: ChainReader> TokenCheck for ChainCheck<R> {
    async fn check(&self, purchase: &VerifiedPurchase) -> Result<(), &'static str> {
        let facts = if purchase.is_native() {
            read_native_facts(&self.0, purchase.chain_id()).await?
        } else {
            read_token_facts(&self.0, purchase.chain_id(), purchase.token()).await?
        };
        if facts.symbol != purchase.symbol() {
            return Err("token_symbol_mismatch");
        }
        if facts.decimals != purchase.decimals() {
            return Err("token_decimals_mismatch");
        }
        if purchase.is_native() {
            return Ok(());
        }
        match transfer_verdict(&self.0, purchase.chain_id(), purchase.token(), purchase.payer()).await {
            Verdict::Exact => Ok(()),
            Verdict::Taxed => Err("token_taxed"),
            Verdict::Unverified => Err("token_unverified"),
        }
    }
}

/// `verify_purchase`, then the chain check. `Err` is the reason the purchase prompts.
async fn verify_all<C: TokenCheck>(check: &C, order: &Value, product: &Value, wallet: &str, now: u64) -> Result<VerifiedPurchase, &'static str> {
    let purchase = verify_purchase(order, product, wallet, now)?;
    check.check(&purchase).await?;
    Ok(purchase)
}

// ------------------------------------------------------------------ Commerce and the wallet

/// Commerce as the tools reach it.
#[allow(async_fn_in_trait)]
pub trait Shop {
    async fn products(&self, query: &str) -> Result<Vec<Value>, String>;
    async fn product(&self, id: &str) -> Result<Value, String>;
    /// The Account agent-spending grant held on this device, if any.
    fn agent_grant(&self) -> Option<String>;
    async fn place_order(&self, args: &BuyArgs, priced: bool, grant: Option<&str>) -> Result<Value, String>;
    async fn submit(&self, order_id: &str, access_token: &str, transaction: &str) -> Result<Value, String>;
    /// A V4 order (purchase-commitment SBT, `purchase_checkout::place_digital_order`): the device picks the holder and the
    /// commitment, Commerce answers with the order. Not vetted yet.
    async fn place_v4_order(&self, market: &Market, args: &BuyArgs, title: &str) -> Result<Placed, String>;
    /// Ties a vetted V4 order to the device's purchase ledger (`paid` once the payment is mined).
    fn record_v4_order(&self, index: u32, order_id: &str, paid: bool) -> Result<(), String>;
}

/// The device wallet as the tools reach it.
#[allow(async_fn_in_trait)]
pub trait ShopWallet {
    fn address(&self) -> Result<String, String>;
    /// Is the agent-purchase switch on? (yes/no only)
    fn agent_enabled(&self) -> bool;
    /// `Ok(None)`: not admitted to the silent path; prompt instead. Nothing was signed.
    async fn pay_silent(&self, purchase: &VerifiedPurchase) -> Result<Option<Vec<String>>, String>;
    /// The native OS prompt for the order's calls.
    async fn pay_prompted(&self, chain_id: u64, calls: &[(String, String, String)], summary: &str) -> Result<Vec<String>, String>;
}

/// The real Commerce.
pub struct HubShop;

const GRANT_SERVICE: &str = "jkamma-hub";
const GRANT_ENTRY: &str = "commerce-agent-grant";

impl Shop for HubShop {
    async fn products(&self, query: &str) -> Result<Vec<Value>, String> {
        let body = crate::commerce::catalog_filtered(Some(query), None, None, None, None, None, None, None).await?;
        Ok(body.get("products").and_then(Value::as_array).cloned().unwrap_or_default())
    }
    async fn product(&self, id: &str) -> Result<Value, String> {
        Ok(crate::commerce::public_product(id).await?.get("product").cloned().unwrap_or(Value::Null))
    }
    fn agent_grant(&self) -> Option<String> {
        // Written only by a future Account grant flow; nothing in this build sets it, so every order is an ordinary one.
        keyring::Entry::new(GRANT_SERVICE, GRANT_ENTRY).ok()?.get_password().ok().filter(|g| !g.is_empty() && g.len() <= 8192)
    }
    async fn place_order(&self, args: &BuyArgs, priced: bool, grant: Option<&str>) -> Result<Value, String> {
        // A priced token is ordered by its address; an unpriced one only as the legacy converted order, which always prompts.
        let token = priced.then_some(args.token.as_str());
        let legacy = (!priced).then(|| crate::byok::market::symbol_of_token(args.chain_id, &args.token)).flatten();
        crate::commerce::agent_order_create(&args.product, args.quantity, token, legacy, args.chain_id, &args.country, grant).await
    }
    async fn submit(&self, order_id: &str, access_token: &str, transaction: &str) -> Result<Value, String> {
        crate::commerce::order_submit(order_id, access_token, transaction).await
    }
    async fn place_v4_order(&self, market: &Market, args: &BuyArgs, title: &str) -> Result<Placed, String> {
        purchase_checkout::place_digital_order(market, &args.product, title, &args.token, &args.country).await
    }
    fn record_v4_order(&self, index: u32, order_id: &str, paid: bool) -> Result<(), String> {
        purchase_checkout::record_order(index, order_id, paid)
    }
}

/// The real device wallet. Every prompted transaction goes through the existing native dialog.
pub struct DeviceWallet<'a> {
    pub app: &'a tauri::AppHandle,
}

async fn mined(chain_id: u64, hash: String) -> Result<(), String> {
    use crate::byok::market_channel::{wait_mined, RpcChain};
    wait_mined(&RpcChain, chain_id, &hash, 45, std::time::Duration::from_secs(2)).await
}

impl ShopWallet for DeviceWallet<'_> {
    fn address(&self) -> Result<String, String> {
        crate::desktop_wallet::wallet_address()
    }
    fn agent_enabled(&self) -> bool {
        crate::desktop_wallet::agent_purchases_enabled()
    }
    async fn pay_silent(&self, purchase: &VerifiedPurchase) -> Result<Option<Vec<String>>, String> {
        let chain_id = purchase.chain_id();
        crate::desktop_wallet::send_agent_purchase(purchase, move |hash| mined(chain_id, hash)).await
    }
    async fn pay_prompted(&self, chain_id: u64, calls: &[(String, String, String)], summary: &str) -> Result<Vec<String>, String> {
        if calls.len() == 1 {
            let (to, value, data) = &calls[0];
            let hash = crate::desktop_wallet::send_contract_confirmed(self.app, chain_id, to, value, data, summary).await?;
            mined(chain_id, hash.clone()).await?;
            return Ok(vec![hash]);
        }
        if calls.iter().any(|(_, value, _)| value != "0x0") {
            return Err("shop_checkout_required".into());
        }
        let pairs: Vec<(String, String)> = calls.iter().map(|(to, _, data)| (to.clone(), data.clone())).collect();
        crate::desktop_wallet::send_contract_sequence_confirmed(self.app, chain_id, &pairs, summary, move |hash| mined(chain_id, hash)).await
    }
}

// ------------------------------------------------------------------ arguments

fn invalid() -> String {
    "shop_request_invalid".to_owned()
}

fn object<'a>(args: &'a Value, allowed: &[&str]) -> Result<&'a Map<String, Value>, String> {
    let map = args.as_object().ok_or_else(invalid)?;
    if map.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid());
    }
    Ok(map)
}

fn text<'a>(map: &'a Map<String, Value>, key: &str, max_chars: usize) -> Result<Option<&'a str>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.chars().count() <= max_chars && !s.chars().any(char::is_control) => Ok(Some(s.trim())),
        _ => Err(invalid()),
    }
}

fn product_id(map: &Map<String, Value>) -> Result<String, String> {
    let id = text(map, "product", 36)?.ok_or_else(invalid)?.to_ascii_lowercase();
    if uuid::Uuid::parse_str(&id).is_ok_and(|u| u.to_string() == id) { Ok(id) } else { Err(invalid()) }
}

fn quantity(map: &Map<String, Value>) -> Result<u64, String> {
    match map.get("quantity") {
        None | Some(Value::Null) => Ok(1),
        Some(Value::Number(n)) => n.as_u64().filter(|q| (1..=20).contains(q)).ok_or_else(invalid),
        _ => Err(invalid()),
    }
}

fn chain_arg(map: &Map<String, Value>) -> Result<Option<u64>, String> {
    match map.get("chainId") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().filter(|c| *c > 0 && *c <= 9_007_199_254_740_991).map(Some).ok_or_else(invalid),
    }
}

/// A token argument: an address, or `native` / the zero address for the chain's coin. Lowercase address out.
fn token_arg(map: &Map<String, Value>) -> Result<Option<String>, String> {
    let Some(raw) = text(map, "token", 42)? else { return Ok(None) };
    if raw.eq_ignore_ascii_case("native") {
        return Ok(Some(ZERO_ADDRESS.to_owned()));
    }
    address(Some(&Value::String(raw.to_owned()))).map(Some).ok_or_else(invalid)
}

/// A checked `shop_buy` argument object.
#[derive(Debug, Clone)]
pub struct BuyArgs {
    pub product: String,
    pub quantity: u64,
    pub chain_id: u64,
    /// The token's lowercase address; the zero address is the chain's native coin.
    pub token: String,
    /// The run-budget key of the token: its market symbol for the four known tokens, else `"<chainId>:<address>"`.
    pub asset: &'static str,
    pub country: String,
    pub max_atomic: u128,
}

fn buy_args(args: &Value) -> Result<BuyArgs, String> {
    let map = object(args, &["product", "quantity", "token", "asset", "chainId", "billingCountry", "maxAtomic"])?;
    let product = product_id(map)?;
    let quantity = quantity(map)?;
    let chain_id = chain_arg(map)?.ok_or_else(invalid)?;
    // `token` names the token. `asset` is only an alias for a token the API market tables know on that chain.
    let named = token_arg(map)?;
    let alias = match text(map, "asset", 12)? {
        None => None,
        Some(symbol) => {
            let found: Vec<String> = crate::byok::market::market_token_keys(symbol).into_iter().filter(|(chain, ..)| *chain == chain_id).map(|(_, token, ..)| token).collect();
            match found.as_slice() {
                [only] => Some(only.clone()),
                _ => return Err(invalid()),
            }
        }
    };
    let token = match (named, alias) {
        (Some(a), Some(b)) if a != b => return Err(invalid()),
        (Some(a), _) | (None, Some(a)) => a,
        (None, None) => return Err(invalid()),
    };
    let asset = crate::run_budget::token_key(chain_id, &token).and_then(|key| crate::run_budget::canonical_asset(&key)).ok_or_else(invalid)?;
    let country = text(map, "billingCountry", 2)?.map(str::to_ascii_uppercase).filter(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase())).ok_or_else(invalid)?;
    let max_atomic = match map.get("maxAtomic") {
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 39 && s.bytes().all(|b| b.is_ascii_digit()) => s.parse::<u128>().ok().filter(|v| *v > 0),
        _ => None,
    }
    .ok_or_else(invalid)?;
    // The four known tokens keep their per-call hard cap; any other token is bounded by the run's and the device's own figures.
    if crate::byok::market::hard_cap_of(asset).is_some_and(|cap| max_atomic > cap) {
        return Err("shop_over_max".into());
    }
    Ok(BuyArgs { product, quantity, chain_id, token, asset, country, max_atomic })
}

/// The error a tool answers with: a stable code, nothing else.
pub fn stable_error(error: &str) -> String {
    match error {
        "run_budget_exhausted" | "run_budget_unset" | "run_cancelled" | "approval_denied" | "shop_request_invalid" | "shop_unavailable"
        | "shop_over_max" | "shop_checkout_required" | "shop_private_blocked" | "shop_remote_not_allowed" | "shop_payment_unconfirmed"
        | "no_price_in_token" | "marketplace_chain_unavailable" => error.to_owned(),
        "wallet_user_rejected" => "approval_denied".to_owned(),
        "market_request_invalid" | "invalid_request" | "commerce_product_invalid" => "shop_request_invalid".to_owned(),
        e if e.starts_with("wallet_chain_switch_required") => "shop_chain_switch_required".to_owned(),
        _ => "shop_unavailable".to_owned(),
    }
}

fn gate(budget: &RunBudget) -> Result<(), String> {
    if !released() {
        return Err("shop_unavailable".into());
    }
    if budget.is_remote() {
        return Err("shop_remote_not_allowed".into());
    }
    Ok(())
}

fn kind_of(product: &Value) -> &str {
    product.get("fulfillmentType").and_then(Value::as_str).unwrap_or("")
}

// ------------------------------------------------------------------ shop_search

/// `shop_search`: `{query, limit?}` -> `{products: [{id, title, kind, priceJpyc, agentBuyable}]}`. Public catalog only.
pub async fn search_in<K: Shop>(shop: &K, args: Value, budget: &RunBudget) -> Result<Value, String> {
    gate(budget)?;
    if budget.is_private() {
        return Err("shop_private_blocked".into());
    }
    let map = object(&args, &["query", "limit"])?;
    let query = text(map, "query", MAX_QUERY_CHARS)?.unwrap_or("").to_owned();
    let limit = match map.get("limit") {
        None | Some(Value::Null) => DEFAULT_LIMIT,
        Some(Value::Number(n)) => n.as_u64().filter(|v| (1..=MAX_LIMIT).contains(v)).ok_or_else(invalid)? as usize,
        _ => return Err(invalid()),
    };
    let raws = shop.products(&query).await.map_err(|_| "shop_unavailable".to_owned())?;
    let products: Vec<Value> = raws
        .iter()
        .filter(|raw| raw.get("id").and_then(Value::as_str).is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()))
        .take(limit)
        .map(|raw| {
            let kind = kind_of(raw);
            json!({
                "id": raw["id"],
                "title": crate::byok::market::clean_text(raw.get("title").and_then(Value::as_str).unwrap_or(""), 80),
                "kind": kind,
                "priceJpyc": raw.get("priceJpyc").and_then(Value::as_u64),
                "agentBuyable": silent_kind(kind),
            })
        })
        .collect();
    Ok(json!({ "products": products, "untrusted": true }))
}

pub async fn search(args: Value, budget: &RunBudget) -> Result<Value, String> {
    search_in(&HubShop, args, budget).await
}

// ------------------------------------------------------------------ shop_quote

/// `shop_quote`: `{product, quantity?, chainId?, token?}` -> `{product, kind, priceJpyc, quantity, agentBuyable, tokenPrices:
/// [{chainId, token, symbol, decimals, amountAtomic, subtotalAtomic, silent}], autoApprove, runRemaining}`. `silent` is only a
/// hint that a payment contract is deployed on that chain and the item may be bought by an agent. With `{chainId, token}` and
/// no entry for it the answer is `{"priced": false, "reason": "no_price_in_token"}`. `autoApprove` is only `on`/`off` (the
/// agent switch); the device's limits are never returned. The exact amount is Commerce's order, made by `shop_buy`; the
/// purchase is silent only if that order passes every check.
pub async fn quote_in<K: Shop, W: ShopWallet>(shop: &K, wallet: &W, args: Value, budget: &RunBudget) -> Result<Value, String> {
    gate(budget)?;
    let map = object(&args, &["product", "quantity", "chainId", "token"])?;
    let id = product_id(map)?;
    let quantity = quantity(map)?;
    let chain_filter = chain_arg(map)?;
    let token_filter = token_arg(map)?;
    if token_filter.is_some() && chain_filter.is_none() {
        return Err(invalid());
    }
    let product = shop.product(&id).await.map_err(|_| "shop_unavailable".to_owned())?;
    let kind = kind_of(&product).to_owned();
    let entries: Vec<PriceEntry> = price_entries(&product)
        .into_iter()
        .filter(|e| chain_filter.is_none_or(|c| c == e.chain_id) && token_filter.as_ref().is_none_or(|t| *t == e.token))
        .collect();
    if token_filter.is_some() && entries.is_empty() {
        return Ok(json!({ "priced": false, "reason": "no_price_in_token" }));
    }
    let agent_buyable = silent_kind(&kind);
    let prices: Vec<Value> = entries
        .iter()
        .map(|e| {
            json!({
                "chainId": e.chain_id,
                "token": e.token,
                "symbol": e.symbol,
                "decimals": e.decimals,
                "amountAtomic": e.amount.to_string(),
                "subtotalAtomic": e.amount.checked_mul(u128::from(quantity)).map(|v| v.to_string()),
                "silent": agent_buyable && (contract_in(MAINNET_CONTRACTS, e.chain_id).is_some() || (kind == "digital" && quantity == 1 && e.token != ZERO_ADDRESS && v4_market(e.chain_id).is_some())),
            })
        })
        .collect();
    let price = product.get("priceJpyc").and_then(Value::as_u64);
    Ok(json!({
        "product": id,
        "kind": kind,
        "priceJpyc": price,
        "quantity": quantity,
        "subtotalJpyc": price.and_then(|p| p.checked_mul(quantity)),
        "agentBuyable": agent_buyable,
        "tokenPrices": prices,
        "autoApprove": if wallet.agent_enabled() { "on" } else { "off" },
        "runRemaining": budget.remaining_json(),
    }))
}

pub async fn quote(args: Value, budget: &RunBudget, app: &tauri::AppHandle) -> Result<Value, String> {
    quote_in(&HubShop, &DeviceWallet { app }, args, budget).await
}

// ------------------------------------------------------------------ shop_buy

/// `shop_buy`: `{product, quantity?, chainId, token (or asset), billingCountry, maxAtomic}` -> `{orderId, status, paidAtomic,
/// asset, token, chainId, mode, runRemaining}`. `mode` is `silent` (inside the device budget, no prompt) or `prompted` (the user
/// confirmed the native dialog).
pub async fn buy_in<K: Shop, W: ShopWallet, C: TokenCheck>(shop: &K, wallet: &W, check: &C, args: Value, budget: &RunBudget, now: u64) -> Result<Value, String> {
    gate(budget).map_err(|e| stable_error(&e))?;
    // 1. Arguments.
    let parsed = buy_args(&args).map_err(|e| stable_error(&e))?;
    if budget.is_private() {
        return Err("shop_private_blocked".into());
    }
    // 2. The run's reservation: never more than the cap leaves. Nothing is ordered before it.
    let left = budget.remaining().get(parsed.asset).copied().unwrap_or(0);
    let wanted = parsed.max_atomic.min(left);
    if wanted == 0 {
        return Err(if budget.cap(parsed.asset) == 0 { "run_budget_unset" } else { "run_budget_exhausted" }.into());
    }
    let hold = Hold::reserve(budget, parsed.asset, wanted).map_err(|e| stable_error(&e))?;
    match paid_buy(shop, wallet, check, &parsed, &hold, now).await {
        Ok(done) => {
            hold.finish_ok(done.paid);
            Ok(json!({
                "orderId": done.order_id,
                "status": done.status,
                "paidAtomic": done.paid.to_string(),
                "asset": done.symbol,
                "token": parsed.token,
                "chainId": parsed.chain_id,
                "mode": done.mode,
                "runRemaining": budget.remaining_json(),
            }))
        }
        Err(error) => {
            hold.finish_err(&error);
            Err(stable_error(&error))
        }
    }
}

pub async fn buy(args: Value, budget: &RunBudget, app: &tauri::AppHandle) -> Result<Value, String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    buy_in(&HubShop, &DeviceWallet { app }, &ChainCheck(RpcReader), args, budget, now).await
}

struct Bought {
    order_id: String,
    status: String,
    paid: u128,
    symbol: String,
    mode: &'static str,
}

/// How a checked order is paid. Pure: `verified` is `verify_all`'s answer, `_grant_used` whether Commerce accepted the
/// order under the Account agent grant (an extra server-side limit when present; the device budget is the gate, AGENTS.md 2026-12-07), `switch_on` the device's agent switch. Only `Silent` may skip the prompt, and the
/// wallet still applies the per-payment and per-day limits and writes the history before signing.
#[derive(Debug, PartialEq)]
pub enum Route {
    Silent,
    Prompt(&'static str),
}

pub fn route(verified: &Result<VerifiedPurchase, &'static str>, _grant_used: bool, switch_on: bool) -> Route {
    match verified {
        Err(reason) => Route::Prompt(reason),
        Ok(_) if !switch_on => Route::Prompt("agent_switch_off"),
        Ok(_) => Route::Silent,
    }
}

async fn paid_buy<K: Shop, W: ShopWallet, C: TokenCheck>(shop: &K, wallet: &W, check: &C, args: &BuyArgs, hold: &Hold<'_>, now: u64) -> Result<Bought, String> {
    // 3. The product: only digital goods and services are bought by an agent. Physical goods need the shop screen
    //    (the delivery address is confirmed there), so they are refused here before any order exists.
    let product = shop.product(&args.product).await.map_err(|_| "shop_unavailable".to_owned())?;
    if !silent_kind(kind_of(&product)) {
        return Err("shop_checkout_required".into());
    }
    let address = wallet.address()?;
    // A chain whose pinned payment contract is V4 (purchase-commitment SBT, the human checkout's contract) has its own path;
    // V2 calldata is never sent to it and V4 calldata never goes through the V2 checks.
    if let Some(market) = v4_market(args.chain_id) {
        return paid_buy_v4(shop, wallet, check, args, hold, now, &product, &market, &address).await;
    }
    // 4. The order is Commerce's quote. A token the seller has priced is ordered by its address; an unpriced token can only be
    //    a legacy converted order (a known market symbol), which never passes `verify_purchase` and so always prompts; any
    //    other unpriced token has no order at all. Under the Account agent grant Commerce checks its own limit; a missing,
    //    refused or unsupported grant gives an ordinary order; the device budget still decides.
    let priced = price_in(&product, args.chain_id, &args.token).is_some();
    if !priced && crate::byok::market::symbol_of_token(args.chain_id, &args.token).is_none() {
        return Err("no_price_in_token".into());
    }
    let grant = shop.agent_grant();
    let (order, grant_used) = match grant.as_deref() {
        Some(grant) => match shop.place_order(args, priced, Some(grant)).await {
            Ok(order) => (order, true),
            Err(code) if code.starts_with("agent_grant") || code == "invalid_payment_authorization" || code == "token_price_channel_unsupported" => (shop.place_order(args, priced, None).await?, false),
            Err(code) => return Err(code),
        },
        None => (shop.place_order(args, priced, None).await?, false),
    };
    let order_id = order.get("id").and_then(Value::as_str).ok_or("shop_unavailable")?.to_owned();
    let token = order.get("accessToken").and_then(Value::as_str).ok_or("shop_unavailable")?.to_owned();
    // 5. The order must be the one asked for, for this wallet, and not above the reservation.
    let amount = atomic_text(order.get("amountAtomic")).filter(|a| *a > 0).ok_or("shop_unavailable")?;
    let order_token = match order.get("tokenContract") {
        None | Some(Value::Null) => ZERO_ADDRESS.to_owned(),
        other => self::address(other).ok_or("shop_unavailable")?,
    };
    if order.get("status").and_then(Value::as_str) != Some("awaiting_payment")
        || order.get("productId").and_then(Value::as_str) != Some(args.product.as_str())
        || order.get("quantity").and_then(Value::as_u64) != Some(args.quantity)
        || order.get("chainId").and_then(Value::as_u64) != Some(args.chain_id)
        || order_token != args.token
        || self::address(order.get("buyerWallet")).as_deref() != Some(address.to_ascii_lowercase().as_str())
    {
        return Err("shop_unavailable".into());
    }
    let symbol = crate::byok::market::clean_text(order.get("currency").and_then(Value::as_str).unwrap_or(""), 12);
    if amount > args.max_atomic {
        return Err("shop_over_max".into());
    }
    hold.permits(args.asset, amount)?;
    // 6. Every check on the exact transactions, and on the chain.
    let verified = verify_all(check, &order, &product, &address, now).await;
    let route = route(&verified, grant_used, wallet.agent_enabled());
    // 7. The wallet. The reservation is marked before the wallet is asked (hub-direct semantics: a refusal before any
    //    transaction exists still releases it).
    hold.ensure_live()?;
    hold.signed(Path2::Direct, amount)?;
    let mut hashes = None;
    if let (Route::Silent, Ok(purchase)) = (&route, &verified) {
        hashes = wallet.pay_silent(purchase).await?;
    }
    let mode = if hashes.is_some() { "silent" } else { "prompted" };
    let hashes = match hashes {
        Some(h) => h,
        None => {
            let calls = prompt_calls(&order)?;
            let title = crate::byok::market::clean_text(product.get("title").and_then(Value::as_str).unwrap_or(""), 60);
            let summary = format!("AIの購入: {title} × {} ({amount} {symbol})", args.quantity);
            wallet.pay_prompted(args.chain_id, &calls, &summary).await?
        }
    };
    let last = hashes.last().ok_or("shop_payment_unconfirmed")?;
    // 8. Commerce verifies the transaction itself. A failure here does not undo the payment: the money moved.
    let status = match shop.submit(&order_id, &token, last).await {
        Ok(body) => body.pointer("/order/status").and_then(Value::as_str).unwrap_or("submitted").to_owned(),
        Err(_) => "submit_pending".to_owned(),
    };
    Ok(Bought { order_id, status, paid: amount, symbol, mode })
}

// ------------------------------------------------------------------ V4 (purchase-commitment SBT)

/// The V4 market of a chain: the pin row of the human checkout (`purchase_checkout::market_in`: the generated mainnet row and
/// Fuji). Not a second copy of the addresses; never taken from a quote, Commerce or Hub. `None`: the chain is a V2 chain or not deployed.
fn v4_market_in(mainnet: Option<(&'static str, &'static str)>, chain_id: u64) -> Option<Market> {
    purchase_checkout::market_in(mainnet, chain_id).ok()
}

fn v4_market(chain_id: u64) -> Option<Market> {
    v4_market_in(crate::p2p_market_pins::MAINNET_MARKET, chain_id)
}

/// The latest deadline a silent V4 payment may carry (seconds after now).
const V4_MAX_DEADLINE_SECS: u128 = 7 * 24 * 3600;

/// Checks of a V4 order. `Err`: `purchase_checkout::vet_order` (the human checkout's own check: contract, exact price, payer, asset,
/// approval, holder, commitment) refused it, so nothing is paid. `Ok((vetted, Err(reason)))`: the order is the human checkout's order
/// but not one an agent may pay silently (reason: payee, deadline, referrer or symbol), so it prompts with the vetted calls.
/// `Ok((vetted, Ok(purchase)))`: every check passed. The agent never names a referrer: the order carries none unless Commerce names
/// one in `referrer`, and then the calldata must carry exactly that one.
fn verify_v4(market: &Market, order: &Value, args: &BuyArgs, entry: &PriceEntry, placed: &Placed, wallet: &str, now: u64) -> Result<(purchase_checkout::Vetted, Result<VerifiedPurchase, &'static str>), String> {
    let wallet = wallet.to_ascii_lowercase();
    let vetted = purchase_checkout::vet_order(
        order,
        &Expect { market: *market, product_id: &args.product, token: &args.token, wallet: &wallet, holder: &placed.holder, commitment: &placed.commitment, price: entry.amount },
    )
    .map_err(|_| "shop_checkout_required".to_owned())?;
    let words = purchase_checkout::pay_words(&vetted.pay_data).ok_or("shop_checkout_required")?;
    let seller = purchase_checkout::word_address(&words[2]).ok_or("shop_checkout_required")?;
    let referrer = purchase_checkout::word_address(&words[8]).ok_or("shop_checkout_required")?;
    let bps = purchase_checkout::word_u128(&words[9]).ok_or("shop_checkout_required")?;
    let deadline = purchase_checkout::word_u128(&words[11]).ok_or("shop_checkout_required")?;
    let extra = (|| -> Result<(), &'static str> {
        // The seller is the order's payee, and neither the buyer nor the payment contract.
        let payee = address(order.get("payoutWallet")).ok_or("seller_mismatch")?;
        if payee != seller || seller == wallet || seller == market.payment {
            return Err("seller_mismatch");
        }
        if deadline <= u128::from(now) || deadline > u128::from(now) + V4_MAX_DEADLINE_SECS {
            return Err("expired");
        }
        let named = match order.get("referrer") {
            None | Some(Value::Null) => None,
            other => Some(address(other).ok_or("referrer_unexpected")?),
        };
        let none = referrer == ZERO_ADDRESS && bps == 0;
        if !none && named.as_deref() != Some(referrer.as_str()) {
            return Err("referrer_unexpected");
        }
        if order.get("currency").and_then(Value::as_str).is_some_and(|c| c != entry.symbol) {
            return Err("token_symbol_mismatch");
        }
        Ok(())
    })();
    let purchase = extra.map(|()| VerifiedPurchase {
        chain_id: market.chain_id,
        contract: market.payment.to_owned(),
        token: args.token.clone(),
        symbol: entry.symbol.clone(),
        decimals: entry.decimals,
        atomic: entry.amount,
        payer: wallet,
        calls: vec![
            (args.token.clone(), "0x0".to_owned(), vetted.approval_data.clone()),
            (market.payment.to_owned(), "0x0".to_owned(), vetted.pay_data.clone()),
        ],
    });
    Ok((vetted, purchase))
}

#[allow(clippy::too_many_arguments)]
async fn paid_buy_v4<K: Shop, W: ShopWallet, C: TokenCheck>(shop: &K, wallet: &W, check: &C, args: &BuyArgs, hold: &Hold<'_>, now: u64, product: &Value, market: &Market, address: &str) -> Result<Bought, String> {
    // One unit of a digital item priced in an ERC-20 the seller named. Anything else is the shop screen's (no order is made).
    if args.quantity != 1 || args.token == ZERO_ADDRESS || kind_of(product) != "digital" {
        return Err("shop_checkout_required".into());
    }
    let entry = price_in(product, args.chain_id, &args.token).ok_or("no_price_in_token")?;
    if entry.amount > args.max_atomic {
        return Err("shop_over_max".into());
    }
    hold.permits(args.asset, entry.amount)?;
    // The order: the device's own holder and commitment (the human checkout's), vetted before anything is recorded or signed.
    let raw_title = crate::byok::market::clean_text(product.get("title").and_then(Value::as_str).unwrap_or(""), 80);
    let title = if raw_title.trim().is_empty() { "AI purchase".to_owned() } else { raw_title };
    let placed = shop.place_v4_order(market, args, &title).await?;
    let order = placed.order.clone();
    let (vetted, checked) = verify_v4(market, &order, args, &entry, &placed, address, now)?;
    let verified = match checked {
        Ok(purchase) => check.check(&purchase).await.map(|()| purchase),
        Err(reason) => Err(reason),
    };
    shop.record_v4_order(placed.index, &vetted.order_id, false)?;
    let route = route(&verified, false, wallet.agent_enabled());
    hold.ensure_live()?;
    hold.signed(Path2::Direct, entry.amount)?;
    let mut hashes = None;
    if let (Route::Silent, Ok(purchase)) = (&route, &verified) {
        hashes = wallet.pay_silent(purchase).await?;
    }
    let mode = if hashes.is_some() { "silent" } else { "prompted" };
    let hashes = match hashes {
        Some(h) => h,
        None => {
            let calls = vec![
                (args.token.clone(), "0x0".to_owned(), vetted.approval_data.clone()),
                (market.payment.to_owned(), "0x0".to_owned(), vetted.pay_data.clone()),
            ];
            let summary = format!("AIの購入: {title} ({} {})", entry.amount, entry.symbol);
            wallet.pay_prompted(args.chain_id, &calls, &summary).await?
        }
    };
    let last = hashes.last().ok_or("shop_payment_unconfirmed")?;
    // Commerce verifies the transaction itself. A failure here does not undo the payment: the money moved.
    let status = match shop.submit(&vetted.order_id, &vetted.access_token, last).await {
        Ok(body) => body.pointer("/order/status").and_then(Value::as_str).unwrap_or("submitted").to_owned(),
        Err(_) => "submit_pending".to_owned(),
    };
    let _ = shop.record_v4_order(placed.index, &vetted.order_id, true);
    Ok(Bought { order_id: vetted.order_id, status, paid: entry.amount, symbol: entry.symbol, mode })
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;

    pub const WALLET: &str = "0x00000000000000000000000000000000000a11ce";
    pub const SELLER: &str = "0x00000000000000000000000000000000005e11e7";
    pub const CONTRACT: &str = "0x3bbe1bfd1cbf43c28a92812d3d3533d7a432659c";
    pub const USDC: &str = "0x036cbd53842c5426634e7929541ec2318f3dcf7e";
    pub const PRODUCT: &str = "11111111-2222-4333-8444-555555555555";
    pub const NOW: u64 = 1_800_000_000;

    fn addr_word(address: &str) -> String {
        format!("{:0>64}", &address[2..])
    }
    fn uint_word(value: u128) -> String {
        format!("{value:064x}")
    }

    pub fn approve_data(spender: &str, amount: u128) -> String {
        format!("0x095ea7b3{}{}", addr_word(spender), uint_word(amount))
    }

    fn pay_with(selector: [u8; 4], payer: &str, seller: &str, asset: &str, gross: u128, fee_base: u128, deadline: u128) -> String {
        let selector: String = selector.iter().map(|b| format!("{b:02x}")).collect();
        let signature = format!("{}{}", "ab".repeat(65), "00".repeat(31));
        format!(
            "0x{selector}{}{}{}{}{}{}{}{}{}{}{signature}",
            "11".repeat(32),
            addr_word(payer),
            addr_word(seller),
            addr_word(asset),
            uint_word(gross),
            uint_word(fee_base),
            uint_word(7),
            uint_word(deadline),
            uint_word(0x120),
            uint_word(65),
        )
    }

    pub fn pay_data(payer: &str, seller: &str, asset: &str, gross: u128, fee_base: u128, deadline: u128) -> String {
        pay_with(pay_erc20_selector(), payer, seller, asset, gross, fee_base, deadline)
    }

    pub fn pay_native_data(payer: &str, seller: &str, gross: u128, fee_base: u128, deadline: u128) -> String {
        pay_with(pay_native_selector(), payer, seller, ZERO_ADDRESS, gross, fee_base, deadline)
    }

    /// A product sold in Base Sepolia USDC (the seller's own figure per unit) and in the chain's native coin.
    pub fn product(usdc_unit: u128, native_unit: u128) -> Value {
        json!({
            "id": PRODUCT,
            "title": "Tool",
            "fulfillmentType": "digital",
            "priceJpyc": 150,
            "tokenPrices": [
                { "chainId": 84532, "tokenAddress": USDC, "symbol": "USDC", "decimals": 6, "amountAtomic": usdc_unit.to_string() },
                { "chainId": 84532, "tokenAddress": ZERO_ADDRESS, "symbol": "ETH", "decimals": 18, "amountAtomic": native_unit.to_string() },
            ],
        })
    }

    /// A Commerce order for a digital good paid in Base Sepolia USDC through the pinned contract (quantity 1).
    pub fn order(amount: u128) -> Value {
        json!({
            "id": "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
            "productId": PRODUCT,
            "quantity": 1,
            "status": "awaiting_payment",
            "accessToken": "tok",
            "chainId": 84532,
            "currency": "USDC",
            "assetKind": "erc20",
            "tokenContract": "0x036CbD53842c5426634e7929541eC2318f3dCF7e",
            "amountAtomic": amount.to_string(),
            "valueAtomic": "0",
            "fulfillmentType": "digital",
            "gasPayer": "buyer",
            "buyerWallet": WALLET,
            "payoutWallet": SELLER,
            "paymentDestination": CONTRACT,
            "escrow": null,
            "refundablePayment": null,
            "payment": { "contractAddress": "0x3BBE1BFD1CBF43C28A92812d3d3533d7A432659C", "approval": { "tokenContract": USDC, "data": approve_data(CONTRACT, amount) } },
            "transferData": pay_data(WALLET, SELLER, USDC, amount, amount, u128::from(NOW) + 600),
        })
    }

    /// A Commerce order for the same product paid in the chain's native coin.
    pub fn native_order(amount: u128) -> Value {
        let mut o = order(amount);
        o["currency"] = json!("ETH");
        o["assetKind"] = json!("native");
        o["tokenContract"] = json!(ZERO_ADDRESS);
        o["valueAtomic"] = json!(amount.to_string());
        o["payment"] = json!({ "contractAddress": CONTRACT, "approval": null });
        o["transferData"] = json!(pay_native_data(WALLET, SELLER, amount, amount, u128::from(NOW) + 600));
        o
    }

    pub fn verified(amount: u128) -> VerifiedPurchase {
        verify_purchase(&order(amount), &product(amount, 1), WALLET, NOW).expect("the fixture passes")
    }

    pub fn native_verified(amount: u128) -> VerifiedPurchase {
        verify_purchase(&native_order(amount), &product(1, amount), WALLET, NOW).expect("the native fixture passes")
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::*;
    use super::*;
    use crate::agent_chain_check::fakes::{healthy, Script};
    use std::sync::Mutex;

    fn refused(order: &Value) -> &'static str {
        let amount = order["amountAtomic"].as_str().and_then(|a| a.parse::<u128>().ok()).unwrap_or(1);
        verify_purchase(order, &product(amount, amount), WALLET, NOW).map(|_| ()).expect_err("must not be silent")
    }

    #[test]
    fn the_pinned_digital_usdc_order_passes_and_routes_silently_only_with_the_switch() {
        let v = verify_purchase(&order(1_500_000), &product(1_500_000, 1), WALLET, NOW);
        let p = v.as_ref().unwrap();
        assert_eq!((p.chain_id(), p.contract(), p.symbol(), p.atomic(), p.is_native()), (84_532, CONTRACT, "USDC", 1_500_000, false));
        assert_eq!(p.calls()[0], (USDC.to_owned(), "0x0".to_owned(), approve_data(CONTRACT, 1_500_000)));
        assert_eq!((p.calls()[1].0.as_str(), p.calls()[1].1.as_str()), (CONTRACT, "0x0"));
        assert_eq!(route(&v, true, true), Route::Silent);
        assert_eq!(route(&v, true, false), Route::Prompt("agent_switch_off"), "flag off");
        assert_eq!(route(&v, false, true), Route::Silent, "no Account grant: the device budget alone decides");
    }

    #[test]
    fn a_native_order_passes_only_as_pay_native_with_no_approval_and_the_amount_as_value() {
        let p = verify_purchase(&native_order(3_000), &product(1, 3_000), WALLET, NOW).expect("native passes");
        assert!(p.is_native());
        assert_eq!((p.token(), p.symbol(), p.decimals(), p.atomic()), (ZERO_ADDRESS, "ETH", 18, 3_000));
        assert_eq!(p.calls().len(), 1);
        assert_eq!((p.calls()[0].0.as_str(), p.calls()[0].1.as_str()), (CONTRACT, "0xbb8"));
        let p2 = |o: &Value| verify_purchase(o, &product(1, 3_000), WALLET, NOW).map(|_| ()).unwrap_err();
        let mut o = native_order(3_000);
        o["valueAtomic"] = json!("2999");
        assert_eq!(p2(&o), "value_mismatch");
        let mut o = native_order(3_000);
        o["payment"]["approval"] = json!({ "tokenContract": USDC, "data": approve_data(CONTRACT, 3_000) });
        assert_eq!(p2(&o), "approval_mismatch");
        let mut o = native_order(3_000);
        o["transferData"] = json!(pay_data(WALLET, SELLER, ZERO_ADDRESS, 3_000, 3_000, u128::from(NOW) + 600));
        assert_eq!(p2(&o), "selector_mismatch", "payErc20 is not the native payment");
        let mut o = native_order(3_000);
        o["transferData"] = json!(pay_native_data(WALLET, SELLER, 3_001, 3_000, u128::from(NOW) + 600));
        assert_eq!(p2(&o), "amount_mismatch");
        let mut o = native_order(3_000);
        o["transferData"] = json!(pay_native_data(WALLET, SELLER, 3_000, 3_000, u128::from(NOW) + 600).replace(&"0".repeat(64), &format!("{:0>64}", "1")));
        assert!(p2(&o) == "token_mismatch" || p2(&o) == "selector_mismatch" || p2(&o) == "payer_mismatch", "an asset word that is not zero is refused");
        let mut o = native_order(3_000);
        o["tokenContract"] = json!(USDC);
        assert_eq!(p2(&o), "token_mismatch");
    }

    #[test]
    fn a_token_the_seller_has_not_priced_prompts() {
        let o = order(1_000);
        let other = json!({ "id": PRODUCT, "fulfillmentType": "digital", "tokenPrices": [
            { "chainId": 84532, "tokenAddress": SELLER, "symbol": "USDC", "decimals": 6, "amountAtomic": "1000" },
            { "chainId": 8453, "tokenAddress": USDC, "symbol": "USDC", "decimals": 6, "amountAtomic": "1000" } ] });
        assert_eq!(verify_purchase(&o, &other, WALLET, NOW).map(|_| ()).unwrap_err(), "no_price_in_token");
        // the legacy JPYC price is not a token price: no list at all
        let legacy = json!({ "id": PRODUCT, "fulfillmentType": "digital", "priceJpyc": 150 });
        assert_eq!(verify_purchase(&o, &legacy, WALLET, NOW).map(|_| ()).unwrap_err(), "no_price_in_token");
        // an entry with a bad figure never prices anything
        let broken = json!({ "id": PRODUCT, "tokenPrices": [{ "chainId": 84532, "tokenAddress": USDC, "symbol": "USDC", "decimals": 6, "amountAtomic": "0" }] });
        assert_eq!(verify_purchase(&o, &broken, WALLET, NOW).map(|_| ()).unwrap_err(), "no_price_in_token");
    }

    #[test]
    fn an_amount_other_than_the_sellers_price_times_the_quantity_prompts() {
        let o = order(1_000);
        assert_eq!(verify_purchase(&o, &product(999, 1), WALLET, NOW).map(|_| ()).unwrap_err(), "price_mismatch");
        assert_eq!(verify_purchase(&o, &product(1_001, 1), WALLET, NOW).map(|_| ()).unwrap_err(), "price_mismatch");
        // quantity 3 at 500 each is 1500, not 1000
        let mut three = order(1_000);
        three["quantity"] = json!(3);
        assert_eq!(verify_purchase(&three, &product(500, 1), WALLET, NOW).map(|_| ()).unwrap_err(), "price_mismatch");
        let mut three = order(1_500);
        three["quantity"] = json!(3);
        assert!(verify_purchase(&three, &product(500, 1), WALLET, NOW).is_ok());
        // the symbol must be the entry's
        let mut o = order(1_000);
        o["currency"] = json!("JPYC");
        assert_eq!(refused(&o), "token_symbol_mismatch");
    }

    #[test]
    fn a_wrong_contract_prompts() {
        let mut o = order(1_000);
        o["payment"]["contractAddress"] = json!("0x43df65fee6f8ff9bd077e37a7ba0084fabc3af92");
        assert_eq!(refused(&o), "contract_not_pinned");
        let mut o = order(1_000);
        o["paymentDestination"] = json!(SELLER);
        assert_eq!(refused(&o), "contract_not_pinned");
        let mut o = order(1_000);
        o["refundablePayment"] = json!({ "contractAddress": CONTRACT });
        assert_eq!(refused(&o), "contract_not_pinned");
    }

    #[test]
    fn a_wrong_selector_prompts() {
        let mut o = order(1_000);
        let data = o["transferData"].as_str().unwrap().to_owned();
        o["transferData"] = json!(format!("0xdeadbeef{}", &data[10..]));
        assert_eq!(refused(&o), "selector_mismatch");
        // a plain ERC-20 transfer to the contract is not the payment function either
        let mut o = order(1_000);
        o["transferData"] = json!(format!("0xa9059cbb{:0>64}{:064x}", &CONTRACT[2..], 1_000));
        assert_eq!(refused(&o), "selector_mismatch");
        // extra bytes after the signature are refused
        let mut o = order(1_000);
        o["transferData"] = json!(format!("{}00", o["transferData"].as_str().unwrap()));
        assert_eq!(refused(&o), "selector_mismatch");
    }

    #[test]
    fn the_payment_fields_must_equal_the_quote() {
        let mut o = order(1_000);
        o["transferData"] = json!(pay_data(WALLET, SELLER, USDC, 1_001, 1_000, u128::from(NOW) + 600));
        assert_eq!(refused(&o), "amount_mismatch");
        let mut o = order(1_000);
        o["transferData"] = json!(pay_data(WALLET, SELLER, USDC, 1_000, 1_001, u128::from(NOW) + 600));
        assert_eq!(refused(&o), "amount_mismatch", "fee base above the gross");
        let mut o = order(1_000);
        o["amountAtomic"] = json!("999");
        assert_eq!(verify_purchase(&o, &product(1_000, 1), WALLET, NOW).map(|_| ()).unwrap_err(), "price_mismatch", "the quote is not the seller's figure");
    }

    #[test]
    fn an_approval_above_the_amount_or_to_another_spender_prompts() {
        let mut o = order(1_000);
        o["payment"]["approval"]["data"] = json!(approve_data(CONTRACT, 1_001));
        assert_eq!(refused(&o), "approval_mismatch");
        let mut o = order(1_000);
        o["payment"]["approval"]["data"] = json!(approve_data(SELLER, 1_000));
        assert_eq!(refused(&o), "approval_mismatch");
        let mut o = order(1_000);
        o["payment"]["approval"]["data"] = json!(format!("0x095ea7b3{:0>64}{}", &CONTRACT[2..], "f".repeat(64)));
        assert_eq!(refused(&o), "approval_mismatch", "unlimited");
        let mut o = order(1_000);
        o["payment"]["approval"]["tokenContract"] = json!(SELLER);
        assert_eq!(refused(&o), "approval_mismatch", "approval on another token");
    }

    #[test]
    fn a_physical_item_prompts() {
        for kind in ["seller_shipping", "platform_3pl", "pickup", ""] {
            let mut o = order(1_000);
            o["fulfillmentType"] = json!(kind);
            assert_eq!(refused(&o), "item_not_digital", "{kind}");
        }
        let mut o = order(1_000);
        o["escrow"] = json!({ "contractAddress": CONTRACT });
        assert_eq!(refused(&o), "item_not_digital");
        let mut o = order(1_000);
        o["fulfillmentType"] = json!("service");
        assert!(verify_purchase(&o, &product(1_000, 1), WALLET, NOW).is_ok(), "a service may be silent");
    }

    #[test]
    fn the_token_must_be_the_one_the_payment_names() {
        let mut o = order(1_000);
        o["assetKind"] = json!("weird");
        assert_eq!(refused(&o), "asset_kind_unsupported");
        let mut o = order(1_000);
        o["transferData"] = json!(pay_data(WALLET, SELLER, SELLER, 1_000, 1_000, u128::from(NOW) + 600));
        assert_eq!(refused(&o), "token_mismatch", "the payment names another token");
        let mut o = order(1_000);
        o["tokenContract"] = json!(ZERO_ADDRESS);
        assert_eq!(refused(&o), "token_mismatch", "an ERC-20 order cannot name the zero address");
    }

    #[test]
    fn a_chain_without_a_deployed_contract_prompts() {
        // Every mainnet of the table is not deployed yet; so is an unknown chain.
        for chain in [43_114u64, 8453, 42_161, 1, 137, 56, 80_002, 43_113, 31_337] {
            let mut o = order(1_000);
            o["chainId"] = json!(chain);
            assert_eq!(refused(&o), "chain_not_deployed", "{chain}");
        }
        assert!(MAINNET_CONTRACTS.iter().all(|(_, contract)| *contract == ZERO_ADDRESS), "only apply-marketplace-mainnet-address.mjs sets a pin");
        assert!(contract_in(MAINNET_CONTRACTS, 43_114).is_none());
        assert_eq!(contract_in(MAINNET_CONTRACTS, 84_532), Some(CONTRACT));
    }

    /// An order for one token on one mainnet chain, paid through `contract`.
    fn mainnet_order(chain: u64, contract: &str, token: &str, symbol: &str, amount: u128) -> (Value, Value) {
        let mut o = order(amount);
        o["chainId"] = json!(chain);
        o["currency"] = json!(symbol);
        o["tokenContract"] = json!(token);
        o["paymentDestination"] = json!(contract);
        o["payment"] = json!({ "contractAddress": contract, "approval": { "tokenContract": token, "data": approve_data(contract, amount) } });
        o["transferData"] = json!(pay_data(WALLET, SELLER, token, amount, amount, u128::from(NOW) + 600));
        let p = json!({ "id": PRODUCT, "fulfillmentType": "digital", "tokenPrices": [{ "chainId": chain, "tokenAddress": token, "symbol": symbol, "decimals": 18, "amountAtomic": amount.to_string() }] });
        (o, p)
    }

    #[test]
    fn a_chain_is_silent_once_its_line_is_applied_and_only_through_the_pinned_contract() {
        const DEPLOYED: &str = "0x2222222222222222222222222222222222222222";
        const JPYC: &str = "0xe7c3d8c9a439fede00d2600032d5db0be71c3c29";
        const OTHER: &str = "0x7777777777777777777777777777777777777777";
        static APPLIED: &[(u64, &str)] = &[(43114, DEPLOYED), (8453, ZERO_ADDRESS)];
        let (o, p) = mainnet_order(43_114, DEPLOYED, JPYC, "JPYC", 5_000_000_000_000_000_000);
        let v = verify_purchase_in(APPLIED, &o, &p, WALLET, NOW).expect("pinned JPYC order");
        assert_eq!((v.chain_id(), v.contract(), v.symbol()), (43_114, DEPLOYED, "JPYC"));
        // any token the seller prices, not only known stables
        let (o, p) = mainnet_order(43_114, DEPLOYED, OTHER, "WETH", 7);
        assert_eq!(verify_purchase_in(APPLIED, &o, &p, WALLET, NOW).unwrap().symbol(), "WETH");
        // a contract that is not the pinned one
        let (o, p) = mainnet_order(43_114, CONTRACT, JPYC, "JPYC", 1_000);
        assert_eq!(verify_purchase_in(APPLIED, &o, &p, WALLET, NOW).map(|_| ()).unwrap_err(), "contract_not_pinned");
        // a chain whose line is still the zero address
        let (o, p) = mainnet_order(8_453, DEPLOYED, JPYC, "JPYC", 1_000);
        assert_eq!(verify_purchase_in(APPLIED, &o, &p, WALLET, NOW).map(|_| ()).unwrap_err(), "chain_not_deployed");
    }

    #[test]
    fn payer_seller_and_deadline_must_match() {
        let mut o = order(1_000);
        o["transferData"] = json!(pay_data(SELLER, SELLER, USDC, 1_000, 1_000, u128::from(NOW) + 600));
        assert_eq!(refused(&o), "payer_mismatch");
        let mut o = order(1_000);
        o["transferData"] = json!(pay_data(WALLET, CONTRACT, USDC, 1_000, 1_000, u128::from(NOW) + 600));
        assert_eq!(refused(&o), "seller_mismatch");
        let mut o = order(1_000);
        o["transferData"] = json!(pay_data(WALLET, SELLER, USDC, 1_000, 1_000, u128::from(NOW)));
        assert_eq!(refused(&o), "expired");
        let mut o = order(1_000);
        o["gasPayer"] = json!("merchant");
        assert_eq!(refused(&o), "gas_not_buyer");
    }

    // ---- the chain check, with a scripted chain

    fn checked(script: Script, amount: u128) -> Result<(), &'static str> {
        let purchase = verified(amount);
        let check = ChainCheck(script);
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(check.check(&purchase))
    }

    #[test]
    fn the_chain_check_lets_an_exact_token_through_and_prompts_for_each_failure_with_its_own_reason() {
        assert_eq!(checked(healthy(84532, "USDC", 6, (9, 9, 9)), 1_000), Ok(()));
        assert_eq!(checked(healthy(84532, "USDC", 6, (9, 8, 8)), 1_000), Err("token_taxed"), "fee on transfer");
        assert_eq!(checked(healthy(84532, "USDC", 6, (0, 0, 0)), 1_000), Err("token_unverified"), "the probe moved nothing");
        assert_eq!(checked(healthy(84532, "DAI", 6, (9, 9, 9)), 1_000), Err("token_symbol_mismatch"), "chain symbol is not Commerce's");
        assert_eq!(checked(healthy(84532, "USDC", 18, (9, 9, 9)), 1_000), Err("token_decimals_mismatch"));
        assert_eq!(checked(healthy(1, "USDC", 6, (9, 9, 9)), 1_000), Err("rpc_chain_mismatch"));
        let no_code = Script::new(|_, method, _| match method {
            "eth_chainId" => Ok(json!("0x14a34")),
            "eth_getCode" => Ok(json!("0x")),
            _ => Err("x".into()),
        });
        assert_eq!(checked(no_code, 1_000), Err("token_no_code"));
        let down = Script::new(|_, _, _| Err("rpc_unreachable".into()));
        assert_eq!(checked(down, 1_000), Err("rpc_unavailable"));
        for which in ["decimals", "symbol"] {
            let split = Script::new(move |host, method, params| {
                let first = host.contains("sepolia.base.org");
                let data = params[0]["data"].as_str().unwrap_or("");
                match method {
                    "eth_chainId" => Ok(json!("0x14a34")),
                    "eth_getCode" => Ok(json!("0x60")),
                    _ if data.starts_with("0x313ce567") => Ok(json!(format!("0x{:064x}", if which == "decimals" && first { 18 } else { 6 }))),
                    _ if data.starts_with("0x95d89b41") => Ok(json!(crate::agent_chain_check::fakes::string_result(if which == "symbol" && first { "USDT" } else { "USDC" }))),
                    _ => Err("x".into()),
                }
            });
            assert_eq!(checked(split, 1_000), Err(if which == "decimals" { "rpc_decimals_disagree" } else { "rpc_symbol_disagree" }));
        }
    }

    #[test]
    fn the_native_chain_check_needs_two_hosts_and_the_chains_coin() {
        let native = native_verified(5_000);
        let run = |script: Script| tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(ChainCheck(script).check(&native));
        let chain_only = |chain: u64| Script::new(move |_, method, _| if method == "eth_chainId" { Ok(json!(format!("0x{chain:x}"))) } else { Err("x".into()) });
        assert_eq!(run(chain_only(84532)), Ok(()));
        assert_eq!(run(chain_only(1)), Err("rpc_chain_mismatch"));
        assert_eq!(run(Script::new(|_, _, _| Err("down".into()))), Err("rpc_unavailable"));
    }

    // ---- V4 (purchase-commitment SBT) on Avalanche C-Chain

    const AVAX_USDC: &str = "0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e";
    const HOLDER: &str = "0x4444444444444444444444444444444444444444";
    const OTHER: &str = "0x6666666666666666666666666666666666666666";
    const REFERRER: &str = "0x9999999999999999999999999999999999999999";
    const V4_PRICE: u128 = 2_000_000;
    const V4_ORDER_ID: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

    fn commit() -> String {
        format!("0x{}", "5e".repeat(32))
    }

    fn word_of(address: &str) -> String {
        format!("{:0>64}", address.trim_start_matches("0x"))
    }

    #[allow(clippy::too_many_arguments)]
    fn v4_pay(payer: &str, seller: &str, asset: &str, gross: u128, commitment: &str, holder: &str, referrer: &str, bps: u128, deadline: u128) -> String {
        let selector: String = selector_of("payErc20((bytes32,address,address,address,uint256,uint256,bytes32,address,address,uint16,uint256,uint48),bytes)").iter().map(|b| format!("{b:02x}")).collect();
        format!(
            "0x{selector}{}{}{}{}{:064x}{:064x}{}{}{}{:064x}{:064x}{:064x}{:064x}{:064x}{}",
            "ab".repeat(32), word_of(payer), word_of(seller), word_of(asset), gross, gross / 100 * 99,
            commitment.trim_start_matches("0x"), word_of(holder), word_of(referrer), bps, 7, deadline, 0x1a0, 65, "cd".repeat(96),
        )
    }

    fn v4_product(price: u128) -> Value {
        json!({ "id": PRODUCT, "title": "Tool", "fulfillmentType": "digital", "tokenPrices": [
            { "chainId": 43114, "tokenAddress": AVAX_USDC, "symbol": "USDC", "decimals": 6, "amountAtomic": price.to_string() } ] })
    }

    fn v4_order(market: &Market) -> Value {
        let deadline = u128::from(NOW) + 600;
        json!({
            "id": V4_ORDER_ID, "accessToken": "tok", "status": "awaiting_payment", "productId": PRODUCT, "quantity": 1, "chainId": market.chain_id,
            "currency": "USDC", "assetKind": "erc20", "tokenContract": AVAX_USDC, "valueAtomic": "0", "gasPayer": "buyer", "buyerWallet": WALLET,
            "payoutWallet": SELLER, "amountAtomic": V4_PRICE.to_string(), "expiresAt": "2030-01-01T00:00:00.000Z",
            "marketplacePayment": { "contractAddress": market.payment, "approval": { "tokenContract": AVAX_USDC, "data": approve_data(market.payment, V4_PRICE) } },
            "transferData": v4_pay(WALLET, SELLER, AVAX_USDC, V4_PRICE, &commit(), HOLDER, ZERO_ADDRESS, 0, deadline),
        })
    }

    fn v4_args() -> BuyArgs {
        BuyArgs { product: PRODUCT.to_owned(), quantity: 1, chain_id: 43114, token: AVAX_USDC.to_owned(), asset: "USDC", country: "JP".to_owned(), max_atomic: V4_PRICE }
    }

    fn placed(order: &Value) -> Placed {
        Placed { order: order.clone(), index: 3, holder: HOLDER.to_owned(), commitment: commit() }
    }

    /// "silent": every check passed. "prompt:<reason>": a human-checkout order the agent may not pay silently. "refuse": not the human checkout's order.
    fn v4_outcome(order: &Value) -> String {
        let market = v4_market(43114).unwrap();
        let entry = price_in(&v4_product(V4_PRICE), 43114, AVAX_USDC).unwrap();
        match verify_v4(&market, order, &v4_args(), &entry, &placed(order), WALLET, NOW) {
            Err(_) => "refuse".to_owned(),
            Ok((_, Ok(_))) => "silent".to_owned(),
            Ok((_, Err(reason))) => format!("prompt:{reason}"),
        }
    }

    #[test]
    fn avalanche_is_a_v4_chain_pinned_to_the_deployment_records_and_v2_chains_are_unchanged() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../smart-wallet-contracts/deployments");
        let read = |path: &str| serde_json::from_str::<Value>(&std::fs::read_to_string(dir.join(path)).unwrap()).unwrap();
        for (path, chain) in [("avalanche/HubMarketplacePaymentV4.json", 43_114u64), ("avalanche-fuji/HubMarketplacePaymentV4.json", 43_113)] {
            let record = read(path);
            let market = v4_market(chain).expect("a V4 chain");
            assert_eq!(market.payment, record["address"].as_str().unwrap().to_lowercase());
            assert_eq!(market.sbt, record["sbt"].as_str().unwrap().to_lowercase());
        }
        assert_eq!(v4_market(43_114).unwrap().payment, "0x6f53dec7941fbae5b6a50947394cb5c421ffed1e");
        assert_eq!(v4_market(43_114).unwrap().sbt, "0xf53dfd33d9c63500c91428c84421827b668edf96");
        assert!(v4_market(84_532).is_none() && v4_market(1).is_none(), "V2 and undeployed chains are not V4 chains");
        assert!(v4_market_in(None, 43_114).is_none(), "an empty pin row fails closed");
        assert_eq!(contract_in(MAINNET_CONTRACTS, 84_532), Some(CONTRACT), "the V2 path still pins Base Sepolia");
    }

    #[test]
    fn a_correct_v4_order_passes_silently_with_the_exact_approval_then_the_vetted_payment() {
        let market = v4_market(43114).unwrap();
        let order = v4_order(&market);
        let entry = price_in(&v4_product(V4_PRICE), 43114, AVAX_USDC).unwrap();
        let (vetted, checked) = verify_v4(&market, &order, &v4_args(), &entry, &placed(&order), WALLET, NOW).unwrap();
        let purchase = checked.unwrap();
        assert_eq!((purchase.chain_id(), purchase.contract(), purchase.atomic(), purchase.is_native()), (43_114, market.payment, V4_PRICE, false));
        assert_eq!(purchase.calls()[0], (AVAX_USDC.to_owned(), "0x0".to_owned(), approve_data(market.payment, V4_PRICE)));
        assert_eq!(purchase.calls()[1], (market.payment.to_owned(), "0x0".to_owned(), vetted.pay_data.clone()));
        assert_eq!(v4_outcome(&order), "silent");
        // The referrer the order names is accepted; the agent never names one itself.
        let mut named = order.clone();
        named["referrer"] = json!(REFERRER);
        named["transferData"] = json!(v4_pay(WALLET, SELLER, AVAX_USDC, V4_PRICE, &commit(), HOLDER, REFERRER, 500, u128::from(NOW) + 600));
        assert_eq!(v4_outcome(&named), "silent");
    }

    #[test]
    fn v4_orders_that_are_not_the_human_checkouts_are_refused_and_nothing_else_is_silent() {
        let market = v4_market(43114).unwrap();
        let good = v4_order(&market);
        let deadline = u128::from(NOW) + 600;
        let mut cases: Vec<(&str, Value, &str)> = Vec::new();
        let mut with = |name: &'static str, expect: &'static str, change: &dyn Fn(&mut Value)| {
            let mut o = good.clone();
            change(&mut o);
            cases.push((name, o, expect));
        };
        with("wrong contract", "refuse", &|o| o["marketplacePayment"]["contractAddress"] = json!(OTHER));
        with("the V2 contract of Base Sepolia", "refuse", &|o| o["marketplacePayment"]["contractAddress"] = json!(CONTRACT));
        with("wrong amount in the order", "refuse", &|o| o["amountAtomic"] = json!((V4_PRICE + 1).to_string()));
        with("wrong amount in the calldata", "refuse", &|o| o["transferData"] = json!(v4_pay(WALLET, SELLER, AVAX_USDC, V4_PRICE + 1, &commit(), HOLDER, ZERO_ADDRESS, 0, deadline)));
        with("different seller in the calldata", "refuse", &|o| o["transferData"] = json!(v4_pay(WALLET, OTHER, AVAX_USDC, V4_PRICE, &commit(), HOLDER, ZERO_ADDRESS, 0, deadline)));
        with("different payee in the order", "refuse", &|o| o["payoutWallet"] = json!(OTHER));
        with("no payee in the order", "prompt:seller_mismatch", &|o| { o.as_object_mut().unwrap().remove("payoutWallet"); });
        with("a referrer the order does not name", "prompt:referrer_unexpected", &|o| o["transferData"] = json!(v4_pay(WALLET, SELLER, AVAX_USDC, V4_PRICE, &commit(), HOLDER, REFERRER, 500, deadline)));
        with("another referrer than the named one", "prompt:referrer_unexpected", &|o| {
            o["referrer"] = json!(OTHER);
            o["transferData"] = json!(v4_pay(WALLET, SELLER, AVAX_USDC, V4_PRICE, &commit(), HOLDER, REFERRER, 500, deadline));
        });
        with("the buyer as referrer", "refuse", &|o| o["transferData"] = json!(v4_pay(WALLET, SELLER, AVAX_USDC, V4_PRICE, &commit(), HOLDER, WALLET, 500, deadline)));
        with("wrong holder", "refuse", &|o| o["transferData"] = json!(v4_pay(WALLET, SELLER, AVAX_USDC, V4_PRICE, &commit(), OTHER, ZERO_ADDRESS, 0, deadline)));
        with("wrong commitment", "refuse", &|o| o["transferData"] = json!(v4_pay(WALLET, SELLER, AVAX_USDC, V4_PRICE, &format!("0x{}", "01".repeat(32)), HOLDER, ZERO_ADDRESS, 0, deadline)));
        with("approve of more than the price", "refuse", &|o| o["marketplacePayment"]["approval"]["data"] = json!(approve_data(market.payment, V4_PRICE + 1)));
        with("unlimited approve", "refuse", &|o| o["marketplacePayment"]["approval"]["data"] = json!(approve_data(market.payment, u128::MAX)));
        with("approve to another spender", "refuse", &|o| o["marketplacePayment"]["approval"]["data"] = json!(approve_data(OTHER, V4_PRICE)));
        with("another payer", "refuse", &|o| o["transferData"] = json!(v4_pay(OTHER, SELLER, AVAX_USDC, V4_PRICE, &commit(), HOLDER, ZERO_ADDRESS, 0, deadline)));
        with("another token", "refuse", &|o| o["transferData"] = json!(v4_pay(WALLET, SELLER, OTHER, V4_PRICE, &commit(), HOLDER, ZERO_ADDRESS, 0, deadline)));
        with("an expired deadline", "prompt:expired", &|o| o["transferData"] = json!(v4_pay(WALLET, SELLER, AVAX_USDC, V4_PRICE, &commit(), HOLDER, ZERO_ADDRESS, 0, u128::from(NOW))));
        with("a deadline a year away", "prompt:expired", &|o| o["transferData"] = json!(v4_pay(WALLET, SELLER, AVAX_USDC, V4_PRICE, &commit(), HOLDER, ZERO_ADDRESS, 0, u128::from(NOW) + 365 * 24 * 3600)));
        with("another symbol", "prompt:token_symbol_mismatch", &|o| o["currency"] = json!("DAI"));
        with("the V2 ABI sent to V4", "refuse", &|o| o["transferData"] = json!(pay_data(WALLET, SELLER, AVAX_USDC, V4_PRICE, V4_PRICE, deadline)));
        with("a truncated calldata", "refuse", &|o| { let t = o["transferData"].as_str().unwrap().to_owned(); o["transferData"] = json!(&t[..t.len() - 2]); });
        with("gas paid by the merchant", "refuse", &|o| o["gasPayer"] = json!("merchant"));
        with("two units", "refuse", &|o| o["quantity"] = json!(2));
        for (name, order, expect) in &cases {
            assert_eq!(&v4_outcome(order), expect, "{name}");
        }
    }

    struct V4Shop {
        product: Value,
        order: Value,
        v4_placed: Mutex<u32>,
        v2_placed: Mutex<u32>,
        records: Mutex<Vec<(u32, String, bool)>>,
        submitted: Mutex<Vec<String>>,
    }

    impl V4Shop {
        fn new(kind: &str) -> Self {
            let mut product = v4_product(V4_PRICE);
            product["fulfillmentType"] = json!(kind);
            V4Shop { product, order: v4_order(&v4_market(43114).unwrap()), v4_placed: Mutex::new(0), v2_placed: Mutex::new(0), records: Mutex::new(vec![]), submitted: Mutex::new(vec![]) }
        }
    }

    impl Shop for V4Shop {
        async fn products(&self, _: &str) -> Result<Vec<Value>, String> {
            Ok(vec![self.product.clone()])
        }
        async fn product(&self, _: &str) -> Result<Value, String> {
            Ok(self.product.clone())
        }
        fn agent_grant(&self) -> Option<String> {
            None
        }
        async fn place_order(&self, _: &BuyArgs, _: bool, _: Option<&str>) -> Result<Value, String> {
            *self.v2_placed.lock().unwrap() += 1;
            Err("the V2 order must not be used on a V4 chain".into())
        }
        async fn submit(&self, _: &str, _: &str, tx: &str) -> Result<Value, String> {
            self.submitted.lock().unwrap().push(tx.to_owned());
            Ok(json!({ "order": { "status": "submitted" } }))
        }
        async fn place_v4_order(&self, _: &Market, _: &BuyArgs, _: &str) -> Result<Placed, String> {
            *self.v4_placed.lock().unwrap() += 1;
            Ok(placed(&self.order))
        }
        fn record_v4_order(&self, index: u32, order_id: &str, paid: bool) -> Result<(), String> {
            self.records.lock().unwrap().push((index, order_id.to_owned(), paid));
            Ok(())
        }
    }

    fn v4_buy_args() -> Value {
        json!({ "product": PRODUCT, "token": AVAX_USDC, "chainId": 43114, "billingCountry": "jp", "maxAtomic": V4_PRICE.to_string() })
    }

    #[tokio::test]
    async fn a_v4_buy_is_silent_inside_the_budget_records_the_ledger_and_never_uses_the_v2_order() {
        let b = budget("v4-silent", 5_000_000);
        let s = V4Shop::new("digital");
        let w = FakeWallet { switch: true, admits: true, events: Mutex::new(vec![]) };
        let c = ChainCheck(healthy(43114, "USDC", 6, (9, 9, 9)));
        let out = buy_in(&s, &w, &c, v4_buy_args(), &b, NOW).await.unwrap();
        assert_eq!((out["mode"].as_str(), out["chainId"].as_u64(), out["paidAtomic"].as_str()), (Some("silent"), Some(43_114), Some("2000000")));
        assert_eq!(*w.events.lock().unwrap(), vec!["silent"]);
        assert_eq!((*s.v4_placed.lock().unwrap(), *s.v2_placed.lock().unwrap()), (1, 0));
        assert_eq!(*s.records.lock().unwrap(), vec![(3, V4_ORDER_ID.to_owned(), false), (3, V4_ORDER_ID.to_owned(), true)]);
        assert_eq!(s.submitted.lock().unwrap().len(), 1);
        // The switch off: the vetted calls go to the native prompt, never silently.
        let b = budget("v4-off", 5_000_000);
        let w = FakeWallet { switch: false, admits: true, events: Mutex::new(vec![]) };
        let out = buy_in(&V4Shop::new("digital"), &w, &c, v4_buy_args(), &b, NOW).await.unwrap();
        assert_eq!(out["mode"], "prompted");
        assert_eq!(*w.events.lock().unwrap(), vec!["prompt"]);
        // A fee-on-transfer token prompts.
        let b = budget("v4-taxed", 5_000_000);
        let w = FakeWallet { switch: true, admits: true, events: Mutex::new(vec![]) };
        let out = buy_in(&V4Shop::new("digital"), &w, &ChainCheck(healthy(43114, "USDC", 6, (9, 8, 8))), v4_buy_args(), &b, NOW).await.unwrap();
        assert_eq!(out["mode"], "prompted");
    }

    #[tokio::test]
    async fn a_v4_buy_that_is_not_the_human_checkouts_order_signs_nothing() {
        let c = ChainCheck(healthy(43114, "USDC", 6, (9, 9, 9)));
        // A physical item (and any non-digital kind) is the shop screen's: no order is made at all.
        for kind in ["pickup", "seller_shipping", "service"] {
            let b = budget(&format!("v4-{kind}"), 5_000_000);
            let s = V4Shop::new(kind);
            let w = FakeWallet { switch: true, admits: true, events: Mutex::new(vec![]) };
            assert_eq!(buy_in(&s, &w, &c, v4_buy_args(), &b, NOW).await.unwrap_err(), "shop_checkout_required", "{kind}");
            assert_eq!((*s.v4_placed.lock().unwrap(), *s.v2_placed.lock().unwrap()), (0, 0));
            assert!(w.events.lock().unwrap().is_empty());
        }
        // A wrong holder, a wrong contract and a V2 ABI are refused before the ledger is touched or the wallet is asked.
        let market = v4_market(43114).unwrap();
        let mut wrong_holder = v4_order(&market);
        wrong_holder["transferData"] = json!(v4_pay(WALLET, SELLER, AVAX_USDC, V4_PRICE, &commit(), OTHER, ZERO_ADDRESS, 0, u128::from(NOW) + 600));
        let mut wrong_contract = v4_order(&market);
        wrong_contract["marketplacePayment"]["contractAddress"] = json!(CONTRACT);
        let mut v2_abi = v4_order(&market);
        v2_abi["transferData"] = json!(pay_data(WALLET, SELLER, AVAX_USDC, V4_PRICE, V4_PRICE, u128::from(NOW) + 600));
        for (i, bad) in [wrong_holder, wrong_contract, v2_abi].into_iter().enumerate() {
            let b = budget(&format!("v4-bad{i}"), 5_000_000);
            let mut s = V4Shop::new("digital");
            s.order = bad;
            let w = FakeWallet { switch: true, admits: true, events: Mutex::new(vec![]) };
            assert_eq!(buy_in(&s, &w, &c, v4_buy_args(), &b, NOW).await.unwrap_err(), "shop_checkout_required", "case {i}");
            assert!(s.records.lock().unwrap().is_empty() && w.events.lock().unwrap().is_empty() && s.submitted.lock().unwrap().is_empty());
        }
        // An unexpected referrer prompts (it is the human checkout's order); it is never signed silently.
        let mut referred = v4_order(&market);
        referred["transferData"] = json!(v4_pay(WALLET, SELLER, AVAX_USDC, V4_PRICE, &commit(), HOLDER, REFERRER, 500, u128::from(NOW) + 600));
        let b = budget("v4-referrer", 5_000_000);
        let mut s = V4Shop::new("digital");
        s.order = referred;
        let w = FakeWallet { switch: true, admits: true, events: Mutex::new(vec![]) };
        assert_eq!(buy_in(&s, &w, &c, v4_buy_args(), &b, NOW).await.unwrap()["mode"], "prompted");
        assert_eq!(*w.events.lock().unwrap(), vec!["prompt"]);
        // Two units are not a V4 purchase.
        let mut two = v4_buy_args();
        two["quantity"] = json!(2);
        let b = budget("v4-two", 5_000_000);
        let s = V4Shop::new("digital");
        let w = FakeWallet { switch: true, admits: true, events: Mutex::new(vec![]) };
        assert_eq!(buy_in(&s, &w, &c, two, &b, NOW).await.unwrap_err(), "shop_checkout_required");
        assert_eq!(*s.v4_placed.lock().unwrap(), 0);
    }

    // ---- the tool, with fakes

    struct FakeShop {
        order: Value,
        product: Value,
        grant: Option<&'static str>,
        placed: Mutex<Vec<(bool, Option<String>)>>,
        submitted: Mutex<Vec<String>>,
    }
    impl Shop for FakeShop {
        async fn products(&self, _: &str) -> Result<Vec<Value>, String> {
            Ok(vec![self.product.clone()])
        }
        async fn product(&self, _: &str) -> Result<Value, String> {
            Ok(self.product.clone())
        }
        fn agent_grant(&self) -> Option<String> {
            self.grant.map(str::to_owned)
        }
        async fn place_order(&self, _: &BuyArgs, priced: bool, grant: Option<&str>) -> Result<Value, String> {
            self.placed.lock().unwrap().push((priced, grant.map(str::to_owned)));
            if grant == Some("bad") {
                return Err("agent_grant_scope_mismatch".into());
            }
            if grant == Some("ai-channel") {
                return Err("token_price_channel_unsupported".into());
            }
            Ok(self.order.clone())
        }
        async fn submit(&self, _: &str, _: &str, tx: &str) -> Result<Value, String> {
            self.submitted.lock().unwrap().push(tx.to_owned());
            Ok(json!({ "order": { "status": "submitted" } }))
        }
        async fn place_v4_order(&self, _: &Market, _: &BuyArgs, _: &str) -> Result<Placed, String> {
            Err("v4_not_used_here".into())
        }
        fn record_v4_order(&self, _: u32, _: &str, _: bool) -> Result<(), String> {
            Err("v4_not_used_here".into())
        }
    }

    struct FakeWallet {
        switch: bool,
        admits: bool,
        events: Mutex<Vec<&'static str>>,
    }
    impl ShopWallet for FakeWallet {
        fn address(&self) -> Result<String, String> {
            Ok(WALLET.to_owned())
        }
        fn agent_enabled(&self) -> bool {
            self.switch
        }
        async fn pay_silent(&self, _: &VerifiedPurchase) -> Result<Option<Vec<String>>, String> {
            self.events.lock().unwrap().push("silent");
            Ok(self.admits.then(|| vec!["0xa".into(), "0xb".into()]))
        }
        async fn pay_prompted(&self, _: u64, calls: &[(String, String, String)], _: &str) -> Result<Vec<String>, String> {
            self.events.lock().unwrap().push("prompt");
            assert!(!calls.is_empty());
            Ok(vec!["0xc".into(), "0xd".into()])
        }
    }

    fn budget(name: &str, usdc: u128) -> RunBudget {
        let dir = std::env::temp_dir().join(format!("agent-shop-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        RunBudget::open(&dir, [("USDC".to_owned(), usdc)].into_iter().collect()).unwrap()
    }

    fn args(max: &str) -> Value {
        json!({ "product": PRODUCT, "token": USDC, "chainId": 84532, "billingCountry": "jp", "maxAtomic": max })
    }

    fn shop(kind: &'static str, grant: Option<&'static str>) -> FakeShop {
        let mut product = product(1_000_000, 1);
        product["fulfillmentType"] = json!(kind);
        FakeShop { order: order(1_000_000), product, grant, placed: Mutex::new(vec![]), submitted: Mutex::new(vec![]) }
    }

    fn exact() -> ChainCheck<Script> {
        ChainCheck(healthy(84532, "USDC", 6, (9, 9, 9)))
    }

    #[tokio::test]
    async fn buy_is_silent_only_with_switch_and_wallet_admission() {
        let b = budget("silent", 5_000_000);
        let s = shop("digital", Some("grant"));
        let w = FakeWallet { switch: true, admits: true, events: Mutex::new(vec![]) };
        let out = buy_in(&s, &w, &exact(), args("2000000"), &b, NOW).await.unwrap();
        assert_eq!((out["mode"].as_str(), out["paidAtomic"].as_str(), out["asset"].as_str()), (Some("silent"), Some("1000000"), Some("USDC")));
        assert_eq!(*w.events.lock().unwrap(), vec!["silent"]);
        assert_eq!(*s.submitted.lock().unwrap(), vec!["0xb".to_owned()]);
        assert_eq!(b.remaining()["USDC"], 4_000_000);
        // the wallet does not admit (over a limit, history failure, switch off on disk): the native prompt
        let b = budget("not-admitted", 5_000_000);
        let w = FakeWallet { switch: true, admits: false, events: Mutex::new(vec![]) };
        let out = buy_in(&shop("digital", Some("grant")), &w, &exact(), args("2000000"), &b, NOW).await.unwrap();
        assert_eq!(out["mode"], "prompted");
        assert_eq!(*w.events.lock().unwrap(), vec!["silent", "prompt"]);
    }

    #[tokio::test]
    async fn the_asset_symbol_is_only_an_alias_resolved_through_the_market_tables() {
        let b = budget("alias", 5_000_000);
        let s = shop("digital", None);
        let w = FakeWallet { switch: true, admits: true, events: Mutex::new(vec![]) };
        let alias = json!({ "product": PRODUCT, "asset": "usdc", "chainId": 84532, "billingCountry": "jp", "maxAtomic": "2000000" });
        assert_eq!(buy_in(&s, &w, &exact(), alias, &b, NOW).await.unwrap()["mode"], "silent");
        // an alias the tables do not know on that chain, or one that disagrees with `token`, is refused
        for bad in [json!({ "asset": "JPYC", "chainId": 84532 }), json!({ "asset": "USDC", "token": SELLER, "chainId": 84532 }), json!({ "chainId": 84532 })] {
            let mut a = json!({ "product": PRODUCT, "billingCountry": "jp", "maxAtomic": "1" });
            for (k, v) in bad.as_object().unwrap() {
                a[k] = v.clone();
            }
            assert_eq!(buy_in(&s, &w, &exact(), a, &budget("alias-bad", 5), NOW).await.unwrap_err(), "shop_request_invalid");
        }
    }

    #[tokio::test]
    async fn every_failed_check_prompts_and_never_signs_silently() {
        let b = budget("prompts", 50_000_000);
        let w = |switch| FakeWallet { switch, admits: true, events: Mutex::new(vec![]) };
        // unpriced token at the product: the order is a mismatch for verify, so it prompts
        let mut s = shop("digital", None);
        s.product["tokenPrices"] = json!([]);
        let wallet = w(true);
        // (an unknown token has no order at all; USDC here is a known market symbol, so a legacy order exists and prompts)
        assert_eq!(buy_in(&s, &wallet, &exact(), args("2000000"), &b, NOW).await.unwrap()["mode"], "prompted");
        assert_eq!(*s.placed.lock().unwrap(), vec![(false, None)], "unpriced: ordered as the legacy converted order");
        assert_eq!(*wallet.events.lock().unwrap(), vec!["prompt"]);
        // a token that is neither priced nor known to the market: no order, a stable error
        let s = shop("digital", None);
        let mut other = args("2000000");
        other["token"] = json!("0x7777777777777777777777777777777777777777");
        assert_eq!(buy_in(&s, &w(true), &exact(), other, &budget("unpriced", 5_000_000), NOW).await.unwrap_err(), "run_budget_unset");
        // the same with a run cap for that token: then it is the stable no_price_in_token and nothing is ordered
        let dir = std::env::temp_dir().join(format!("agent-shop-{}-token-cap", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key = crate::run_budget::token_key(84532, "0x7777777777777777777777777777777777777777").unwrap();
        let capped = RunBudget::open(&dir, [(key, 9_000_000)].into_iter().collect()).unwrap();
        let mut other = args("2000000");
        other["token"] = json!("0x7777777777777777777777777777777777777777");
        assert_eq!(buy_in(&s, &w(true), &exact(), other, &capped, NOW).await.unwrap_err(), "no_price_in_token");
        assert!(s.placed.lock().unwrap().is_empty());
        // amount other than the seller's price
        let mut s = shop("digital", None);
        s.product = product(999_999, 1);
        let wallet = w(true);
        assert_eq!(buy_in(&s, &wallet, &exact(), args("2000000"), &b, NOW).await.unwrap()["mode"], "prompted");
        assert_eq!(*wallet.events.lock().unwrap(), vec!["prompt"]);
        // fee on transfer, no code, a split between hosts: all prompt
        for chain in [
            healthy(84532, "USDC", 6, (9, 8, 8)),
            Script::new(|_, method, _| if method == "eth_chainId" { Ok(json!("0x14a34")) } else { Ok(json!("0x")) }),
            healthy(84532, "USDC", 18, (9, 9, 9)),
        ] {
            let wallet = w(true);
            assert_eq!(buy_in(&shop("digital", None), &wallet, &ChainCheck(chain), args("2000000"), &b, NOW).await.unwrap()["mode"], "prompted");
            assert_eq!(*wallet.events.lock().unwrap(), vec!["prompt"], "no silent attempt");
        }
        // switch off
        let wallet = w(false);
        assert_eq!(buy_in(&shop("digital", None), &wallet, &exact(), args("2000000"), &b, NOW).await.unwrap()["mode"], "prompted");
        assert_eq!(*wallet.events.lock().unwrap(), vec!["prompt"]);
    }

    #[tokio::test]
    async fn a_native_purchase_is_silent_through_pay_native() {
        let b = RunBudget::open(&std::env::temp_dir().join(format!("agent-shop-{}-native", std::process::id())), [(crate::run_budget::token_key(84532, ZERO_ADDRESS).unwrap(), 10_000u128)].into_iter().collect()).unwrap();
        let mut s = shop("digital", None);
        s.product = product(1, 3_000);
        s.order = native_order(3_000);
        let w = FakeWallet { switch: true, admits: true, events: Mutex::new(vec![]) };
        let native_args = json!({ "product": PRODUCT, "token": "native", "chainId": 84532, "billingCountry": "jp", "maxAtomic": "5000" });
        let check = ChainCheck(Script::new(|_, method, _| if method == "eth_chainId" { Ok(json!("0x14a34")) } else { Err("x".into()) }));
        let out = buy_in(&s, &w, &check, native_args, &b, NOW).await.unwrap();
        assert_eq!((out["mode"].as_str(), out["asset"].as_str(), out["paidAtomic"].as_str()), (Some("silent"), Some("ETH"), Some("3000")));
        assert_eq!(*w.events.lock().unwrap(), vec!["silent"]);
    }

    #[tokio::test]
    async fn with_the_switch_off_the_wallet_prompts_and_never_tries_silently() {
        let b = budget("prompt", 5_000_000);
        let s = shop("digital", Some("grant"));
        let w = FakeWallet { switch: false, admits: true, events: Mutex::new(vec![]) };
        let out = buy_in(&s, &w, &exact(), args("2000000"), &b, NOW).await.unwrap();
        assert_eq!(out["mode"], "prompted");
        assert_eq!(*w.events.lock().unwrap(), vec!["prompt"]);
    }

    #[tokio::test]
    async fn without_an_account_grant_the_device_budget_alone_decides() {
        for grant in [None, Some("bad"), Some("ai-channel")] {
            let b = budget("no-grant", 5_000_000);
            let s = shop("digital", grant);
            let w = FakeWallet { switch: true, admits: true, events: Mutex::new(vec![]) };
            let out = buy_in(&s, &w, &exact(), args("2000000"), &b, NOW).await.unwrap();
            assert_eq!(out["mode"], "silent", "{grant:?}");
            assert_eq!(*w.events.lock().unwrap(), vec!["silent"]);
            if let Some(g) = grant {
                assert_eq!(*s.placed.lock().unwrap(), vec![(true, Some(g.to_owned())), (true, None)], "a refused or unsupported grant gives an ordinary order");
            }
        }
    }

    #[tokio::test]
    async fn physical_items_and_over_max_never_reach_the_wallet() {
        let b = budget("physical", 5_000_000);
        let w = FakeWallet { switch: true, admits: true, events: Mutex::new(vec![]) };
        assert_eq!(buy_in(&shop("seller_shipping", Some("grant")), &w, &exact(), args("2000000"), &b, NOW).await.unwrap_err(), "shop_checkout_required");
        assert!(w.events.lock().unwrap().is_empty());
        assert_eq!(b.remaining()["USDC"], 5_000_000, "the reservation is released");

        let b = budget("over", 5_000_000);
        let s = shop("digital", Some("grant"));
        assert_eq!(buy_in(&s, &w, &exact(), args("999999"), &b, NOW).await.unwrap_err(), "shop_over_max");
        assert!(w.events.lock().unwrap().is_empty());
        assert_eq!(b.remaining()["USDC"], 5_000_000);
        // a known token keeps its per-call hard cap (100 USDC)
        assert_eq!(buy_in(&s, &w, &exact(), args("100000001"), &budget("hard", 5_000_000), NOW).await.unwrap_err(), "shop_over_max");
    }

    #[tokio::test]
    async fn the_run_cap_bounds_the_reservation_and_remote_or_private_runs_are_refused() {
        let b = budget("cap", 500_000);
        let w = FakeWallet { switch: true, admits: true, events: Mutex::new(vec![]) };
        assert_eq!(buy_in(&shop("digital", Some("grant")), &w, &exact(), args("2000000"), &b, NOW).await.unwrap_err(), "run_budget_exhausted", "the order is above what the cap leaves");
        assert!(w.events.lock().unwrap().is_empty());
        let b = budget("unset", 0);
        assert_eq!(buy_in(&shop("digital", None), &w, &exact(), args("2000000"), &b, NOW).await.unwrap_err(), "run_budget_unset");
        let b = budget("remote", 5_000_000);
        b.mark_remote();
        assert_eq!(buy_in(&shop("digital", None), &w, &exact(), args("2000000"), &b, NOW).await.unwrap_err(), "shop_remote_not_allowed");
        let b = budget("private", 5_000_000);
        b.mark_private();
        assert_eq!(buy_in(&shop("digital", None), &w, &exact(), args("2000000"), &b, NOW).await.unwrap_err(), "shop_private_blocked");
        assert_eq!(buy_in(&shop("digital", None), &w, &exact(), json!({ "product": "x" }), &budget("bad", 1), NOW).await.unwrap_err(), "shop_request_invalid");
    }

    #[tokio::test]
    async fn search_and_quote_never_order_and_never_reveal_limits() {
        let b = budget("read", 5_000_000);
        let s = shop("digital", Some("grant"));
        let w = FakeWallet { switch: false, admits: true, events: Mutex::new(vec![]) };
        let found = search_in(&s, json!({ "query": "tool" }), &b).await.unwrap();
        assert_eq!(found["products"][0]["agentBuyable"], true);
        let q = quote_in(&s, &w, json!({ "product": PRODUCT, "quantity": 2 }), &b).await.unwrap();
        assert_eq!((q["subtotalJpyc"].as_u64(), q["autoApprove"].as_str()), (Some(300), Some("off")));
        assert_eq!(q["tokenPrices"].as_array().unwrap().len(), 2);
        assert_eq!((q["tokenPrices"][0]["subtotalAtomic"].as_str(), q["tokenPrices"][0]["silent"].as_bool()), (Some("2000000"), Some(true)), "Base Sepolia has a deployed contract");
        assert!(!q.to_string().contains("perPayment") && !q.to_string().contains("perDay"));
        // a token the seller has not priced
        let unpriced = quote_in(&s, &w, json!({ "product": PRODUCT, "chainId": 8453, "token": USDC }), &b).await.unwrap();
        assert_eq!(unpriced, json!({ "priced": false, "reason": "no_price_in_token" }));
        let priced = quote_in(&s, &w, json!({ "product": PRODUCT, "chainId": 84532, "token": "native" }), &b).await.unwrap();
        assert_eq!(priced["tokenPrices"].as_array().unwrap().len(), 1);
        assert_eq!(priced["tokenPrices"][0]["symbol"], "ETH");
        assert_eq!(quote_in(&s, &w, json!({ "product": PRODUCT, "token": USDC }), &b).await.unwrap_err(), "shop_request_invalid", "a token needs its chain");
        assert!(s.placed.lock().unwrap().is_empty() && w.events.lock().unwrap().is_empty());
    }

    #[test]
    fn nothing_here_logs() {
        let source = include_str!("agent_shop.rs");
        for needle in [concat!("print", "ln!("), concat!("eprint", "ln!("), concat!("log", "::"), concat!("tracing", "::"), concat!("dbg", "!(")] {
            assert!(!source.contains(needle), "{needle}");
        }
    }

    #[test]
    fn the_mainnet_table_lines_match_the_apply_script_format() {
        let source = include_str!("agent_shop.rs");
        let lines: Vec<&str> = source.lines().filter(|l| l.starts_with("    (") && l.contains(", ZERO_ADDRESS),")).collect();
        assert_eq!(lines.len(), 17, "one line per marketplace mainnet");
        for line in lines {
            let (id, rest) = line.trim().trim_start_matches('(').split_once(", ").unwrap();
            assert!(id.parse::<u64>().is_ok() && rest == "ZERO_ADDRESS),", "{line}");
        }
    }
}
