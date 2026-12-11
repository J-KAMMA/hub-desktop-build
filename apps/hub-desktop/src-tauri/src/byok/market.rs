//! AI / API market call (docs/hub-ai-market/DESIGN.md). Testnets (Base Sepolia, Avalanche Fuji). Avalanche C-Chain
//! mainnet (43114) is in the table but CLOSED: `MAINNET_ENABLED` is false and its factory / channel are zero.
//!
//! The device calls a listed endpoint directly on the BYOK HTTP path (https, no redirects). Hub never sees the
//! request or the answer. The seller's 402 quote is judged here: only a network in the table below, only that
//! network's USDC, never more than the listed (and the caller's) maximum, only the CREATE2 splitter of the listed
//! seller as payee. The wallet confirmation shows the maximum charge, the payee and the 1% / 99% split; after the
//! user agrees the device signs the EIP-3009 authorization locally and retries once. Any failure ends the call
//! (fail closed).
//!
//! Two entry points share the judge and the signing step: `run` (OpenAI-compatible chat) and `request`
//! (any GET/POST under the listing's base URL).
//!
//! Mainnet needs an external audit of the splitter and a separate explicit owner instruction
//! (docs/mainnet-readiness/MAINNET-SWITCH.md).

use serde_json::{json, Value};

use super::market_channel::{Chain, NoChain, PayPlans, PendingRec};
use super::{http, openai, ChatMessage, Kind};
use crate::run_budget::{Hold, Path2};
use base64::{engine::general_purpose::STANDARD as B64, Engine};

const FEE_BPS: u128 = 100;
/// Hard cap per call, per asset, in that asset's own atomic units (owner, 2026-11-29: USDC 100, JPYC 15,000, AVAX 10).
/// The caps are never converted into each other.
const USDC_HARD_CAP: u128 = 100_000_000;
const JPYC_HARD_CAP: u128 = 15_000 * 1_000_000_000_000_000_000;
const AVAX_HARD_CAP: u128 = 10 * 1_000_000_000_000_000_000;
/// The default auto-approve budget per asset (never summed across assets). Every one is at most its hard cap.
const USDC_DEFAULT_BUDGET: u128 = 10_000_000;
const JPYC_DEFAULT_BUDGET: u128 = 1_500 * 1_000_000_000_000_000_000;
const AVAX_DEFAULT_BUDGET: u128 = 1_000_000_000_000_000_000;
/// JPYC on Avalanche C-Chain and on Fuji: the same address (EIP-3009, EIP-712 domain "JPY Coin" / "1", 18 decimals).
const JPYC_ADDRESS: &str = "0xe7c3d8c9a439fede00d2600032d5db0be71c3c29";
/// MockJpycEip3009 on Fuji ("JPY Coin" / "1", 18 decimals, open mint): the Fuji end-to-end run pays with it. It is Fuji's JPYC
/// only when the build flag below says so, in debug builds and tests; a release build and every other network use the real JPYC.
const FUJI_MOCK_JPYC_ADDRESS: &str = "0xd0a8511c75715e633f5f2cebf2556bd305322bd4";
/// Environment switch for the mock (debug builds only): `HUB_MARKET_FUJI_MOCK_JPYC=1`.
#[cfg(debug_assertions)]
fn fuji_mock_jpyc_on() -> bool {
    std::env::var("HUB_MARKET_FUJI_MOCK_JPYC").is_ok_and(|v| v == "1")
}
#[cfg(not(debug_assertions))]
fn fuji_mock_jpyc_on() -> bool {
    false
}
/// The JPYC address of a network. The mock only ever replaces it on Fuji (43113); never on mainnet.
fn jpyc_address(chain_id: u64, mock: bool) -> &'static str {
    if mock && chain_id == 43113 { FUJI_MOCK_JPYC_ADDRESS } else { JPYC_ADDRESS }
}
/// EURC (Circle FiatToken v2, EIP-3009, 6 decimals, domain version "2"). The domain NAME differs by network: "Euro Coin" on
/// mainnet, "EUR Coin" on Fuji.
const EURC_MAINNET_ADDRESS: &str = "0xc891eb4cbdeff6e073e859e987815ed1505c2acd";
const EURC_FUJI_ADDRESS: &str = "0x5e44db7996c682e92a960b65ac713a54ad815c6b";
const EURC_HARD_CAP: u128 = 100_000_000;
const EURC_DEFAULT_BUDGET: u128 = 10_000_000;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Largest response text `request` hands back to the UI.
pub const MAX_API_TEXT_BYTES: usize = 1024 * 1024;
const MAX_API_REQUEST_BYTES: usize = 256 * 1024;
const MAX_MESSAGES: usize = 50;
const MAX_CHARS: usize = 100_000;
/// Network id used only by local end-to-end tests; it exists in debug builds and tests only.
pub const LOCAL_NETWORK: &str = "eip155:31337";

/// One market network: where payments may go, which asset, and the factory that derives each seller's splitter.
#[derive(Debug, Clone, PartialEq)]
pub struct Network {
    pub id: String,
    pub chain_id: u64,
    /// Lowercase 0x USDC address.
    pub usdc: String,
    pub domain_name: String,
    pub domain_version: String,
    /// AiEndpointSplitterFactoryV1 on this network. All zero = not deployed = every call fails closed.
    pub factory: String,
    /// AiEndpointSplitterFactoryV2 (USDC, JPYC and native AVAX via `pay`). All zero = not deployed: JPYC and AVAX are refused
    /// (`market_factory_unset`) and USDC keeps using the V1 splitter. Once set (with `init_hash_v2`) it replaces V1 for every asset.
    pub factory_v2: String,
    /// keccak256 of the V2 splitter creation code, 0x + 64 hex. All zero until lane A pins it.
    pub init_hash_v2: String,
    /// ApiPaymentChannelV2 on this network (prepaid balance). All zero = not deployed = prepaid disabled.
    pub channel: String,
}

pub(super) const ZERO_ADDRESS: &str = "0x0000000000000000000000000000000000000000";
const ZERO_HASH: &str = "0x0000000000000000000000000000000000000000000000000000000000000000";
/// AiEndpointSplitterFactoryV2 per network. Fuji: deployed (below). Mainnet: ZERO until the owner deploys it; see
/// docs/hub-ai-market/MULTI-ASSET-2026-11-29.md. Must equal the Hub V2 factory settings.
/// THE one place for the Fuji V2 factory address. Deployed 2026-11-29 (apps/smart-wallet-contracts/deployments/avalanche-fuji/
/// AiEndpointSplitterFactoryV2.json, commit 80343b75f, allowlist with EURC; the earlier 0x0BfB..9451 is retired). Replace the
/// address on a redeploy.
const FUJI_FACTORY_V2_DEPLOYED: &str = "0x4a55caa937199a4d7a7e97dc3dd645e8cd228549";
#[cfg(not(test))]
const FUJI_FACTORY_V2: &str = FUJI_FACTORY_V2_DEPLOYED;
/// The unit tests that exercise the V1 splitter on the Fuji table keep it V1; every V2 test builds its own Network, and
/// `the_shipped_fuji_table_uses_the_deployed_v2_factory` checks the shipped values.
#[cfg(test)]
const FUJI_FACTORY_V2: &str = ZERO_ADDRESS;
const MAINNET_FACTORY_V2: &str = "0xd79d14437d1e289e92f8e6f131a724fc603332fc";
/// The assets Desktop pays on Avalanche mainnet (G-M3). One constant, enforced here regardless of what a Hub listing's prices say.
/// USDC, JPYC, EURC and AVAX are all open (owner request 2026-11-29). Widen it in the release that opens each further asset.
const MAINNET_ASSETS: &[AssetId] = &[AssetId::Usdc, AssetId::Jpyc, AssetId::Eurc, AssetId::Avax];
/// Pinned V2 init code hash: apps/smart-wallet-contracts/artifacts-pinned/ai-splitter-v2.json, `splitterInitCodeHash` (lane A, commit
/// 8989c7418, with paySellerNative and sellerOwed). V2 stays off until a factory address is set above.
const SPLITTER_V2_INIT_CODE_HASH: &str = "0x3909fd433bcd9284d311e15c76a62691df12cf88364315c12e09a1eb6f621c35";
const FUJI_FACTORY: &str = "0xfec216a319e9938cc61e2cf7f0836f09cd98cdd9";

/// Avalanche C-Chain mainnet.
pub const MAINNET_CHAIN_ID: u64 = 43114;
/// Compile-time master switch. While false, a 43114 listing is refused (`market_mainnet_disabled`) before anything else.
/// Flip to true only in the reviewed release that turns mainnet on (MAINNET-SWITCH.md), together with real factory / channel
/// addresses below. With the switch on and a zero factory the call still fails closed (`market_factory_unset`).
pub const MAINNET_ENABLED: bool = true;
/// AiEndpointSplitterFactoryV1 / ApiPaymentChannelV2 on 43114. ZERO until deployed by the owner. Must equal
/// AI_SPLITTER_FACTORY_AVALANCHE / AI_PAYMENT_CHANNEL_AVALANCHE on the Hub.
const MAINNET_FACTORY: &str = "0x0e024c73cf8619490419bf3055e3f824173571d3";
const MAINNET_CHANNEL: &str = ZERO_ADDRESS;

/// (id, chainId, USDC, EIP-712 name, version, factory). Fill the factory column when the factory is deployed
/// (same address as AI_SPLITTER_FACTORY_TESTNET / the Fuji counterpart on the Hub). Zero = disabled.
/// Base Sepolia USDC and Fuji USDC (Circle) were read on-chain: name() / version() / decimals() = 6.
/// Avalanche C-Chain native USDC was read on-chain 2026-11-22 via eth_call: name() "USD Coin", version() "2", decimals() 6.
const BUILTIN: [(&str, u64, &str, &str, &str, &str); 3] = [
    ("eip155:84532", 84532, "0x036cbd53842c5426634e7929541ec2318f3dcf7e", "USDC", "2", ZERO_ADDRESS),
    // Fuji の工場は 2026-11-22 に配備（tx は配備用の住所の nonce 0）。initCodeHash がピン留めと一致することを鎖の上で確かめた。
    ("eip155:43113", 43113, "0x5425890298aed601595a70ab815c96711a31bc65", "USD Coin", "2", FUJI_FACTORY),
    ("eip155:43114", MAINNET_CHAIN_ID, "0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e", "USD Coin", "2", MAINNET_FACTORY),
];

/// ApiPaymentChannelV2 per network (id, address). Zero = disabled. Fuji: deployed 2026-11-24 (challenge 86400 s,
/// deposit cap 1000 USDC, token Fuji USDC). Must equal AI_PAYMENT_CHANNEL_FUJI on the Hub.
const CHANNELS: [(&str, &str); 3] = [
    ("eip155:84532", ZERO_ADDRESS),
    ("eip155:43113", "0xa5e4707344b624a7217b7814da1b3611bf4b4559"),
    ("eip155:43114", MAINNET_CHANNEL),
];

fn factory_v2_of(id: &str) -> &'static str {
    match id {
        "eip155:43113" => FUJI_FACTORY_V2,
        "eip155:43114" => MAINNET_FACTORY_V2,
        _ => ZERO_ADDRESS,
    }
}

pub fn builtin_networks() -> Vec<Network> {
    BUILTIN
        .iter()
        .map(|(id, chain_id, usdc, name, version, factory)| Network {
            id: (*id).to_owned(),
            chain_id: *chain_id,
            usdc: (*usdc).to_owned(),
            domain_name: (*name).to_owned(),
            domain_version: (*version).to_owned(),
            factory: (*factory).to_owned(),
            factory_v2: factory_v2_of(id).to_owned(),
            init_hash_v2: SPLITTER_V2_INIT_CODE_HASH.to_owned(),
            channel: CHANNELS.iter().find(|(cid, _)| cid == id).map(|(_, a)| (*a).to_owned()).unwrap_or_else(|| ZERO_ADDRESS.to_owned()),
        })
        .collect()
}

/// Reads a local-chain description: `{ "chainId": 31337, "usdc": "0x..", "factory": "0x..", "channelContract"?, "name"?, "version"? }`.
#[cfg(any(debug_assertions, test))]
fn parse_local_chain(value: &Value) -> Option<Network> {
    if value.get("chainId").and_then(Value::as_u64) != Some(31337) {
        return None;
    }
    let usdc = value.get("usdc").and_then(Value::as_str).filter(|a| address_ok(a))?.to_lowercase();
    let factory = value.get("factory").and_then(Value::as_str).filter(|a| address_ok(a))?.to_lowercase();
    let text = |key: &str, default: &str| {
        value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 64).unwrap_or(default).to_owned()
    };
    Some(Network {
        id: LOCAL_NETWORK.to_owned(),
        chain_id: 31337,
        usdc,
        domain_name: text("name", "USD Coin"),
        domain_version: text("version", "2"),
        factory,
        factory_v2: value.get("factoryV2").and_then(Value::as_str).filter(|a| address_ok(a)).map(str::to_lowercase).unwrap_or_else(|| ZERO_ADDRESS.to_owned()),
        init_hash_v2: value.get("initCodeHashV2").and_then(Value::as_str).filter(|h| hash_ok(h)).map(str::to_lowercase).unwrap_or_else(|| ZERO_HASH.to_owned()),
        channel: value
            .get("channelContract")
            .and_then(Value::as_str)
            .filter(|a| address_ok(a))
            .map(str::to_lowercase)
            .unwrap_or_else(|| ZERO_ADDRESS.to_owned()),
    })
}

// ------------------------------------------------------------------ assets: USDC, JPYC, native AVAX

/// The three assets a market payment may use. Fixed ids; they are what the Hub's listing JSON calls them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AssetId {
    Usdc,
    Jpyc,
    Avax,
    Eurc,
}

impl AssetId {
    pub const ALL: [AssetId; 4] = [AssetId::Usdc, AssetId::Jpyc, AssetId::Avax, AssetId::Eurc];
    /// The user's fixed order when none was set: USDC, JPYC, AVAX, EURC. Never derived from prices.
    pub const DEFAULT_ORDER: [AssetId; 4] = [AssetId::Usdc, AssetId::Jpyc, AssetId::Avax, AssetId::Eurc];

    pub fn as_str(self) -> &'static str {
        match self {
            AssetId::Usdc => "usdc",
            AssetId::Jpyc => "jpyc",
            AssetId::Avax => "avax",
            AssetId::Eurc => "eurc",
        }
    }

    pub fn parse(text: &str) -> Option<AssetId> {
        Self::ALL.into_iter().find(|a| a.as_str() == text)
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// How an asset is paid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// `transferWithAuthorization` (EIP-3009), sent by the buyer's own wallet.
    Eip3009,
    /// The splitter's `pay(ref, validBefore)` with the price as the transaction value.
    NativePay,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Eip3009 => "eip3009",
            Method::NativePay => "native-pay",
        }
    }
}

/// One payable asset on one network.
#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub id: AssetId,
    pub symbol: &'static str,
    /// Lowercase 0x address; all zero for native AVAX.
    pub address: String,
    pub decimals: u32,
    pub method: Method,
    /// EIP-712 domain of an EIP-3009 token (empty for native).
    pub name: String,
    pub version: String,
    /// The most one call may pay, in this asset's atomic units.
    pub hard_cap: u128,
}

impl Network {
    /// The assets this network pays in. Only the Avalanche networks (Fuji, mainnet) carry JPYC and AVAX; every other
    /// network, and the local test chain, pays USDC only.
    pub fn assets(&self) -> Vec<Asset> {
        let mut list = self.asset_table();
        if self.chain_id == MAINNET_CHAIN_ID {
            list.retain(|asset| MAINNET_ASSETS.contains(&asset.id));
        }
        list
    }

    /// Every asset this network's table knows, before the mainnet gate (`MAINNET_ASSETS`). Tests read the full table through it.
    #[cfg(test)]
    pub(crate) fn table_asset(&self, id: AssetId) -> Option<Asset> {
        self.asset_table().into_iter().find(|a| a.id == id)
    }

    fn asset_table(&self) -> Vec<Asset> {
        let mut list = vec![Asset {
            id: AssetId::Usdc,
            symbol: "USDC",
            address: self.usdc.clone(),
            decimals: 6,
            method: Method::Eip3009,
            name: self.domain_name.clone(),
            version: self.domain_version.clone(),
            hard_cap: USDC_HARD_CAP,
        }];
        if self.chain_id == 43113 || self.chain_id == MAINNET_CHAIN_ID {
            list.push(Asset {
                id: AssetId::Jpyc,
                symbol: "JPYC",
                address: jpyc_address(self.chain_id, fuji_mock_jpyc_on()).to_owned(),
                decimals: 18,
                method: Method::Eip3009,
                name: "JPY Coin".to_owned(),
                version: "1".to_owned(),
                hard_cap: JPYC_HARD_CAP,
            });
            list.push(Asset {
                id: AssetId::Avax,
                symbol: "AVAX",
                address: ZERO_ADDRESS.to_owned(),
                decimals: 18,
                method: Method::NativePay,
                name: String::new(),
                version: String::new(),
                hard_cap: AVAX_HARD_CAP,
            });
            let fuji = self.chain_id == 43113;
            list.push(Asset {
                id: AssetId::Eurc,
                symbol: "EURC",
                address: (if fuji { EURC_FUJI_ADDRESS } else { EURC_MAINNET_ADDRESS }).to_owned(),
                decimals: 6,
                method: Method::Eip3009,
                name: (if fuji { "EUR Coin" } else { "Euro Coin" }).to_owned(),
                version: "2".to_owned(),
                hard_cap: EURC_HARD_CAP,
            });
        }
        list
    }

    pub fn asset(&self, id: AssetId) -> Option<Asset> {
        self.assets().into_iter().find(|a| a.id == id)
    }

    /// The asset whose token address (or the zero address, for AVAX) this is.
    pub fn asset_at(&self, address: &str) -> Option<Asset> {
        let lower = address.to_lowercase();
        self.assets().into_iter().find(|a| a.address == lower)
    }

    /// True once a V2 factory with a pinned init code hash is configured.
    pub fn v2_on(&self) -> bool {
        address_bytes(&self.factory_v2).is_some_and(|a| a.iter().any(|b| *b != 0)) && hash_bytes(&self.init_hash_v2).is_some_and(|h| h.iter().any(|b| *b != 0))
    }

    /// The splitter that receives a seller's payments on this network: the V2 CREATE2 address once V2 is on, the V1 one
    /// before. A zero V1 factory (and no V2) fails closed with `market_factory_unset`.
    pub fn payee_of(&self, seller: &str) -> Result<String, String> {
        if self.v2_on() {
            splitter_for_with(&self.factory_v2, seller, &hash_bytes(&self.init_hash_v2).ok_or("market_factory_unset")?)
        } else {
            splitter_for(&self.factory, seller)
        }
    }

    /// The splitter an asset is paid to. JPYC and native AVAX need V2: without a configured V2 factory they are refused.
    pub fn payee_for(&self, asset: &Asset, seller: &str) -> Result<String, String> {
        if asset.id != AssetId::Usdc && !self.v2_on() {
            return Err("market_factory_unset".into());
        }
        self.payee_of(seller)
    }
}

fn hash_ok(value: &str) -> bool {
    hash_bytes(value).is_some()
}

fn hash_bytes(value: &str) -> Option<[u8; 32]> {
    parse_hex32(&value.to_lowercase())
}

/// The per-call hard cap of an asset by its symbol ("USDC", "JPYC", "EURC", "AVAX"), in that asset's atomic units.
pub fn hard_cap_of(symbol: &str) -> Option<u128> {
    match symbol.to_ascii_uppercase().as_str() {
        "USDC" => Some(USDC_HARD_CAP),
        "JPYC" => Some(JPYC_HARD_CAP),
        "EURC" => Some(EURC_HARD_CAP),
        "AVAX" => Some(AVAX_HARD_CAP),
        _ => None,
    }
}

/// The asset and amount a payment typed-data authorizes (`TransferWithAuthorization`): its token is looked up in the network
/// table of the signed chain. `None` for anything else, which then always prompts.
pub(crate) fn typed_payment(typed: &Value) -> Option<(&'static str, u64, String, u128)> {
    let chain_id = typed.pointer("/domain/chainId").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))?;
    let token = typed.pointer("/domain/verifyingContract").and_then(Value::as_str)?;
    let value = typed.pointer("/message/value").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 39 && s.bytes().all(|b| b.is_ascii_digit()))?;
    let net = networks().into_iter().find(|n| n.chain_id == chain_id)?;
    let asset = net.asset_at(token)?;
    Some((asset.symbol, chain_id, asset.address, value.parse().ok()?))
}

/// Every (chain, token address, symbol, decimals) the API market table knows for `symbol` (the built-in networks only).
/// The wallet's old symbol-keyed auto-approve limits migrate onto these (agent purchases, 2026-12-07).
pub fn market_token_keys(symbol: &str) -> Vec<(u64, String, &'static str, u8)> {
    let mut out = Vec::new();
    for net in builtin_networks() {
        for asset in net.assets() {
            if asset.symbol.eq_ignore_ascii_case(symbol.trim()) {
                out.push((net.chain_id, asset.address.clone(), asset.symbol, asset.decimals as u8));
            }
        }
    }
    out
}

/// The market symbol of a token on a chain (the zero address is native AVAX on Avalanche), if the market table knows it.
pub fn symbol_of_token(chain_id: u64, token: &str) -> Option<&'static str> {
    let token = token.to_ascii_lowercase();
    builtin_networks().into_iter().filter(|n| n.chain_id == chain_id).find_map(|n| n.asset_at(&token).map(|a| a.symbol))
}

/// The user's per-asset settings for one call: a maximum per asset (the auto-approve budget; never summed or converted),
/// the fixed order to try assets in, and an explicit choice for this listing. The asset is never picked by comparing prices.
#[derive(Debug, Clone, PartialEq)]
pub struct Prefs {
    budgets: [u128; 4],
    pub order: Vec<AssetId>,
    pub chosen: Option<AssetId>,
}

impl Prefs {
    /// The default budgets, in USDC / JPYC / AVAX / EURC order.
    pub fn default_budgets() -> [u128; 4] {
        [USDC_DEFAULT_BUDGET, JPYC_DEFAULT_BUDGET, AVAX_DEFAULT_BUDGET, EURC_DEFAULT_BUDGET]
    }

    /// The default budgets and order, with USDC allowed up to `usdc` (the caller's maximum for the call).
    pub fn with_usdc(usdc: u128) -> Prefs {
        let mut budgets = Self::default_budgets();
        budgets[AssetId::Usdc.index()] = usdc;
        Prefs { budgets, order: AssetId::DEFAULT_ORDER.to_vec(), chosen: None }
    }

    /// A call without its own maximum (chat): USDC is bounded by the listing only, the others by their default budget.
    pub fn open() -> Prefs {
        Self::with_usdc(u128::MAX)
    }

    pub fn set_budget(&mut self, id: AssetId, atomic: u128) {
        self.budgets[id.index()] = atomic;
    }

    /// What may be paid in `asset` in this call: the budget, never above the asset's hard cap.
    pub fn budget(&self, asset: &Asset) -> u128 {
        self.budgets[asset.id.index()].min(asset.hard_cap)
    }

    /// The assets to try, in the user's order. Ids missing from `order` follow in the default order, and nothing repeats.
    pub fn ordered(&self) -> Vec<AssetId> {
        let mut out: Vec<AssetId> = Vec::new();
        for id in self.order.iter().chain(AssetId::DEFAULT_ORDER.iter()) {
            if !out.contains(id) {
                out.push(*id);
            }
        }
        out
    }
}

/// Reads the UI's asset settings: `max_by_asset` is an object of decimal strings (`{usdc, jpyc, avax}`), `order` a list of
/// asset ids, `asset` the explicit choice. Anything malformed is refused.
pub fn prefs_from_ui(usdc_max: u128, max_by_asset: Option<&Value>, asset: Option<&str>, order: Option<&[String]>) -> Result<Prefs, String> {
    let invalid = || "market_request_invalid".to_owned();
    let mut prefs = Prefs::with_usdc(usdc_max);
    match max_by_asset {
        None | Some(Value::Null) => {}
        Some(Value::Object(map)) => {
            for (key, value) in map {
                let id = AssetId::parse(key).ok_or_else(invalid)?;
                if id == AssetId::Usdc {
                    continue; // USDC's maximum is `maxAtomic`
                }
                prefs.set_budget(id, parse_atomic_text(value)?);
            }
        }
        Some(_) => return Err(invalid()),
    }
    if let Some(list) = order {
        let mut out = Vec::new();
        for text in list {
            let id = AssetId::parse(text).ok_or_else(invalid)?;
            if out.contains(&id) {
                return Err(invalid());
            }
            out.push(id);
        }
        prefs.order = out;
    }
    if let Some(text) = asset {
        prefs.chosen = Some(AssetId::parse(text).ok_or_else(invalid)?);
    }
    Ok(prefs)
}

/// A positive atomic amount from the UI: a decimal string (a JSON number is refused: it cannot hold 18 decimals).
fn parse_atomic_text(value: &Value) -> Result<u128, String> {
    match value {
        Value::String(s) if !s.is_empty() && s.len() <= 39 && s.bytes().all(|b| b.is_ascii_digit()) => s.parse::<u128>().ok().filter(|v| *v > 0),
        _ => None,
    }
    .ok_or_else(|| "market_request_invalid".to_owned())
}

/// An atomic amount as a person reads it, in its own unit with exact decimals (integer arithmetic, no float); trailing
/// zeros are trimmed: 0.5, 0.000125, 15000. USDC is kept at its 6 places by `usdc_text`.
pub(crate) fn amount_text(atomic: u128, decimals: u32) -> String {
    let unit = 10u128.pow(decimals);
    let (whole, frac) = (atomic / unit, atomic % unit);
    if frac == 0 {
        return whole.to_string();
    }
    format!("{whole}.{}", format!("{frac:0width$}", width = decimals as usize).trim_end_matches('0'))
}

/// The networks a market call may use right now. Release builds never include 31337.
pub fn networks() -> Vec<Network> {
    #[allow(unused_mut)]
    let mut list = builtin_networks();
    #[cfg(any(debug_assertions, test))]
    if let Some(path) = std::env::var_os("HUB_MARKET_LOCAL_CHAIN_JSON") {
        let parsed = std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        if let Some(local) = parsed.as_ref().and_then(parse_local_chain) {
            list.push(local);
        }
    }
    list
}

pub(super) fn find<'a>(nets: &'a [Network], id: &str) -> Option<&'a Network> {
    nets.iter().find(|n| n.id == id)
}

/// True for the real-money network.
pub(super) fn is_mainnet(net: &Network) -> bool {
    net.chain_id == MAINNET_CHAIN_ID
}

/// Mainnet is refused unless the switch is on. Testnets and the local chain are unaffected.
fn ensure_network_enabled(net: &Network, mainnet_enabled: bool) -> Result<(), String> {
    if is_mainnet(net) && !mainnet_enabled {
        return Err("market_mainnet_disabled".into());
    }
    Ok(())
}

/// A seller-supplied string made safe for a confirmation text: control (Cc), format (Cf: zero-width, bidi marks and
/// isolates), line and paragraph separators and blank-looking fillers become spaces or vanish, and runs of white space
/// collapse, so the text can never start a line of its own. Cut to `max` characters. The one helper for every such string.
pub(crate) fn clean_text(text: &str, max: usize) -> String {
    let format_char = |c: char| {
        matches!(c as u32,
            0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x08E2 | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E
            | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F)
    };
    let spaced: String = text
        .chars()
        .filter(|c| !format_char(*c))
        .map(|c| if c.is_control() || c.is_whitespace() || matches!(c as u32, 0x2028 | 0x2029 | 0x115F | 0x1160 | 0x2800 | 0x3164 | 0xFFA0) { ' ' } else { c })
        .collect();
    let joined = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = joined.chars().take(max).collect();
    if cut.is_empty() { "（名前なし）".to_owned() } else { cut.trim_end().to_owned() }
}

/// An atomic USDC amount (6 decimals) as shown to a person: "0.01", "2", "1.5". Trailing zeros are trimmed.
pub(crate) fn usdc_text(atomic: u128) -> String {
    let (whole, frac) = (atomic / 1_000_000, atomic % 1_000_000);
    if frac == 0 {
        return whole.to_string();
    }
    format!("{whole}.{}", format!("{frac:06}").trim_end_matches('0'))
}

/// What the wallet confirmation calls the network: the testnets say "test", mainnet says real USDC.
pub(super) fn network_label(net: &Network) -> &'static str {
    if is_mainnet(net) {
        "本番ネットワーク・本物の USDC"
    } else {
        "テスト用ネットワーク"
    }
}

/// keccak256 of the AiEndpointSplitterV1 creation code (no constructor arguments), from the Foundry build.
/// Must equal SPLITTER_INIT_CODE_HASH in apps/hub/lib/ai-endpoint-splitter.ts and the pinned value in the Solidity test.
const SPLITTER_INIT_CODE_HASH: [u8; 32] = [
    0x68, 0xf3, 0x7a, 0x46, 0x23, 0x4b, 0x5a, 0x65, 0xeb, 0x59, 0x51, 0x10, 0x4a, 0x62, 0xa7, 0x66,
    0x6a, 0x80, 0xc1, 0x90, 0x27, 0x95, 0xc9, 0xc0, 0xab, 0x3a, 0xfd, 0x35, 0xf9, 0x47, 0x89, 0x74,
];

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    /// Hub listing id; used only as the usage-row label.
    #[serde(default)]
    pub id: Option<String>,
    pub provider_name: String,
    pub base_url: String,
    pub network: String,
    /// The USDC maximum (the Hub's legacy field). A number or a decimal string; u128 (never u64: 18 JPYC would overflow it).
    /// A listing priced only in other assets carries 0 here. Per-asset maxima are in `prices`.
    #[serde(default, deserialize_with = "atomic_value")]
    pub max_price_atomic: u128,
    /// One entry per asset the seller accepts (the Hub's `prices`). Empty on a legacy listing, which means USDC only.
    #[serde(default)]
    pub prices: Vec<ListedPrice>,
    pub payee_address: String,
    pub seller_address: String,
    /// What the Hub says the listing offers besides per-call exact. Claims only: the quote and the configured
    /// network table decide; these can only lower a price or contradict a contract (fail closed).
    #[serde(default)]
    pub prepaid: Option<ListedPrepaid>,
    #[serde(default)]
    pub monthly: Option<ListedMonthly>,
}

/// One asset price of a listing. Amounts are decimal strings (or numbers up to the JS-safe range) and kept as u128.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedPrice {
    pub asset: String,
    #[serde(default, deserialize_with = "atomic_value")]
    pub price_atomic: u128,
    #[serde(default, deserialize_with = "atomic_value")]
    pub max_price_atomic: u128,
}

/// A non-negative integer as a decimal string or a JSON number. Floats, signs, exponents and spaces are refused.
fn atomic_value<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u128, D::Error> {
    use serde::de::Error;
    match <Value as serde::Deserialize>::deserialize(d)? {
        Value::Number(n) => n.as_u64().map(u128::from).ok_or_else(|| D::Error::custom("amount")),
        Value::String(s) if !s.is_empty() && s.len() <= 39 && s.bytes().all(|b| b.is_ascii_digit()) => s.parse::<u128>().map_err(|_| D::Error::custom("amount")),
        Value::Null => Ok(0),
        _ => Err(D::Error::custom("amount")),
    }
}

impl Listing {
    /// What the listing says it accepts as a maximum per call in `asset`: its `prices` entry, or, on a legacy listing
    /// without `prices`, the old field for USDC. `None` = the asset is not listed.
    pub fn max_for(&self, asset: AssetId) -> Option<u128> {
        if self.prices.is_empty() {
            return (asset == AssetId::Usdc).then_some(self.max_price_atomic);
        }
        self.prices.iter().find(|p| p.asset == asset.as_str()).map(|p| p.max_price_atomic)
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ListedPrepaid {
    pub price_per_call_atomic: Option<u64>,
    pub channel_contract: Option<String>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ListedMonthly {
    pub price_atomic: Option<u64>,
    pub quota: Option<u64>,
    pub period_days: Option<u64>,
}

/// The network of a listing, checked like every call (factory, payee, endpoint).
pub fn listing_net(listing: &Listing) -> Result<Network, String> {
    let nets = networks();
    check_listing(listing, &nets).map(|(_, net)| net.clone())
}

/// The request header carrying the payment: (name, value, `hub-idempotency-key`). `None` = unpaid first request.
pub type Pay<'a> = Option<(&'static str, &'a str, Option<&'a str>)>;

/// What the transport hands back: status, the `payment-required` header if any, and the JSON body.
pub struct Reply {
    pub status: u16,
    pub payment_required: Option<String>,
    /// `hub-payment-status` header: what became of the payment.
    pub payment_status: Option<String>,
    /// `retry-after` header in seconds, when the seller sent one.
    pub retry_after: Option<u64>,
    pub body: Value,
}

#[allow(async_fn_in_trait)]
pub trait Transport {
    async fn post(&self, url: &str, body: &Value, pay: Pay<'_>) -> Result<Reply, String>;
}

/// Raw reply of the generic call path.
pub struct ApiReply {
    pub status: u16,
    pub payment_required: Option<String>,
    pub payment_response: Option<String>,
    /// `hub-payment-status` header: what became of the payment.
    pub payment_status: Option<String>,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
    pub truncated: bool,
    /// `hub-subscription` response header (monthly plan purchase).
    pub subscription: Option<String>,
    /// `retry-after` header in seconds, when the seller sent one.
    pub retry_after: Option<u64>,
}

#[allow(async_fn_in_trait)]
pub trait ApiTransport {
    /// `method` is GET or POST; `json_body` is the serialized JSON (POST only).
    async fn send(&self, method: &str, url: &str, json_body: Option<&str>, pay: Pay<'_>) -> Result<ApiReply, String>;
}

/// Signs typed data after showing the wallet confirmation. The real one is the Desktop wallet.
#[allow(async_fn_in_trait)]
pub trait Signer {
    async fn from_address(&self) -> Result<String, String>;
    async fn sign(&self, detail: &str, typed_data: &Value) -> Result<String, String>;
    /// Would a payment of `atomic` in `symbol` sign without a prompt (the wallet's device-only auto-approve limits)?
    /// `Some(true)` yes, `Some(false)` it would prompt, `None` the wallet does not say. Never reveals the limits.
    fn auto_approve_covers(&self, _symbol: &str, _atomic: u128) -> Option<bool> {
        None
    }
    /// Signs WITHOUT a prompt. Only a prepaid-channel voucher of `channel_contract` on `chain_id` may pass
    /// (`market_channel::validate_voucher`); the default refuses everything.
    fn sign_silent(&self, _typed_data: &Value, _chain_id: u64, _channel_contract: &str) -> Result<String, String> {
        Err("market_silent_signing_unavailable".into())
    }
    /// Signs one prepaid-channel voucher for a call that costs `price` (atomic USDC; the voucher's own amount is cumulative).
    /// `detail` is the confirmation text and names the maximum charge. The real wallet applies the auto-approve per-payment and
    /// per-day limits to `price` and prompts when the voucher is outside them. The default is the prompt-free `sign_silent`.
    async fn sign_voucher(&self, _detail: &str, typed_data: &Value, chain_id: u64, channel_contract: &str, _price: u128) -> Result<String, String> {
        self.sign_silent(typed_data, chain_id, channel_contract)
    }
    /// hub-direct (`market_direct`). Signs WITHOUT a prompt the one canonical TransferWithAuthorization to `pay_to` on
    /// `asset` (`market_direct::validate_direct_typed`); the user approves the transaction that carries it.
    fn sign_direct(&self, _typed_data: &Value, _chain_id: u64, _asset: &str, _pay_to: &str) -> Result<String, String> {
        Err("market_direct_unavailable".into())
    }
    /// Confirms and sends `data` to `to` from the user's wallet; the user pays the gas. `persist` is called with the
    /// transaction hash BEFORE the broadcast. Missing gas: `market_gas_insufficient`, nothing sent. `symbol` names the paid asset in the
    /// confirmation title.
    async fn send_direct(&self, _chain_id: u64, _to: &str, _data: &str, _summary: &str, _symbol: &str, _persist: &(dyn Fn(&str) -> Result<(), String> + Sync)) -> Result<String, String> {
        Err("market_direct_unavailable".into())
    }
    /// Native AVAX payment: confirms and sends `data` (the splitter's `pay(ref, validBefore)`) to `to` with `value` wei from the
    /// user's wallet; the user pays the gas on top. `persist` is called with the hash BEFORE the broadcast. Missing
    /// balance (value plus gas): `market_gas_insufficient`, nothing sent.
    async fn send_native(&self, _chain_id: u64, _to: &str, _value: u128, _data: &str, _summary: &str, _persist: &(dyn Fn(&str) -> Result<(), String> + Sync)) -> Result<String, String> {
        Err("market_direct_unavailable".into())
    }
    /// Before a native payment: the seller's splitter at `splitter` must have code and report `seller` as its seller. Without
    /// code a `pay` would succeed and move AVAX that no gate can ever match (`market_splitter_not_deployed`); another seller is
    /// `market_splitter_mismatch`. Nothing is sent or recorded when this fails.
    async fn direct_native_ready(&self, _chain_id: u64, _splitter: &str, _seller: &str) -> Result<(), String> {
        Err("market_direct_unavailable".into())
    }
    /// The wallet's balance of `asset` (a token address, or the zero address for native AVAX) on `chain_id`.
    async fn direct_balance(&self, _chain_id: u64, _asset: &str, _from: &str) -> Result<u128, String> {
        Err("market_direct_unavailable".into())
    }
    /// Native payment state of `(from, ref)` at `splitter`: `refUsed` and, when used, the transaction that carries `Paid`.
    async fn direct_native_state(&self, _chain_id: u64, _splitter: &str, _from: &str, _ref: &str) -> Result<super::market_direct::Auth, String> {
        Err("market_direct_unavailable".into())
    }
    async fn direct_receipt(&self, _chain_id: u64, _tx: &str) -> Result<super::market_direct::TxState, String> {
        Err("market_direct_unavailable".into())
    }
    /// (number, timestamp) of the latest block.
    async fn direct_head(&self, _chain_id: u64) -> Result<(u64, u64), String> {
        Err("market_direct_unavailable".into())
    }
    /// The sender nonce of a transaction the node knows (for the doubt resolver). Default: unknown.
    async fn direct_tx_nonce(&self, _chain_id: u64, _tx: &str) -> Result<u64, String> {
        Err("market_direct_unavailable".into())
    }
    async fn direct_authorization(&self, _chain_id: u64, _asset: &str, _from: &str, _nonce: &str) -> Result<super::market_direct::Auth, String> {
        Err("market_direct_unavailable".into())
    }
    /// Waits between two looks (a test does not sleep).
    async fn direct_wait(&self, seconds: u64) {
        tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
    }
}

fn address_bytes(value: &str) -> Option<[u8; 20]> {
    if value.len() != 42 || !value.starts_with("0x") {
        return None;
    }
    let mut out = [0u8; 20];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[2 + 2 * i..4 + 2 * i], 16).ok()?;
    }
    Some(out)
}

/// CREATE2 address of a seller's splitter, computed offline: keccak256(0xff ++ factory ++ salt ++ initCodeHash)[12..],
/// salt = the seller address left-padded to 32 bytes. Returns the lowercase 0x address. A zero factory is refused.
pub fn splitter_for(factory: &str, seller: &str) -> Result<String, String> {
    splitter_for_with(factory, seller, &SPLITTER_INIT_CODE_HASH)
}

/// The same with another init code hash (the V2 splitter).
pub fn splitter_for_with(factory: &str, seller: &str, init_code_hash: &[u8; 32]) -> Result<String, String> {
    use sha3::{Digest, Keccak256};
    let factory = address_bytes(factory).filter(|a| a.iter().any(|b| *b != 0)).ok_or("market_factory_unset")?;
    let seller = address_bytes(seller).ok_or("market_listing_invalid")?;
    let mut input = Vec::with_capacity(85);
    input.push(0xff);
    input.extend_from_slice(&factory);
    input.extend_from_slice(&[0u8; 12]);
    input.extend_from_slice(&seller);
    input.extend_from_slice(init_code_hash);
    let digest = Keccak256::digest(&input);
    Ok(format!("0x{}", digest[12..].iter().map(|b| format!("{b:02x}")).collect::<String>()))
}

pub(super) fn address_ok(value: &str) -> bool {
    value.len() == 42 && value.starts_with("0x") && value[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// https only (a market endpoint is a third party), on top of the BYOK custom-endpoint rules. The one exception is
/// a loopback http endpoint for the local test chain, in debug builds and tests only.
pub fn market_base(listing: &Listing) -> Result<String, &'static str> {
    let base = http::base_url(Kind::OpenaiCompatible, Some(&listing.base_url))?;
    let local_test = cfg!(any(debug_assertions, test)) && listing.network == LOCAL_NETWORK && http::is_loopback_base(&base);
    if local_test {
        return Ok(base);
    }
    if !base.starts_with("https://") || http::is_loopback_base(&base) {
        return Err("market_endpoint_not_allowed");
    }
    Ok(base)
}

/// Every listed price names an asset of this network's table, once, within `0 < price <= max <= that asset's hard cap`.
/// A legacy listing (no `prices`) is a USDC maximum under the USDC cap. Anything else is `market_listing_invalid`.
fn check_listed_prices(listing: &Listing, net: &Network) -> Result<(), String> {
    let invalid = || "market_listing_invalid".to_owned();
    if listing.prices.is_empty() {
        let usdc = net.asset(AssetId::Usdc).ok_or_else(invalid)?;
        let max = listing.max_for(AssetId::Usdc).unwrap_or(0);
        return if max == 0 || max > usdc.hard_cap { Err(invalid()) } else { Ok(()) };
    }
    let mut seen: Vec<AssetId> = Vec::new();
    for price in &listing.prices {
        let id = AssetId::parse(&price.asset).ok_or_else(invalid)?;
        let asset = net.asset(id).ok_or_else(invalid)?;
        if seen.contains(&id) || price.price_atomic == 0 || price.price_atomic > price.max_price_atomic || price.max_price_atomic > asset.hard_cap {
            return Err(invalid());
        }
        seen.push(id);
    }
    Ok(())
}

pub(super) fn check_listing<'a>(listing: &Listing, nets: &'a [Network]) -> Result<(String, &'a Network), String> {
    let net = find(nets, &listing.network).ok_or("market_network_not_testnet")?;
    ensure_network_enabled(net, MAINNET_ENABLED)?;
    check_listed_prices(listing, net)?;
    if !address_ok(&listing.payee_address) || !address_ok(&listing.seller_address) {
        return Err("market_listing_invalid".into());
    }
    // The payee is recomputed from the factory and the seller; the listing's own field is never trusted.
    if net.payee_of(&listing.seller_address)? != listing.payee_address.to_lowercase() {
        return Err("market_payee_mismatch".into());
    }
    let base = market_base(listing).map_err(str::to_owned)?;
    Ok((base, net))
}

fn check_messages(messages: &[ChatMessage]) -> Result<(), String> {
    let chars: usize = messages.iter().map(|m| m.content.chars().count()).sum();
    let roles = messages.iter().all(|m| matches!(m.role.as_str(), "system" | "user" | "assistant"));
    if messages.is_empty() || messages.len() > MAX_MESSAGES || chars > MAX_CHARS || !roles {
        return Err("market_request_invalid".into());
    }
    Ok(())
}

/// 1% to the Hub fee address, the rest to the seller (rounded down fee, as the splitter contract does).
pub fn split(amount: u128) -> (u128, u128) {
    let fee = amount * FEE_BPS / 10_000;
    (fee, amount - fee)
}

/// Judges one `accepts` entry against the listing and the network table. `cap` is the largest amount the caller
/// accepts (already <= the listing maximum). Returns the parsed requirement and its amount.
pub(super) fn judge(
    accepts: &Value,
    listing: &Listing,
    net: &Network,
    nets: &[Network],
    cap: u128,
) -> Result<(crate::ai_client::Accepted, u128), String> {
    let list = accepts.as_array().ok_or("market_quote_unsupported")?;
    let mut foreign_seen = false;
    for entry in list {
        if entry.get("scheme").and_then(Value::as_str) != Some("exact") {
            continue;
        }
        // A monthly plan is its own entry (extra.plan); it is never the per-call price.
        if entry.pointer("/extra/plan").is_some_and(|p| !p.is_null()) {
            continue;
        }
        let network = entry.get("network").and_then(Value::as_str).unwrap_or("");
        if network != net.id {
            // Another table network is just not the listed one; anything else on eip155 is a chain we do not pay on.
            foreign_seen |= network.starts_with("eip155:") && find(nets, network).is_none();
            continue;
        }
        // In production the buyer pays with hub-direct only (`market_direct`); a facilitator scheme is never used there.
        if is_mainnet(net) {
            return Err("market_direct_required".into());
        }
        let req = crate::ai_client::accepted_requirements(entry).map_err(|_| "market_quote_invalid".to_owned())?;
        let amount: u128 = req.amount.parse().map_err(|_| "market_quote_invalid".to_owned())?;
        if amount == 0 || req.chain_id != net.chain_id {
            return Err("market_quote_invalid".into());
        }
        if req.asset != net.usdc {
            return Err("market_asset_mismatch".into());
        }
        if req.domain_name != net.domain_name || req.domain_version != net.domain_version {
            return Err("market_quote_invalid".into());
        }
        if let Some(seller) = entry.pointer("/extra/seller") {
            let same = seller.as_str().is_some_and(|s| s.to_lowercase() == listing.seller_address.to_lowercase());
            if !same {
                return Err("market_seller_mismatch".into());
            }
        }
        if amount > listing.max_for(AssetId::Usdc).unwrap_or(0) {
            return Err("market_over_listed_max".into());
        }
        if amount > cap {
            return Err("market_over_requested_max".into());
        }
        if req.pay_to != net.payee_of(&listing.seller_address)? {
            return Err("market_payee_mismatch".into());
        }
        return Ok((req, amount));
    }
    Err(if foreign_seen { "market_network_not_testnet" } else { "market_quote_unsupported" }.into())
}

/// The text the wallet confirmation shows next to the typed data. `call` names what is being bought.
pub fn confirmation_detail(listing: &Listing, req: &crate::ai_client::Accepted, amount: u128, from: &str, call: &str) -> String {
    let (fee, seller) = split(amount);
    let real_money = req.chain_id == MAINNET_CHAIN_ID;
    let head = if real_money {
        "AI市場（本番ネットワーク）\n【本物の USDC が実際に支払われます。テスト用ではありません】\n"
    } else {
        "AI市場（テスト用ネットワーク）\n"
    };
    format!(
        "{head}提供者: {}\n呼び出し: {}\n最大の請求額: {} USDC（原子単位 {amount}）\n支払い先（スプリッター）: {}\n内訳: Hub手数料 1% = {} USDC（{fee}） / 売り手 {} への分配 = {} USDC（{seller}）\n資産: {}\nネットワーク: {}\n送る側: {from}",
        clean_text(&listing.provider_name, 80),
        clean_text(call, 200),
        usdc_text(amount),
        req.pay_to,
        usdc_text(fee),
        listing.seller_address.to_lowercase(),
        usdc_text(seller),
        req.asset,
        req.network,
    )
}

pub(super) fn quote_from(header: Option<&str>, body: Value) -> Option<Value> {
    header
        .and_then(|v| B64.decode(v).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .or_else(|| body.get("accepts").map(|_| body.clone()))
}

fn quote_of(reply: &Reply) -> Option<Value> {
    quote_from(reply.payment_required.as_deref(), reply.body.clone())
}

fn answer(body: &Value) -> Option<&str> {
    body.pointer("/choices/0/message/content").and_then(Value::as_str).filter(|t| !t.trim().is_empty())
}

/// Gate binding (seller kit 0.4.0, `src/gate-binding.mjs`): the nonce of a payment made for one gate is
/// keccak256(abi.encode(DOMAIN, chainId, asset, payTo, gateId, r)) with DOMAIN = keccak256("hub-gate-v1"), so that no other
/// gate accepts it. The same rule on every network.
const GATE_DOMAIN_TEXT: &[u8] = b"hub-gate-v1";

pub(super) fn hex32(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str("0x");
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// `0x` and exactly 32 bytes of hex, as the kit's HEX32.
pub(super) fn parse_hex32(text: &str) -> Option<[u8; 32]> {
    let digits = text.strip_prefix("0x")?;
    if digits.len() != 64 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn address_word(address: &str) -> Option<[u8; 32]> {
    let raw = address_bytes(address)?;
    let mut word = [0u8; 32];
    word[12..].copy_from_slice(&raw);
    Some(word)
}

/// The nonce a buyer signs for this gate and this `r`: `keccak256(abi.encode(bytes32, uint256, address, address, bytes32, bytes32))`.
pub(super) fn bound_nonce(chain_id: u64, asset: &str, pay_to: &str, gate_id: &[u8; 32], r: &[u8; 32]) -> Result<String, String> {
    let invalid = || "market_gate_binding_invalid".to_owned();
    let mut chain_word = [0u8; 32];
    chain_word[24..].copy_from_slice(&chain_id.to_be_bytes());
    let mut data = Vec::with_capacity(192);
    data.extend_from_slice(&super::market_channel::keccak(GATE_DOMAIN_TEXT));
    data.extend_from_slice(&chain_word);
    data.extend_from_slice(&address_word(asset).ok_or_else(invalid)?);
    data.extend_from_slice(&address_word(pay_to).ok_or_else(invalid)?);
    data.extend_from_slice(gate_id);
    data.extend_from_slice(r);
    Ok(hex32(&super::market_channel::keccak(&data)))
}

/// `extra.gateBinding` of an accepts entry. No such member: `None` (paid as before). Present but not `{ v: 1, gateId: 0x 32
/// bytes, required?: bool }`: refused, nothing is signed.
pub(super) fn gate_binding_of(raw: &Value) -> Result<Option<[u8; 32]>, String> {
    let Some(found) = raw.pointer("/extra/gateBinding") else { return Ok(None) };
    let invalid = || "market_gate_binding_invalid".to_owned();
    let object = found.as_object().ok_or_else(invalid)?;
    if object.get("v").and_then(Value::as_u64) != Some(1) || object.get("required").is_some_and(|r| !r.is_boolean()) {
        return Err(invalid());
    }
    object.get("gateId").and_then(Value::as_str).and_then(parse_hex32).map(Some).ok_or_else(invalid)
}

/// Confirms with the wallet, signs locally and returns the payment, ready to store and send. `from` = the wallet this
/// call started with (its pending payments were looked up); any other wallet is refused. With a gate binding the nonce is
/// derived from the gate and a fresh random `r`, and the header carries `binding: { v: 1, r }`; both live in the stored
/// header, which a resend sends unchanged (with the same `hub-idempotency-key`).
pub(super) async fn pay_header<S: Signer>(
    signer: &S,
    listing: &Listing,
    req: &crate::ai_client::Accepted,
    amount: u128,
    call: &str,
    from: &str,
) -> Result<PendingRec, String> {
    let gate = gate_binding_of(&req.raw)?; // before the wallet: a malformed binding is never signed
    if !signer.from_address().await?.eq_ignore_ascii_case(from) {
        return Err("market_wallet_changed".into());
    }
    let (nonce, binding_r) = match gate {
        Some(gate_id) => {
            let r: [u8; 32] = rand::random();
            (bound_nonce(req.chain_id, &req.asset, &req.pay_to, &gate_id, &r)?, Some(hex32(&r)))
        }
        None => (crate::ai_client::hex_nonce(), None),
    };
    let valid_before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + req.timeout;
    let typed = crate::ai_client::payment_typed_data(req, from, &nonce, valid_before);
    let signature = signer.sign(&confirmation_detail(listing, req, amount, from, call), &typed).await?;
    let mut payload = json!({
        "x402Version": 2,
        "accepted": req.raw,
        "payload": { "signature": signature, "authorization": {
            "from": from, "to": req.pay_to, "value": req.amount,
            "validAfter": "0", "validBefore": valid_before.to_string(), "nonce": nonce } }
    });
    if let Some(r) = binding_r {
        payload["binding"] = json!({ "v": 1, "r": r });
    }
    Ok(PendingRec {
        header: B64.encode(payload.to_string()),
        key: format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple()),
        amount: amount.to_string(),
        from: from.to_owned(),
        nonce,
        valid_before,
        url: String::new(),
        not_taken: false,
    })
}

/// The public identity of a signed authorization, kept in the run ledger so a payment in doubt can be checked on chain later.
fn voucher_of(net: &Network, listing: &Listing, rec: &PendingRec, pay_to: &str) -> crate::run_budget::Voucher {
    crate::run_budget::Voucher {
        chain_id: net.chain_id,
        token: net.usdc.clone(),
        from: rec.from.clone(),
        nonce: rec.nonce.clone(),
        valid_before: rec.valid_before,
        pay_to: pay_to.to_owned(),
        label: clean_text(&listing.provider_name, 80),
        at: super::market_channel::now_secs(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    Free,
    Monthly,
    Channel,
    Exact,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Free => "free",
            Mode::Monthly => "monthly",
            Mode::Channel => "channel",
            Mode::Exact => "exact",
        }
    }
}

/// One request/answer shape (chat or generic API) the payment flow can drive.
#[allow(async_fn_in_trait)]
pub(super) trait Exchange {
    type Out;
    async fn send(&self, pay: Pay<'_>) -> Result<Self::Out, String>;
    fn status(out: &Self::Out) -> u16;
    fn quote(out: &Self::Out) -> Option<Value>;
    /// The JSON body (or null).
    fn body(out: &Self::Out) -> Value;
    fn payment_status(out: &Self::Out) -> Option<&str>;
    /// `retry-after` of the reply, in seconds.
    fn retry_after(out: &Self::Out) -> Option<u64>;
    /// (method, url, body): what makes two requests the same.
    fn identity(&self) -> (String, String, String);
}

pub(super) struct Settled<O> {
    pub(super) out: O,
    pub(super) mode: Mode,
    /// In `asset`'s own atomic units.
    pub(super) paid: u128,
    pub(super) asset: AssetId,
    pub(super) remaining: Option<u128>,
}

fn after_pay(status: u16, refuse_redirects: bool) -> Result<(), String> {
    if status == 402 {
        return Err("market_payment_rejected".into());
    }
    if refuse_redirects && (300..400).contains(&status) {
        return Err("market_redirect_refused".into());
    }
    if !(200..300).contains(&status) {
        return Err(http::classify(status, "").to_owned());
    }
    Ok(())
}

// ------------------------------------------------------------------ one payment per request

/// After the payment's own expiry plus this, the chain decides whether it was used.
const PENDING_MARGIN_SECONDS: i64 = 600;

/// Name of one request: the same one is never paid with two live payments.
pub(super) fn pending_key(listing: &Listing, from: &str, kind: &str, url: &str, body: &str) -> String {
    let text = [super::market_channel::listing_key(listing).as_str(), &from.to_lowercase(), kind, url, body].join("\n");
    super::market_channel::keccak(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// The unfinished payment of this request, if it still has to be used, and whether it ran out after it was taken. One
/// that ran out unused on chain is forgotten (a new one is safe); one that was taken only when the user asked for a new
/// payment (`pay_again`); one that cannot be checked stays. A record that cannot be read blocks new payments
/// (`can_pay`), not free calls.
pub(super) async fn open_pending<C: Chain>(plans: &PayPlans<'_, C>, net: &Network, key: &str, now: i64, pay_again: bool) -> Result<Option<(PendingRec, bool)>, String> {
    let Ok(Some(rec)) = plans.store.pending(key) else { return Ok(None) };
    if now <= rec.valid_before.saturating_add(PENDING_MARGIN_SECONDS) {
        return Ok(Some((rec, false)));
    }
    let unresolved = |_| "market_payment_unresolved".to_owned();
    // The clock here may be wrong, and a late node does not know yet what was taken: the state is read at a block
    // that is itself past the expiry.
    let (block, time) = plans.chain.latest_block(net.chain_id).await.map_err(unresolved)?;
    if i64::try_from(time).unwrap_or(i64::MAX) <= rec.valid_before {
        return Ok(Some((rec, false)));
    }
    let used = plans.authorization_used(net, &rec.from, &rec.nonce, Some(block)).await.map_err(unresolved)?;
    if used && !pay_again {
        return Ok(Some((rec, true)));
    }
    plans.store.clear_pending(key, &rec)?;
    Ok(None)
}

/// The error of a repeated payment. One that ran out after it was taken stays until the user asks for a new one.
pub(super) fn repeat_error(taken: bool, error: String) -> String {
    if taken && error != "market_payment_done_no_reply" { "market_payment_taken".into() } else { error }
}

/// `payment` and `error` of a reply (the seller kit's Notes); the header speaks for replies that are not the kit's.
pub(super) fn payment_words(header: Option<&str>, body: &Value) -> (String, String) {
    let word = |name: &str| body.get(name).and_then(Value::as_str).unwrap_or("").to_owned();
    (header.map_or_else(|| word("payment"), str::to_owned), word("error"))
}

/// What the reply to a paid request means for the stored payment. 2xx: done. A settled payment whose reply was already
/// handed out (409 already_served) is finished too, once the chain says it was taken. Anything else leaves it, and the same request sends the
/// same payment again.
pub(super) async fn after_exact<C: Chain>(
    held: Option<(&PayPlans<'_, C>, &Network, &str, &PendingRec)>,
    status: u16,
    (payment, error): (String, String),
    refuse_redirects: bool,
) -> Result<(), String> {
    let verdict = after_pay(status, refuse_redirects);
    let Some((plans, net, key, rec)) = held else { return verdict };
    if verdict.is_ok() {
        // Kept when this fails: a repeat then finds it settled.
        let _ = plans.store.clear_pending(key, rec);
        return Ok(());
    }
    // The seller refused it for another gate (or for lacking a binding) before settling anything. Never safe to pay again.
    if matches!(error.as_str(), "payment_for_another_gate" | "payment_not_bound") {
        return Err("market_payment_rejected".into());
    }
    if payment == "not_taken" {
        return Err("market_not_charged".into());
    }
    // Every other error may still owe the reply. A monthly payment ends only with its token.
    let done = error == "already_served" && rec.url.is_empty();
    if status == 409 && payment == "settled" && done && plans.authorization_used(net, &rec.from, &rec.nonce, None).await == Ok(true) {
        plans.store.clear_pending(key, rec).map_err(|_| "market_payment_unresolved")?;
        return Err("market_payment_done_no_reply".into());
    }
    if status == 402 {
        return verdict;
    }
    Err("market_payment_unresolved".into())
}

/// Order of payment for one call: an unfinished payment for the same request (sent again, nothing new is signed) -> a
/// valid monthly token (sent on the first request) -> an open prepaid channel with enough left (silent voucher) ->
/// per-call exact (wallet confirmation). A token the seller does not accept falls through to the next way; a voucher
/// that was sent ends the call whatever the answer, and so does a resting channel.
#[allow(clippy::too_many_arguments)]
async fn pay_flow<X: Exchange, S: Signer, C: Chain>(
    x: &X,
    signer: &S,
    plans: Option<&PayPlans<'_, C>>,
    nets: &[Network],
    listing: &Listing,
    net: &Network,
    prefs: &Prefs,
    label: &str,
    refuse_redirects: bool,
    pay_again: bool,
    hold: Option<&Hold<'_>>,
) -> Result<Settled<X::Out>, String> {
    // The USDC maximum of this call (the prepaid channel and the facilitator path pay USDC only).
    let cap = net.asset(AssetId::Usdc).map_or(0, |usdc| prefs.budget(&usdc)).min(listing.max_for(AssetId::Usdc).unwrap_or(0));
    // No wallet: nothing was ever paid from here, and a free or monthly call still works.
    let wallet = signer.from_address().await.ok();
    // An unfinished hub-direct payment of this request is followed up first; a new one is never signed over it. A file
    // that cannot be read does not stop free calls: the payment itself then fails closed.
    if let (Some(plans), Some(from)) = (plans, &wallet) {
        let (method, url, body) = x.identity();
        let key = pending_key(listing, from, &format!("DIRECT {method}"), &url, &body);
        if matches!(super::market_direct::recorded(plans.store, &key), Ok(Some(_))) {
            match super::market_direct::resume(x, signer, plans.store, &key, pay_again, false).await {
                Ok(Some(done)) => {
                    // The earlier payment already moved money: it is counted in its own asset, whatever this call reserved.
                    if let Some(h) = hold {
                        h.resumed(done.asset.as_str(), done.paid);
                    }
                    return Ok(done);
                }
                Ok(None) => {}
                Err(error) => {
                    // An earlier payment of this request is followed up: its money may move, so the run holds on to the reservation.
                    if let Some(h) = hold {
                        let _ = h.signed(Path2::Resumed, h.amount());
                    }
                    return Err(error);
                }
            }
        }
    }
    let pending = match (plans, &wallet) {
        (Some(plans), Some(from)) => {
            let (method, url, body) = x.identity();
            Some((plans, pending_key(listing, from, &method, &url, &body)))
        }
        _ => None,
    };
    if let Some((plans, key)) = &pending {
        if let Some((rec, taken)) = open_pending(plans, net, key, super::market_channel::now_secs(), pay_again).await? {
            if let Some(h) = hold {
                // Sending a stored payment again is a charge of this run: the same limits apply, and nothing is sent when they fail.
                let amount = rec.amount.parse().unwrap_or(u128::MAX);
                h.permits("USDC", amount)?;
                let signed = h.signed(Path2::Exact, amount);
                h.note_voucher(voucher_of(net, listing, &rec, &listing.payee_address));
                signed?; // a cancelled run sends nothing
            }
            if let Some(h) = hold {
                h.ensure_live()?;
            }
            let again = x.send(Some(("payment-signature", &rec.header, Some(&rec.key)))).await.map_err(|_| repeat_error(taken, "market_payment_unresolved".into()))?;
            let words = payment_words(X::payment_status(&again), &X::body(&again));
            after_exact(Some((plans, net, key, &rec)), X::status(&again), words, refuse_redirects).await.map_err(|e| repeat_error(taken, e))?;
            let paid = rec.amount.parse().unwrap_or(0);
            return Ok(Settled { out: again, mode: Mode::Exact, paid, asset: AssetId::Usdc, remaining: None });
        }
    }

    let held_token = plans.map_or(Ok(None), |p| p.monthly_header(listing));
    let token = held_token.as_ref().ok().cloned().flatten();
    let first = x.send(token.as_deref().map(|t| ("hub-subscription", t, None))).await?;
    let status = X::status(&first);
    if refuse_redirects && (300..400).contains(&status) {
        return Err("market_redirect_refused".into());
    }
    if (200..300).contains(&status) {
        let mode = if token.is_some() { Mode::Monthly } else { Mode::Free };
        return Ok(Settled { out: first, mode, paid: 0, asset: AssetId::Usdc, remaining: None });
    }
    if status != 402 {
        return Err(http::classify(status, "").to_owned());
    }
    let quote = X::quote(&first).ok_or("market_quote_invalid")?;
    let accepts = quote.get("accepts").unwrap_or(&Value::Null);
    held_token?; // a plan file that cannot be read now: nothing is paid in place of a plan that may be held

    // A channel pays USDC only: a run whose reservation is another asset never uses one.
    let channel_ok = hold.map_or(true, |h| h.asset() == "USDC");
    if let (Some(plans), Some(from), true) = (plans, &wallet, channel_ok) {
        if let Some(key) = plans.usable_channel(listing, net, accepts, from)? {
            let _guard = plans.lock(&key).await;
            if let Some(h) = hold {
                h.ensure_live()?; // right before the voucher is signed
            }
            if let Some(mut pay) = plans.channel_payment(signer, listing, net, accepts, cap, from).await? {
                if let Some(h) = hold {
                    h.permits("USDC", pay.price)?; // before the voucher is stored or sent
                    h.signed(Path2::Channel, pay.price)?;
                }
                plans.reserve(&pay)?;
                if let Some(h) = hold {
                    h.ensure_live()?; // right before the voucher is sent
                }
                let unserved = |_| "market_prepaid_unserved".to_owned();
                let mut second = x.send(Some(("hub-channel-voucher", &pay.header, None))).await.map_err(unserved)?;
                let arrived = pay.again && X::status(&second) == 402 && X::body(&second)["error"].as_str() == Some("voucher_not_increasing");
                if arrived {
                    plans.arrived_before(&pay)?;
                    if let Some(h) = hold {
                        h.ensure_live()?;
                    }
                    if let Some(next) = plans.channel_payment(signer, listing, net, accepts, cap, from).await? {
                        pay = next;
                        if let Some(h) = hold {
                            // A second voucher is a second payment: its amount is reserved on top first, or nothing is sent.
                            h.permits("USDC", pay.price)?;
                            h.signed(Path2::Channel, pay.price)?;
                        }
                        plans.reserve(&pay)?;
                        if let Some(h) = hold {
                            h.ensure_live()?;
                        }
                        second = x.send(Some(("hub-channel-voucher", &pay.header, None))).await.map_err(unserved)?;
                    }
                }
                let verdict = after_pay(X::status(&second), refuse_redirects);
                if X::status(&second) != 402 { verdict.map_err(unserved) } else { verdict }?;
                plans.served(&pay);
                return Ok(Settled { out: second, mode: Mode::Channel, paid: pay.price, asset: AssetId::Usdc, remaining: Some(pay.remaining) });
            }
        }
    }

    // hub-direct: the buyer's own wallet sends the payment and pays the gas. Preferred wherever it is offered; the only
    // scheme in production.
    let offers = super::market_direct::judge_direct_offers(accepts, listing, net, prefs, false)?;
    if !offers.is_empty() {
        let Some(from) = wallet.clone() else {
            signer.from_address().await?;
            return Err("market_wallet_changed".into());
        };
        // The offers are in the user's fixed order (or only the chosen asset): the first the wallet can pay wins. Never by price.
        let offer = super::market_direct::pick_offer(signer, net, offers, &from).await?;
        if let Some(h) = hold {
            // The asset of the offer must be the reserved one (no conversion) and the amount within it: nothing is signed otherwise.
            h.permits(offer.asset.symbol, offer.amount)?;
            h.signed(Path2::Direct, offer.amount)?;
        }
        let plans = plans.ok_or_else(|| "market_store_unavailable".to_owned())?;
        let (method, url, body) = x.identity();
        let key = pending_key(listing, &from, &format!("DIRECT {method}"), &url, &body);
        // The payment is recorded beside the run, so the doubt resolver can follow it up later: a token authorization as a
        // voucher (proved used or dead on the token itself), a native transaction by its hash and sender nonce.
        let note_tx = |noted: super::market_direct::Noted<'_>| {
            let Some(h) = hold else { return };
            match noted {
                super::market_direct::Noted::Auth { nonce, valid_before } => h.note_voucher(crate::run_budget::Voucher {
                    chain_id: net.chain_id,
                    token: offer.req.asset.to_lowercase(),
                    from: from.clone(),
                    nonce: nonce.to_owned(),
                    valid_before,
                    pay_to: offer.req.pay_to.clone(),
                    label: label.to_owned(),
                    at: super::market_channel::now_secs(),
                }),
                super::market_direct::Noted::Tx { hash, nonce } => h.note_direct(crate::run_budget::DirectPay {
                    chain_id: net.chain_id,
                    from: from.clone(),
                    pay_to: offer.req.pay_to.clone(),
                    amount: offer.amount,
                    tx: hash.to_owned(),
                    tx_nonce: nonce,
                    label: label.to_owned(),
                    at: super::market_channel::now_secs(),
                }),
            }
        };
        return super::market_direct::pay(x, signer, plans.store, listing, net, &offer, &key, label, &from, false, Some(&note_tx)).await;
    }
    let (req, amount) = judge(accepts, listing, net, nets, cap)?;
    let Some(from) = wallet else {
        signer.from_address().await?;
        return Err("market_wallet_changed".into()); // it appeared meanwhile: its pending payments were not looked up
    };
    if let Some(plans) = plans {
        plans.store.can_pay()?;
    }
    if let Some(h) = hold {
        h.permits("USDC", amount)?; // the 402's amount against the reservation, before the wallet is asked
    }
    let rec = pay_header(signer, listing, &req, amount, label, &from).await?;
    if let Some(h) = hold {
        // The signature exists now. It is counted first; a cancelled run (or a reservation that was already given back) sends nothing.
        let signed = h.signed(Path2::Exact, amount);
        h.note_voucher(voucher_of(net, listing, &rec, &req.pay_to));
        signed?;
    }
    let held = pending.as_ref().map(|(plans, key)| (*plans, net, key.as_str(), &rec));
    if let Some((plans, _, key, rec)) = held {
        plans.store.add_pending(key, rec.clone())?; // stored before it is sent
    }
    if let Some(h) = hold {
        h.ensure_live()?; // right before the signed header is sent
    }
    let second = x.send(Some(("payment-signature", &rec.header, Some(&rec.key)))).await;
    let second = if held.is_some() { second.map_err(|_| "market_payment_unresolved".to_owned())? } else { second? };
    let words = payment_words(X::payment_status(&second), &X::body(&second));
    after_exact(held, X::status(&second), words, refuse_redirects).await?;
    Ok(Settled { out: second, mode: Mode::Exact, paid: amount, asset: AssetId::Usdc, remaining: None })
}

struct ChatExchange<'a, T: Transport> {
    transport: &'a T,
    url: &'a str,
    body: &'a Value,
}

impl<T: Transport> Exchange for ChatExchange<'_, T> {
    type Out = Reply;
    async fn send(&self, pay: Pay<'_>) -> Result<Reply, String> {
        self.transport.post(self.url, self.body, pay).await
    }
    fn status(out: &Reply) -> u16 {
        out.status
    }
    fn quote(out: &Reply) -> Option<Value> {
        quote_of(out)
    }
    fn payment_status(out: &Reply) -> Option<&str> {
        out.payment_status.as_deref()
    }
    fn retry_after(out: &Reply) -> Option<u64> {
        out.retry_after
    }
    fn body(out: &Reply) -> Value {
        out.body.clone()
    }
    fn identity(&self) -> (String, String, String) {
        ("POST".into(), self.url.to_owned(), self.body.to_string())
    }
}

/// One call: ask, and if the endpoint wants payment, pay the best way (see `pay_flow`) and retry once.
/// `private` content never goes to a market endpoint in this slice (no attestation exists yet).
pub async fn run<T: Transport, S: Signer>(
    nets: &[Network],
    transport: &T,
    signer: &S,
    listing: &Listing,
    model: &str,
    messages: &[ChatMessage],
    private: bool,
) -> Result<Value, String> {
    run_with::<T, S, NoChain>(nets, transport, signer, None, listing, model, messages, private, false).await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_with<T: Transport, S: Signer, C: Chain>(
    nets: &[Network],
    transport: &T,
    signer: &S,
    plans: Option<&PayPlans<'_, C>>,
    listing: &Listing,
    model: &str,
    messages: &[ChatMessage],
    private: bool,
    pay_again: bool,
) -> Result<Value, String> {
    if private {
        return Err("market_private_blocked".into());
    }
    let (base, net) = check_listing(listing, nets)?;
    if !http::valid_model(Kind::OpenaiCompatible, model) {
        return Err("byok_invalid_request".into());
    }
    check_messages(messages)?;
    let url = openai::chat_url(&base);
    let body = openai::chat_body(model, messages, false, None);
    let prefs = Prefs::open();
    let x = ChatExchange { transport, url: &url, body: &body };
    let settled = pay_flow(&x, signer, plans, nets, listing, net, &prefs, "POST /chat/completions", false, pay_again, None).await?;
    let text = answer(&settled.out.body);
    if text.is_none() && settled.mode == Mode::Free {
        return Err("byok_provider_failed".into());
    }
    let mut out = json!({ "status": "ok", "text": text, "paidAtomic": settled.paid.to_string(), "paidAsset": settled.asset.as_str(), "paymentMode": settled.mode.as_str() });
    if let Some(left) = settled.remaining {
        out["remainingAtomic"] = json!(left.to_string());
    }
    Ok(out)
}

/// Counts a finished chat call. A reply without text was paid for all the same, and the error says so.
pub fn finish_chat(listing: &Listing, out: Value, record: impl FnOnce(&Listing, &str, &str, &str)) -> Result<Value, String> {
    let field = |name: &str| out[name].as_str().unwrap_or("").to_owned();
    let (mode, paid) = (field("paymentMode"), usage_paid(&field("paidAsset"), &field("paidAtomic")));
    record(listing, "/chat/completions", &mode, &paid);
    if out["text"].is_null() {
        return Err(if mode == "monthly" { "byok_provider_failed" } else { "market_paid_no_text" }.into());
    }
    Ok(out)
}

// ------------------------------------------------------------------ generic API call

/// What the UI asks for: a GET/POST under the listing's base URL.
pub struct ApiRequest {
    pub method: String,
    pub path: String,
    pub query: Option<serde_json::Map<String, Value>>,
    pub json_body: Option<Value>,
    /// The USDC maximum for this call (the UI's `maxAtomic`).
    pub max_atomic: u128,
    /// The user's per-asset budgets, asset order and choice. `None` = the defaults.
    pub prefs: Option<Prefs>,
    /// The user asked for a new payment after `market_payment_taken`.
    pub pay_again: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiOutcome {
    pub status: u16,
    pub content_type: String,
    pub body: String,
    pub truncated: bool,
    pub paid_atomic: String,
    /// The asset `paid_atomic` is counted in: "usdc", "jpyc" or "avax".
    pub paid_asset: String,
    pub tx_hash: Option<String>,
    pub network: String,
    /// "free" | "monthly" | "channel" | "exact".
    pub payment_mode: String,
    /// Channel calls: what is left of the deposit after this call (atomic).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_atomic: Option<String>,
}

fn path_ok(path: &str) -> bool {
    if !path.starts_with('/') || path.starts_with("//") || path.len() > 1024 {
        return false;
    }
    if path.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '?' | '#')) {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    if ["%2e", "%2f", "%5c", "%00"].iter().any(|bad| lower.contains(bad)) {
        return false;
    }
    !path.split('/').any(|segment| segment == "." || segment == "..")
}

/// The base's scheme, host and port, its path or below; no user, query or fragment.
pub(super) fn url_under(base: &str, url: &reqwest::Url) -> bool {
    let Ok(base) = reqwest::Url::parse(base) else { return false };
    let prefix = base.path().trim_end_matches('/');
    url.origin() == base.origin()
        && url.username().is_empty()
        && url.password().is_none()
        && (url.path() == prefix || url.path().starts_with(&format!("{prefix}/")))
        && url.query().is_none()
        && url.fragment().is_none()
}

/// base + path (+ query), proven to stay on the listing's scheme, host, port and base path.
pub fn build_url(base: &str, path: &str, query: Option<&serde_json::Map<String, Value>>) -> Result<String, String> {
    let invalid = || "market_request_invalid".to_owned();
    if !path_ok(path) {
        return Err(invalid());
    }
    let mut url = reqwest::Url::parse(&format!("{}{path}", base.trim_end_matches('/'))).map_err(|_| invalid())?;
    if !url_under(base, &url) {
        return Err(invalid());
    }
    if let Some(map) = query.filter(|m| !m.is_empty()) {
        if map.len() > 32 {
            return Err(invalid());
        }
        let mut pairs = url.query_pairs_mut();
        for (key, value) in map {
            let text = match value {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => return Err(invalid()),
            };
            if key.is_empty() || key.len() > 64 || text.len() > 512 {
                return Err(invalid());
            }
            pairs.append_pair(key, &text);
        }
    }
    Ok(url.to_string())
}

pub(super) fn tx_hash_of(header: Option<&str>) -> Option<String> {
    let raw = header?;
    let bytes = B64.decode(raw).unwrap_or_else(|_| raw.as_bytes().to_vec());
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let hash = ["transaction", "txHash", "transactionHash"]
        .iter()
        .find_map(|k| value.get(*k).and_then(Value::as_str))?;
    (hash.len() == 66 && hash.starts_with("0x") && hash[2..].bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_lowercase())
}

fn outcome(reply: &ApiReply, paid: u128, asset: AssetId, net: &Network, mode: Mode, remaining: Option<u128>) -> ApiOutcome {
    ApiOutcome {
        status: reply.status,
        content_type: reply.content_type.clone().unwrap_or_default().chars().filter(|c| !c.is_control()).take(120).collect(),
        body: String::from_utf8_lossy(&reply.body).into_owned(),
        truncated: reply.truncated,
        paid_atomic: paid.to_string(),
        paid_asset: asset.as_str().to_owned(),
        tx_hash: if mode == Mode::Exact { tx_hash_of(reply.payment_response.as_deref()) } else { None },
        network: net.id.clone(),
        payment_mode: mode.as_str().to_owned(),
        remaining_atomic: remaining.map(|v| v.to_string()),
    }
}

pub(super) struct ApiExchange<'a, T: ApiTransport> {
    pub(super) transport: &'a T,
    pub(super) method: &'a str,
    pub(super) url: &'a str,
    pub(super) body: Option<&'a str>,
}

impl<T: ApiTransport> Exchange for ApiExchange<'_, T> {
    type Out = ApiReply;
    async fn send(&self, pay: Pay<'_>) -> Result<ApiReply, String> {
        self.transport.send(self.method, self.url, self.body, pay).await
    }
    fn status(out: &ApiReply) -> u16 {
        out.status
    }
    fn quote(out: &ApiReply) -> Option<Value> {
        quote_from(out.payment_required.as_deref(), Self::body(out))
    }
    fn payment_status(out: &ApiReply) -> Option<&str> {
        out.payment_status.as_deref()
    }
    fn retry_after(out: &ApiReply) -> Option<u64> {
        out.retry_after
    }
    fn body(out: &ApiReply) -> Value {
        serde_json::from_slice::<Value>(&out.body).unwrap_or(Value::Null)
    }
    fn identity(&self) -> (String, String, String) {
        (self.method.to_owned(), self.url.to_owned(), self.body.unwrap_or("").to_owned())
    }
}

/// One generic call: ask, and on a 402 pay the best way (see `pay_flow`) and retry once. Redirects are never followed.
pub async fn request<T: ApiTransport, S: Signer>(
    nets: &[Network],
    transport: &T,
    signer: &S,
    listing: &Listing,
    call: &ApiRequest,
) -> Result<ApiOutcome, String> {
    request_with::<T, S, NoChain>(nets, transport, signer, None, listing, call).await
}

pub async fn request_with<T: ApiTransport, S: Signer, C: Chain>(
    nets: &[Network],
    transport: &T,
    signer: &S,
    plans: Option<&PayPlans<'_, C>>,
    listing: &Listing,
    call: &ApiRequest,
) -> Result<ApiOutcome, String> {
    request_run(nets, transport, signer, plans, listing, call, None).await
}

/// `request_with` for a harness run: `hold` is the run's reservation (see `run_budget::Hold`). Every payment is checked
/// against it before anything is signed. The caller finishes the hold (settle / release / doubt) from the result. With
/// `None` this is exactly `request_with`.
#[allow(clippy::too_many_arguments)]
pub async fn request_run<T: ApiTransport, S: Signer, C: Chain>(
    nets: &[Network],
    transport: &T,
    signer: &S,
    plans: Option<&PayPlans<'_, C>>,
    listing: &Listing,
    call: &ApiRequest,
    hold: Option<&Hold<'_>>,
) -> Result<ApiOutcome, String> {
    let (base, net) = check_listing(listing, nets)?;
    let method = call.method.trim().to_ascii_uppercase();
    if method != "GET" && method != "POST" {
        return Err("market_request_invalid".into());
    }
    if call.max_atomic == 0 {
        return Err("market_request_invalid".into());
    }
    let url = build_url(&base, &call.path, call.query.as_ref())?;
    let body = match (&call.json_body, method.as_str()) {
        (None, _) => None,
        (Some(_), "GET") => return Err("market_request_invalid".into()),
        (Some(value), _) => {
            let text = value.to_string();
            if text.len() > MAX_API_REQUEST_BYTES {
                return Err("market_request_invalid".into());
            }
            Some(text)
        }
    };
    let label = format!("{method} {}", clean_text(&call.path, 200));
    let mut prefs = call.prefs.clone().unwrap_or_else(|| Prefs::with_usdc(call.max_atomic));
    prefs.set_budget(AssetId::Usdc, call.max_atomic);
    let x = ApiExchange { transport, method: &method, url: &url, body: body.as_deref() };
    let settled = pay_flow(&x, signer, plans, nets, listing, net, &prefs, &label, true, call.pay_again, hold).await?;
    Ok(outcome(&settled.out, settled.paid, settled.asset, net, settled.mode, settled.remaining))
}

/// `maxAtomic` from the UI (the USDC maximum): a decimal string or a non-negative integer; at most the USDC hard cap.
pub fn parse_max_atomic(value: &Value) -> Result<u128, String> {
    let parsed = match value {
        Value::String(s) if !s.is_empty() && s.len() <= 12 && s.bytes().all(|b| b.is_ascii_digit()) => s.parse::<u128>().ok(),
        Value::Number(n) => n.as_u64().map(u128::from),
        _ => None,
    };
    parsed.filter(|v| *v > 0 && *v <= USDC_HARD_CAP).ok_or_else(|| "market_request_invalid".to_owned())
}

/// Label for the usage row: the provider's name as listed (what the person recognises), else the listing id,
/// else "<host><path>" (no query). "/" becomes "／" so the usage table does not cut it as a provider prefix.
pub fn usage_label(listing: &Listing, path: &str) -> String {
    let name = listing.provider_name.trim();
    let raw = match (!name.is_empty()).then(|| name.replace('/', "／")).or_else(|| listing.id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)) {
        Some(label) => label,
        None => {
            let host = reqwest::Url::parse(&listing.base_url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
            format!("{host}{}", path.split(['?', '#']).next().unwrap_or(""))
        }
    };
    raw.chars().filter(|c| !c.is_control()).take(120).collect()
}

/// Records one paid success in the local usage counter (source "market"). Free answers are not counted.
pub fn record_paid(listing: &Listing, path: &str, paid_atomic: &str) {
    if paid_atomic == "0" || paid_atomic.is_empty() {
        return;
    }
    super::usage::record_market(&usage_label(listing, path), paid_atomic, &listing.network);
}

/// Usage row for a paid call of a harness run: like `record_paid`, with the run's local ID so the usage view can group by run. A
/// payment in an asset other than USDC is counted as a request with 0 paid (units are never added across assets). Nothing about
/// the wallet, the request or the answer is stored.
pub fn record_run_usage(listing: &Listing, path: &str, paid_asset: &str, paid_atomic: &str, run: &str) {
    super::usage::record_market_run(&usage_label(listing, path), &usage_paid(paid_asset, paid_atomic), &listing.network, run);
}

/// The amount the usage table counts: it sums USDC atomic units, so a payment in another asset (JPYC, AVAX) is never added to
/// it (it would be a different unit); that call is counted with 0 paid. A missing asset is USDC (a result from before JPYC and AVAX).
pub fn usage_paid(asset: &str, paid_atomic: &str) -> String {
    if asset.is_empty() || asset == AssetId::Usdc.as_str() { paid_atomic.to_owned() } else { "0".to_owned() }
}

/// Usage row for a finished call: a paid call adds its price; a monthly-token call is counted with 0 paid
/// (the monthly price was recorded once at purchase).
pub fn record_result(listing: &Listing, path: &str, mode: &str, paid_atomic: &str) {
    if mode == "monthly" {
        super::usage::record_market(&usage_label(listing, path), "0", &listing.network);
    } else {
        record_paid(listing, path, paid_atomic);
    }
}

/// Real transport: the BYOK client (https, no redirects), no credentials of any kind.
pub struct HttpTransport {
    pub base: String,
}

impl Transport for HttpTransport {
    async fn post(&self, url: &str, body: &Value, pay: Pay<'_>) -> Result<Reply, String> {
        let client = super::client(&self.base, Some(std::time::Duration::from_secs(120))).map_err(str::to_owned)?;
        let mut request = client.post(url).header("content-type", "application/json").body(body.to_string());
        if let Some((name, value, key)) = pay {
            request = request.header(name, value);
            if let Some(key) = key {
                request = request.header("hub-idempotency-key", key);
            }
        }
        let response = request.send().await.map_err(|_| "byok_unreachable".to_owned())?;
        let status = response.status().as_u16();
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let (payment_required, payment_status) = (header("payment-required"), header("hub-payment-status"));
        let retry_after = header("retry-after").and_then(|v| v.trim().parse::<u64>().ok());
        let bytes = response.bytes().await.map_err(|_| "byok_connection_lost".to_owned())?;
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err("byok_response_too_large".into());
        }
        Ok(Reply { status, payment_required, payment_status, retry_after, body: serde_json::from_slice(&bytes).unwrap_or(Value::Null) })
    }
}

/// Real transport of the generic path. The body is read up to MAX_API_TEXT_BYTES and flagged when cut.
pub struct HttpApiTransport {
    pub base: String,
}

impl ApiTransport for HttpApiTransport {
    async fn send(&self, method: &str, url: &str, json_body: Option<&str>, pay: Pay<'_>) -> Result<ApiReply, String> {
        let client = super::client(&self.base, Some(std::time::Duration::from_secs(120))).map_err(str::to_owned)?;
        let method = if method == "GET" { reqwest::Method::GET } else { reqwest::Method::POST };
        let mut request = client.request(method, url).header("accept", "*/*");
        if let Some(text) = json_body {
            request = request.header("content-type", "application/json").body(text.to_owned());
        }
        if let Some((name, value, key)) = pay {
            request = request.header(name, value);
            if let Some(key) = key {
                request = request.header("hub-idempotency-key", key);
            }
        }
        let mut response = request.send().await.map_err(|_| "byok_unreachable".to_owned())?;
        let status = response.status().as_u16();
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let payment_required = header("payment-required");
        let payment_response = header("payment-response").or_else(|| header("x-payment-response"));
        let content_type = header("content-type");
        let subscription = header("hub-subscription");
        let payment_status = header("hub-payment-status");
        let retry_after = header("retry-after").and_then(|v| v.trim().parse::<u64>().ok());
        let mut body = Vec::new();
        let mut truncated = false;
        while let Some(chunk) = response.chunk().await.map_err(|_| "byok_connection_lost".to_owned())? {
            let room = MAX_API_TEXT_BYTES - body.len();
            if chunk.len() > room {
                body.extend_from_slice(&chunk[..room]);
                truncated = true;
                break;
            }
            body.extend_from_slice(&chunk);
        }
        Ok(ApiReply { status, payment_required, payment_response, payment_status, content_type, body, truncated, subscription, retry_after })
    }
}

/// Real signer: the Desktop wallet confirmation, then a local signature.
pub struct WalletSigner<'a> {
    pub app: &'a tauri::AppHandle,
}

impl Signer for WalletSigner<'_> {
    async fn from_address(&self) -> Result<String, String> {
        crate::desktop_wallet::wallet_address()
    }
    fn auto_approve_covers(&self, symbol: &str, atomic: u128) -> Option<bool> {
        // A symbol alone names the real-money market chain's token; testnets and other chains answer "unknown".
        let (chain_id, token, _, _) = market_token_keys(symbol).into_iter().find(|(chain, ..)| *chain == MAINNET_CHAIN_ID)?;
        crate::desktop_wallet::auto_approve_question(chain_id, &token, atomic)
    }
    async fn sign(&self, detail: &str, typed_data: &Value) -> Result<String, String> {
        // Inside the device's own auto-approve limits (none set by default) the signature needs no prompt.
        if let Some((symbol, chain_id, token, atomic)) = typed_payment(typed_data) {
            if let Some(signature) = crate::desktop_wallet::try_auto_approved_typed(typed_data, chain_id, &token, symbol, atomic)? {
                return Ok(signature);
            }
        }
        // Mainnet says so in the confirmation title too; the typed data's own chain id decides, never the caller.
        let real = typed_data.pointer("/domain/chainId").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))) == Some(MAINNET_CHAIN_ID);
        let purpose = if real { "AI市場への支払い（本物のUSDC）" } else { "AI市場への支払い（テスト用）" };
        let signature = crate::desktop_wallet::sign_typed_data_purpose(self.app, purpose, detail, typed_data).await?;
        if let Some((symbol, _, _, atomic)) = typed_payment(typed_data) {
            crate::desktop_wallet::record_payment_signature("approved", symbol, atomic, typed_data);
        }
        Ok(signature)
    }
    fn sign_silent(&self, _typed_data: &Value, _chain_id: u64, _channel_contract: &str) -> Result<String, String> {
        // No unchecked path: a voucher goes through `sign_voucher`, which applies the auto-approve limits.
        Err("market_silent_signing_unavailable".into())
    }
    async fn sign_voucher(&self, detail: &str, typed_data: &Value, chain_id: u64, channel_contract: &str, price: u128) -> Result<String, String> {
        // Only a canonical channel voucher passes. It is a payment like any other: the per-payment and per-day auto-approve limits
        // apply to what this call costs and are counted, and outside them the wallet asks, with the maximum charge in the text.
        super::market_channel::validate_voucher(typed_data, chain_id, channel_contract)?;
        let usdc = networks().into_iter().find(|n| n.chain_id == chain_id).map(|n| n.usdc);
        if let Some(usdc) = usdc {
            if let Some(signature) = crate::desktop_wallet::try_auto_approved_typed(typed_data, chain_id, &usdc, "USDC", price)? {
                return Ok(signature);
            }
        }
        let purpose = if chain_id == MAINNET_CHAIN_ID { "AI市場の前払いチャネル（本物のUSDC）" } else { "AI市場の前払いチャネル（テスト用）" };
        let signature = crate::desktop_wallet::sign_typed_data_purpose(self.app, purpose, detail, typed_data).await?;
        crate::desktop_wallet::record_payment_signature("approved", "USDC", price, typed_data);
        Ok(signature)
    }
    fn sign_direct(&self, typed_data: &Value, chain_id: u64, asset: &str, pay_to: &str) -> Result<String, String> {
        // Only the canonical authorization for this payee and token, from this wallet, short-lived. The prompt is the
        // transaction confirmation that follows (`send_direct`).
        super::market_direct::validate_direct_typed(typed_data, chain_id, asset, pay_to, super::market_channel::now_secs())?;
        let from = typed_data.pointer("/message/from").and_then(Value::as_str).unwrap_or("");
        if !crate::desktop_wallet::wallet_address()?.eq_ignore_ascii_case(from) {
            return Err("market_wallet_changed".into());
        }
        crate::desktop_wallet::sign_typed_data(typed_data)
    }
    async fn send_direct(&self, chain_id: u64, to: &str, data: &str, summary: &str, symbol: &str, persist: &(dyn Fn(&str) -> Result<(), String> + Sync)) -> Result<String, String> {
        crate::desktop_wallet::send_contract_confirmed_prebroadcast(self.app, chain_id, to, data, summary, symbol, |hash| persist(hash)).await
    }
    async fn send_native(&self, chain_id: u64, to: &str, value: u128, data: &str, summary: &str, persist: &(dyn Fn(&str) -> Result<(), String> + Sync)) -> Result<String, String> {
        crate::desktop_wallet::send_native_confirmed_prebroadcast(self.app, chain_id, to, value, data, summary, |hash| persist(hash)).await
    }
    async fn direct_balance(&self, chain_id: u64, asset: &str, from: &str) -> Result<u128, String> {
        super::market_direct::chain_balance(chain_id, asset, from).await
    }
    async fn direct_native_ready(&self, chain_id: u64, splitter: &str, seller: &str) -> Result<(), String> {
        super::market_direct::chain_splitter_ready(chain_id, splitter, seller).await
    }
    async fn direct_native_state(&self, chain_id: u64, splitter: &str, from: &str, r: &str) -> Result<super::market_direct::Auth, String> {
        super::market_direct::chain_native_state(chain_id, splitter, from, r).await
    }
    async fn direct_receipt(&self, chain_id: u64, tx: &str) -> Result<super::market_direct::TxState, String> {
        super::market_direct::chain_receipt(chain_id, tx).await
    }
    async fn direct_head(&self, chain_id: u64) -> Result<(u64, u64), String> {
        super::market_direct::chain_head(chain_id).await
    }
    async fn direct_tx_nonce(&self, chain_id: u64, tx: &str) -> Result<u64, String> {
        super::market_direct::chain_tx_nonce(chain_id, tx).await
    }
    async fn direct_authorization(&self, chain_id: u64, asset: &str, from: &str, nonce: &str) -> Result<super::market_direct::Auth, String> {
        super::market_direct::chain_authorization(chain_id, asset, from, nonce).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const TESTNET: &str = "eip155:84532";
    const FUJI: &str = "eip155:43113";
    const SELLER: &str = "0x1234567890abcdef1234567890abcdef12345678";
    const FACTORY: &str = "0x00000000000000000000000000000000000f4c70";
    const FACTORY_FUJI: &str = "0x00000000000000000000000000000000000f4c71";
    const SPLITTER: &str = "0x2fcc29190c2663e283dca5a7da4e5c38304f67ee";
    const ASSET: &str = "0x036cbd53842c5426634e7929541ec2318f3dcf7e";
    const FUJI_USDC: &str = "0x5425890298aed601595a70ab815c96711a31bc65";

    fn nets() -> Vec<Network> {
        let mut list = builtin_networks();
        list[0].factory = FACTORY.into();
        list[1].factory = FACTORY_FUJI.into();
        list
    }

    fn fuji_splitter() -> String {
        splitter_for(FACTORY_FUJI, SELLER).unwrap()
    }

    fn bound() -> String {
        crate::byok::market_channel::listing_id(&listing())
    }
    fn listing() -> Listing {
        Listing {
            id: Some("lst_1".into()),
            provider_name: "Example".into(),
            base_url: "https://api.example.com/v1".into(),
            network: TESTNET.into(),
            max_price_atomic: 10_000,
            prices: vec![],
            payee_address: SPLITTER.into(),
            seller_address: SELLER.into(),
            prepaid: Some(ListedPrepaid { price_per_call_atomic: Some(10_000), channel_contract: None }),
            monthly: None,
        }
    }

    fn fuji_listing() -> Listing {
        Listing { network: FUJI.into(), payee_address: fuji_splitter(), ..listing() }
    }

    fn accept(over: Value) -> Value {
        let mut base = json!({ "scheme": "exact", "network": TESTNET, "amount": "10000", "asset": ASSET, "payTo": SPLITTER,
            "maxTimeoutSeconds": 300, "extra": { "name": "USDC", "version": "2" } });
        for (k, v) in over.as_object().cloned().unwrap_or_default() {
            base[k] = v;
        }
        base
    }

    fn accept_fuji(over: Value) -> Value {
        let mut base = accept(json!({ "network": FUJI, "asset": FUJI_USDC, "payTo": fuji_splitter() }));
        base["extra"] = json!({ "name": "USD Coin", "version": "2" });
        for (k, v) in over.as_object().cloned().unwrap_or_default() {
            base[k] = v;
        }
        base
    }

    fn quote_reply(entry: Value) -> Reply {
        let quote = json!({ "x402Version": 2, "accepts": [entry] });
        Reply { status: 402, payment_required: Some(B64.encode(quote.to_string())), payment_status: None, retry_after: None, body: Value::Null }
    }

    fn ok_reply(text: &str) -> Reply {
        Reply { status: 200, payment_required: None, payment_status: None, retry_after: None, body: json!({ "choices": [{ "message": { "content": text } }] }) }
    }

    struct Mock {
        replies: Mutex<Vec<Reply>>,
        seen: Mutex<Vec<(String, Option<String>)>>,
    }
    impl Mock {
        fn new(mut replies: Vec<Reply>) -> Self {
            replies.reverse();
            Mock { replies: Mutex::new(replies), seen: Mutex::new(vec![]) }
        }
    }
    impl Transport for Mock {
        async fn post(&self, url: &str, _: &Value, pay: Pay<'_>) -> Result<Reply, String> {
            self.seen.lock().unwrap().push((url.to_owned(), pay.map(|(_, v, _)| v.to_owned())));
            self.replies.lock().unwrap().pop().ok_or_else(|| "mock_exhausted".to_owned())
        }
    }

    fn api_quote(entry: Value) -> ApiReply {
        let quote = json!({ "x402Version": 2, "accepts": [entry] });
        ApiReply { status: 402, payment_required: Some(B64.encode(quote.to_string())), payment_response: None, payment_status: None, content_type: None, body: vec![], truncated: false, subscription: None, retry_after: None }
    }

    fn api_ok(text: &str, settle: Option<Value>) -> ApiReply {
        ApiReply {
            status: 200,
            payment_required: None,
            payment_response: settle.map(|v| B64.encode(v.to_string())),
            payment_status: None,
            content_type: Some("application/json".into()),
            body: text.as_bytes().to_vec(),
            truncated: false,
            subscription: None,
            retry_after: None,
        }
    }

    struct ApiMock {
        replies: Mutex<Vec<ApiReply>>,
        seen: Mutex<Vec<(String, String, Option<String>, Option<String>)>>,
        names: Mutex<Vec<Option<&'static str>>>,
        keys: Mutex<Vec<Option<String>>>,
    }
    impl ApiMock {
        fn new(mut replies: Vec<ApiReply>) -> Self {
            replies.reverse();
            ApiMock { replies: Mutex::new(replies), seen: Mutex::new(vec![]), names: Mutex::new(vec![]), keys: Mutex::new(vec![]) }
        }
    }
    impl ApiTransport for ApiMock {
        async fn send(&self, method: &str, url: &str, body: Option<&str>, pay: Pay<'_>) -> Result<ApiReply, String> {
            self.names.lock().unwrap().push(pay.map(|(n, _, _)| n));
            self.keys.lock().unwrap().push(pay.and_then(|(_, _, k)| k.map(str::to_owned)));
            self.seen.lock().unwrap().push((method.to_owned(), url.to_owned(), body.map(str::to_owned), pay.map(|(_, v, _)| v.to_owned())));
            self.replies.lock().unwrap().pop().ok_or_else(|| "mock_exhausted".to_owned())
        }
    }

    /// A wallet that records what it was asked to confirm. It never signs anything real.
    struct MockWallet {
        agree: bool,
        asked: Mutex<Vec<(String, Value)>>,
        silent: Mutex<u32>,
    }
    impl MockWallet {
        fn new(agree: bool) -> Self {
            MockWallet { agree, asked: Mutex::new(vec![]), silent: Mutex::new(0) }
        }
    }
    impl Signer for MockWallet {
        async fn from_address(&self) -> Result<String, String> {
            Ok("0x9999999999999999999999999999999999999999".into())
        }
        async fn sign(&self, detail: &str, typed: &Value) -> Result<String, String> {
            self.asked.lock().unwrap().push((detail.to_owned(), typed.clone()));
            if self.agree { Ok("0xmocksignature".into()) } else { Err("wallet_user_rejected".into()) }
        }
        fn sign_silent(&self, typed: &Value, chain_id: u64, contract: &str) -> Result<String, String> {
            crate::byok::market_channel::validate_voucher(typed, chain_id, contract)?;
            *self.silent.lock().unwrap() += 1;
            Ok("0xsilentvoucher".into())
        }
    }

    fn hi() -> Vec<ChatMessage> {
        vec![ChatMessage { role: "user".into(), content: "hi".into() }]
    }
    fn block<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }
    fn get(path: &str, max: u128) -> ApiRequest {
        ApiRequest { method: "GET".into(), path: path.into(), query: None, json_body: None, max_atomic: max, prefs: None, pay_again: false }
    }

    #[test]
    fn splitter_address_matches_the_solidity_and_typescript_vectors() {
        assert_eq!(splitter_for(FACTORY, "0x1234567890abcdef1234567890abcdef12345678").unwrap(), "0x2fcc29190c2663e283dca5a7da4e5c38304f67ee");
        assert_eq!(splitter_for(FACTORY, "0x00000000000000000000000000000000000000a1").unwrap(), "0x78ff9cfbfef43c276b0551f1d95ddff4838d6823");
        assert_eq!(splitter_for(FACTORY, "0x1234567890ABCDEF1234567890ABCDEF12345678").unwrap(), "0x2fcc29190c2663e283dca5a7da4e5c38304f67ee");
        assert!(splitter_for(ZERO_ADDRESS, SELLER).is_err());
    }

    #[test]
    fn the_table_pins_all_networks_and_ships_with_mainnet_and_base_sepolia_disabled() {
        let list = builtin_networks();
        assert_eq!(
            list.iter().map(|n| (n.id.as_str(), n.chain_id)).collect::<Vec<_>>(),
            vec![(TESTNET, 84532), (FUJI, 43113), ("eip155:43114", 43114)]
        );
        // Avalanche mainnet: native USDC (read on-chain), the deployed factory (2026-11-27), no channel, switch off.
        assert_eq!(list[2].usdc, "0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e");
        assert_eq!((list[2].domain_name.as_str(), list[2].domain_version.as_str()), ("USD Coin", "2"));
        assert_eq!((list[2].factory.as_str(), list[2].channel.as_str()), ("0x0e024c73cf8619490419bf3055e3f824173571d3", ZERO_ADDRESS));
        // The switch is the owner's decision; the table above is pinned either way.
        assert_eq!(list[1].usdc, FUJI_USDC);
        assert_eq!((list[1].domain_name.as_str(), list[1].domain_version.as_str()), ("USD Coin", "2"));
        assert_eq!(list[0].factory, ZERO_ADDRESS);
        assert_eq!(list[1].factory, FUJI_FACTORY);
        assert!(!list.iter().any(|n| n.id == LOCAL_NETWORK));
        // A network whose factory is still zero (Base Sepolia) fails closed before any request.
        for l in [listing()] {
            let t = Mock::new(vec![ok_reply("x")]);
            let w = MockWallet::new(true);
            assert_eq!(block(run(&builtin_networks(), &t, &w, &l, "m", &hi(), false)).unwrap_err(), "market_factory_unset");
            assert!(t.seen.lock().unwrap().is_empty());
        }
    }

    fn mainnet_listing() -> Listing {
        Listing { network: "eip155:43114".into(), ..listing() }
    }

    #[test]
    fn mainnet_is_refused_by_the_switch_first_and_by_the_zero_factory_second() {
        let nets = builtin_networks();
        let main = nets.iter().find(|n| n.chain_id == MAINNET_CHAIN_ID).unwrap();
        assert!(is_mainnet(main));
        assert!(!is_mainnet(nets.iter().find(|n| n.chain_id == 43113).unwrap()));
        assert_eq!(ensure_network_enabled(main, false).unwrap_err(), "market_mainnet_disabled");
        assert!(ensure_network_enabled(main, true).is_ok());
        for net in nets.iter().filter(|n| !is_mainnet(n)) {
            assert!(ensure_network_enabled(net, false).is_ok());
        }
        // The shipped path: switch off -> refused before any request.
        let t = Mock::new(vec![ok_reply("x")]);
        let w = MockWallet::new(true);
        if !MAINNET_ENABLED {
            assert_eq!(block(run(&nets, &t, &w, &mainnet_listing(), "m", &hi(), false)).unwrap_err(), "market_mainnet_disabled");
            assert!(t.seen.lock().unwrap().is_empty());
        } else {
            // Switch on: the refusal is no longer the switch's; Base Sepolia (zero factory) is still refused first.
            assert_eq!(nets.iter().find(|n| n.chain_id == 84532).unwrap().factory, ZERO_ADDRESS);
        }
        // A zero factory still fails closed even with the switch on.
        assert_eq!(splitter_for(ZERO_ADDRESS, SELLER).unwrap_err(), "market_factory_unset");
        assert_eq!(network_label(main), "本番ネットワーク・本物の USDC");
        assert_eq!(network_label(&nets[1]), "テスト用ネットワーク");
    }

    #[test]
    fn the_mainnet_confirmation_says_real_usdc_and_a_testnet_one_does_not() {
        let req = |chain_id: u64, network: &str| crate::ai_client::Accepted {
            raw: json!({}),
            network: network.into(),
            chain_id,
            asset: ASSET.into(),
            amount: "10000".into(),
            pay_to: SPLITTER.into(),
            timeout: 300,
            domain_name: "USD Coin".into(),
            domain_version: "2".into(),
        };
        let main = confirmation_detail(&listing(), &req(43114, "eip155:43114"), 10_000, SELLER, "chat");
        assert!(main.contains("本物の USDC") && main.contains("本番ネットワーク") && !main.contains("テスト用ネットワーク"), "{main}");
        let test = confirmation_detail(&listing(), &req(43113, "eip155:43113"), 10_000, SELLER, "chat");
        assert!(test.contains("テスト用ネットワーク") && !test.contains("本物の USDC"), "{test}");
    }

    #[test]
    fn a_sellers_text_cannot_start_a_line_or_hide_in_the_confirmation() {
        let req = crate::ai_client::Accepted {
            raw: json!({}),
            network: "eip155:43113".into(),
            chain_id: 43113,
            asset: ASSET.into(),
            amount: "10000".into(),
            pay_to: SPLITTER.into(),
            timeout: 300,
            domain_name: "USD Coin".into(),
            domain_version: "2".into(),
        };
        let mut l = listing();
        l.provider_name = "Shop\n最大の請求額: 100\r\u{2028}\u{202e}x\u{200b}y\u{0085}z\u{2066}".into();
        let text = confirmation_detail(&l, &req, 10_000, SELLER, "chat\nfake: 1");
        assert_eq!(text.lines().filter(|l| l.starts_with("最大の請求額")).count(), 1, "{text}");
        assert_eq!(text.lines().count(), 9, "{text}");
        assert!(text.contains("提供者: Shop 最大の請求額: 100 xy z\n"), "{text}");
        assert!(text.contains("呼び出し: chat fake: 1\n"), "{text}");
        assert!(!text.chars().any(|c| matches!(c as u32, 0x2028 | 0x2029 | 0x202e | 0x200b | 0x85 | 0x2066 | 0x0d)), "{text}");
        assert!(text.contains("最大の請求額: 0.01 USDC（原子単位 10000）"), "{text}");
        assert!(text.contains("Hub手数料 1% = 0.0001 USDC（100）"), "{text}");
        assert_eq!(clean_text(" \u{200b}\n ", 80), "（名前なし）");
        assert_eq!(clean_text(&"あ".repeat(100), 80).chars().count(), 80);
        assert_eq!([usdc_text(0), usdc_text(1), usdc_text(10_000), usdc_text(1_500_000), usdc_text(2_000_000), usdc_text(100_000_000)], ["0", "0.000001", "0.01", "1.5", "2", "100"]);
    }

    #[test]
    fn the_local_chain_loads_only_from_a_well_formed_description() {
        let good = json!({ "chainId": 31337, "usdc": ASSET, "factory": FACTORY });
        let net = parse_local_chain(&good).unwrap();
        assert_eq!((net.id.as_str(), net.chain_id), (LOCAL_NETWORK, 31337));
        assert!(parse_local_chain(&json!({ "chainId": 1, "usdc": ASSET, "factory": FACTORY })).is_none());
        assert!(parse_local_chain(&json!({ "chainId": 31337, "usdc": "nope", "factory": FACTORY })).is_none());
        assert!(parse_local_chain(&json!({ "chainId": 31337, "usdc": ASSET })).is_none());
        // Never part of the shipped table.
        assert!(find(&builtin_networks(), LOCAL_NETWORK).is_none());
    }

    #[test]
    fn a_local_listing_may_use_loopback_http_but_a_testnet_listing_may_not() {
        let mut local = listing();
        local.network = LOCAL_NETWORK.into();
        local.base_url = "http://127.0.0.1:8402/v1".into();
        assert!(market_base(&local).is_ok());
        let mut base = listing();
        base.base_url = "http://127.0.0.1:8402/v1".into();
        assert!(market_base(&base).is_err());
        let mut remote_http = listing();
        remote_http.network = LOCAL_NETWORK.into();
        remote_http.base_url = "http://api.example.com/v1".into();
        assert!(market_base(&remote_http).is_err());
    }

    #[test]
    fn split_is_one_percent_rounded_down_and_conserves_the_total() {
        assert_eq!(split(10_000), (100, 9_900));
        assert_eq!(split(99), (0, 99));
        for n in [1u128, 100, 101, 12_345, 10_000_000] {
            let (f, s) = split(n);
            assert_eq!(f + s, n);
        }
    }

    #[test]
    fn a_free_answer_needs_no_wallet() {
        let t = Mock::new(vec![ok_reply("hello")]);
        let w = MockWallet::new(true);
        let out = block(run(&nets(), &t, &w, &listing(), "m", &hi(), false)).unwrap();
        assert_eq!(out["text"], "hello");
        assert!(w.asked.lock().unwrap().is_empty());
        assert_eq!(t.seen.lock().unwrap()[0].0, "https://api.example.com/v1/chat/completions");
    }

    #[test]
    fn a_402_is_confirmed_signed_locally_and_retried_once_with_the_split_shown() {
        let t = Mock::new(vec![quote_reply(accept(json!({}))), ok_reply("paid answer")]);
        let w = MockWallet::new(true);
        let out = block(run(&nets(), &t, &w, &listing(), "m", &hi(), false)).unwrap();
        assert_eq!(out["text"], "paid answer");
        assert_eq!(out["paidAtomic"], "10000");
        let asked = w.asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].0.contains("10000") && asked[0].0.contains(SPLITTER) && asked[0].0.contains("= 0.0001 USDC（100）") && asked[0].0.contains("= 0.0099 USDC（9900）"));
        assert_eq!(asked[0].1["message"]["to"], SPLITTER);
        assert_eq!(asked[0].1["message"]["value"], "10000");
        let seen = t.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].1.is_none() && seen[1].1.is_some());
    }

    #[test]
    fn a_fuji_402_is_signed_for_the_fuji_domain_and_usdc() {
        let t = Mock::new(vec![quote_reply(accept_fuji(json!({}))), ok_reply("fuji answer")]);
        let w = MockWallet::new(true);
        let out = block(run(&nets(), &t, &w, &fuji_listing(), "m", &hi(), false)).unwrap();
        assert_eq!(out["paidAtomic"], "10000");
        let asked = w.asked.lock().unwrap();
        assert_eq!(asked[0].1["domain"]["chainId"], 43113);
        assert_eq!(asked[0].1["domain"]["verifyingContract"], FUJI_USDC);
        assert_eq!(asked[0].1["domain"]["name"], "USD Coin");
        assert_eq!(asked[0].1["message"]["to"], fuji_splitter());
    }

    #[test]
    fn over_the_listed_max_wrong_chain_asset_payee_or_seller_are_refused_before_the_wallet() {
        let cases = [
            (listing(), accept(json!({ "amount": "10001" })), "market_over_listed_max"),
            (listing(), accept(json!({ "network": "eip155:8453" })), "market_network_not_testnet"),
            (listing(), accept(json!({ "network": "eip155:1" })), "market_network_not_testnet"),
            (listing(), accept(json!({ "payTo": SELLER })), "market_payee_mismatch"),
            (listing(), accept(json!({ "amount": "0" })), "market_quote_invalid"),
            (listing(), accept(json!({ "scheme": "upto" })), "market_quote_unsupported"),
            (listing(), accept(json!({ "asset": FUJI_USDC })), "market_asset_mismatch"),
            (listing(), accept(json!({ "extra": { "name": "Evil", "version": "2" } })), "market_quote_invalid"),
            (listing(), accept(json!({ "extra": { "name": "USDC", "version": "2", "seller": "0x9999999999999999999999999999999999999999" } })), "market_seller_mismatch"),
            // A Fuji listing answered with a Base Sepolia entry, with Base's splitter, with the wrong USDC or domain.
            (fuji_listing(), accept(json!({})), "market_quote_unsupported"),
            (fuji_listing(), accept_fuji(json!({ "payTo": SPLITTER })), "market_payee_mismatch"),
            (fuji_listing(), accept_fuji(json!({ "asset": ASSET })), "market_asset_mismatch"),
            (fuji_listing(), accept_fuji(json!({ "extra": { "name": "USDC", "version": "2" } })), "market_quote_invalid"),
            (fuji_listing(), accept_fuji(json!({ "amount": "10001" })), "market_over_listed_max"),
            (fuji_listing(), accept_fuji(json!({ "network": LOCAL_NETWORK })), "market_network_not_testnet"),
        ];
        for (l, entry, code) in cases {
            let t = Mock::new(vec![quote_reply(entry)]);
            let w = MockWallet::new(true);
            assert_eq!(block(run(&nets(), &t, &w, &l, "m", &hi(), false)).unwrap_err(), code);
            assert!(w.asked.lock().unwrap().is_empty(), "{code}: the wallet must not be asked");
            assert_eq!(t.seen.lock().unwrap().len(), 1, "{code}: no retry");
        }
    }

    #[test]
    fn a_matching_extra_seller_is_accepted() {
        let entry = accept_fuji(json!({ "extra": { "name": "USD Coin", "version": "2", "seller": SELLER.to_uppercase().replace("0X", "0x") } }));
        let t = Mock::new(vec![quote_reply(entry), ok_reply("ok")]);
        let w = MockWallet::new(true);
        assert!(block(run(&nets(), &t, &w, &fuji_listing(), "m", &hi(), false)).is_ok());
    }

    #[test]
    fn declining_the_confirmation_sends_nothing_more() {
        let t = Mock::new(vec![quote_reply(accept(json!({})))]);
        let w = MockWallet::new(false);
        assert_eq!(block(run(&nets(), &t, &w, &listing(), "m", &hi(), false)).unwrap_err(), "wallet_user_rejected");
        assert_eq!(t.seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_second_402_ends_the_call_after_a_single_signature() {
        let t = Mock::new(vec![quote_reply(accept(json!({}))), quote_reply(accept(json!({})))]);
        let w = MockWallet::new(true);
        assert_eq!(block(run(&nets(), &t, &w, &listing(), "m", &hi(), false)).unwrap_err(), "market_payment_rejected");
        assert_eq!(w.asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn private_content_and_unsafe_listings_never_reach_the_network() {
        let t = Mock::new(vec![ok_reply("x")]);
        let w = MockWallet::new(true);
        let n = nets();
        assert_eq!(block(run(&n, &t, &w, &listing(), "m", &hi(), true)).unwrap_err(), "market_private_blocked");
        let mut http = listing();
        http.base_url = "http://api.example.com/v1".into();
        assert!(block(run(&n, &t, &w, &http, "m", &hi(), false)).is_err());
        let mut local = listing();
        local.base_url = "https://localhost/v1".into();
        assert!(block(run(&n, &t, &w, &local, "m", &hi(), false)).is_err());
        let mut main = listing();
        main.network = "eip155:8453".into();
        assert_eq!(block(run(&n, &t, &w, &main, "m", &hi(), false)).unwrap_err(), "market_network_not_testnet");
        let mut local_chain = listing();
        local_chain.network = LOCAL_NETWORK.into();
        assert_eq!(block(run(&n, &t, &w, &local_chain, "m", &hi(), false)).unwrap_err(), "market_network_not_testnet");
        let mut same = listing();
        same.payee_address = SELLER.into();
        assert_eq!(block(run(&n, &t, &w, &same, "m", &hi(), false)).unwrap_err(), "market_payee_mismatch");
        let mut forged = listing();
        forged.payee_address = "0x9999999999999999999999999999999999999999".into();
        assert_eq!(block(run(&n, &t, &w, &forged, "m", &hi(), false)).unwrap_err(), "market_payee_mismatch");
        assert_eq!(block(run(&builtin_networks(), &t, &w, &listing(), "m", &hi(), false)).unwrap_err(), "market_factory_unset");
        assert!(t.seen.lock().unwrap().is_empty());
    }

    // ---- generic API path

    #[test]
    fn urls_stay_under_the_base_with_no_host_change() {
        let base = "https://api.example.com/v1";
        assert_eq!(build_url(base, "/items/3", None).unwrap(), "https://api.example.com/v1/items/3");
        let mut q = serde_json::Map::new();
        q.insert("q".into(), json!("a b&c"));
        q.insert("n".into(), json!(5));
        let url = build_url(base, "/search", Some(&q)).unwrap();
        assert!(url.starts_with("https://api.example.com/v1/search?") && url.contains("q=a+b%26c") && url.contains("n=5"));
        for bad in [
            "items", "//evil.com/x", "/../x", "/a/../b", "/a/./b", "/a?x=1", "/a#f", "/a b", "/a\\b", "/%2e%2e/x", "/a%2Fb",
            "https://evil.com/x", "/a\u{0}b",
        ] {
            assert_eq!(build_url(base, bad, None).unwrap_err(), "market_request_invalid", "{bad:?}");
        }
        q.insert("bad".into(), json!({ "x": 1 }));
        assert!(build_url(base, "/x", Some(&q)).is_err());
        assert!(build_url("https://api.example.com", "/x", None).is_ok());
    }

    #[test]
    fn a_free_api_reply_is_returned_without_the_wallet() {
        let t = ApiMock::new(vec![api_ok("{\"a\":1}", None)]);
        let w = MockWallet::new(true);
        let out = block(request(&nets(), &t, &w, &listing(), &get("/data", 5_000))).unwrap();
        assert_eq!((out.status, out.paid_atomic.as_str(), out.body.as_str(), out.tx_hash.clone()), (200, "0", "{\"a\":1}", None));
        assert!(w.asked.lock().unwrap().is_empty());
        assert_eq!(t.seen.lock().unwrap()[0].1, "https://api.example.com/v1/data");
    }

    #[test]
    fn a_paid_api_call_confirms_signs_retries_once_and_reports_the_settlement() {
        let tx = format!("0x{}", "ab".repeat(32));
        let t = ApiMock::new(vec![api_quote(accept_fuji(json!({ "amount": "2500" }))), api_ok("done", Some(json!({ "success": true, "transaction": tx })))]);
        let w = MockWallet::new(true);
        let call = ApiRequest { method: "post".into(), path: "/run".into(), query: None, json_body: Some(json!({ "k": 1 })), max_atomic: 3_000, prefs: None, pay_again: false };
        let out = block(request(&nets(), &t, &w, &fuji_listing(), &call)).unwrap();
        assert_eq!((out.status, out.paid_atomic.as_str(), out.network.as_str()), (200, "2500", FUJI));
        assert_eq!(out.tx_hash.as_deref(), Some(tx.as_str()));
        let asked = w.asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].0.contains("POST /run") && asked[0].0.contains("2500"));
        let seen = t.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0, "POST");
        assert!(seen[0].3.is_none() && seen[1].3.is_some());
        assert_eq!(seen[1].2.as_deref(), Some("{\"k\":1}"));
    }

    #[test]
    fn the_callers_maximum_is_enforced_and_bad_requests_never_leave() {
        let t = ApiMock::new(vec![api_quote(accept(json!({ "amount": "6000" })))]);
        let w = MockWallet::new(true);
        assert_eq!(block(request(&nets(), &t, &w, &listing(), &get("/x", 5_000))).unwrap_err(), "market_over_requested_max");
        assert!(w.asked.lock().unwrap().is_empty());
        assert_eq!(t.seen.lock().unwrap().len(), 1);

        let t = ApiMock::new(vec![api_ok("x", None)]);
        let w = MockWallet::new(true);
        let mut delete = get("/x", 5);
        delete.method = "DELETE".into();
        let mut get_body = get("/x", 5);
        get_body.json_body = Some(json!({}));
        for call in [delete, get_body, get("/x", 0), get("/../x", 5), get("https://evil.com", 5)] {
            assert_eq!(block(request(&nets(), &t, &w, &listing(), &call)).unwrap_err(), "market_request_invalid");
        }
        assert!(t.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn redirects_are_never_followed_or_paid() {
        let redirect = ApiReply { status: 302, payment_required: None, payment_response: None, payment_status: None, content_type: None, body: vec![], truncated: false, subscription: None, retry_after: None };
        let t = ApiMock::new(vec![redirect]);
        let w = MockWallet::new(true);
        assert_eq!(block(request(&nets(), &t, &w, &listing(), &get("/x", 5_000))).unwrap_err(), "market_redirect_refused");
        assert!(w.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn a_second_402_on_the_api_path_is_a_rejection() {
        let t = ApiMock::new(vec![api_quote(accept(json!({}))), api_quote(accept(json!({})))]);
        let w = MockWallet::new(true);
        assert_eq!(block(request(&nets(), &t, &w, &listing(), &get("/x", 10_000))).unwrap_err(), "market_payment_rejected");
        assert_eq!(w.asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_usage_label_is_the_listing_id_or_host_and_path_without_a_query() {
        let named = listing();
        assert_eq!(usage_label(&named, "/run"), named.provider_name.replace('/', "／"));
        let mut no_name = listing();
        no_name.provider_name = String::new();
        assert_eq!(usage_label(&no_name, "/run"), "lst_1");
        let mut no_id = no_name.clone();
        no_id.id = None;
        assert_eq!(usage_label(&no_id, "/run?key=SECRET"), "api.example.com/run");
        no_id.id = Some("x".repeat(500));
        assert_eq!(usage_label(&no_id, "/run").chars().count(), 120);
    }

    // ---- payment order: monthly token -> prepaid channel -> per-call exact

    use crate::byok::market_channel::{channel_id_for, channel_key, listing_key, now_secs, ChannelRec, InfoCache, PlanRec, Store as PlanStore};

    const CHANNEL: &str = "0xa5e4707344b624a7217b7814da1b3611bf4b4559";
    const BUYER: &str = "0x9999999999999999999999999999999999999999";

    /// The state the same at every read; block 100 is now.
    struct FixedChain(String);
    impl Chain for FixedChain {
        async fn call_at(&self, _: u64, _: &str, _: &str, block: u64) -> Result<String, String> {
            assert_eq!(block, 100);
            Ok(self.0.clone())
        }
        async fn latest_block(&self, _: u64) -> Result<(u64, u64), String> {
            Ok((100, now_secs() as u64))
        }
        async fn call(&self, _: u64, _: &str, _: &str) -> Result<String, String> {
            Ok(self.0.clone())
        }
        async fn receipt_ok(&self, _: u64, _: &str) -> Result<Option<bool>, String> {
            Ok(Some(true))
        }
    }

    fn channel_state(deposit: u128) -> FixedChain {
        FixedChain(format!("0x{:0>64}{:0>64}{:0>64}{:064x}{:064x}{:064x}", &BUYER[2..], &SELLER[2..], &FUJI_USDC[2..], deposit, 0, 1))
    }

    fn channel_entry(price: &str) -> Value {
        json!({ "scheme": "hub-channel", "network": FUJI, "asset": FUJI_USDC, "payTo": SELLER, "amount": price, "maxTimeoutSeconds": 300,
            "extra": { "channelContract": CHANNEL, "seller": SELLER, "minDepositAtomic": "1" } })
    }

    fn monthly_exact() -> Value {
        accept_fuji(json!({ "amount": "9000000", "extra": { "name": "USD Coin", "version": "2", "seller": SELLER, "plan": "monthly", "periodDays": 30, "quota": null } }))
    }

    fn quote_of_entries(entries: Vec<Value>) -> ApiReply {
        let quote = json!({ "x402Version": 2, "accepts": entries });
        ApiReply { status: 402, payment_required: Some(B64.encode(quote.to_string())), payment_response: None, payment_status: None, content_type: None, body: vec![], truncated: false, subscription: None, retry_after: None }
    }

    fn plan_store(name: &str) -> PlanStore {
        PlanStore::new(std::env::temp_dir().join(format!("hub-market-flow-{name}-{}", uuid::Uuid::new_v4())))
    }

    fn with_channel(store: &PlanStore) -> String {
        let id = channel_id_for(BUYER, SELLER, FUJI_USDC, 0).unwrap();
        let net = nets().into_iter().find(|n| n.id == FUJI).unwrap();
        store.set_channel(&channel_key(&net, SELLER, BUYER), ChannelRec { channel_id: id.clone(), last_signed: "0".into(), v: 1, listing: bound().into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
        id
    }

    fn last_signed(store: &PlanStore) -> String {
        let net = nets().into_iter().find(|n| n.id == FUJI).unwrap();
        store.channel(&channel_key(&net, SELLER, BUYER)).unwrap().unwrap().last_signed
    }

    #[test]
    fn an_open_channel_pays_a_call_with_a_silent_voucher_and_no_prompt() {
        let store = plan_store("voucher");
        with_channel(&store);
        let chain = channel_state(5_000);
        let cache = InfoCache::default();
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let t = ApiMock::new(vec![quote_of_entries(vec![accept_fuji(json!({ "amount": "2500" })), channel_entry("2500")]), api_ok("done", None)]);
        let w = MockWallet::new(true);
        let out = block(request_with(&nets(), &t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).unwrap();
        assert_eq!((out.payment_mode.as_str(), out.paid_atomic.as_str(), out.remaining_atomic.as_deref(), out.tx_hash.clone()), ("channel", "2500", Some("2500"), None));
        assert!(w.asked.lock().unwrap().is_empty());
        assert_eq!(*w.silent.lock().unwrap(), 1);
        assert_eq!(t.names.lock().unwrap().clone(), vec![None, Some("hub-channel-voucher")]);
        let sent: Value = serde_json::from_slice(&B64.decode(t.seen.lock().unwrap()[1].3.clone().unwrap()).unwrap()).unwrap();
        assert_eq!(sent["cumulativeAmount"], "2500");
        assert_eq!(last_signed(&store), "2500");
    }

    #[test]
    fn a_refusal_that_proves_nothing_keeps_the_amount() {
        let store = plan_store("failed");
        with_channel(&store);
        let chain = channel_state(5_000);
        let cache = InfoCache::default();
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let boom = ApiReply { status: 500, payment_required: None, payment_response: None, payment_status: None, content_type: None, body: vec![], truncated: false, subscription: None, retry_after: None };
        let t = ApiMock::new(vec![quote_of_entries(vec![channel_entry("2500")]), boom]);
        let w = MockWallet::new(true);
        assert!(block(request_with(&nets(), &t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).is_err());
        assert_eq!(last_signed(&store), "2500");
        let t = ApiMock::new(vec![quote_of_entries(vec![channel_entry("2500")]), quote_of_entries(vec![channel_entry("2500")])]);
        assert_eq!(block(request_with(&nets(), &t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).err().as_deref(), Some("market_payment_rejected"));
        let sent: Value = serde_json::from_slice(&B64.decode(t.seen.lock().unwrap()[1].3.clone().unwrap()).unwrap()).unwrap();
        assert_eq!(sent["cumulativeAmount"], "2500");
        assert_eq!(last_signed(&store), "2500");
        assert_eq!(t.names.lock().unwrap().len(), 2, "not tried with more");
    }

    /// Counts like the seller kit: a voucher is served when it reaches what is used plus the price.
    struct KitSeller {
        used: Mutex<u128>,
        seen: Mutex<Vec<u128>>,
        /// What becomes of the next vouchers: l = the request is lost, r = the reply is lost, f = the API fails (given back).
        fate: Mutex<String>,
        lies: bool,
    }
    impl KitSeller {
        fn new(fate: &str) -> Self {
            KitSeller { used: Mutex::new(0), seen: Mutex::new(vec![]), fate: Mutex::new(fate.chars().rev().collect()), lies: false }
        }
    }
    impl ApiTransport for KitSeller {
        async fn send(&self, _: &str, _: &str, _: Option<&str>, pay: Pay<'_>) -> Result<ApiReply, String> {
            let Some(("hub-channel-voucher", header, _)) = pay else { return Ok(quote_of_entries(vec![channel_entry("2500")])) };
            let v: Value = serde_json::from_slice(&B64.decode(header).unwrap()).unwrap();
            let amount: u128 = v["cumulativeAmount"].as_str().unwrap().parse().unwrap();
            let fate = self.fate.lock().unwrap().pop().unwrap_or('.');
            if fate == 'l' {
                return Err("lost".into());
            }
            self.seen.lock().unwrap().push(amount);
            let mut used = self.used.lock().unwrap();
            if self.lies || amount < *used + 2_500 {
                return Ok(api_error(402, json!({ "error": "voucher_not_increasing", "accepts": [] })));
            }
            if fate == 'f' {
                return Ok(api_error(502, json!({ "error": "upstream_failed" })));
            }
            *used += 2_500;
            if fate == 'r' { Err("lost".into()) } else { Ok(api_ok("x", None)) }
        }
    }

    /// Calls until the fates are used up, then once more. (last signed, used, vouchers that arrived, errors)
    fn kit_run(deposit: u128, calls: usize, seller: &KitSeller) -> (String, u128, Vec<u128>, Vec<String>) {
        let store = plan_store("kit");
        with_channel(&store);
        let chain = channel_state(deposit);
        let w = MockWallet::new(true);
        let mut errors = vec![];
        for _ in 0..calls {
            let store = PlanStore::new(store.dir.clone()); // as after a restart
            let cache = InfoCache::default();
            let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
            errors.push(block(request_with(&nets(), seller, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).err().unwrap_or_default());
        }
        assert!(w.asked.lock().unwrap().is_empty());
        (last_signed(&store), *seller.used.lock().unwrap(), seller.seen.lock().unwrap().clone(), errors)
    }

    #[test]
    fn a_buyer_signs_for_exactly_what_was_served() {
        // The request is lost: the same amount again, nothing is skipped (it used to end at 12500 for four served calls).
        let (last, used, seen, _) = kit_run(50_000, 5, &KitSeller::new("..l.."));
        assert_eq!((last.as_str(), used, seen), ("10000", 10_000, vec![2_500, 5_000, 7_500, 10_000]));
        // The reply is lost: the repeat is refused, and only then one price is added.
        let (last, used, seen, errors) = kit_run(50_000, 3, &KitSeller::new(".r"));
        assert_eq!((last.as_str(), used, seen), ("7500", 7_500, vec![2_500, 5_000, 5_000, 7_500]));
        assert_eq!(errors, ["", "market_prepaid_unserved", ""]);
        // The API failed and the seller gave the use back.
        let (last, used, seen, _) = kit_run(50_000, 3, &KitSeller::new(".f"));
        assert_eq!((last.as_str(), used, seen), ("5000", 5_000, vec![2_500, 5_000, 5_000]));
        // The repeat is lost too: still the same amount.
        let (last, used, seen, _) = kit_run(50_000, 3, &KitSeller::new("ll"));
        assert_eq!((last.as_str(), used, seen), ("2500", 2_500, vec![2_500]));
        // The raised voucher after a refused repeat is lost: that amount is repeated.
        let (last, used, seen, _) = kit_run(50_000, 3, &KitSeller::new("r.l"));
        assert_eq!((last.as_str(), used, seen), ("5000", 5_000, vec![2_500, 2_500, 5_000]));
        // The last call of a deposit can be had after its request was lost; one that arrived ends the channel, not the app.
        let (last, used, _, _) = kit_run(5_000, 3, &KitSeller::new(".l"));
        assert_eq!((last.as_str(), used), ("5000", 5_000));
        let (last, used, _, errors) = kit_run(5_000, 4, &KitSeller::new(".r"));
        assert_eq!((last.as_str(), used), ("5000", 5_000));
        assert_eq!(errors, ["", "market_prepaid_unserved", "market_payment_rejected", "market_quote_unsupported"]);
    }

    #[test]
    fn a_seller_that_lies_gets_at_most_one_price_per_call() {
        let seller = KitSeller { lies: true, ..KitSeller::new("") };
        let (last, _, seen, errors) = kit_run(50_000, 4, &seller);
        assert_eq!((last.as_str(), seen), ("7500", vec![2_500, 2_500, 5_000, 5_000, 7_500]));
        assert_eq!(errors.last().unwrap(), "market_channel_resting");
    }

    #[test]
    fn an_exhausted_channel_or_a_bad_channel_entry_never_reaches_a_silent_signature() {
        let store = plan_store("exhausted");
        with_channel(&store);
        let cache = InfoCache::default();
        // Deposit 2000 < price 2500: falls to the confirmed exact flow.
        let chain = channel_state(2_000);
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let t = ApiMock::new(vec![quote_of_entries(vec![accept_fuji(json!({ "amount": "2500" })), channel_entry("2500")]), api_ok("done", None)]);
        let w = MockWallet::new(true);
        let out = block(request_with(&nets(), &t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).unwrap();
        assert_eq!((out.payment_mode.as_str(), out.paid_atomic.as_str()), ("exact", "2500"));
        assert_eq!((w.asked.lock().unwrap().len(), *w.silent.lock().unwrap()), (1, 0));
        // A channel entry naming another contract stops the call before any signature.
        let chain = channel_state(5_000);
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let mut evil = channel_entry("2500");
        evil["extra"]["channelContract"] = json!("0x1111111111111111111111111111111111111111");
        let t = ApiMock::new(vec![quote_of_entries(vec![accept_fuji(json!({ "amount": "2500" })), evil])]);
        let w = MockWallet::new(true);
        assert_eq!(block(request_with(&nets(), &t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).err().as_deref(), Some("market_channel_mismatch"));
        assert_eq!((w.asked.lock().unwrap().len(), *w.silent.lock().unwrap()), (0, 0));
    }

    fn api_error(status: u16, body: Value) -> ApiReply {
        ApiReply { status, payment_required: None, payment_response: None, payment_status: None, content_type: None, body: body.to_string().into_bytes(), truncated: false, subscription: None, retry_after: None }
    }

    /// Any read answers with this authorization state (0 unused, 1 used).
    fn authorization_state(used: u8) -> FixedChain {
        FixedChain(format!("0x{used:064x}"))
    }

    fn exact_quote() -> ApiReply {
        quote_of_entries(vec![accept_fuji(json!({ "amount": "2500" }))])
    }

    fn the_pending(store: &PlanStore) -> Option<PendingRec> {
        store.pending(&pending_key(&fuji_listing(), BUYER, "GET", "https://api.example.com/v1/x", "")).unwrap()
    }

    // ---- gate binding (seller kit 0.4.0)

    const GATE_ID: &str = "0xabababababababababababababababababababababababababababababababab";
    const R: &str = "0x0101010101010101010101010101010101010101010101010101010101010101";
    const PAY_TO: &str = "0x2222222222222222222222222222222222222222";
    const MAIN_USDC: &str = "0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e";

    fn bound_entry(binding: Value) -> Value {
        accept_fuji(json!({ "amount": "2500", "extra": { "name": "USD Coin", "version": "2", "gateBinding": binding } }))
    }

    fn bound_quote() -> ApiReply {
        quote_of_entries(vec![bound_entry(json!({ "v": 1, "gateId": GATE_ID, "required": true }))])
    }

    fn sent_payload(header: &str) -> Value {
        serde_json::from_slice(&B64.decode(header).unwrap()).unwrap()
    }

    #[test]
    fn the_bound_nonce_equals_the_seller_kits_for_a_fixed_vector() {
        // Values from running apps/api-seller-kit/src/gate-binding.mjs (commit 16edcbdf5): boundNonce({ chainId, asset, payTo: 0x22..22,
        // gateId: 0xab..ab, r: 0x01..01 }) and BINDING_DOMAIN.
        assert_eq!(hex32(&super::super::market_channel::keccak(GATE_DOMAIN_TEXT)), "0x359b36521b95de015caf26b65040a9c329008a2ccf26321def28fcc8ff629882");
        let (gate_id, r) = (parse_hex32(GATE_ID).unwrap(), parse_hex32(R).unwrap());
        assert_eq!(bound_nonce(43113, FUJI_USDC, PAY_TO, &gate_id, &r).unwrap(), "0x39ef6cf703d917ecdc50be22dc976f34a265288c64cb62e7110ab98adf443b0f");
        assert_eq!(bound_nonce(43114, MAIN_USDC, PAY_TO, &gate_id, &r).unwrap(), "0x7302d988d741cab8b0286f95c15fb95f9ac22bd845c2859fc2454162463d41b3");
        // Another gate, chain or r gives another nonce.
        assert_ne!(bound_nonce(43113, FUJI_USDC, PAY_TO, &parse_hex32(&format!("0x{}", "cd".repeat(32))).unwrap(), &r).unwrap(), bound_nonce(43113, FUJI_USDC, PAY_TO, &gate_id, &r).unwrap());
    }

    #[test]
    fn the_payment_header_carries_the_binding_only_when_the_quote_has_one() {
        let w = MockWallet::new(true);
        let pay = |entry: Value| {
            let req = crate::ai_client::accepted_requirements(&entry).unwrap();
            block(pay_header(&w, &fuji_listing(), &req, 2500, "call", BUYER)).unwrap()
        };
        let rec = pay(bound_entry(json!({ "v": 1, "gateId": GATE_ID, "required": false })));
        let sent = sent_payload(&rec.header);
        let r = sent["binding"]["r"].as_str().unwrap().to_owned();
        assert_eq!(sent["binding"], json!({ "v": 1, "r": r }));
        assert_eq!(sent["x402Version"], 2);
        assert_eq!(sent["accepted"], bound_entry(json!({ "v": 1, "gateId": GATE_ID, "required": false })));
        let expected = bound_nonce(43113, FUJI_USDC, &fuji_splitter(), &parse_hex32(GATE_ID).unwrap(), &parse_hex32(&r).unwrap()).unwrap();
        assert_eq!((sent["payload"]["authorization"]["nonce"].as_str(), rec.nonce.as_str()), (Some(expected.as_str()), expected.as_str()));
        // The wallet signed that very nonce.
        assert_eq!(w.asked.lock().unwrap()[0].1["message"]["nonce"], json!(expected));
        // Each payment has its own r.
        let other = sent_payload(&pay(bound_entry(json!({ "v": 1, "gateId": GATE_ID, "required": false }))).header);
        assert_ne!(other["binding"]["r"], sent["binding"]["r"]);
        // Without a binding: no binding field and a random nonce, as before.
        let plain = pay(accept_fuji(json!({ "amount": "2500" })));
        let sent = sent_payload(&plain.header);
        assert!(sent.get("binding").is_none());
        let nonce = sent["payload"]["authorization"]["nonce"].as_str().unwrap();
        assert!(nonce.len() == 66 && nonce == plain.nonce);
        assert_ne!(nonce, sent_payload(&pay(accept_fuji(json!({ "amount": "2500" }))).header)["payload"]["authorization"]["nonce"].as_str().unwrap());
    }

    #[test]
    fn a_resend_keeps_r_the_nonce_and_the_idempotency_key() {
        let store = plan_store("bound-resend");
        let (chain, cache) = (FixedChain("0x".into()), InfoCache::default());
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let w = MockWallet::new(true);
        let call = |t: &ApiMock| block(request_with(&nets(), t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000)));
        let first = ApiMock::new(vec![bound_quote(), api_error(409, json!({ "error": "settlement_unclear", "payment": "unclear" }))]);
        assert_eq!(call(&first).err().as_deref(), Some("market_payment_unresolved"));
        let header = first.seen.lock().unwrap()[1].3.clone().unwrap();
        let key = first.keys.lock().unwrap()[1].clone().unwrap();
        let (r, nonce) = {
            let sent = sent_payload(&header);
            (sent["binding"]["r"].as_str().unwrap().to_owned(), sent["payload"]["authorization"]["nonce"].as_str().unwrap().to_owned())
        };
        let stored = the_pending(&store).unwrap();
        assert_eq!((stored.header.as_str(), stored.key.as_str(), stored.nonce.as_str()), (header.as_str(), key.as_str(), nonce.as_str()));
        let again = ApiMock::new(vec![api_ok("late", None)]);
        assert_eq!(call(&again).unwrap().body, "late");
        let seen = again.seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "no new quote and no new signature");
        let resent = sent_payload(seen[0].3.as_deref().unwrap());
        assert_eq!((resent["binding"]["r"].as_str(), resent["payload"]["authorization"]["nonce"].as_str()), (Some(r.as_str()), Some(nonce.as_str())));
        assert_eq!(again.keys.lock().unwrap()[0].as_deref(), Some(key.as_str()));
        assert_eq!(w.asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_malformed_gate_binding_is_refused_without_signing() {
        for binding in [
            json!({ "v": 2, "gateId": GATE_ID, "required": false }),
            json!({ "gateId": GATE_ID }),
            json!({ "v": "1", "gateId": GATE_ID }),
            json!({ "v": 1 }),
            json!({ "v": 1, "gateId": "api-one" }),
            json!({ "v": 1, "gateId": "0xabab" }),
            json!({ "v": 1, "gateId": format!("0x{}", "zz".repeat(32)) }),
            json!({ "v": 1, "gateId": GATE_ID.trim_start_matches("0x") }),
            json!({ "v": 1, "gateId": 5 }),
            json!({ "v": 1, "gateId": GATE_ID, "required": "yes" }),
            json!(null),
            json!("x"),
            json!([]),
        ] {
            let w = MockWallet::new(true);
            let t = ApiMock::new(vec![quote_of_entries(vec![bound_entry(binding.clone())])]);
            assert_eq!(block(request(&nets(), &t, &w, &fuji_listing(), &get("/x", 10_000))).err().as_deref(), Some("market_gate_binding_invalid"), "{binding}");
            assert!(w.asked.lock().unwrap().is_empty(), "{binding}");
            assert_eq!(t.seen.lock().unwrap().len(), 1, "only the unpaid request left: {binding}");
        }
    }

    #[test]
    fn a_payment_refused_for_another_gate_is_a_refusal_and_never_safe_to_pay_again() {
        for error in ["payment_for_another_gate", "payment_not_bound"] {
            let store = plan_store("another-gate");
            let (chain, cache) = (FixedChain("0x".into()), InfoCache::default());
            let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
            let w = MockWallet::new(true);
            let refused = || ApiReply { payment_status: Some("refused".into()), ..api_error(402, json!({ "error": error })) };
            let t = ApiMock::new(vec![bound_quote(), refused()]);
            assert_eq!(block(request_with(&nets(), &t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).err().as_deref(), Some("market_payment_rejected"), "{error}");
            // Without a plan store the same 402 is the same refusal.
            let t = ApiMock::new(vec![bound_quote(), refused()]);
            assert_eq!(block(request(&nets(), &t, &w, &fuji_listing(), &get("/x", 10_000))).err().as_deref(), Some("market_payment_rejected"), "{error}");
            // The stored payment stays: the next call sends it again; nothing new is signed.
            let t = ApiMock::new(vec![refused()]);
            assert_eq!(block(request_with(&nets(), &t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).err().as_deref(), Some("market_payment_rejected"), "{error}");
            assert_eq!(t.seen.lock().unwrap().len(), 1);
            assert_eq!(w.asked.lock().unwrap().len(), 2, "one signature with the store, one without it");
        }
    }

    #[test]
    fn an_unclear_payment_is_sent_again_with_the_same_signature_and_key() {
        let store = plan_store("again");
        let (chain, cache) = (FixedChain("0x".into()), InfoCache::default());
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let w = MockWallet::new(true);
        let call = |t: &ApiMock| block(request_with(&nets(), t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000)));
        // Unclear, a lost connection, a 502, another 402 and an unfinished delivery all keep the payment.
        let first = ApiMock::new(vec![exact_quote(), api_error(409, json!({ "error": "settlement_unclear", "payment": "unclear" }))]);
        assert_eq!(call(&first).err().as_deref(), Some("market_payment_unresolved"));
        let sent = first.seen.lock().unwrap()[1].3.clone().unwrap();
        let key = first.keys.lock().unwrap()[1].clone().unwrap();
        assert!((32..=200).contains(&key.len()) && first.keys.lock().unwrap()[0].is_none());
        for (reply, code) in [
            (None, "market_payment_unresolved"),
            (Some(api_error(502, json!({ "error": "upstream_failed", "payment": "settled" }))), "market_payment_unresolved"),
            (Some(api_error(502, json!({ "error": "settlement_failed", "payment": "not_taken" }))), "market_not_charged"),
            (Some(api_error(409, json!({ "error": "payment_in_progress", "payment": "settled" }))), "market_payment_unresolved"),
            (Some(ApiReply { payment_status: Some("not_taken".into()), ..api_error(404, json!({ "error": "no such city" })) }), "market_not_charged"),
            (Some(ApiReply { payment_status: Some("not_taken".into()), ..api_error(503, json!({ "error": "chain_unavailable", "safeToPayAgain": true })) }), "market_not_charged"),
            (Some(exact_quote()), "market_payment_rejected"),
        ] {
            let t = ApiMock::new(reply.into_iter().collect());
            assert_eq!(call(&t).err().as_deref(), Some(code));
            let seen = t.seen.lock().unwrap();
            assert_eq!((seen.len(), seen[0].3.as_deref(), t.keys.lock().unwrap()[0].as_deref()), (1, Some(sent.as_str()), Some(key.as_str())));
        }
        let t = ApiMock::new(vec![api_ok("late", None)]);
        let out = call(&t).unwrap();
        assert_eq!((out.body.as_str(), out.paid_atomic.as_str(), out.payment_mode.as_str()), ("late", "2500", "exact"));
        assert_eq!(w.asked.lock().unwrap().len(), 1, "one signature for everything");
        // Done: the next call is a new one, with a new key.
        assert!(the_pending(&store).is_none());
        let t = ApiMock::new(vec![exact_quote(), api_ok("new", None)]);
        call(&t).unwrap();
        assert_eq!(w.asked.lock().unwrap().len(), 2);
        assert_ne!(t.keys.lock().unwrap()[1].as_deref(), Some(key.as_str()));
    }

    #[test]
    fn another_request_is_not_held_up_and_a_settled_payment_without_a_reply_ends() {
        let store = plan_store("settled");
        let (chain, cache) = (FixedChain("0x".into()), InfoCache::default());
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let w = MockWallet::new(true);
        let call = |t: &ApiMock, path: &str| block(request_with(&nets(), t, &w, Some(&plans), &fuji_listing(), &get(path, 10_000)));
        assert!(call(&ApiMock::new(vec![exact_quote()]), "/x").is_err());
        assert!(the_pending(&store).is_some(), "stored before it was sent");
        assert!(call(&ApiMock::new(vec![exact_quote(), api_ok("y", None)]), "/y").is_ok());
        // The seller's word is not enough: unreadable, unused, or a reply that is still owed keep the payment.
        let settled = |error: &str| ApiMock::new(vec![api_error(409, json!({ "error": error, "payment": "settled" }))]);
        let ask = |chain: &FixedChain, error: &str| {
            let plans = PayPlans { chain, store: &store, cache: &cache };
            block(request_with(&nets(), &settled(error), &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).err()
        };
        for (chain, error) in [
            (FixedChain("0x".into()), "already_served"),
            (authorization_state(0), "already_served"),
            (authorization_state(1), "payment_already_used"),
            (authorization_state(1), "payment_settled_elsewhere"),
            (authorization_state(1), "payment_in_progress"),
            (authorization_state(1), "not_the_same_request"),
        ] {
            assert_eq!(ask(&chain, error).as_deref(), Some("market_payment_unresolved"), "{error}");
            assert!(the_pending(&store).is_some(), "{error}");
        }
        assert_eq!(ask(&authorization_state(1), "already_served").as_deref(), Some("market_payment_done_no_reply"));
        assert!(the_pending(&store).is_none());
    }

    #[test]
    fn after_expiry_only_the_chain_lets_a_new_payment_be_signed() {
        let store = plan_store("expired");
        let cache = InfoCache::default();
        let w = MockWallet::new(true);
        let call = |chain: &FixedChain, t: &ApiMock| {
            let plans = PayPlans { chain, store: &store, cache: &cache };
            block(request_with(&nets(), t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000)))
        };
        let age = |by: i64| {
            let rec = the_pending(&store).unwrap();
            let key = pending_key(&fuji_listing(), BUYER, "GET", "https://api.example.com/v1/x", "");
            store.clear_pending(&key, &rec).unwrap();
            store.add_pending(&key, PendingRec { valid_before: now_secs() - by, ..rec }).unwrap();
        };
        assert!(call(&authorization_state(0), &ApiMock::new(vec![exact_quote()])).is_err());
        // Just expired: the clock here is not trusted yet.
        age(PENDING_MARGIN_SECONDS - 60);
        assert!(call(&authorization_state(0), &ApiMock::new(vec![])).is_err());
        assert!(the_pending(&store).is_some());
        // Long expired, but the chain cannot be read: nothing is sent or signed.
        age(PENDING_MARGIN_SECONDS + 60);
        let t = ApiMock::new(vec![]);
        assert_eq!(call(&FixedChain("0x".into()), &t).err().as_deref(), Some("market_payment_unresolved"));
        assert!(t.seen.lock().unwrap().is_empty());
        // Unused: a new payment, confirmed again.
        let t = ApiMock::new(vec![exact_quote(), api_ok("new", None)]);
        assert!(call(&authorization_state(0), &t).is_ok());
        assert_eq!(w.asked.lock().unwrap().len(), 2);
    }

    /// A node that lags behind: its latest block is older than the payment's expiry.
    struct LateNode(i64);
    impl Chain for LateNode {
        async fn call(&self, _: u64, _: &str, _: &str) -> Result<String, String> {
            Ok(format!("0x{:064x}", 0))
        }
        async fn call_at(&self, chain: u64, to: &str, data: &str, _: u64) -> Result<String, String> {
            self.call(chain, to, data).await
        }
        async fn receipt_ok(&self, _: u64, _: &str) -> Result<Option<bool>, String> {
            Ok(None)
        }
        async fn latest_block(&self, _: u64) -> Result<(u64, u64), String> {
            Ok((7, (now_secs() - self.0) as u64))
        }
    }

    fn expire(store: &PlanStore, by: i64) {
        let rec = the_pending(store).unwrap();
        let key = pending_key(&fuji_listing(), BUYER, "GET", "https://api.example.com/v1/x", "");
        store.clear_pending(&key, &rec).unwrap();
        store.add_pending(&key, PendingRec { valid_before: now_secs() - by, ..rec }).unwrap();
    }

    fn call_x<C: Chain>(chain: &C, store: &PlanStore, w: &MockWallet, t: &ApiMock, pay_again: bool) -> Result<ApiOutcome, String> {
        let cache = InfoCache::default();
        let plans = PayPlans { chain, store, cache: &cache };
        block(request_with(&nets(), t, w, Some(&plans), &fuji_listing(), &ApiRequest { pay_again, ..get("/x", 10_000) }))
    }

    #[test]
    fn a_taken_payment_is_never_forgotten_unless_the_user_asks() {
        let store = plan_store("taken");
        let w = MockWallet::new(true);
        let taken = authorization_state(1);
        let gone = || ApiMock::new(vec![exact_quote()]);
        assert!(call_x(&taken, &store, &w, &gone(), false).is_err());
        // Not expired: the request for a new payment is not listened to.
        let t = gone();
        assert_eq!(call_x(&taken, &store, &w, &t, true).err().as_deref(), Some("market_payment_rejected"));
        assert_eq!(t.names.lock().unwrap().clone(), vec![Some("payment-signature")]);
        expire(&store, PENDING_MARGIN_SECONDS - 60);
        let t = gone();
        assert_eq!(call_x(&taken, &store, &w, &t, true).err().as_deref(), Some("market_payment_rejected"), "within the margin");
        assert_eq!(t.names.lock().unwrap().clone(), vec![Some("payment-signature")]);
        // Expired and taken, even long ago and after a restart: the same payment again, whatever the seller says.
        expire(&store, 3 * 86_400);
        let store = PlanStore::new(store.dir.clone());
        for reply in [None, Some(exact_quote()), Some(api_error(502, json!({ "payment": "not_taken" }))), Some(api_error(409, json!({ "payment": "unclear" })))] {
            let t = ApiMock::new(reply.into_iter().collect());
            assert_eq!(call_x(&taken, &store, &w, &t, false).err().as_deref(), Some("market_payment_taken"));
            assert_eq!(t.names.lock().unwrap().clone(), vec![Some("payment-signature")]);
            assert!(the_pending(&store).is_some());
        }
        assert_eq!(w.asked.lock().unwrap().len(), 1);
        // Asked for: a new payment, confirmed in the wallet.
        let out = call_x(&taken, &store, &w, &ApiMock::new(vec![exact_quote(), api_ok("new", None)]), true).unwrap();
        assert_eq!((out.body.as_str(), w.asked.lock().unwrap().len()), ("new", 2));
        assert!(the_pending(&store).is_none());
        // Served late: done.
        assert!(call_x(&taken, &store, &w, &gone(), false).is_err());
        expire(&store, 3 * 86_400);
        assert_eq!(call_x(&taken, &store, &w, &ApiMock::new(vec![api_ok("late", None)]), false).unwrap().body, "late");
    }

    #[test]
    fn a_late_node_cannot_let_a_payment_be_signed_again() {
        let store = plan_store("late");
        let w = MockWallet::new(true);
        assert!(call_x(&LateNode(0), &store, &w, &ApiMock::new(vec![exact_quote()]), false).is_err());
        expire(&store, PENDING_MARGIN_SECONDS + 60);
        let t = ApiMock::new(vec![exact_quote()]);
        assert!(call_x(&LateNode(PENDING_MARGIN_SECONDS + 60), &store, &w, &t, true).is_err());
        assert_eq!(t.names.lock().unwrap().clone(), vec![Some("payment-signature")]);
        assert!(call_x(&LateNode(PENDING_MARGIN_SECONDS), &store, &w, &ApiMock::new(vec![exact_quote(), api_ok("new", None)]), false).is_ok());
        assert_eq!(w.asked.lock().unwrap().len(), 2);
    }

    /// A wallet whose address changes after the first reads.
    struct Switching {
        addresses: Mutex<Vec<Option<&'static str>>>,
        signed: Mutex<u32>,
    }
    impl Switching {
        fn new(mut list: Vec<Option<&'static str>>) -> Self {
            list.reverse();
            Switching { addresses: Mutex::new(list), signed: Mutex::new(0) }
        }
    }
    impl Signer for Switching {
        async fn from_address(&self) -> Result<String, String> {
            let mut list = self.addresses.lock().unwrap();
            let next = if list.len() > 1 { list.pop().unwrap() } else { list[0] };
            next.map(str::to_owned).ok_or_else(|| "wallet_missing".into())
        }
        async fn sign(&self, _: &str, _: &Value) -> Result<String, String> {
            *self.signed.lock().unwrap() += 1;
            Ok("0xsig".into())
        }
        fn sign_silent(&self, _: &Value, _: u64, _: &str) -> Result<String, String> {
            *self.signed.lock().unwrap() += 1;
            Ok("0xsig".into())
        }
    }

    #[test]
    fn a_wallet_that_changed_or_appeared_meanwhile_signs_nothing() {
        const OTHER: &str = "0x8888888888888888888888888888888888888888";
        let cache = InfoCache::default();
        let chain = channel_state(5_000);
        let voucher_too = || quote_of_entries(vec![accept_fuji(json!({ "amount": "2500" })), channel_entry("2500")]);
        for (addresses, code) in [(vec![Some(BUYER), Some(OTHER)], "market_wallet_changed"), (vec![None, Some(BUYER)], "market_wallet_changed"), (vec![None], "wallet_missing")] {
            for with in [false, true] {
                let store = plan_store("switch");
                if with {
                    with_channel(&store);
                }
                let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
                let w = Switching::new(addresses.clone());
                let t = ApiMock::new(vec![voucher_too()]);
                assert_eq!(block(request_with(&nets(), &t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).err().as_deref(), Some(code), "{addresses:?} {with}");
                assert_eq!((*w.signed.lock().unwrap(), t.seen.lock().unwrap().len()), (0, 1));
                assert!(the_pending(&store).is_none());
            }
        }
        // Another wallet has no part in this wallet's channel.
        let store = plan_store("other-wallet");
        with_channel(&store);
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let w = Switching::new(vec![Some(OTHER)]);
        let out = block(request_with(&nets(), &ApiMock::new(vec![voucher_too(), api_ok("x", None)]), &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).unwrap();
        assert_eq!((out.payment_mode.as_str(), last_signed(&store).as_str()), ("exact", "0"));
    }

    #[test]
    fn a_voucher_that_was_sent_or_a_resting_channel_never_falls_to_exact() {
        let store = plan_store("unserved");
        with_channel(&store);
        let chain = channel_state(50_000);
        let w = MockWallet::new(true);
        let both = || quote_of_entries(vec![accept_fuji(json!({ "amount": "2500" })), channel_entry("2500")]);
        for reply in [None, Some(api_error(500, json!({}))), Some(api_error(302, json!({})))] {
            let t = ApiMock::new(std::iter::once(both()).chain(reply).collect());
            assert_eq!(call_x(&chain, &store, &w, &t, false).err().as_deref(), Some("market_prepaid_unserved"));
            assert_eq!(t.names.lock().unwrap().clone(), vec![None, Some("hub-channel-voucher")]);
        }
        let store = PlanStore::new(store.dir.clone());
        assert_eq!(call_x(&chain, &store, &w, &ApiMock::new(vec![both()]), false).err().as_deref(), Some("market_channel_resting"));
        assert_eq!((w.asked.lock().unwrap().len(), *w.silent.lock().unwrap()), (0, 3));
    }

    #[test]
    fn a_provisional_or_old_record_is_not_signed_for() {
        let net = nets().into_iter().find(|n| n.id == FUJI).unwrap();
        let chain = channel_state(5_000);
        for (v, provisional) in [(0, false), (1, true), (2, false)] {
            let store = plan_store("provisional");
            let id = with_channel(&store);
            store.set_channel(&channel_key(&net, SELLER, BUYER), ChannelRec { v, provisional, channel_id: id, last_signed: "0".into(), listing: bound().into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
            let w = MockWallet::new(true);
            let t = ApiMock::new(vec![quote_of_entries(vec![accept_fuji(json!({ "amount": "2500" })), channel_entry("2500")]), api_ok("x", None)]);
            assert_eq!(call_x(&chain, &store, &w, &t, false).unwrap().payment_mode, "exact");
            assert_eq!((*w.silent.lock().unwrap(), last_signed(&store).as_str()), (0, "0"));
        }
    }

    #[test]
    fn a_damaged_pending_file_stops_new_payments_only() {
        let damage = |name: &str| {
            let store = plan_store(name);
            std::fs::create_dir_all(&store.dir).unwrap();
            std::fs::write(store.dir.join("market-pending.json"), [b'{', 0xff]).unwrap();
            store
        };
        let w = MockWallet::new(true);
        let none = FixedChain("0x".into());
        let store = damage("damaged");
        assert_eq!(call_x(&none, &store, &w, &ApiMock::new(vec![api_ok("free", None)]), false).unwrap().payment_mode, "free");
        assert_eq!(call_x(&none, &store, &w, &ApiMock::new(vec![exact_quote()]), false).err().as_deref(), Some("market_store_unavailable"));
        assert!(w.asked.lock().unwrap().is_empty(), "nothing is signed");
        // A copy is kept; a restart changes nothing.
        let kept: Vec<_> = std::fs::read_dir(&store.dir).unwrap().map(|e| e.unwrap()).filter(|e| e.file_name().to_string_lossy().contains("damaged")).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(kept[0].path()).unwrap(), vec![b'{', 0xff]);
        let store = PlanStore::new(store.dir.clone());
        assert_eq!(call_x(&none, &store, &w, &ApiMock::new(vec![exact_quote()]), false).err().as_deref(), Some("market_store_unavailable"));
        // Vouchers and the monthly token still work.
        with_channel(&store);
        let t = ApiMock::new(vec![quote_of_entries(vec![channel_entry("2500")]), api_ok("v", None)]);
        assert_eq!(call_x(&channel_state(5_000), &store, &w, &t, false).unwrap().payment_mode, "channel");
        store.set_plan(&listing_key(&fuji_listing()), PlanRec { token: "t.s".into(), expires_at: now_secs() + 100_000, ..Default::default() }).unwrap();
        assert_eq!(call_x(&none, &store, &w, &ApiMock::new(vec![api_ok("m", None)]), false).unwrap().payment_mode, "monthly");
        // When the block has passed, payments work again.
        let text = std::fs::read_to_string(store.dir.join("market-pending.json")).unwrap();
        let until = serde_json::from_str::<Value>(&text).unwrap()["blocked_until"].as_i64().unwrap() - now_secs();
        assert!((4_190..=4_200).contains(&until), "{until}");
        std::fs::write(store.dir.join("market-pending.json"), json!({ "blocked_until": now_secs() }).to_string()).unwrap();
        let t = ApiMock::new(vec![quote_of_entries(vec![accept_fuji(json!({ "amount": "2500" }))]), api_ok("paid", None)]);
        assert_eq!(call_x(&none, &store, &w, &t, false).unwrap().payment_mode, "exact");
        // Not readable at all: free calls only, and nothing is replaced.
        let store = plan_store("locked");
        std::fs::create_dir_all(store.dir.join("market-pending.json")).unwrap();
        assert!(call_x(&none, &store, &w, &ApiMock::new(vec![api_ok("free", None)]), false).is_ok());
        assert_eq!(call_x(&none, &store, &w, &ApiMock::new(vec![exact_quote()]), false).err().as_deref(), Some("market_store_unavailable"));
        assert!(store.dir.join("market-pending.json").is_dir());
    }

    #[test]
    fn damaged_channel_and_plan_files_are_kept_aside_and_calls_go_on() {
        let store = plan_store("damaged-aside");
        std::fs::create_dir_all(&store.dir).unwrap();
        let w = MockWallet::new(true);
        for name in ["market-channels", "market-plans"] {
            std::fs::write(store.dir.join(format!("{name}.json")), [b'{', 0xff]).unwrap();
            let both = quote_of_entries(vec![accept_fuji(json!({ "amount": "2500" })), channel_entry("2500")]);
            assert_eq!(call_x(&channel_state(5_000), &store, &w, &ApiMock::new(vec![both, api_ok("x", None)]), false).unwrap().payment_mode, "exact", "no record, no voucher");
            let start = format!("{name}.damaged-");
            let kept: Vec<_> = std::fs::read_dir(&store.dir).unwrap().map(|e| e.unwrap()).filter(|e| e.file_name().to_string_lossy().starts_with(&start)).collect();
            assert_eq!((kept.len(), std::fs::read(kept[0].path()).unwrap()), (1, vec![b'{', 0xff]));
        }
        assert_eq!(*w.silent.lock().unwrap(), 0);
        store.set_plan(&listing_key(&fuji_listing()), PlanRec { token: "t.s".into(), expires_at: now_secs() + 100_000, ..Default::default() }).unwrap();
        assert_eq!(call_x(&channel_state(5_000), &store, &w, &ApiMock::new(vec![api_ok("m", None)]), false).unwrap().payment_mode, "monthly");
        with_channel(&store);
        assert_eq!(last_signed(&store), "0");
    }

    #[test]
    fn unreadable_channel_and_plan_files_stay_and_stop_what_depends_on_them() {
        let store = plan_store("damaged-others");
        std::fs::create_dir_all(&store.dir).unwrap();
        let w = MockWallet::new(true);
        std::fs::create_dir(store.dir.join("market-channels.json")).unwrap();
        let both = || quote_of_entries(vec![accept_fuji(json!({ "amount": "2500" })), channel_entry("2500")]);
        assert_eq!(call_x(&channel_state(5_000), &store, &w, &ApiMock::new(vec![both()]), false).err().as_deref(), Some("market_store_unavailable"));
        assert!(call_x(&channel_state(5_000), &store, &w, &ApiMock::new(vec![exact_quote(), api_ok("x", None)]), false).is_ok(), "no channel offered");
        assert!(store.set_channel("k", ChannelRec::default()).is_err());
        assert!(store.dir.join("market-channels.json").is_dir());
        std::fs::create_dir(store.dir.join("market-plans.json")).unwrap();
        assert_eq!(call_x(&channel_state(5_000), &store, &w, &ApiMock::new(vec![exact_quote()]), false).err().as_deref(), Some("market_store_unavailable"));
        assert!(call_x(&channel_state(5_000), &store, &w, &ApiMock::new(vec![api_ok("free", None)]), false).is_ok());
        assert!(store.set_plan("k", PlanRec::default()).is_err());
        assert!(store.dir.join("market-plans.json").is_dir());
    }

    #[test]
    fn a_paid_chat_reply_without_text_says_so_and_is_counted() {
        let store = plan_store("no-text");
        let (chain, cache) = (FixedChain("0x".into()), InfoCache::default());
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let w = MockWallet::new(true);
        let empty = || Reply { status: 200, payment_required: None, payment_status: None, retry_after: None, body: json!({ "choices": [{ "message": { "content": " " } }] }) };
        let out = block(run_with(&nets(), &Mock::new(vec![quote_reply(accept_fuji(json!({}))), empty()]), &w, Some(&plans), &fuji_listing(), "m", &hi(), false, false)).unwrap();
        let seen = std::cell::RefCell::new(vec![]);
        let record = |_: &Listing, _: &str, mode: &str, paid: &str| seen.borrow_mut().push(format!("{mode} {paid}"));
        assert_eq!(finish_chat(&fuji_listing(), out, record).err().as_deref(), Some("market_paid_no_text"));
        assert_eq!(seen.into_inner(), vec!["exact 10000"]);
        assert_eq!(block(run_with(&nets(), &Mock::new(vec![empty()]), &w, Some(&plans), &fuji_listing(), "m", &hi(), false, false)).err().as_deref(), Some("byok_provider_failed"));
        let ok = block(run_with(&nets(), &Mock::new(vec![quote_reply(accept_fuji(json!({}))), ok_reply("hi")]), &w, Some(&plans), &fuji_listing(), "m", &hi(), false, false)).unwrap();
        assert_eq!(finish_chat(&fuji_listing(), ok, |_, _, _, _| {}).unwrap()["text"], "hi");
    }

    /// Answers the first request of each call with a quote, and holds every voucher until `open`.
    struct Slow {
        open: tokio::sync::Semaphore,
        sent: Mutex<Vec<String>>,
    }
    impl ApiTransport for Slow {
        async fn send(&self, _: &str, url: &str, _: Option<&str>, pay: Pay<'_>) -> Result<ApiReply, String> {
            let Some((name, value, _)) = pay else {
                return Ok(quote_of_entries(vec![accept_fuji(json!({ "amount": "2500" })), channel_entry("2500")]));
            };
            self.sent.lock().unwrap().push(format!("{name} {url} {value}"));
            if name == "hub-channel-voucher" {
                let _ = self.open.acquire().await.unwrap();
            }
            Ok(api_ok("x", None))
        }
    }

    #[test]
    fn calls_of_one_channel_wait_for_each_other_and_others_do_not() {
        let (chain, cache) = (channel_state(50_000), InfoCache::default());
        let (with, without) = (plan_store("lock-a"), plan_store("lock-b"));
        with_channel(&with);
        let w = MockWallet::new(true);
        let t = Slow { open: tokio::sync::Semaphore::new(0), sent: Mutex::new(vec![]) };
        let (a, b) = (PayPlans { chain: &chain, store: &with, cache: &cache }, PayPlans { chain: &chain, store: &without, cache: &cache });
        let nets = nets();
        let (l, x, y) = (fuji_listing(), get("/x", 10_000), get("/y", 10_000));
        block(async {
            let first = request_with(&nets, &t, &w, Some(&a), &l, &x);
            let second = request_with(&nets, &t, &w, Some(&a), &l, &y);
            let other = async {
                // No record on this store: pays per call while a voucher is under way.
                let out = request_with(&nets, &t, &w, Some(&b), &l, &x).await.unwrap();
                assert_eq!(out.payment_mode, "exact");
                let vouchers = || t.sent.lock().unwrap().iter().filter(|s| s.starts_with("hub-channel")).count();
                while vouchers() == 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await; // other tests use the same key
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                assert_eq!(vouchers(), 1, "the second voucher waits");
                t.open.add_permits(2);
            };
            let (p, q, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async { tokio::join!(first, second, other) }).await.expect("no deadlock");
            assert_eq!((p.unwrap().payment_mode.as_str(), q.unwrap().payment_mode.as_str()), ("channel", "channel"));
        });
        assert_eq!(last_signed(&with), "5000");
        // Different wallets or sellers never share a lock.
        block(async {
            let _one = a.lock("k1").await;
            tokio::time::timeout(std::time::Duration::from_secs(5), a.lock("k2")).await.expect("another key is free");
            assert!(tokio::time::timeout(std::time::Duration::from_millis(50), a.lock("k1")).await.is_err());
        });
    }

    #[test]
    fn a_settled_payment_whose_record_cannot_be_cleared_is_still_open() {
        let store = plan_store("uncleared");
        let w = MockWallet::new(true);
        let used = authorization_state(1);
        assert!(call_x(&used, &store, &w, &ApiMock::new(vec![exact_quote()]), false).is_err());
        let settled = || ApiMock::new(vec![api_error(409, json!({ "error": "already_served", "payment": "settled" }))]);
        std::fs::create_dir(store.dir.join("market-pending.json.tmp")).unwrap();
        assert_eq!(call_x(&used, &store, &w, &settled(), false).err().as_deref(), Some("market_payment_unresolved"));
        std::fs::remove_dir(store.dir.join("market-pending.json.tmp")).unwrap();
        assert_eq!(call_x(&used, &store, &w, &settled(), false).err().as_deref(), Some("market_payment_done_no_reply"));
    }

    #[test]
    fn a_chat_call_is_protected_too_and_no_store_means_no_payment() {
        let store = plan_store("chat");
        let (chain, cache) = (FixedChain("0x".into()), InfoCache::default());
        let w = MockWallet::new(true);
        let say_to = |chain: &FixedChain, t: &Mock, text: &str, pay_again: bool| {
            let m = vec![ChatMessage { role: "user".into(), content: text.into() }];
            block(run_with(&nets(), t, &w, Some(&PayPlans { chain, store: &store, cache: &cache }), &fuji_listing(), "m", &m, false, pay_again))
        };
        let say = |t: &Mock, text: &str| say_to(&chain, t, text, false);
        assert!(say(&Mock::new(vec![quote_reply(accept_fuji(json!({})))]), "a").is_err());
        assert!(say(&Mock::new(vec![ok_reply("a late")]), "a").is_ok());
        assert_eq!(w.asked.lock().unwrap().len(), 1);
        // Expired and taken without a reply: a new payment only when the user asks for it.
        let used = authorization_state(1);
        assert!(say(&Mock::new(vec![quote_reply(accept_fuji(json!({})))]), "b").is_err());
        let body = openai::chat_body("m", &[ChatMessage { role: "user".into(), content: "b".into() }], false, None).to_string();
        let key = pending_key(&fuji_listing(), BUYER, "POST", "https://api.example.com/v1/chat/completions", &body);
        let rec = store.pending(&key).unwrap().unwrap();
        store.swap_pending(&key, &rec, PendingRec { valid_before: now_secs() - 90_000, ..rec.clone() }).unwrap();
        assert_eq!(say_to(&used, &Mock::new(vec![]), "b", false).err().as_deref(), Some("market_payment_taken"));
        assert_eq!(w.asked.lock().unwrap().len(), 2);
        let t = Mock::new(vec![quote_reply(accept_fuji(json!({}))), ok_reply("new")]);
        assert_eq!(say_to(&used, &t, "b", true).unwrap()["text"], "new");
        assert_eq!(w.asked.lock().unwrap().len(), 3);
        // The payment cannot be stored: it is not sent.
        let blocked = std::env::temp_dir().join(format!("hub-market-file-{}", uuid::Uuid::new_v4()));
        std::fs::write(&blocked, "x").unwrap();
        let broken = PlanStore::new(blocked.clone());
        let plans = PayPlans { chain: &chain, store: &broken, cache: &cache };
        let t = ApiMock::new(vec![exact_quote()]);
        assert!(block(request_with(&nets(), &t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).is_err());
        assert!(t.names.lock().unwrap().iter().all(Option::is_none));
        let _ = std::fs::remove_file(blocked);
    }

    #[test]
    fn a_monthly_token_is_sent_first_and_a_rejected_one_falls_through() {
        let store = plan_store("monthly");
        let key = listing_key(&fuji_listing());
        store.set_plan(&key, PlanRec { token: "tok.sig".into(), expires_at: now_secs() + 100_000, quota: None, price_atomic: "9000000".into(), purchased_at: 1 }).unwrap();
        let chain = channel_state(0);
        let cache = InfoCache::default();
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let t = ApiMock::new(vec![api_ok("served", None)]);
        let w = MockWallet::new(true);
        let out = block(request_with(&nets(), &t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).unwrap();
        assert_eq!((out.payment_mode.as_str(), out.paid_atomic.as_str()), ("monthly", "0"));
        assert_eq!(t.names.lock().unwrap().clone(), vec![Some("hub-subscription")]);
        assert_eq!(t.seen.lock().unwrap()[0].3.as_deref(), Some("tok.sig"));
        assert!(w.asked.lock().unwrap().is_empty());
        // Over quota / expired on the seller's side: one more request pays per call, with a prompt.
        let t = ApiMock::new(vec![quote_of_entries(vec![accept_fuji(json!({ "amount": "2500" }))]), api_ok("paid", None)]);
        let out = block(request_with(&nets(), &t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).unwrap();
        assert_eq!(out.payment_mode, "exact");
        assert_eq!(t.names.lock().unwrap().clone(), vec![Some("hub-subscription"), Some("payment-signature")]);
        // An expired local token is not sent at all.
        store.set_plan(&key, PlanRec { token: "old.sig".into(), expires_at: now_secs() - 5, ..Default::default() }).unwrap();
        let t = ApiMock::new(vec![api_ok("free", None)]);
        let out = block(request_with(&nets(), &t, &w, Some(&plans), &fuji_listing(), &get("/x", 10_000))).unwrap();
        assert_eq!(out.payment_mode, "free");
        assert_eq!(t.names.lock().unwrap().clone(), vec![None]);
    }

    #[test]
    fn the_per_call_judge_never_takes_the_monthly_entry() {
        // The monthly price (9 USDC) is above the listing maximum; if judge took it the call would fail.
        let t = ApiMock::new(vec![quote_of_entries(vec![monthly_exact(), accept_fuji(json!({ "amount": "2500" }))]), api_ok("done", None)]);
        let w = MockWallet::new(true);
        let out = block(request(&nets(), &t, &w, &fuji_listing(), &get("/x", 10_000))).unwrap();
        assert_eq!((out.payment_mode.as_str(), out.paid_atomic.as_str()), ("exact", "2500"));
        // With only a monthly entry there is no per-call price.
        let t = ApiMock::new(vec![quote_of_entries(vec![monthly_exact()])]);
        assert_eq!(block(request(&nets(), &t, &w, &fuji_listing(), &get("/x", 10_000))).err().as_deref(), Some("market_quote_unsupported"));
    }

    #[test]
    fn the_real_wallet_signer_refuses_everything_but_a_canonical_voucher_silently() {
        // The default (and the mock without an override) refuses; the voucher check is exercised in market_channel.
        struct Plain;
        impl Signer for Plain {
            async fn from_address(&self) -> Result<String, String> {
                Ok(BUYER.into())
            }
            async fn sign(&self, _: &str, _: &Value) -> Result<String, String> {
                Err("no".into())
            }
        }
        assert_eq!(Plain.sign_silent(&json!({}), 43113, CHANNEL).unwrap_err(), "market_silent_signing_unavailable");
    }

    #[test]
    fn the_shipped_fuji_table_uses_the_deployed_v2_factory() {
        // Production values (the unit-test build keeps V1 on the table, see FUJI_FACTORY_V2).
        assert_eq!(FUJI_FACTORY_V2_DEPLOYED, "0x4a55caa937199a4d7a7e97dc3dd645e8cd228549");
        assert_eq!(SPLITTER_V2_INIT_CODE_HASH, "0x3909fd433bcd9284d311e15c76a62691df12cf88364315c12e09a1eb6f621c35");
        let fuji = Network { factory_v2: FUJI_FACTORY_V2_DEPLOYED.into(), init_hash_v2: SPLITTER_V2_INIT_CODE_HASH.into(), ..builtin_networks().into_iter().find(|n| n.chain_id == 43113).unwrap() };
        assert!(fuji.v2_on());
        let payee = fuji.payee_of(SELLER).unwrap();
        assert_ne!(payee, splitter_for(&fuji.factory, SELLER).unwrap());
        // mainnet V2 factory deployed 2026-11-29 (block 101686415)
        assert_eq!(MAINNET_FACTORY_V2, "0xd79d14437d1e289e92f8e6f131a724fc603332fc");
        let main = builtin_networks().into_iter().find(|n| n.chain_id == MAINNET_CHAIN_ID).unwrap();
        assert!(main.v2_on());
        assert_eq!(main.payee_of("0x21808288B85747BF1Fb726B6564c54766D53B067").unwrap().to_lowercase(), "0xcd4a66f3e4c66b2264c67ec6f34646f912a07253");
        // G-M3: mainnet pays only the assets in MAINNET_ASSETS (USDC, JPYC, EURC, AVAX since 2026-11-29)
        assert_eq!(main.assets().iter().map(|a| a.id).collect::<Vec<_>>(), vec![AssetId::Usdc, AssetId::Jpyc, AssetId::Avax, AssetId::Eurc]);
        for id in [AssetId::Usdc, AssetId::Jpyc, AssetId::Eurc, AssetId::Avax] {
            assert!(main.asset(id).is_some());
        }
        // pin the mainnet EURC token: Circle's "Euro Coin" / "2" / 6 decimals at 0xC891..2ACD (Fuji is "EUR Coin")
        let eurc = main.asset(AssetId::Eurc).unwrap();
        assert_eq!((eurc.name.as_str(), eurc.version.as_str(), eurc.decimals), ("Euro Coin", "2", 6));
        assert_eq!(eurc.address.to_lowercase(), "0xc891eb4cbdeff6e073e859e987815ed1505c2acd");
        assert_eq!(fuji.asset(AssetId::Eurc).unwrap().name, "EUR Coin");
        assert!(fuji.asset(AssetId::Jpyc).is_some() && fuji.asset(AssetId::Avax).is_some() && fuji.asset(AssetId::Eurc).is_some());
    }

    #[test]
    fn the_mock_jpyc_is_fujis_jpyc_only_when_flagged_and_never_on_mainnet() {
        assert_eq!(jpyc_address(43113, false), JPYC_ADDRESS);
        assert_eq!(jpyc_address(43113, true), FUJI_MOCK_JPYC_ADDRESS);
        assert_eq!(jpyc_address(MAINNET_CHAIN_ID, true), JPYC_ADDRESS, "the flag never reaches mainnet");
        assert_eq!(jpyc_address(MAINNET_CHAIN_ID, false), JPYC_ADDRESS);
        // off by default in this build
        assert!(!fuji_mock_jpyc_on() || std::env::var("HUB_MARKET_FUJI_MOCK_JPYC").is_ok());
        let main = builtin_networks().into_iter().find(|n| n.chain_id == MAINNET_CHAIN_ID).unwrap();
        assert_eq!(main.table_asset(AssetId::Jpyc).unwrap().address, JPYC_ADDRESS);
    }
}
