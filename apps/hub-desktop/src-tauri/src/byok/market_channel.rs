//! Prepaid balance for the API market: ApiPaymentChannelV2 (docs/api-market-fuji/PREPAID-MONTHLY.md). Testnets only while
//! mainnet stays closed (market.rs MAINNET_ENABLED = false; the 43114 channel address is zero, so prepaid is disabled there).
//!
//! The buyer deposits once (USDC approve + `open`, or `topUp`, one wallet confirmation). Every later call carries an
//! off-chain EIP-712 `Voucher(channelId, cumulativeAmount)` that this device signs silently, but only when
//! * the typed data is byte-for-byte the canonical voucher for the configured channel contract and chain,
//! * the channel (read on chain) is Open, has no close request, and its buyer is this wallet and its seller the
//!   listed seller and its token the network's USDC,
//! * `cumulative <= on-chain deposit` and `cumulative >= last signed` (stored locally BEFORE a voucher is sent; it never
//!   goes back). The same amount is sent again only while nothing was served for it: the seller serves it when the first
//!   one never arrived, and refuses it (nothing is served or counted) when it did. Only that refusal adds one price.
//! A channel this device did not open itself (its own `open` transaction logged the contract's `Opened` event) is never
//! signed for: what was already signed is not known here.
//! Anything else keeps the normal confirmation. No key ever leaves the device; the local files hold no secrets
//! except the monthly bearer token kept in `market_plan`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha3::{Digest, Keccak256};

use super::market::{address_ok, Listing, Network, Signer};

pub const MAX_PREPAID_CALL_ATOMIC: u128 = 10_000_000;
pub const MAX_MONTHLY_ATOMIC: u128 = 100_000_000;
const INFO_TTL: Duration = Duration::from_secs(30);
const MAX_SCAN: usize = 16;
const MAX_DEPOSIT_DIGITS: usize = 15;
/// After this many vouchers in a row without a served reply the channel rests.
const MAX_FAILURES: u32 = 3;
const FAILURE_REST_SECONDS: i64 = 600;
/// How long a sent `open` that is not seen yet keeps another one from being sent.
const OPEN_WAIT_SECONDS: i64 = 600;

// ------------------------------------------------------------------ ABI helpers

pub fn keccak(data: &[u8]) -> [u8; 32] {
    Keccak256::digest(data).into()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str("0x");
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn unhex(text: &str) -> Result<Vec<u8>, String> {
    let body = text.strip_prefix("0x").unwrap_or(text);
    if body.len() % 2 != 0 || !body.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("market_chain_bad_response".into());
    }
    (0..body.len() / 2).map(|i| u8::from_str_radix(&body[2 * i..2 * i + 2], 16).map_err(|_| "market_chain_bad_response".to_owned())).collect()
}

fn addr_word(address: &str) -> Result<[u8; 32], String> {
    if !address_ok(address) {
        return Err("market_listing_invalid".into());
    }
    let mut word = [0u8; 32];
    word[12..].copy_from_slice(&unhex(address)?);
    Ok(word)
}

fn u_word(value: u128) -> [u8; 32] {
    let mut word = [0u8; 32];
    word[16..].copy_from_slice(&value.to_be_bytes());
    word
}

fn id_word(id: &str) -> Result<[u8; 32], String> {
    if id.len() != 66 || !id.starts_with("0x") {
        return Err("market_channel_invalid".into());
    }
    unhex(id)?.try_into().map_err(|_| "market_channel_invalid".to_owned())
}

fn calldata(signature: &str, words: &[[u8; 32]]) -> String {
    let mut bytes = keccak(signature.as_bytes())[..4].to_vec();
    for word in words {
        bytes.extend_from_slice(word);
    }
    hex(&bytes)
}

/// keccak256(abi.encode(buyer, seller, token, nonce)), as `channelIdFor` in the contract.
pub fn channel_id_for(buyer: &str, seller: &str, token: &str, nonce: u128) -> Result<String, String> {
    let mut data = Vec::with_capacity(128);
    for word in [addr_word(buyer)?, addr_word(seller)?, addr_word(token)?, u_word(nonce)] {
        data.extend_from_slice(&word);
    }
    Ok(hex(&keccak(&data)))
}

fn pair_key(buyer: &str, seller: &str, token: &str) -> Result<[u8; 32], String> {
    let mut data = Vec::with_capacity(96);
    for word in [addr_word(buyer)?, addr_word(seller)?, addr_word(token)?] {
        data.extend_from_slice(&word);
    }
    Ok(keccak(&data))
}

fn first_u128(bytes: &[u8]) -> Result<u128, String> {
    let word = bytes.get(..32).ok_or("market_chain_bad_response")?;
    if word[..16].iter().any(|b| *b != 0) {
        return Err("market_chain_bad_response".into());
    }
    Ok(u128::from_be_bytes(word[16..].try_into().expect("16 bytes")))
}

fn out_address(word: &[u8]) -> Result<String, String> {
    if word.len() != 32 || word[..12].iter().any(|b| *b != 0) {
        return Err("market_chain_bad_response".into());
    }
    Ok(hex(&word[12..]))
}

// ------------------------------------------------------------------ on-chain channel

#[derive(Clone, Debug, PartialEq)]
pub struct ChannelInfo {
    pub buyer: String,
    pub seller: String,
    pub token: String,
    pub deposit: u128,
    pub close_requested_at: u64,
    /// 0 none, 1 open, 2 closed.
    pub status: u8,
}

/// `getChannel` returns a struct of static types: six words, no offset.
pub fn parse_channel(result: &str) -> Result<ChannelInfo, String> {
    let bytes = unhex(result)?;
    if bytes.len() != 192 {
        return Err("market_chain_bad_response".into());
    }
    let deposit = first_u128(&bytes[96..128])?;
    let close = first_u128(&bytes[128..160])?;
    let status = first_u128(&bytes[160..192])?;
    if close > u128::from(u64::MAX) || status > 2 {
        return Err("market_chain_bad_response".into());
    }
    Ok(ChannelInfo {
        buyer: out_address(&bytes[0..32])?,
        seller: out_address(&bytes[32..64])?,
        token: out_address(&bytes[64..96])?,
        deposit,
        close_requested_at: close as u64,
        status: status as u8,
    })
}

#[allow(async_fn_in_trait)]
pub trait Chain {
    /// Read-only `eth_call` at `latest` on `chain_id`; the hex result.
    async fn call(&self, chain_id: u64, to: &str, data: &str) -> Result<String, String>;
    /// `Some(true)` mined and succeeded, `Some(false)` reverted, `None` not mined yet.
    async fn receipt_ok(&self, chain_id: u64, tx: &str) -> Result<Option<bool>, String>;
    /// Like `call`, but at this block.
    async fn call_at(&self, _chain_id: u64, _to: &str, _data: &str, _block: u64) -> Result<String, String> {
        Err("market_channel_unavailable".into())
    }
    /// (number, timestamp) of the latest block.
    async fn latest_block(&self, _chain_id: u64) -> Result<(u64, u64), String> {
        Err("market_channel_unavailable".into())
    }
    /// The logs of a mined, successful transaction.
    async fn receipt_logs(&self, _chain_id: u64, _tx: &str) -> Result<Vec<Log>, String> {
        Err("market_channel_unavailable".into())
    }
    /// The native coin balance (wei) of `address`.
    async fn native_balance(&self, _chain_id: u64, _address: &str) -> Result<u128, String> {
        Err("market_channel_unavailable".into())
    }
    /// A transaction by hash (`None`: the node does not know it). `to`, `from` and `value` are what it carries.
    async fn transaction(&self, _chain_id: u64, _tx: &str) -> Result<Option<TxInfo>, String> {
        Err("market_channel_unavailable".into())
    }
    /// The confirmed transaction count of `address` at `latest` (the next nonce that is not yet used on chain).
    async fn account_nonce(&self, _chain_id: u64, _address: &str) -> Result<u64, String> {
        Err("market_channel_unavailable".into())
    }
}

/// What a transaction carries (`eth_getTransactionByHash`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxInfo {
    pub from: String,
    pub to: String,
    pub value: u128,
    pub nonce: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Log {
    pub address: String,
    pub topics: Vec<String>,
}

/// Used where no channel support is wired (the plain exact path).
pub struct NoChain;

impl Chain for NoChain {
    async fn call(&self, _: u64, _: &str, _: &str) -> Result<String, String> {
        Err("market_channel_unavailable".into())
    }
    async fn receipt_ok(&self, _: u64, _: &str) -> Result<Option<bool>, String> {
        Err("market_channel_unavailable".into())
    }
}

/// Read-only RPC for the market networks. The endpoint's `eth_chainId` must match before any answer is used.
pub struct RpcChain;

fn rpc_urls(chain_id: u64) -> Vec<String> {
    if let Ok(value) = std::env::var(format!("HUB_WALLET_RPC_{chain_id}")) {
        if !value.trim().is_empty() {
            return vec![value.trim().to_owned()];
        }
    }
    match chain_id {
        43113 => vec!["https://api.avax-test.network/ext/bc/C/rpc".into()],
        43114 => vec!["https://api.avax.network/ext/bc/C/rpc".into()],
        84532 => vec!["https://sepolia.base.org".into()],
        _ => vec![],
    }
}

async fn rpc(endpoint: &str, method: &str, params: Value) -> Result<Value, String> {
    let client = crate::anon_http::shared_client(crate::tor_net::Dest::Rpc, Duration::from_secs(20), false).map_err(|_| "rpc_unavailable".to_owned())?;
    let response = client
        .post(endpoint)
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
        .send()
        .await
        .map_err(|_| "rpc_unreachable".to_owned())?;
    let body: Value = response.json().await.map_err(|_| "rpc_bad_response".to_owned())?;
    if body.get("error").is_some() {
        return Err("rpc_error".into());
    }
    body.get("result").cloned().ok_or_else(|| "rpc_bad_response".to_owned())
}

fn quantity(value: &Value) -> Option<u64> {
    u64::from_str_radix(value.as_str()?.strip_prefix("0x")?, 16).ok()
}

async fn verified_rpc(chain_id: u64, method: &str, params: Value) -> Result<Value, String> {
    let mut last = "rpc_unreachable".to_owned();
    for endpoint in rpc_urls(chain_id) {
        match rpc(&endpoint, "eth_chainId", json!([])).await {
            Ok(v) if quantity(&v) == Some(chain_id) => {}
            Ok(_) => {
                last = "wallet_chain_mismatch".into();
                continue;
            }
            Err(e) => {
                last = e;
                continue;
            }
        }
        match rpc(&endpoint, method, params.clone()).await {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
    }
    Err(last)
}

impl Chain for RpcChain {
    async fn call(&self, chain_id: u64, to: &str, data: &str) -> Result<String, String> {
        let value = verified_rpc(chain_id, "eth_call", json!([{ "to": to, "data": data }, "latest"])).await?;
        value.as_str().map(str::to_owned).ok_or_else(|| "rpc_bad_response".to_owned())
    }
    async fn receipt_ok(&self, chain_id: u64, tx: &str) -> Result<Option<bool>, String> {
        let value = verified_rpc(chain_id, "eth_getTransactionReceipt", json!([tx])).await?;
        if value.is_null() {
            return Ok(None);
        }
        Ok(Some(value.get("status").and_then(Value::as_str) == Some("0x1")))
    }
    async fn call_at(&self, chain_id: u64, to: &str, data: &str, block: u64) -> Result<String, String> {
        let value = verified_rpc(chain_id, "eth_call", json!([{ "to": to, "data": data }, format!("0x{block:x}")])).await?;
        value.as_str().map(str::to_owned).ok_or_else(|| "rpc_bad_response".to_owned())
    }
    async fn latest_block(&self, chain_id: u64) -> Result<(u64, u64), String> {
        let block = verified_rpc(chain_id, "eth_getBlockByNumber", json!(["latest", false])).await?;
        quantity(&block["number"]).zip(quantity(&block["timestamp"])).ok_or_else(|| "rpc_bad_response".to_owned())
    }
    async fn native_balance(&self, chain_id: u64, address: &str) -> Result<u128, String> {
        let value = verified_rpc(chain_id, "eth_getBalance", json!([address, "latest"])).await?;
        let hex = value.as_str().and_then(|s| s.strip_prefix("0x")).ok_or_else(|| "rpc_bad_response".to_owned())?;
        u128::from_str_radix(hex, 16).map_err(|_| "rpc_bad_response".to_owned())
    }
    async fn transaction(&self, chain_id: u64, tx: &str) -> Result<Option<TxInfo>, String> {
        let value = verified_rpc(chain_id, "eth_getTransactionByHash", json!([tx])).await?;
        if value.is_null() {
            return Ok(None);
        }
        if value["hash"].as_str().map(str::to_lowercase) != Some(tx.to_lowercase()) {
            return Err("rpc_bad_response".into());
        }
        let text = |name: &str| value[name].as_str().map(str::to_owned).ok_or_else(|| "rpc_bad_response".to_owned());
        let hex = text("value")?;
        let value_wei = u128::from_str_radix(hex.strip_prefix("0x").ok_or("rpc_bad_response")?, 16).map_err(|_| "rpc_bad_response".to_owned())?;
        Ok(Some(TxInfo { from: text("from")?, to: text("to")?, value: value_wei, nonce: quantity(&value["nonce"]).ok_or("rpc_bad_response")? }))
    }
    async fn account_nonce(&self, chain_id: u64, address: &str) -> Result<u64, String> {
        let value = verified_rpc(chain_id, "eth_getTransactionCount", json!([address, "latest"])).await?;
        quantity(&value).ok_or_else(|| "rpc_bad_response".to_owned())
    }
    async fn receipt_logs(&self, chain_id: u64, tx: &str) -> Result<Vec<Log>, String> {
        let value = verified_rpc(chain_id, "eth_getTransactionReceipt", json!([tx])).await?;
        if value["status"].as_str() != Some("0x1") {
            return Err("market_tx_pending".into());
        }
        serde_json::from_value(value["logs"].clone()).map_err(|_| "rpc_bad_response".to_owned())
    }
}

pub async fn wait_mined<C: Chain>(chain: &C, chain_id: u64, tx: &str, tries: u32, interval: Duration) -> Result<(), String> {
    for attempt in 0..tries {
        match chain.receipt_ok(chain_id, tx).await {
            Ok(Some(true)) => return Ok(()),
            Ok(Some(false)) => return Err("market_tx_reverted".into()),
            Ok(None) | Err(_) => {}
        }
        if attempt + 1 < tries {
            tokio::time::sleep(interval).await;
        }
    }
    Err("market_tx_pending".into())
}

/// Short-lived memory of `getChannel` answers (buyer, seller and token never change; deposit and close state do).
#[derive(Default)]
pub struct InfoCache(Mutex<HashMap<String, (Instant, ChannelInfo)>>);

impl InfoCache {
    fn get(&self, key: &str) -> Option<ChannelInfo> {
        let map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        map.get(key).filter(|(at, _)| at.elapsed() < INFO_TTL).map(|(_, info)| info.clone())
    }
    fn put(&self, key: String, info: ChannelInfo) {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 64 {
            map.clear();
        }
        map.insert(key, (Instant::now(), info));
    }
    pub fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

pub fn info_cache() -> &'static InfoCache {
    static CACHE: OnceLock<InfoCache> = OnceLock::new();
    CACHE.get_or_init(InfoCache::default)
}

async fn read_bytes<C: Chain>(chain: &C, chain_id: u64, to: &str, data: String) -> Result<Vec<u8>, String> {
    unhex(&chain.call(chain_id, to, &data).await?)
}

async fn read_info<C: Chain>(chain: &C, cache: &InfoCache, chain_id: u64, contract: &str, id: &str, fresh: bool) -> Result<ChannelInfo, String> {
    let key = format!("{chain_id}|{contract}|{id}");
    if !fresh {
        if let Some(info) = cache.get(&key) {
            return Ok(info);
        }
    }
    let bytes = read_bytes(chain, chain_id, contract, calldata("getChannel(bytes32)", &[id_word(id)?])).await?;
    let info = parse_channel(&hex(&bytes))?;
    cache.put(key, info.clone());
    Ok(info)
}

fn fits(info: &ChannelInfo, net: &Network, buyer: &str, seller: &str) -> bool {
    info.status == 1 && info.buyer == buyer && info.seller == seller && info.token == net.usdc
}

/// The open channel of (buyer, seller, USDC): the stored hint first, then the newest nonces on chain.
async fn find_open<C: Chain>(
    chain: &C,
    cache: &InfoCache,
    net: &Network,
    contract: &str,
    buyer: &str,
    seller: &str,
    hint: Option<&str>,
) -> Result<Option<(String, ChannelInfo)>, String> {
    if let Some(id) = hint {
        let info = read_info(chain, cache, net.chain_id, contract, id, true).await?;
        if fits(&info, net, buyer, seller) {
            return Ok(Some((id.to_owned(), info)));
        }
    }
    let key = pair_key(buyer, seller, &net.usdc)?;
    let count = first_u128(&read_bytes(chain, net.chain_id, contract, calldata("nextNonce(bytes32)", &[key])).await?)?;
    for nonce in (0..count).rev().take(MAX_SCAN) {
        let id = channel_id_for(buyer, seller, &net.usdc, nonce)?;
        if Some(id.as_str()) == hint {
            continue;
        }
        let info = read_info(chain, cache, net.chain_id, contract, &id, true).await?;
        if fits(&info, net, buyer, seller) {
            return Ok(Some((id, info)));
        }
    }
    Ok(None)
}

/// The configured channel contract of a network (lowercase), or None when disabled (zero) or malformed.
pub fn channel_of(net: &Network) -> Option<String> {
    let value = net.channel.to_lowercase();
    (address_ok(&value) && value[2..].bytes().any(|b| b != b'0')).then_some(value)
}

// ------------------------------------------------------------------ voucher

pub fn voucher_typed_data(chain_id: u64, contract: &str, channel_id: &str, cumulative: u128) -> Value {
    json!({
        "types": {
            "EIP712Domain": [
                { "name": "name", "type": "string" },
                { "name": "version", "type": "string" },
                { "name": "chainId", "type": "uint256" },
                { "name": "verifyingContract", "type": "address" }
            ],
            "Voucher": [
                { "name": "channelId", "type": "bytes32" },
                { "name": "cumulativeAmount", "type": "uint256" }
            ]
        },
        "primaryType": "Voucher",
        "domain": { "name": "ApiPaymentChannel", "version": "1", "chainId": chain_id, "verifyingContract": contract },
        "message": { "channelId": channel_id, "cumulativeAmount": cumulative.to_string() }
    })
}

/// The only typed data that may be signed without a prompt: exactly the canonical voucher of `contract` on
/// `chain_id`. Returns (channelId, cumulativeAmount).
pub fn validate_voucher(typed: &Value, chain_id: u64, contract: &str) -> Result<(String, u128), String> {
    let invalid = || "market_voucher_refused".to_owned();
    if !address_ok(contract) || contract[2..].bytes().all(|b| b == b'0') {
        return Err(invalid());
    }
    let contract = contract.to_lowercase();
    let id = typed.pointer("/message/channelId").and_then(Value::as_str).ok_or_else(invalid)?;
    let cumulative = typed
        .pointer("/message/cumulativeAmount")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 30 && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u128>().ok())
        .ok_or_else(invalid)?;
    id_word(id).map_err(|_| invalid())?;
    if typed != &voucher_typed_data(chain_id, &contract, id, cumulative) {
        return Err(invalid());
    }
    Ok((id.to_owned(), cumulative))
}

// ------------------------------------------------------------------ local files

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ChannelRec {
    /// 1: written by code that marks records provisional until this device's own `open` is seen on chain.
    pub v: u32,
    pub provisional: bool,
    pub channel_id: String,
    /// Highest cumulative this device ever signed (atomic, decimal).
    pub last_signed: String,
    /// Vouchers sent in a row without a served reply, and when the last one was sent.
    pub failures: u32,
    pub failed_at: i64,
    /// The last voucher was not seen to be served: it may never have arrived.
    pub unserved: bool,
    /// Provisional only: the `open` transaction as sent, and when.
    pub open_tx: String,
    pub opened_at: i64,
    /// The one listing this channel was opened for (`listing_id`) and the per-call price the user approved when it was
    /// opened (atomic, decimal). Empty = written before these fields existed: such a record signs nothing until a
    /// top-up for a listing binds it.
    pub listing: String,
    pub price_atomic: String,
}

impl ChannelRec {
    /// This device opened the channel and knows everything that was signed for it.
    pub fn usable(&self) -> bool {
        self.v == 1 && !self.provisional
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PlanRec {
    pub token: String,
    pub expires_at: i64,
    pub quota: Option<u64>,
    pub price_atomic: String,
    pub purchased_at: i64,
}

/// One signed payment whose result is not known yet. The same request sends the same payment again, never a new one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PendingRec {
    /// The payment header as sent.
    pub header: String,
    /// `hub-idempotency-key`: proves to the seller that the repeat comes from the same buyer.
    pub key: String,
    pub amount: String,
    pub from: String,
    pub nonce: String,
    pub valid_before: i64,
    /// Monthly only: the address it was sent to (an API call's address is in the key).
    pub url: String,
    /// Monthly only: the last reply said the payment was not taken.
    pub not_taken: bool,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct PendingFile {
    /// Set when a damaged file was put aside: until then a payment in it may still be open.
    blocked_until: i64,
    pending: BTreeMap<String, PendingRec>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct ChannelFile {
    channels: BTreeMap<String, ChannelRec>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct PlanFile {
    plans: BTreeMap<String, PlanRec>,
}

/// The longest a lost payment can stay valid (`ai_client::MAX_TIMEOUT_SECONDS`), plus the margin.
const PENDING_LOST_SECONDS: i64 = 3_600 + 600;
static FILE_LOCK: Mutex<()> = Mutex::new(());

/// Small JSON files in the app data folder. No keys.
pub struct Store {
    pub(super) dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store { dir }
    }

    pub fn default_dir() -> Option<Store> {
        let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME"))?;
        Some(Store::new(PathBuf::from(base).join("jkamma-hub")))
    }

    /// A missing file is empty; one that cannot be read never is (and so is never written over). Damaged content is put
    /// aside (a copy is kept) and replaced by `fresh`.
    fn read<T: Default + Serialize + serde::de::DeserializeOwned>(&self, name: &str, fresh: impl FnOnce() -> T) -> Result<T, String> {
        let unavailable = || "market_store_unavailable".to_owned();
        let bytes = match std::fs::read(self.dir.join(name)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
            Err(_) => return Err(unavailable()),
        };
        if let Ok(value) = serde_json::from_slice(&bytes) {
            return Ok(value);
        }
        let copy = format!("{}.damaged-{}-{}.json", name.trim_end_matches(".json"), now_secs(), uuid::Uuid::new_v4().simple());
        std::fs::write(self.dir.join(copy), &bytes).map_err(|_| unavailable())?;
        let value = fresh();
        self.write(name, &value)?;
        Ok(value)
    }

    fn channel_file(&self) -> Result<ChannelFile, String> {
        self.read("market-channels.json", ChannelFile::default)
    }

    fn plan_file(&self) -> Result<PlanFile, String> {
        self.read("market-plans.json", PlanFile::default)
    }

    fn write<T: Serialize>(&self, name: &str, value: &T) -> Result<(), String> {
        let unavailable = || "market_store_unavailable".to_owned();
        std::fs::create_dir_all(&self.dir).map_err(|_| unavailable())?;
        let path: &Path = &self.dir.join(name);
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec(value).map_err(|_| unavailable())?;
        let mut file = std::fs::File::create(&tmp).map_err(|_| unavailable())?;
        std::io::Write::write_all(&mut file, &bytes).and_then(|()| file.sync_all()).map_err(|_| unavailable())?;
        drop(file);
        std::fs::rename(&tmp, path).map_err(|_| unavailable())
    }

    pub fn channel(&self, key: &str) -> Result<Option<ChannelRec>, String> {
        let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.channel_file()?.channels.get(key).cloned())
    }

    /// Replaces exactly `expected` (`None` = no record) by `next` (`None` = remove). `false`: something else is there.
    pub fn swap_channel(&self, key: &str, expected: Option<&ChannelRec>, next: Option<ChannelRec>) -> Result<bool, String> {
        let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.channel_file()?;
        if file.channels.get(key) != expected {
            return Ok(false);
        }
        match next {
            Some(rec) => file.channels.insert(key.to_owned(), rec),
            None => file.channels.remove(key),
        };
        self.write("market-channels.json", &file)?;
        Ok(true)
    }

    #[cfg(test)]
    pub fn set_channel(&self, key: &str, rec: ChannelRec) -> Result<(), String> {
        let old = self.channel(key)?;
        self.swap_channel(key, old.as_ref(), Some(rec)).map(|_| ())
    }

    /// Changes a stored channel; `None` = there is no record to change.
    fn update_channel(&self, key: &str, change: impl FnOnce(&mut ChannelRec) -> Result<(), String>) -> Result<(), String> {
        let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.channel_file()?;
        change(file.channels.get_mut(key).ok_or("market_channel_record_missing")?)?;
        self.write("market-channels.json", &file)
    }

    /// A damaged file becomes an empty one that blocks new payments for as long as a lost one can still be taken.
    fn pending_file(&self) -> Result<PendingFile, String> {
        self.read("market-pending.json", || PendingFile { blocked_until: now_secs() + PENDING_LOST_SECONDS, ..Default::default() })
    }

    fn payable_file(&self) -> Result<PendingFile, String> {
        let file = self.pending_file()?;
        if now_secs() < file.blocked_until {
            return Err("market_store_unavailable".into());
        }
        Ok(file)
    }

    /// Asked before a new payment is signed.
    pub fn can_pay(&self) -> Result<(), String> {
        let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.payable_file().map(|_| ())
    }

    pub fn pending(&self, key: &str) -> Result<Option<PendingRec>, String> {
        let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.pending_file()?.pending.get(key).cloned())
    }

    /// Stores a payment before it is sent. Another unfinished payment for the same request refuses this one.
    pub fn add_pending(&self, key: &str, rec: PendingRec) -> Result<(), String> {
        let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.payable_file()?;
        if file.pending.contains_key(key) {
            return Err("market_payment_unresolved".into());
        }
        file.pending.insert(key.to_owned(), rec);
        self.write("market-pending.json", &file)
    }

    /// Removes exactly this payment.
    pub fn clear_pending(&self, key: &str, rec: &PendingRec) -> Result<(), String> {
        let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.pending_file()?;
        if file.pending.get(key) != Some(rec) {
            return Ok(());
        }
        file.pending.remove(key);
        self.write("market-pending.json", &file)
    }

    /// Replaces exactly `old`. `false`: something else is there.
    pub fn swap_pending(&self, key: &str, old: &PendingRec, next: PendingRec) -> Result<bool, String> {
        let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.pending_file()?;
        if file.pending.get(key) != Some(old) {
            return Ok(false);
        }
        file.pending.insert(key.to_owned(), next);
        self.write("market-pending.json", &file)?;
        Ok(true)
    }

    pub fn plan(&self, key: &str) -> Result<Option<PlanRec>, String> {
        let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.plan_file()?.plans.get(key).cloned())
    }

    pub fn set_plan(&self, key: &str, rec: PlanRec) -> Result<(), String> {
        let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.plan_file()?;
        file.plans.insert(key.to_owned(), rec);
        self.write("market-plans.json", &file)
    }
}

/// The contract is part of the key: a channel id does not contain the contract address, so a redeployed contract reuses
/// the same ids and must not inherit the amount signed for the previous one.
pub fn channel_key(net: &Network, seller: &str, buyer: &str) -> String {
    format!("{}|{}|{}|{}", net.id, net.channel.to_lowercase(), seller.to_lowercase(), buyer.to_lowercase())
}

/// The scheme, host and port of an API base (lowercase); the trimmed base itself when it does not parse.
fn base_origin(base: &str) -> String {
    reqwest::Url::parse(base.trim()).map(|u| u.origin().ascii_serialization()).unwrap_or_else(|_| base.trim().trim_end_matches('/').to_lowercase())
}

/// Name of the listing a channel is bound to: its Hub id plus seller and base origin, else (listings without one) network, seller and API base.
pub fn listing_id(listing: &Listing) -> String {
    match listing.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => format!("id:{id}|{}|{}", listing.seller_address.trim().to_lowercase(), base_origin(&listing.base_url)),
        None => format!("key:{}", listing_key(listing)),
    }
}

/// What a channel may be opened for: the listing's name and its advertised per-call price. A listing that does not
/// advertise a prepaid price has none, and never uses a channel.
pub fn channel_binding(listing: &Listing) -> Option<(String, u128)> {
    let price = listing.prepaid.as_ref()?.price_per_call_atomic.map(u128::from).filter(|p| *p > 0 && *p <= MAX_PREPAID_CALL_ATOMIC)?;
    Some((listing_id(listing), price))
}

/// The price a stored channel was approved at, when (and only when) it belongs to this listing.
fn approved_price(rec: &ChannelRec, listing: &Listing) -> Option<u128> {
    let (id, _) = channel_binding(listing)?;
    if rec.listing != id {
        return None;
    }
    rec.price_atomic.parse::<u128>().ok().filter(|p| *p > 0 && *p <= MAX_PREPAID_CALL_ATOMIC)
}

/// A monthly token belongs to one listing (network, seller, API base).
pub fn listing_key(listing: &Listing) -> String {
    format!("{}|{}|{}", listing.network, listing.seller_address.to_lowercase(), listing.base_url.trim().trim_end_matches('/').to_lowercase())
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ------------------------------------------------------------------ the payment planner used by market.rs

/// One lock per channel key.
static CHANNEL_LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();

/// A voucher ready to send.
pub struct ChannelPay {
    pub header: String,
    /// `channel_key` of the record it is signed from.
    pub key: String,
    pub price: u128,
    pub channel_id: String,
    pub cumulative: u128,
    /// The same amount as last time, which was not seen to be served.
    pub again: bool,
    pub remaining: u128,
}

/// EIP-3009 `authorizationState(authorizer, nonce)` on `token`, at `block` (`None` = latest): `true` once the authorization was
/// used or cancelled. Any RPC or decoding failure is an `Err`, never a guess.
pub async fn authorization_state<C: Chain>(chain: &C, chain_id: u64, token: &str, from: &str, nonce: &str, block: Option<u64>) -> Result<bool, String> {
    let data = calldata("authorizationState(address,bytes32)", &[addr_word(from)?, id_word(nonce)?]);
    let answer = match block {
        Some(block) => chain.call_at(chain_id, token, &data, block).await?,
        None => chain.call(chain_id, token, &data).await?,
    };
    match first_u128(&unhex(&answer)?)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err("market_chain_bad_response".into()),
    }
}

pub struct PayPlans<'a, C: Chain> {
    pub chain: &'a C,
    pub store: &'a Store,
    pub cache: &'a InfoCache,
}

fn judge_channel(entry: &Value, listing: &Listing, net: &Network, contract: &str, cap: u128) -> Result<u128, String> {
    let amount = entry
        .get("amount")
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty() && a.len() <= 30 && a.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|a| a.parse::<u128>().ok())
        .filter(|a| *a > 0)
        .ok_or("market_quote_invalid")?;
    let lower = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_lowercase);
    if lower(entry.get("asset")).as_deref() != Some(net.usdc.as_str()) {
        return Err("market_asset_mismatch".into());
    }
    let seller = listing.seller_address.to_lowercase();
    if lower(entry.get("payTo")).as_deref() != Some(seller.as_str()) {
        return Err("market_seller_mismatch".into());
    }
    if lower(entry.pointer("/extra/channelContract")).as_deref() != Some(contract) {
        return Err("market_channel_mismatch".into());
    }
    if let Some(s) = entry.pointer("/extra/seller") {
        if s.as_str().map(str::to_lowercase).as_deref() != Some(seller.as_str()) {
            return Err("market_seller_mismatch".into());
        }
    }
    if let Some(listed) = listing.prepaid.as_ref().and_then(|p| p.channel_contract.as_deref()) {
        if listed.to_lowercase() != contract {
            return Err("market_channel_mismatch".into());
        }
    }
    let listed_price = listing.prepaid.as_ref().and_then(|p| p.price_per_call_atomic).map(u128::from);
    if amount > MAX_PREPAID_CALL_ATOMIC || listed_price.is_some_and(|p| amount > p) || amount > listing.max_for(super::market::AssetId::Usdc).unwrap_or(0) {
        return Err("market_over_listed_max".into());
    }
    if amount > cap {
        return Err("market_over_requested_max".into());
    }
    Ok(amount)
}

fn channel_entry<'a>(net: &Network, accepts: &'a Value) -> Option<&'a Value> {
    let offered = |e: &&Value| e["scheme"].as_str() == Some("hub-channel") && e["network"].as_str() == Some(net.id.as_str());
    accepts.as_array()?.iter().find(offered)
}

impl<C: Chain> PayPlans<'_, C> {
    /// Held from signing a voucher until its result is stored, so two calls never sign the same cumulative.
    pub async fn lock(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = CHANNEL_LOCKS.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner()).entry(key.to_owned()).or_default().clone();
        lock.lock_owned().await
    }

    /// The stored monthly token of this listing, if it has not expired.
    pub fn monthly_header(&self, listing: &Listing) -> Result<Option<String>, String> {
        Ok(self.store.plan(&listing_key(listing))?.filter(|p| !p.token.is_empty() && p.expires_at > now_secs() + 30).map(|p| p.token))
    }

    /// The key of a channel this device may sign for, when the quote offers one.
    pub fn usable_channel(&self, listing: &Listing, net: &Network, accepts: &Value, buyer: &str) -> Result<Option<String>, String> {
        if channel_of(net).is_none() || channel_entry(net, accepts).is_none() {
            return Ok(None);
        }
        let key = channel_key(net, &listing.seller_address, buyer);
        Ok(self.store.channel(&key)?.filter(|r| r.usable() && approved_price(r, listing).is_some()).map(|_| key))
    }

    /// `Ok(None)` = no usable channel, use the next payment way. `Err` = a quote entry that failed verification, or a
    /// channel that rests. `buyer` = the wallet this call started with.
    pub async fn channel_payment<S: Signer>(
        &self,
        signer: &S,
        listing: &Listing,
        net: &Network,
        accepts: &Value,
        cap: u128,
        buyer: &str,
    ) -> Result<Option<ChannelPay>, String> {
        let Some(contract) = channel_of(net) else { return Ok(None) };
        let seller = listing.seller_address.to_lowercase();
        let Some(entry) = channel_entry(net, accepts) else { return Ok(None) };
        let key = channel_key(net, &seller, buyer);
        let Some(rec) = self.store.channel(&key)?.filter(ChannelRec::usable) else { return Ok(None) };
        // Only the listing this channel was opened for, and never above the price approved then. A record that cannot be
        // matched safely signs nothing (the call falls to the per-call confirmation).
        let Some(approved) = approved_price(&rec, listing) else { return Ok(None) };
        let price = judge_channel(entry, listing, net, &contract, cap)?;
        if price > approved {
            return Err("market_over_approved_price".into());
        }
        let buyer = buyer.to_lowercase();
        if signer.from_address().await?.to_lowercase() != buyer {
            return Err("market_wallet_changed".into());
        }
        let info = read_info(self.chain, self.cache, net.chain_id, &contract, &rec.channel_id, false).await?;
        if !fits(&info, net, &buyer, &seller) || info.close_requested_at != 0 {
            return Ok(None);
        }
        let resting = now_secs().saturating_sub(rec.failed_at);
        if rec.failures >= MAX_FAILURES && (0..FAILURE_REST_SECONDS).contains(&resting) {
            return Err("market_channel_resting".into());
        }
        // A seller that wants a larger deposit refuses every voucher of this channel: send none.
        let smallest = entry.pointer("/extra/minDepositAtomic").and_then(Value::as_str).and_then(|v| v.parse::<u128>().ok());
        if smallest.is_some_and(|m| info.deposit < m) {
            return Ok(None);
        }
        let last: u128 = rec.last_signed.parse().map_err(|_| "market_channel_record_missing".to_owned())?;
        let again = rec.unserved && last > 0;
        let cumulative = if again { last } else { last.checked_add(price).ok_or("market_quote_invalid")? };
        if cumulative > info.deposit {
            return Ok(None);
        }
        let typed = voucher_typed_data(net.chain_id, &contract, &rec.channel_id, cumulative);
        validate_voucher(&typed, net.chain_id, &contract)?;
        let detail = format!(
            "AI市場の前払いチャネル（1回分の支払い）
提供者: {}
最大の請求額: {} USDC（原子単位 {price}）
チャネルの累計の署名額: {cumulative}（原子単位）
チャネル: {contract}
ネットワーク（チェーンID）: {}",
            super::market::clean_text(&listing.provider_name, 80),
            super::market::usdc_text(price),
            net.chain_id,
        );
        let signature = signer.sign_voucher(&detail, &typed, net.chain_id, &contract, price).await?;
        let header = B64.encode(json!({ "channelId": rec.channel_id, "cumulativeAmount": cumulative.to_string(), "signature": signature }).to_string());
        Ok(Some(ChannelPay { header, key, price, channel_id: rec.channel_id, cumulative, again, remaining: info.deposit - cumulative }))
    }

    /// EIP-3009 `authorizationState` on the network's USDC, at this block (`None` = latest).
    pub async fn authorization_used(&self, net: &Network, from: &str, nonce: &str, block: Option<u64>) -> Result<bool, String> {
        authorization_state(self.chain, net.chain_id, &net.usdc, from, nonce, block).await
    }

    /// Call before sending the voucher: this cumulative counts as spent, whatever becomes of the reply.
    pub fn reserve(&self, pay: &ChannelPay) -> Result<(), String> {
        self.store.update_channel(&pay.key, |rec| {
            let old: u128 = rec.last_signed.parse().map_err(|_| "market_channel_record_missing".to_owned())?;
            if !rec.usable() || rec.channel_id != pay.channel_id || pay.cumulative < old || (pay.cumulative == old && !(pay.again && rec.unserved)) {
                return Err("market_channel_record_missing".into());
            }
            rec.last_signed = pay.cumulative.to_string();
            rec.failures = rec.failures.saturating_add(1);
            rec.failed_at = now_secs();
            rec.unserved = true;
            Ok(())
        })
    }

    /// The seller refused a repeated voucher because it had arrived before: the next one adds a price.
    pub fn arrived_before(&self, pay: &ChannelPay) -> Result<(), String> {
        self.store.update_channel(&pay.key, |rec| {
            if rec.channel_id != pay.channel_id || rec.last_signed != pay.cumulative.to_string() {
                return Err("market_channel_record_missing".into());
            }
            rec.unserved = false;
            rec.failures = rec.failures.saturating_sub(1); // this try reached nothing
            Ok(())
        })
    }

    /// The seller answered 2xx.
    pub fn served(&self, pay: &ChannelPay) {
        let _ = self.store.update_channel(&pay.key, |rec| {
            if rec.channel_id == pay.channel_id {
                rec.failures = 0;
                rec.unserved = false;
            }
            Ok(())
        });
    }
}

// ------------------------------------------------------------------ buyer commands

#[allow(async_fn_in_trait)]
pub trait Txs {
    /// One confirmation for the whole list; every transaction is mined before the next one is sent. `sent` gets each hash
    /// as soon as it is sent.
    async fn send_sequence(&self, chain_id: u64, calls: &[(String, String)], summary: &str, sent: &(dyn Fn(&str) + Send + Sync)) -> Result<Vec<String>, String>;
    /// One confirmed call to a contract (value 0); returns the hash once mined.
    async fn send_one(&self, chain_id: u64, to: &str, data: &str, summary: &str) -> Result<String, String>;
}

pub struct WalletTxs<'a> {
    pub app: &'a tauri::AppHandle,
}

impl Txs for WalletTxs<'_> {
    async fn send_sequence(&self, chain_id: u64, calls: &[(String, String)], summary: &str, sent: &(dyn Fn(&str) + Send + Sync)) -> Result<Vec<String>, String> {
        crate::desktop_wallet::send_contract_sequence_confirmed(self.app, chain_id, calls, summary, move |hash: String| {
            sent(&hash);
            async move { wait_mined(&RpcChain, chain_id, &hash, 45, Duration::from_secs(2)).await }
        })
        .await
    }
    async fn send_one(&self, chain_id: u64, to: &str, data: &str, summary: &str) -> Result<String, String> {
        let hash = crate::desktop_wallet::send_contract_confirmed(self.app, chain_id, to, "0x0", data, summary).await?;
        wait_mined(&RpcChain, chain_id, &hash, 45, Duration::from_secs(2)).await?;
        Ok(hash)
    }
}

/// `depositAtomic` from the UI: a decimal string or a non-negative integer.
pub fn parse_atomic(value: &Value) -> Result<u128, String> {
    let parsed = match value {
        Value::String(s) if !s.is_empty() && s.len() <= MAX_DEPOSIT_DIGITS && s.bytes().all(|b| b.is_ascii_digit()) => s.parse::<u128>().ok(),
        Value::Number(n) => n.as_u64().map(u128::from),
        _ => None,
    };
    parsed.filter(|v| *v > 0).ok_or_else(|| "market_request_invalid".to_owned())
}

fn usdc(atomic: u128) -> String {
    super::market::usdc_text(atomic)
}

/// Whether this transaction's receipt says that it opened exactly this channel.
async fn opened<C: Chain>(chain: &C, net: &Network, contract: &str, id: &str, tx: &str, tries: u32) -> bool {
    let event = hex(&keccak(b"Opened(bytes32,address,address,address,uint256,uint256)"));
    for attempt in 0..tries {
        if let Ok(logs) = chain.receipt_logs(net.chain_id, tx).await {
            let same = |log: &Log, at: usize, want: &str| log.topics.get(at).is_some_and(|t| t.eq_ignore_ascii_case(want));
            return logs.iter().any(|log| log.address.eq_ignore_ascii_case(contract) && same(log, 0, &event) && same(log, 1, id));
        }
        if attempt + 1 < tries {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    false
}

/// A provisional record becomes usable once its own `open` transaction is seen to have opened its channel.
async fn promote<C: Chain>(chain: &C, store: &Store, net: &Network, contract: &str, key: &str, rec: Option<ChannelRec>, tries: u32) -> Option<ChannelRec> {
    let Some(old) = rec.as_ref().filter(|r| r.v == 1 && r.provisional && !r.open_tx.is_empty()) else { return rec };
    if !opened(chain, net, contract, &old.channel_id, &old.open_tx, tries).await {
        return rec;
    }
    let ready = ChannelRec { provisional: false, open_tx: String::new(), opened_at: 0, ..old.clone() };
    match store.swap_channel(key, Some(old), Some(ready.clone())) {
        Ok(true) => Some(ready),
        _ => store.channel(key).ok().flatten(),
    }
}

pub async fn channel_open<C: Chain, T: Txs, S: Signer>(
    chain: &C,
    txs: &T,
    signer: &S,
    store: &Store,
    cache: &InfoCache,
    net: &Network,
    listing: &Listing,
    deposit: u128,
) -> Result<Value, String> {
    let contract = channel_of(net).ok_or("market_channel_unavailable")?;
    if deposit == 0 {
        return Err("market_request_invalid".into());
    }
    // A channel is opened for one listing at one per-call price.
    let (bound_listing, approved) = channel_binding(listing).ok_or("market_prepaid_not_offered")?;
    let buyer = signer.from_address().await?.to_lowercase();
    let seller = listing.seller_address.to_lowercase();
    let key = channel_key(net, &seller, &buyer);
    let hint = promote(chain, store, net, &contract, &key, store.channel(&key)?, 1).await;
    let cap = first_u128(&read_bytes(chain, net.chain_id, &contract, calldata("depositCap(address)", &[addr_word(&net.usdc)?])).await?)?;
    if cap == 0 {
        return Err("market_token_not_allowed".into());
    }
    let existing = find_open(chain, cache, net, &contract, &buyer, &seller, hint.as_ref().map(|r| r.channel_id.as_str())).await?;
    let (id, mut calls, expected, action, note) = match &existing {
        Some((id, info)) => {
            if info.close_requested_at != 0 {
                return Err("market_channel_closing".into());
            }
            if !hint.as_ref().is_some_and(|r| r.usable() && r.channel_id == *id) {
                return Err("market_channel_record_missing".into());
            }
            if hint.as_ref().is_some_and(|r| !r.listing.is_empty() && r.listing != bound_listing) {
                return Err("market_channel_other_listing".into());
            }
            let total = info.deposit.checked_add(deposit).ok_or("market_request_invalid")?;
            if total > cap {
                return Err("market_deposit_cap_exceeded".into());
            }
            let data = calldata("topUp(bytes32,uint256)", &[id_word(id)?, u_word(deposit)]);
            (id.clone(), vec![(contract.clone(), data)], total, "topUp", format!("既存の前払い残高に {} USDC を追加（追加後の預け入れ総額 {} USDC）", usdc(deposit), usdc(total)))
        }
        None => {
            // A channel this device opened is replaced only once the chain says it is closed ("none" is a late node).
            if let Some(old) = hint.as_ref().filter(|r| r.usable()) {
                if read_info(chain, cache, net.chain_id, &contract, &old.channel_id, true).await?.status != 2 {
                    return Err("market_channel_not_confirmed".into());
                }
            }
            // An `open` that was just sent may still land: opening again would deposit twice and forget the first.
            if let Some(r) = hint.as_ref().filter(|r| r.provisional && !r.open_tx.is_empty()) {
                if (0..OPEN_WAIT_SECONDS).contains(&now_secs().saturating_sub(r.opened_at)) && chain.receipt_ok(net.chain_id, &r.open_tx).await != Ok(Some(false)) {
                    return Err("market_tx_pending".into());
                }
            }
            if deposit > cap {
                return Err("market_deposit_cap_exceeded".into());
            }
            let nonce = first_u128(&read_bytes(chain, net.chain_id, &contract, calldata("nextNonce(bytes32)", &[pair_key(&buyer, &seller, &net.usdc)?])).await?)?;
            let id = channel_id_for(&buyer, &seller, &net.usdc, nonce)?;
            let data = calldata("open(address,address,uint256)", &[addr_word(&seller)?, addr_word(&net.usdc)?, u_word(deposit)]);
            (id, vec![(contract.clone(), data)], deposit, "open", format!("前払い残高を新しく開設して {} USDC を預け入れ", usdc(deposit)))
        }
    };
    let balance = first_u128(&read_bytes(chain, net.chain_id, &net.usdc, calldata("balanceOf(address)", &[addr_word(&buyer)?])).await?)?;
    if balance < deposit {
        return Err("market_insufficient_balance".into());
    }
    let allowance = first_u128(&read_bytes(chain, net.chain_id, &net.usdc, calldata("allowance(address,address)", &[addr_word(&buyer)?, addr_word(&contract)?])).await?)?;
    let mut steps = String::new();
    if allowance < deposit {
        let approve = calldata("approve(address,uint256)", &[addr_word(&contract)?, u_word(deposit)]);
        calls.insert(0, (net.usdc.clone(), approve));
        steps.push_str(&format!("手順1: USDC の承認（approve）{} USDC → チャネル契約\n", usdc(deposit)));
    }
    steps.push_str(&format!("手順{}: チャネル契約の {action}\n", calls.len()));
    let net_label = super::market::network_label(net);
    let summary = format!(
        "API市場の前払い（{net_label}）\n提供者: {}\n売り手: {seller}\n預け入れる額（合計）: {} USDC（原子単位 {deposit}）\n1回あたりの承認単価: {} USDC（これを超える請求には、確認なしでは署名しません）\n{note}\n{steps}チャネル契約: {contract}\n未使用分は、売り手が締めたとき、または「締めを申し出る」から猶予期間のあとに引き出して戻ります。使った分だけ売り手へ渡り、Hub手数料は1%です。ガス代はあなたの負担です。",
        super::market::clean_text(&listing.provider_name, 80),
        usdc(deposit),
        usdc(approved)
    );
    // Nothing is signed from a record until this device's own transaction is known to have opened the channel.
    let provisional = ChannelRec {
        v: 1,
        provisional: true,
        channel_id: id.clone(),
        last_signed: "0".into(),
        listing: bound_listing.clone(),
        price_atomic: approved.to_string(),
        ..Default::default()
    };
    if existing.is_none() && !store.swap_channel(&key, hint.as_ref(), Some(provisional.clone()))? {
        return Err("market_channel_not_confirmed".into());
    }
    // (transactions sent, the record as stored); the `open` is the last one.
    let held = Mutex::new((0, provisional.clone()));
    let on_sent = |hash: &str| {
        let mut held = held.lock().unwrap_or_else(|e| e.into_inner());
        held.0 += 1;
        if existing.is_none() && held.0 == calls.len() {
            let next = ChannelRec { open_tx: hash.to_owned(), opened_at: now_secs(), ..held.1.clone() };
            if store.swap_channel(&key, Some(&held.1), Some(next.clone())) == Ok(true) {
                held.1 = next;
            }
        }
    };
    let hashes = match txs.send_sequence(net.chain_id, &calls, &summary, &on_sent).await {
        Err(e) if e == "wallet_user_rejected" && existing.is_none() => {
            let _ = store.swap_channel(&key, Some(&provisional), None);
            return Err(e);
        }
        sent => sent?,
    };
    if existing.is_some() {
        // Only the count of failures: vouchers may have been signed meanwhile.
        let _ = store.update_channel(&key, |rec| {
            if rec.channel_id == id {
                rec.failures = 0;
                // A record from before the binding existed is bound by this confirmed top-up.
                if rec.listing.is_empty() {
                    rec.listing = bound_listing.clone();
                    rec.price_atomic = approved.to_string();
                }
            }
            Ok(())
        });
    } else {
        let rec = held.into_inner().unwrap_or_else(|e| e.into_inner()).1;
        let now = promote(chain, store, net, &contract, &key, Some(rec), 3).await;
        if !now.is_some_and(|r| r.usable() && r.channel_id == id) {
            return Err("market_channel_not_confirmed".into());
        }
    }
    cache.clear();
    let info = read_info(chain, cache, net.chain_id, &contract, &id, true).await?;
    if !fits(&info, net, &buyer, &seller) || info.deposit < expected {
        return Err("market_channel_not_confirmed".into());
    }
    Ok(json!({ "channelId": id, "action": action, "depositAtomic": info.deposit.to_string(), "txHashes": hashes }))
}

async fn challenge_seconds<C: Chain>(chain: &C, net: &Network, contract: &str) -> Result<u64, String> {
    let v = first_u128(&read_bytes(chain, net.chain_id, contract, calldata("challengePeriod()", &[])).await?)?;
    u64::try_from(v).map_err(|_| "market_chain_bad_response".to_owned())
}

pub async fn channel_status<C: Chain, S: Signer>(
    chain: &C,
    signer: &S,
    store: &Store,
    cache: &InfoCache,
    net: &Network,
    listing: &Listing,
) -> Result<Value, String> {
    let empty = |status: &str, contract: Option<&str>| {
        json!({ "channelId": null, "depositAtomic": "0", "spentAtomic": "0", "remainingAtomic": "0", "closeRequestedAt": 0,
                "withdrawableAt": 0, "status": status, "channelContract": contract })
    };
    let Some(contract) = channel_of(net) else { return Ok(empty("unavailable", None)) };
    let buyer = signer.from_address().await?.to_lowercase();
    let seller = listing.seller_address.to_lowercase();
    // An unreadable record is no record: the deposit can still be shown and taken back.
    let key = channel_key(net, &seller, &buyer);
    let rec = promote(chain, store, net, &contract, &key, store.channel(&key).ok().flatten(), 1).await;
    match find_open(chain, cache, net, &contract, &buyer, &seller, rec.as_ref().map(|r| r.channel_id.as_str())).await? {
        Some((id, info)) => {
            // Without a record here, how much is spent is not known: the deposit can be shown and taken back, not used.
            let spent = rec.as_ref().filter(|r| r.usable() && r.channel_id == id).and_then(|r| r.last_signed.parse::<u128>().ok()).map(|s| s.min(info.deposit));
            let challenge = challenge_seconds(chain, net, &contract).await?;
            let closing = info.close_requested_at != 0;
            Ok(json!({
                "channelId": id, "depositAtomic": info.deposit.to_string(), "usable": spent.is_some(),
                "spentAtomic": spent.map(|s| s.to_string()), "remainingAtomic": spent.map(|s| (info.deposit - s).to_string()), "closeRequestedAt": info.close_requested_at,
                "withdrawableAt": if closing { info.close_requested_at.saturating_add(challenge) } else { 0 },
                "challengePeriodSeconds": challenge, "status": if closing { "closing" } else { "open" }, "channelContract": contract
            }))
        }
        None => match rec {
            Some(r) => {
                let info = read_info(chain, cache, net.chain_id, &contract, &r.channel_id, true).await?;
                let mut v = empty("closed", Some(&contract));
                v["channelId"] = json!(r.channel_id);
                if info.buyer != buyer || info.status == 0 {
                    v["status"] = json!("none");
                    v["channelId"] = Value::Null;
                }
                Ok(v)
            }
            None => Ok(empty("none", Some(&contract))),
        },
    }
}

async fn open_channel_or_err<C: Chain, S: Signer>(
    chain: &C,
    signer: &S,
    store: &Store,
    cache: &InfoCache,
    net: &Network,
    listing: &Listing,
) -> Result<(String, String, ChannelInfo), String> {
    let contract = channel_of(net).ok_or("market_channel_unavailable")?;
    let buyer = signer.from_address().await?.to_lowercase();
    let seller = listing.seller_address.to_lowercase();
    let rec = store.channel(&channel_key(net, &seller, &buyer)).ok().flatten();
    let (id, info) = find_open(chain, cache, net, &contract, &buyer, &seller, rec.as_ref().map(|r| r.channel_id.as_str()))
        .await?
        .ok_or("market_channel_none")?;
    Ok((contract, id, info))
}

pub async fn channel_request_close<C: Chain, T: Txs, S: Signer>(
    chain: &C,
    txs: &T,
    signer: &S,
    store: &Store,
    cache: &InfoCache,
    net: &Network,
    listing: &Listing,
) -> Result<Value, String> {
    let (contract, id, info) = open_channel_or_err(chain, signer, store, cache, net, listing).await?;
    if info.close_requested_at != 0 {
        return Err("market_channel_closing".into());
    }
    let net_label = super::market::network_label(net);
    let summary = format!(
        "API市場の前払いを締める申し出（{net_label}）\n提供者: {}\nチャネル: {id}\n預け入れ額: {} USDC\n申し出のあとはこの前払いでの新しい呼び出しはできません。猶予期間のあいだに売り手が使った分を受け取り、残りは猶予期間のあとに引き出せます。ガス代はあなたの負担です。",
        super::market::clean_text(&listing.provider_name, 80),
        usdc(info.deposit)
    );
    let hash = txs.send_one(net.chain_id, &contract, &calldata("requestClose(bytes32)", &[id_word(&id)?]), &summary).await?;
    cache.clear();
    Ok(json!({ "channelId": id, "txHash": hash, "status": "closing" }))
}

pub async fn channel_withdraw<C: Chain, T: Txs, S: Signer>(
    chain: &C,
    txs: &T,
    signer: &S,
    store: &Store,
    cache: &InfoCache,
    net: &Network,
    listing: &Listing,
    now: i64,
) -> Result<Value, String> {
    let (contract, id, info) = open_channel_or_err(chain, signer, store, cache, net, listing).await?;
    if info.close_requested_at == 0 {
        return Err("market_close_not_requested".into());
    }
    let challenge = challenge_seconds(chain, net, &contract).await?;
    if i64::try_from(info.close_requested_at.saturating_add(challenge)).unwrap_or(i64::MAX) > now {
        return Err("market_challenge_running".into());
    }
    let net_label = super::market::network_label(net);
    let summary = format!(
        "API市場の前払い残高の引き出し（{net_label}）\n提供者: {}\nチャネル: {id}\n戻る額（預け入れ全額）: {} USDC\n猶予期間が終わりました。売り手が締めなかった場合、預け入れ全額があなたへ戻ります。ガス代はあなたの負担です。",
        super::market::clean_text(&listing.provider_name, 80),
        usdc(info.deposit)
    );
    let hash = txs.send_one(net.chain_id, &contract, &calldata("withdraw(bytes32)", &[id_word(&id)?]), &summary).await?;
    cache.clear();
    let key = channel_key(net, &info.seller, &info.buyer);
    if let Ok(Some(rec)) = store.channel(&key) {
        if rec.channel_id == id {
            let _ = store.swap_channel(&key, Some(&rec), None);
        }
    }
    Ok(json!({ "channelId": id, "txHash": hash, "amountAtomic": info.deposit.to_string(), "status": "closed" }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::byok::market::{builtin_networks, splitter_for, ListedPrepaid};

    #[test]
    fn a_redeployed_contract_does_not_inherit_the_signed_amount() {
        let new = builtin_networks().into_iter().find(|n| n.chain_id == 43113).unwrap();
        let mut old = new.clone();
        old.channel = "0xd896c44acdfdff4d4dd1298b19c6a668c9e01c11".into();
        assert_ne!(old.channel, new.channel);
        assert_ne!(channel_key(&old, SELLER, BUYER), channel_key(&new, SELLER, BUYER));
    }

    const CONTRACT: &str = "0xa5e4707344b624a7217b7814da1b3611bf4b4559";
    const BUYER: &str = "0x9999999999999999999999999999999999999999";
    const SELLER: &str = "0x1234567890abcdef1234567890abcdef12345678";
    const FACTORY: &str = "0xfec216a319e9938cc61e2cf7f0836f09cd98cdd9";
    const USDC: &str = "0x5425890298aed601595a70ab815c96711a31bc65";

    fn net() -> Network {
        let n = builtin_networks().into_iter().find(|n| n.chain_id == 43113).unwrap();
        assert_eq!(n.channel, CONTRACT);
        n
    }

    fn bound() -> String {
        listing_id(&listing())
    }
    fn listing() -> Listing {
        Listing {
            id: Some("lst_1".into()),
            provider_name: "Example".into(),
            base_url: "https://api.example.com/v1".into(),
            network: "eip155:43113".into(),
            max_price_atomic: 10_000,
            prices: vec![],
            payee_address: splitter_for(FACTORY, SELLER).unwrap(),
            seller_address: SELLER.into(),
            prepaid: Some(ListedPrepaid { price_per_call_atomic: Some(10_000), channel_contract: None }),
            monthly: None,
        }
    }

    fn tmp(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("hub-market-{name}-{}", uuid::Uuid::new_v4()));
        Store::new(dir)
    }

    fn word(addr_or_num: &str) -> String {
        format!("{:0>64}", addr_or_num.trim_start_matches("0x"))
    }

    fn channel_result(buyer: &str, seller: &str, token: &str, deposit: u128, close: u64, status: u8) -> String {
        format!("0x{}{}{}{:064x}{:064x}{:064x}", word(buyer), word(seller), word(token), deposit, close, status)
    }

    struct MockChain {
        answers: Mutex<HashMap<String, String>>,
        calls: Mutex<Vec<String>>,
        logs: Mutex<Result<Vec<Log>, String>>,
    }
    impl MockChain {
        fn new() -> Self {
            MockChain { answers: Mutex::new(HashMap::new()), calls: Mutex::new(vec![]), logs: Mutex::new(Ok(vec![])) }
        }
        fn set(&self, to: &str, data: String, result: String) {
            self.answers.lock().unwrap().insert(format!("{to}|{data}"), result);
        }
        fn uint(v: u128) -> String {
            format!("0x{v:064x}")
        }
        fn channel(&self, id: &str, buyer: &str, deposit: u128, close: u64, status: u8) {
            self.set(CONTRACT, calldata("getChannel(bytes32)", &[id_word(id).unwrap()]), channel_result(buyer, SELLER, USDC, deposit, close, status));
        }
        /// Every receipt now says that this contract opened this channel.
        fn opened(&self, contract: &str, id: &str) {
            let event = hex(&keccak(b"Opened(bytes32,address,address,address,uint256,uint256)"));
            *self.logs.lock().unwrap() = Ok(vec![Log { address: contract.into(), topics: vec![event, id.into()] }]);
        }
        fn funded(&self, nonce: u128) {
            self.cap(1_000_000_000);
            self.nonce(nonce);
            self.set(USDC, calldata("balanceOf(address)", &[addr_word(BUYER).unwrap()]), Self::uint(9_000_000));
            self.set(USDC, calldata("allowance(address,address)", &[addr_word(BUYER).unwrap(), addr_word(CONTRACT).unwrap()]), Self::uint(9_000_000));
        }
        fn nonce(&self, n: u128) {
            self.set(CONTRACT, calldata("nextNonce(bytes32)", &[pair_key(BUYER, SELLER, USDC).unwrap()]), Self::uint(n));
        }
        fn cap(&self, v: u128) {
            self.set(CONTRACT, calldata("depositCap(address)", &[addr_word(USDC).unwrap()]), Self::uint(v));
        }
    }
    impl Chain for MockChain {
        async fn call(&self, _: u64, to: &str, data: &str) -> Result<String, String> {
            self.calls.lock().unwrap().push(format!("{to}|{data}"));
            self.answers.lock().unwrap().get(&format!("{to}|{data}")).cloned().ok_or_else(|| "mock_no_answer".to_owned())
        }
        async fn receipt_logs(&self, _: u64, tx: &str) -> Result<Vec<Log>, String> {
            self.calls.lock().unwrap().push(format!("logs|{tx}"));
            self.logs.lock().unwrap().clone()
        }
        async fn receipt_ok(&self, _: u64, _: &str) -> Result<Option<bool>, String> {
            Ok(Some(true))
        }
    }

    struct MockSigner {
        silent: Mutex<Vec<Value>>,
        confirmed: Mutex<u32>,
    }
    impl MockSigner {
        fn new() -> Self {
            MockSigner { silent: Mutex::new(vec![]), confirmed: Mutex::new(0) }
        }
    }
    impl Signer for MockSigner {
        async fn from_address(&self) -> Result<String, String> {
            Ok(BUYER.into())
        }
        async fn sign(&self, _: &str, _: &Value) -> Result<String, String> {
            *self.confirmed.lock().unwrap() += 1;
            Ok("0xconfirmed".into())
        }
        fn sign_silent(&self, typed: &Value, chain_id: u64, contract: &str) -> Result<String, String> {
            validate_voucher(typed, chain_id, contract)?;
            self.silent.lock().unwrap().push(typed.clone());
            Ok("0xsilent".into())
        }
    }

    struct MockTxs<'a> {
        chain: &'a MockChain,
        sent: Mutex<Vec<(Vec<(String, String)>, String)>>,
        after: Box<dyn Fn(&MockChain) + Send + Sync>,
    }
    impl Txs for MockTxs<'_> {
        async fn send_sequence(&self, _: u64, calls: &[(String, String)], summary: &str, sent: &(dyn Fn(&str) + Send + Sync)) -> Result<Vec<String>, String> {
            self.sent.lock().unwrap().push((calls.to_vec(), summary.to_owned()));
            let hashes: Vec<String> = calls.iter().enumerate().map(|(i, _)| format!("0x{:064x}", i + 1)).collect();
            hashes.iter().for_each(|h| sent(h));
            (self.after)(self.chain);
            Ok(hashes)
        }
        async fn send_one(&self, _: u64, to: &str, data: &str, summary: &str) -> Result<String, String> {
            self.sent.lock().unwrap().push((vec![(to.to_owned(), data.to_owned())], summary.to_owned()));
            (self.after)(self.chain);
            Ok(format!("0x{:064x}", 9))
        }
    }

    fn block<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    fn quote(over: Value) -> Value {
        let mut entry = json!({ "scheme": "hub-channel", "network": "eip155:43113", "asset": USDC, "payTo": SELLER, "amount": "2500",
            "maxTimeoutSeconds": 300, "extra": { "channelContract": CONTRACT, "seller": SELLER, "minDepositAtomic": "5000" } });
        for (k, v) in over.as_object().cloned().unwrap_or_default() {
            entry[k] = v;
        }
        json!([entry])
    }

    #[test]
    fn selectors_and_ids_match_known_values() {
        assert_eq!(&calldata("approve(address,uint256)", &[])[..10], "0x095ea7b3");
        assert_eq!(&calldata("balanceOf(address)", &[])[..10], "0x70a08231");
        assert_eq!(&calldata("allowance(address,address)", &[])[..10], "0xdd62ed3e");
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        assert_eq!(id.len(), 66);
        assert_ne!(id, channel_id_for(BUYER, SELLER, USDC, 1).unwrap());
        assert_eq!(parse_atomic(&json!("2500000")).unwrap(), 2_500_000);
        assert!(parse_atomic(&json!("0")).is_err() && parse_atomic(&json!("-1")).is_err() && parse_atomic(&json!(1.5)).is_err());
    }

    #[test]
    fn the_channel_table_leaves_mainnet_disabled_and_reads_the_public_mainnet_rpc() {
        let nets = builtin_networks();
        assert_eq!(channel_of(nets.iter().find(|n| n.chain_id == 43114).unwrap()), None);
        assert_eq!(rpc_urls(43114), vec!["https://api.avax.network/ext/bc/C/rpc".to_owned()]);
    }

    #[test]
    fn the_channel_table_pins_fuji_and_leaves_base_sepolia_disabled() {
        let nets = builtin_networks();
        assert_eq!(channel_of(nets.iter().find(|n| n.chain_id == 43113).unwrap()).as_deref(), Some(CONTRACT));
        assert_eq!(channel_of(nets.iter().find(|n| n.chain_id == 84532).unwrap()), None);
    }

    #[test]
    fn parse_channel_reads_the_static_struct() {
        let info = parse_channel(&channel_result(BUYER, SELLER, USDC, 5_000_000, 7, 1)).unwrap();
        assert_eq!((info.buyer.as_str(), info.seller.as_str(), info.token.as_str()), (BUYER, SELLER, USDC));
        assert_eq!((info.deposit, info.close_requested_at, info.status), (5_000_000, 7, 1));
        assert!(parse_channel("0x00").is_err());
        assert!(parse_channel(&channel_result(BUYER, SELLER, USDC, 1, 0, 3)).is_err());
    }

    #[test]
    fn only_the_canonical_voucher_can_be_signed_silently() {
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        let good = voucher_typed_data(43113, CONTRACT, &id, 2500);
        assert_eq!(validate_voucher(&good, 43113, CONTRACT).unwrap(), (id.clone(), 2500));
        let mut cases = vec![];
        let mut wrong_chain = good.clone();
        wrong_chain["domain"]["chainId"] = json!(1);
        cases.push(wrong_chain);
        let mut wrong_contract = good.clone();
        wrong_contract["domain"]["verifyingContract"] = json!(USDC);
        cases.push(wrong_contract);
        let mut wrong_name = good.clone();
        wrong_name["domain"]["name"] = json!("USD Coin");
        cases.push(wrong_name);
        let mut wrong_primary = good.clone();
        wrong_primary["primaryType"] = json!("TransferWithAuthorization");
        cases.push(wrong_primary);
        let mut extra_field = good.clone();
        extra_field["message"]["to"] = json!(SELLER);
        cases.push(extra_field);
        let mut extra_type = good.clone();
        extra_type["types"]["Other"] = json!([]);
        cases.push(extra_type);
        let mut bad_amount = good.clone();
        bad_amount["message"]["cumulativeAmount"] = json!("-1");
        cases.push(bad_amount);
        let mut salt = good.clone();
        salt["domain"]["salt"] = json!(id.clone());
        cases.push(salt);
        for case in cases {
            assert_eq!(validate_voucher(&case, 43113, CONTRACT).unwrap_err(), "market_voucher_refused", "{case}");
        }
        assert!(validate_voucher(&good, 43113, "0x0000000000000000000000000000000000000000").is_err());
        // The wallet's own EIP-3009 payload is never a voucher.
        assert!(validate_voucher(&json!({ "primaryType": "TransferWithAuthorization" }), 43113, CONTRACT).is_err());
    }

    /// A signer that, like the real wallet, judges a voucher itself (`sign_voucher`) and has no prompt-free `sign_silent`.
    struct LimitedSigner {
        seen: Mutex<Vec<(String, u128)>>,
        deny: bool,
    }
    impl Signer for LimitedSigner {
        async fn from_address(&self) -> Result<String, String> {
            Ok(BUYER.into())
        }
        async fn sign(&self, _: &str, _: &Value) -> Result<String, String> {
            Err("not_used".into())
        }
        async fn sign_voucher(&self, detail: &str, typed: &Value, chain_id: u64, contract: &str, price: u128) -> Result<String, String> {
            validate_voucher(typed, chain_id, contract)?;
            self.seen.lock().unwrap().push((detail.to_owned(), price));
            if self.deny { Err("wallet_user_rejected".into()) } else { Ok("0xvoucher".into()) }
        }
    }

    /// A voucher is a payment: the wallet is asked through `sign_voucher` with what this call costs (so the auto-approve limits and
    /// their count apply), the maximum charge is in the text it shows, and a refusal leaves the channel record untouched.
    #[test]
    fn a_voucher_goes_through_the_wallets_limits_with_the_maximum_charge_in_the_text() {
        let chain = MockChain::new();
        let store = tmp("voucher-limits");
        let cache = InfoCache::default();
        let (net, listing) = (net(), listing());
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        chain.channel(&id, BUYER, 5_000, 0, 1);
        let key = channel_key(&net, SELLER, BUYER);
        store.set_channel(&key, ChannelRec { channel_id: id.clone(), last_signed: "0".into(), v: 1, listing: bound().into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let ask = |signer: &LimitedSigner| block(plans.channel_payment(signer, &listing, &net, &quote(json!({})), 10_000, BUYER));
        let refuses = LimitedSigner { seen: Mutex::new(vec![]), deny: true };
        assert_eq!(ask(&refuses).err().as_deref(), Some("wallet_user_rejected"));
        assert_eq!(store.channel(&key).unwrap().unwrap().last_signed, "0", "a refused voucher advances nothing");
        let allows = LimitedSigner { seen: Mutex::new(vec![]), deny: false };
        let pay = ask(&allows).unwrap().unwrap();
        assert_eq!((pay.price, pay.cumulative), (2_500, 2_500));
        let seen = allows.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].1, 2_500, "the limits judge the price of this call, not the cumulative amount");
        assert!(seen[0].0.contains("最大の請求額") && seen[0].0.contains("原子単位 2500"), "{}", seen[0].0);
        // a signer without `sign_voucher` falls back to its own `sign_silent`, which refuses by default
        struct Bare;
        impl Signer for Bare {
            async fn from_address(&self) -> Result<String, String> {
                Ok(BUYER.into())
            }
            async fn sign(&self, _: &str, _: &Value) -> Result<String, String> {
                Err("not_used".into())
            }
        }
        assert_eq!(block(plans.channel_payment(&Bare, &listing, &net, &quote(json!({})), 10_000, BUYER)).err().as_deref(), Some("market_silent_signing_unavailable"));
    }

    #[test]
    fn a_voucher_is_signed_silently_advances_and_never_passes_the_deposit() {
        let chain = MockChain::new();
        let store = tmp("voucher");
        let cache = InfoCache::default();
        let signer = MockSigner::new();
        let (net, listing) = (net(), listing());
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        chain.channel(&id, BUYER, 5_000, 0, 1);
        store.set_channel(&channel_key(&net, SELLER, BUYER), ChannelRec { channel_id: id.clone(), last_signed: "0".into(), v: 1, listing: bound().into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };

        let first = block(plans.channel_payment(&signer, &listing, &net, &quote(json!({})), 10_000, BUYER)).unwrap().unwrap();
        assert_eq!((first.cumulative, first.remaining), (2_500, 2_500));
        let sent: Value = serde_json::from_slice(&B64.decode(&first.header).unwrap()).unwrap();
        assert_eq!((sent["channelId"].as_str().unwrap(), sent["cumulativeAmount"].as_str().unwrap(), sent["signature"].as_str().unwrap()), (id.as_str(), "2500", "0xsilent"));
        assert_eq!(*signer.confirmed.lock().unwrap(), 0);
        plans.reserve(&first).unwrap();
        assert_eq!(store.channel(&channel_key(&net, SELLER, BUYER)).unwrap().unwrap().last_signed, "2500", "stored before it is sent");
        // The reply was lost: the same voucher again, and a new one only after the seller says that it had arrived.
        let same = block(plans.channel_payment(&signer, &listing, &net, &quote(json!({})), 10_000, BUYER)).unwrap().unwrap();
        assert_eq!((same.cumulative, same.again, same.remaining), (2_500, true, 2_500));
        plans.reserve(&same).unwrap();
        plans.arrived_before(&same).unwrap();
        assert!(plans.reserve(&same).is_err(), "not a third time");
        let second = block(plans.channel_payment(&signer, &listing, &net, &quote(json!({})), 10_000, BUYER)).unwrap().unwrap();
        assert_eq!((second.cumulative, second.remaining), (5_000, 0));
        plans.reserve(&second).unwrap();
        assert!(plans.reserve(&first).is_err(), "never goes backwards");
        assert_eq!(store.channel(&channel_key(&net, SELLER, BUYER)).unwrap().unwrap().last_signed, "5000");
        plans.served(&second);
        // Deposit exhausted: no voucher, fall through to the confirmed exact flow.
        assert!(block(plans.channel_payment(&signer, &listing, &net, &quote(json!({})), 10_000, BUYER)).unwrap().is_none());
        assert_eq!(signer.silent.lock().unwrap().len(), 3);
    }

    #[test]
    fn a_channel_record_is_bound_to_listing_id_seller_and_base_origin() {
        let chain = MockChain::new();
        let store = tmp("origin-bind");
        let cache = InfoCache::default();
        let signer = MockSigner::new();
        let net = net();
        let key = channel_key(&net, SELLER, BUYER);
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        chain.channel(&id, BUYER, 100_000, 0, 1);
        store.set_channel(&key, ChannelRec { channel_id: id.clone(), last_signed: "0".into(), v: 1, listing: bound().into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let ask = |l: &Listing| block(plans.channel_payment(&signer, l, &net, &quote(json!({})), 10_000, BUYER));
        assert!(ask(&listing()).unwrap().is_some(), "the listing it was opened for");
        let mut moved = listing();
        moved.base_url = "https://evil.example.net/v1".into();
        assert!(ask(&moved).unwrap().is_none(), "same id, other origin");
        assert!(plans.usable_channel(&moved, &net, &quote(json!({})), BUYER).unwrap().is_none());
        let mut sameorigin = listing();
        sameorigin.base_url = "HTTPS://API.example.com/v2/".into();
        let mut other = SELLER.to_owned();
        other.replace_range(2..4, "ff");
        let mut reseller = listing();
        reseller.seller_address = other;
        assert!(ask(&reseller).is_err() || ask(&reseller).unwrap().is_none(), "other seller");
        assert_eq!(signer.silent.lock().unwrap().len(), 1, "only the first call signed");
    }

    #[test]
    fn a_channel_rests_after_three_unserved_vouchers_and_a_served_one_resets() {
        let chain = MockChain::new();
        let store = tmp("rest");
        let cache = InfoCache::default();
        let signer = MockSigner::new();
        let (net, listing) = (net(), listing());
        let key = channel_key(&net, SELLER, BUYER);
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        chain.channel(&id, BUYER, 100_000, 0, 1);
        store.set_channel(&key, ChannelRec { channel_id: id.clone(), last_signed: "0".into(), v: 1, listing: bound().into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let ask = || block(plans.channel_payment(&signer, &listing, &net, &quote(json!({})), 10_000, BUYER));
        let next = || ask().unwrap();
        for _ in 0..2 {
            plans.reserve(&next().unwrap()).unwrap();
        }
        let third = next().unwrap();
        plans.reserve(&third).unwrap();
        assert_eq!(ask().err().as_deref(), Some("market_channel_resting"), "three in a row");
        let mut rec = store.channel(&key).unwrap().unwrap();
        rec.failed_at -= FAILURE_REST_SECONDS;
        store.set_channel(&key, rec).unwrap();
        let fourth = next().expect("rested");
        assert_eq!((fourth.cumulative, fourth.again), (2_500, true), "the same promise, however often");
        plans.reserve(&fourth).unwrap();
        assert_eq!(ask().err().as_deref(), Some("market_channel_resting"), "still failing");
        plans.served(&fourth);
        assert_eq!(next().unwrap().cumulative, 5_000);
    }

    #[test]
    fn no_voucher_is_signed_below_the_sellers_smallest_deposit_or_with_a_damaged_record() {
        let chain = MockChain::new();
        let store = tmp("smallest");
        let cache = InfoCache::default();
        let signer = MockSigner::new();
        let (net, listing) = (net(), listing());
        let key = channel_key(&net, SELLER, BUYER);
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        chain.channel(&id, BUYER, 5_000, 0, 1);
        store.set_channel(&key, ChannelRec { channel_id: id.clone(), last_signed: "0".into(), v: 1, listing: bound().into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let ask = |min: &str| block(plans.channel_payment(&signer, &listing, &net, &quote(json!({ "extra": { "channelContract": CONTRACT, "seller": SELLER, "minDepositAtomic": min } })), 10_000, BUYER));
        assert!(ask("5001").unwrap().is_none());
        assert!(ask("5000").unwrap().is_some());
        store.set_channel(&key, ChannelRec { channel_id: id, last_signed: "x".into(), v: 1, listing: bound().into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
        assert_eq!(ask("1").err().as_deref(), Some("market_channel_record_missing"));
    }

    #[test]
    fn a_channel_without_a_local_record_is_shown_but_never_used_or_topped_up() {
        let chain = MockChain::new();
        let store = tmp("norecord");
        let cache = InfoCache::default();
        let signer = MockSigner::new();
        let (net, listing) = (net(), listing());
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        chain.nonce(1);
        chain.cap(5_000_000);
        chain.set(CONTRACT, calldata("challengePeriod()", &[]), MockChain::uint(86_400));
        chain.channel(&id, BUYER, 5_000, 0, 1);
        let s = block(channel_status(&chain, &signer, &store, &cache, &net, &listing)).unwrap();
        assert_eq!((s["status"].as_str(), s["depositAtomic"].as_str(), s["usable"].as_bool()), (Some("open"), Some("5000"), Some(false)));
        assert!(s["spentAtomic"].is_null() && s["remainingAtomic"].is_null());
        assert!(store.channel(&channel_key(&net, SELLER, BUYER)).unwrap().is_none(), "looking must not start a record at zero");
        let txs = MockTxs { chain: &chain, sent: Mutex::new(vec![]), after: Box::new(|_| {}) };
        assert_eq!(block(channel_open(&chain, &txs, &signer, &store, &cache, &net, &listing, 1_000)).err().as_deref(), Some("market_channel_record_missing"));
        // It can still be closed.
        assert_eq!(block(channel_request_close(&chain, &txs, &signer, &store, &cache, &net, &listing)).unwrap()["status"], "closing");
    }

    #[test]
    fn a_pending_payment_is_kept_once_and_an_unreadable_file_is_not_empty() {
        let store = tmp("pending");
        let rec = PendingRec { header: "h".into(), key: "k".into(), valid_before: 5, ..Default::default() };
        assert_eq!(store.pending("a").unwrap(), None);
        store.add_pending("a", rec.clone()).unwrap();
        assert_eq!(store.add_pending("a", PendingRec::default()).unwrap_err(), "market_payment_unresolved");
        store.clear_pending("a", &PendingRec::default()).unwrap();
        assert_eq!(store.pending("a").unwrap(), Some(rec.clone()), "only exactly this payment is removed");
        store.clear_pending("a", &rec).unwrap();
        assert_eq!(store.pending("a").unwrap(), None);
        std::fs::write(store.dir.join("market-pending.json"), "{").unwrap();
        assert_eq!(store.can_pay().unwrap_err(), "market_store_unavailable");
        assert_eq!(store.add_pending("a", rec).unwrap_err(), "market_store_unavailable");
    }

    #[test]
    fn an_unusable_channel_falls_through_and_a_bad_quote_entry_is_refused() {
        let store = tmp("fall");
        let cache = InfoCache::default();
        let signer = MockSigner::new();
        let (net, listing) = (net(), listing());
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        let key = channel_key(&net, SELLER, BUYER);
        let run = |chain: &MockChain, q: Value| {
            cache.clear();
            let plans = PayPlans { chain, store: &store, cache: &cache };
            block(plans.channel_payment(&signer, &listing, &net, &q, 10_000, BUYER))
        };
        let chain = MockChain::new();
        // No stored channel: not even a chain read.
        assert!(run(&chain, quote(json!({}))).unwrap().is_none());
        assert!(chain.calls.lock().unwrap().is_empty());
        store.set_channel(&key, ChannelRec { channel_id: id.clone(), last_signed: "0".into(), v: 1, listing: bound().into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
        // Other buyer, closing, closed, none.
        for (buyer, close, status) in [("0x8888888888888888888888888888888888888888", 0, 1), (BUYER, 5, 1), (BUYER, 0, 2), (BUYER, 0, 0)] {
            let c = MockChain::new();
            c.channel(&id, buyer, 5_000, close, status);
            assert!(run(&c, quote(json!({}))).unwrap().is_none(), "{buyer} {close} {status}");
        }
        let good = MockChain::new();
        good.channel(&id, BUYER, 5_000, 0, 1);
        // No hub-channel entry in the quote.
        assert!(run(&good, json!([{ "scheme": "exact" }])).unwrap().is_none());
        let bad = [
            (json!({ "extra": { "channelContract": "0x1111111111111111111111111111111111111111", "seller": SELLER } }), "market_channel_mismatch"),
            (json!({ "extra": { "seller": SELLER } }), "market_channel_mismatch"),
            (json!({ "asset": "0x036cbd53842c5426634e7929541ec2318f3dcf7e" }), "market_asset_mismatch"),
            (json!({ "payTo": "0x1111111111111111111111111111111111111111" }), "market_seller_mismatch"),
            (json!({ "extra": { "channelContract": CONTRACT, "seller": "0x1111111111111111111111111111111111111111" } }), "market_seller_mismatch"),
            (json!({ "amount": "10001" }), "market_over_listed_max"),
            (json!({ "amount": "0" }), "market_quote_invalid"),
            (json!({ "amount": "x" }), "market_quote_invalid"),
        ];
        for (over, code) in bad {
            assert_eq!(run(&good, quote(over)).err().as_deref(), Some(code));
        }
        assert!(signer.silent.lock().unwrap().is_empty());
        // The listing's own claims can only lower the price or contradict the contract.
        let mut cheaper = listing.clone();
        cheaper.prepaid = Some(ListedPrepaid { price_per_call_atomic: Some(1_000), channel_contract: None });
        let plans = PayPlans { chain: &good, store: &store, cache: &cache };
        assert_eq!(block(plans.channel_payment(&signer, &cheaper, &net, &quote(json!({})), 10_000, BUYER)).err().as_deref(), Some("market_over_listed_max"));
        let mut other = listing.clone();
        other.prepaid = Some(ListedPrepaid { price_per_call_atomic: Some(10_000), channel_contract: Some("0x1111111111111111111111111111111111111111".into()) });
        assert_eq!(block(plans.channel_payment(&signer, &other, &net, &quote(json!({})), 10_000, BUYER)).err().as_deref(), Some("market_channel_mismatch"));
        // The caller's own maximum.
        assert_eq!(block(plans.channel_payment(&signer, &listing, &net, &quote(json!({})), 1_000, BUYER)).err().as_deref(), Some("market_over_requested_max"));
    }

    #[test]
    fn a_channel_is_used_only_by_its_own_listing_and_never_above_the_approved_price() {
        let store = tmp("bound");
        let cache = InfoCache::default();
        let signer = MockSigner::new();
        let (net, own) = (net(), listing());
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        let key = channel_key(&net, SELLER, BUYER);
        let chain = MockChain::new();
        chain.channel(&id, BUYER, 50_000_000, 0, 1);
        let plans = PayPlans { chain: &chain, store: &store, cache: &cache };
        let pay = |l: &Listing, amount: &str, cap: u128| {
            cache.clear();
            block(plans.channel_payment(&signer, l, &net, &quote(json!({ "amount": amount })), cap, BUYER))
        };
        let rec = |extra: ChannelRec| ChannelRec { channel_id: id.clone(), last_signed: "0".into(), v: 1, ..extra };
        // Opened for lst_1 at 0.01 USDC.
        store.set_channel(&key, rec(ChannelRec { listing: bound().into(), price_atomic: "10000".into(), ..Default::default() })).unwrap();
        assert!(pay(&own, "10000", 10_000_000).unwrap().is_some());
        // Another listing of the same seller, with no prepaid price and a 10 USDC cap: no voucher.
        let mut other = Listing { id: Some("lst_2".into()), max_price_atomic: 10_000_000, prepaid: None, ..own.clone() };
        assert!(pay(&other, "10000000", 10_000_000).unwrap().is_none());
        assert!(plans.usable_channel(&other, &net, &json!([{ "scheme": "hub-channel", "network": net.id }]), BUYER).unwrap().is_none());
        // Another listing that does advertise prepaid is still not the channel's own listing.
        other.prepaid = Some(ListedPrepaid { price_per_call_atomic: Some(10_000_000), channel_contract: None });
        assert!(pay(&other, "10000000", 10_000_000).unwrap().is_none());
        // The channel's own listing raising its advertised price cannot raise what was approved.
        let mut dearer = own.clone();
        dearer.max_price_atomic = 10_000_000;
        dearer.prepaid = Some(ListedPrepaid { price_per_call_atomic: Some(2_000_000), channel_contract: None });
        assert_eq!(pay(&dearer, "2000000", 10_000_000).err().as_deref(), Some("market_over_approved_price"));
        assert!(signer.silent.lock().unwrap().len() == 1, "only the first call signed");
        // Records written before the binding existed, or with a damaged price, sign nothing.
        for old in [ChannelRec::default(), ChannelRec { listing: bound().into(), ..Default::default() }, ChannelRec { listing: bound().into(), price_atomic: "x".into(), ..Default::default() }] {
            store.set_channel(&key, rec(old)).unwrap();
            assert!(pay(&own, "10000", 10_000_000).unwrap().is_none());
        }
        assert_eq!(signer.silent.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_channel_opens_only_for_a_listing_with_a_price_and_a_top_up_binds_an_old_record() {
        let (net, signer) = (net(), MockSigner::new());
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        let key = channel_key(&net, SELLER, BUYER);
        let topup = MockChain::new();
        topup.cap(5_000_000);
        topup.nonce(1);
        topup.set(USDC, calldata("balanceOf(address)", &[addr_word(BUYER).unwrap()]), MockChain::uint(9_000_000));
        topup.set(USDC, calldata("allowance(address,address)", &[addr_word(BUYER).unwrap(), addr_word(CONTRACT).unwrap()]), MockChain::uint(9_000_000));
        topup.channel(&id, BUYER, 4_000_000, 0, 1);
        // No advertised price: nothing is opened or topped up.
        let store = tmp("noprice");
        let mut free = listing();
        free.prepaid = None;
        let txs = MockTxs { chain: &topup, sent: Mutex::new(vec![]), after: Box::new(|_| {}) };
        assert_eq!(block(channel_open(&topup, &txs, &signer, &store, &InfoCache::default(), &net, &free, 1_000_000)).err().as_deref(), Some("market_prepaid_not_offered"));
        assert!(txs.sent.lock().unwrap().is_empty());
        // A record bound to another listing is not topped up from this one.
        store.set_channel(&key, ChannelRec { channel_id: id.clone(), last_signed: "0".into(), v: 1, listing: "id:lst_9".into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
        assert_eq!(block(channel_open(&topup, &txs, &signer, &store, &InfoCache::default(), &net, &listing(), 1_000_000)).err().as_deref(), Some("market_channel_other_listing"));
        assert!(txs.sent.lock().unwrap().is_empty());
        // An old record (no binding) is bound by the top-up the user confirms.
        store.set_channel(&key, ChannelRec { channel_id: id.clone(), last_signed: "700".into(), v: 1, ..Default::default() }).unwrap();
        let after = id.clone();
        let txs = MockTxs { chain: &topup, sent: Mutex::new(vec![]), after: Box::new(move |c| c.channel(&after, BUYER, 5_000_000, 0, 1)) };
        block(channel_open(&topup, &txs, &signer, &store, &InfoCache::default(), &net, &listing(), 1_000_000)).unwrap();
        let rec = store.channel(&key).unwrap().unwrap();
        assert_eq!((rec.listing.as_str(), rec.price_atomic.as_str(), rec.last_signed.as_str()), (bound().as_str(), "10000", "700"));
    }

    #[test]
    fn open_confirms_once_for_approve_and_open_then_stores_the_channel() {
        let chain = MockChain::new();
        let store = tmp("open");
        let cache = InfoCache::default();
        let signer = MockSigner::new();
        let (net, listing) = (net(), listing());
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        chain.cap(1_000_000_000);
        chain.nonce(0);
        chain.set(USDC, calldata("balanceOf(address)", &[addr_word(BUYER).unwrap()]), MockChain::uint(9_000_000));
        chain.set(USDC, calldata("allowance(address,address)", &[addr_word(BUYER).unwrap(), addr_word(CONTRACT).unwrap()]), MockChain::uint(0));
        let after_id = id.clone();
        let txs = MockTxs { chain: &chain, sent: Mutex::new(vec![]), after: Box::new(move |c| {
            c.channel(&after_id, BUYER, 2_000_000, 0, 1);
            c.opened(CONTRACT, &after_id);
        }) };
        let out = block(channel_open(&chain, &txs, &signer, &store, &cache, &net, &listing, 2_000_000)).unwrap();
        assert_eq!((out["channelId"].as_str().unwrap(), out["action"].as_str().unwrap(), out["depositAtomic"].as_str().unwrap()), (id.as_str(), "open", "2000000"));
        assert_eq!(out["txHashes"].as_array().unwrap().len(), 2);
        let sent = txs.sent.lock().unwrap();
        assert_eq!(sent.len(), 1, "one confirmation");
        let calls = &sent[0].0;
        assert_eq!((calls[0].0.as_str(), &calls[0].1[..10]), (USDC, "0x095ea7b3"));
        assert_eq!(calls[1].0, CONTRACT);
        assert!(sent[0].1.contains("2 USDC") && sent[0].1.contains("1回あたりの承認単価: 0.01 USDC") && sent[0].1.contains(CONTRACT));
        assert_eq!(store.channel(&channel_key(&net, SELLER, BUYER)).unwrap().unwrap(), ChannelRec { channel_id: id, last_signed: "0".into(), v: 1, listing: bound().into(), price_atomic: "10000".into(), ..Default::default() });
    }

    struct FailingTxs<'a>(&'a str, Box<dyn Fn() + Send + Sync + 'a>);
    impl Txs for FailingTxs<'_> {
        async fn send_sequence(&self, _: u64, calls: &[(String, String)], _: &str, sent: &(dyn Fn(&str) + Send + Sync)) -> Result<Vec<String>, String> {
            (self.1)();
            if self.0 == "lost" {
                calls.iter().enumerate().for_each(|(i, _)| sent(&format!("0x{:064x}", i + 7)));
            }
            Err(self.0.to_owned())
        }
        async fn send_one(&self, _: u64, _: &str, _: &str, _: &str) -> Result<String, String> {
            Err(self.0.to_owned())
        }
    }

    #[test]
    fn a_record_becomes_usable_only_by_this_devices_own_opened_event() {
        let (net, listing, signer) = (net(), listing(), MockSigner::new());
        let key = channel_key(&net, SELLER, BUYER);
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        let other = channel_id_for(BUYER, SELLER, USDC, 1).unwrap();
        let cache = InfoCache::default();
        // While the wallet is open, the record is there and cannot be used.
        let chain = MockChain::new();
        chain.funded(0);
        chain.channel(&id, "0x0000000000000000000000000000000000000000", 0, 0, 0);
        let store = tmp("prov");
        let look = || assert!(Store::new(store.dir.clone()).channel(&key).unwrap().is_some_and(|r| r.v == 1 && r.provisional && !r.usable()));
        let open = |txs: &FailingTxs<'_>| block(channel_open(&chain, txs, &signer, &store, &cache, &net, &listing, 1_000)).err();
        assert_eq!(open(&FailingTxs("market_tx_pending", Box::new(look))).as_deref(), Some("market_tx_pending"));
        look(); // any failure but a rejection leaves it, across a restart too
        assert_eq!(open(&FailingTxs("wallet_user_rejected", Box::new(look))).as_deref(), Some("wallet_user_rejected"));
        assert!(store.channel(&key).unwrap().is_none());
        // Rejected, but another record was written meanwhile: that one stays.
        let newer = ChannelRec { v: 1, channel_id: id.clone(), last_signed: "5".into(), listing: bound().into(), price_atomic: "10000".into(), ..Default::default() };
        open(&FailingTxs("wallet_user_rejected", Box::new(|| store.set_channel(&key, newer.clone()).unwrap())));
        assert_eq!(store.channel(&key).unwrap(), Some(newer));
        // No event, another channel's, another contract's: the money is there, but the record stays unusable.
        for (contract, opened) in [(None, &id), (Some(CONTRACT), &other), (Some(USDC), &id)] {
            let chain = MockChain::new();
            chain.funded(0);
            let store = tmp("prov-event");
            let after_id = id.clone();
            let opened = opened.clone();
            let txs = MockTxs { chain: &chain, sent: Mutex::new(vec![]), after: Box::new(move |c| {
                c.channel(&after_id, BUYER, 1_000, 0, 1);
                c.nonce(1);
                if let Some(contract) = contract {
                    c.opened(contract, &opened);
                }
            }) };
            assert_eq!(block(channel_open(&chain, &txs, &signer, &store, &cache, &net, &listing, 1_000)).err().as_deref(), Some("market_channel_not_confirmed"));
            assert!(store.channel(&key).unwrap().unwrap().provisional);
            assert!(chain.calls.lock().unwrap().contains(&format!("logs|0x{:064x}", 1)), "its own open transaction");
            // It is shown, not topped up, and can be closed and withdrawn.
            chain.set(CONTRACT, calldata("challengePeriod()", &[]), MockChain::uint(10));
            let s = block(channel_status(&chain, &signer, &store, &cache, &net, &listing)).unwrap();
            assert_eq!((s["status"].as_str(), s["usable"].as_bool(), s["remainingAtomic"].is_null()), (Some("open"), Some(false), true));
            assert_eq!(block(channel_open(&chain, &txs, &signer, &store, &cache, &net, &listing, 1_000)).err().as_deref(), Some("market_channel_record_missing"));
            assert_eq!(block(channel_request_close(&chain, &txs, &signer, &store, &cache, &net, &listing)).unwrap()["status"], "closing");
            chain.channel(&id, BUYER, 1_000, 5, 1);
            assert_eq!(block(channel_withdraw(&chain, &txs, &signer, &store, &cache, &net, &listing, 100)).unwrap()["status"], "closed");
            assert!(store.channel(&key).unwrap().is_none());
        }
    }

    #[test]
    fn an_open_that_was_not_seen_to_land_is_taken_up_later() {
        let (net, listing, signer) = (net(), listing(), MockSigner::new());
        let key = channel_key(&net, SELLER, BUYER);
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        let other = channel_id_for(BUYER, SELLER, USDC, 1).unwrap();
        let cache = InfoCache::default();
        let lost = FailingTxs("lost", Box::new(|| {}));
        for by_status in [true, false] {
            let chain = MockChain::new();
            chain.funded(0);
            chain.set(USDC, calldata("allowance(address,address)", &[addr_word(BUYER).unwrap(), addr_word(CONTRACT).unwrap()]), MockChain::uint(0));
            chain.set(CONTRACT, calldata("challengePeriod()", &[]), MockChain::uint(10));
            chain.channel(&id, "0x0000000000000000000000000000000000000000", 0, 0, 0);
            *chain.logs.lock().unwrap() = Err("market_tx_pending".into());
            let dir = tmp("late-open").dir;
            let store = Store::new(dir.clone());
            let open = || block(channel_open(&chain, &lost, &signer, &store, &cache, &net, &listing, 1_000)).err();
            let status = || block(channel_status(&chain, &signer, &Store::new(dir.clone()), &cache, &net, &listing)).unwrap();
            assert_eq!(open().as_deref(), Some("lost"));
            let rec = store.channel(&key).unwrap().unwrap();
            assert_eq!((rec.open_tx, rec.provisional), (format!("0x{:064x}", 8), true), "the open, not the approve");
            assert_eq!(open().as_deref(), Some("market_tx_pending"), "not sent again while it may land");
            // It lands. The same check as right after opening: contract, event and channel.
            chain.nonce(1);
            chain.channel(&id, BUYER, 1_000, 0, 1);
            for (contract, opened) in [(CONTRACT, &other), (USDC, &id)] {
                chain.opened(contract, opened);
                assert_eq!(status()["usable"], false);
                assert_eq!(open().as_deref(), Some("market_channel_record_missing"));
            }
            chain.opened(CONTRACT, &id);
            if by_status {
                assert_eq!((status()["usable"].as_bool(), status()["spentAtomic"].as_str()), (Some(true), Some("0")));
            } else {
                assert_eq!(open().as_deref(), Some("lost"), "a top-up, as the channel is this device's");
            }
            assert!(chain.calls.lock().unwrap().contains(&format!("logs|0x{:064x}", 8)));
            let rec = store.channel(&key).unwrap().unwrap();
            assert_eq!(rec, ChannelRec { v: 1, channel_id: id.clone(), last_signed: "0".into(), listing: bound().into(), price_atomic: "10000".into(), ..Default::default() });
            // Only exactly the record that was looked at is replaced.
            let seen = ChannelRec { provisional: true, open_tx: "0x8".into(), ..rec.clone() };
            store.set_channel(&key, ChannelRec { last_signed: "900".into(), ..rec }).unwrap();
            let now = block(promote(&chain, &store, &net, CONTRACT, &key, Some(seen.clone()), 1)).unwrap();
            assert_eq!((now.last_signed.as_str(), store.channel(&key).unwrap().unwrap().last_signed.as_str()), ("900", "900"));
            // Without a stored hash it stays unusable.
            store.set_channel(&key, ChannelRec { open_tx: String::new(), ..seen }).unwrap();
            assert_eq!(status()["usable"], false);
            assert!(store.channel(&key).unwrap().unwrap().provisional);
        }
        // One that never lands does not hold the next one up forever.
        let chain = MockChain::new();
        chain.funded(0);
        chain.channel(&id, "0x0000000000000000000000000000000000000000", 0, 0, 0);
        let store = tmp("dropped-open");
        store.set_channel(&key, ChannelRec { v: 1, provisional: true, channel_id: id, last_signed: "0".into(), open_tx: "0x8".into(), opened_at: now_secs() - OPEN_WAIT_SECONDS, listing: bound().into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
        assert_eq!(block(channel_open(&chain, &lost, &signer, &store, &cache, &net, &listing, 1_000)).err().as_deref(), Some("lost"));
    }

    #[test]
    fn an_open_channel_record_is_never_replaced() {
        let (net, listing, signer) = (net(), listing(), MockSigner::new());
        let key = channel_key(&net, SELLER, BUYER);
        let (old, new) = (channel_id_for(BUYER, SELLER, USDC, 0).unwrap(), channel_id_for(BUYER, SELLER, USDC, 1).unwrap());
        let cache = InfoCache::default();
        let rec = ChannelRec { v: 1, channel_id: old.clone(), last_signed: "700".into(), listing: bound().into(), price_atomic: "10000".into(), ..Default::default() };
        let none = |_: &MockChain| {};
        // A node that does not know the channel yet, or knows it under this nonce again.
        for nonce in [0, 1] {
            let chain = MockChain::new();
            chain.funded(nonce);
            chain.channel(&old, "0x0000000000000000000000000000000000000000", 0, 0, 0);
            let store = tmp("keep");
            store.set_channel(&key, rec.clone()).unwrap();
            let txs = MockTxs { chain: &chain, sent: Mutex::new(vec![]), after: Box::new(none) };
            assert_eq!(block(channel_open(&chain, &txs, &signer, &store, &cache, &net, &listing, 1_000)).err().as_deref(), Some("market_channel_not_confirmed"));
            assert_eq!((store.channel(&key).unwrap(), txs.sent.lock().unwrap().len()), (Some(rec.clone()), 0));
        }
        // A voucher signed while the top-up waits for the wallet is not lost.
        let chain = MockChain::new();
        chain.funded(1);
        chain.channel(&old, BUYER, 5_000, 0, 1);
        let store = tmp("keep-topup");
        store.set_channel(&key, rec.clone()).unwrap();
        let dir = store.dir.clone();
        let (k, id) = (key.clone(), old.clone());
        let txs = MockTxs { chain: &chain, sent: Mutex::new(vec![]), after: Box::new(move |c| {
            c.channel(&id, BUYER, 6_000, 0, 1);
            Store::new(dir.clone()).update_channel(&k, |r| { r.last_signed = "900".into(); Ok(()) }).unwrap();
        }) };
        block(channel_open(&chain, &txs, &signer, &store, &cache, &net, &listing, 1_000)).unwrap();
        assert_eq!(store.channel(&key).unwrap().unwrap().last_signed, "900");
        // Closed on chain: a new one may take its place.
        let chain = MockChain::new();
        chain.funded(1);
        chain.channel(&old, BUYER, 5_000, 0, 2);
        let after_id = new.clone();
        let txs = MockTxs { chain: &chain, sent: Mutex::new(vec![]), after: Box::new(move |c| {
            c.channel(&after_id, BUYER, 1_000, 0, 1);
            c.opened(CONTRACT, &after_id);
        }) };
        block(channel_open(&chain, &txs, &signer, &store, &cache, &net, &listing, 1_000)).unwrap();
        let now = store.channel(&key).unwrap().unwrap();
        assert_eq!((now.channel_id.as_str(), now.last_signed.as_str(), now.usable()), (new.as_str(), "0", true));
    }

    #[test]
    fn open_refuses_over_cap_low_balance_and_a_closing_channel_and_skips_approve_when_allowed() {
        let (net, listing) = (net(), listing());
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        let signer = MockSigner::new();
        let base = |nonce: u128, balance: u128, allowance: u128| {
            let c = MockChain::new();
            c.cap(5_000_000);
            c.nonce(nonce);
            c.set(USDC, calldata("balanceOf(address)", &[addr_word(BUYER).unwrap()]), MockChain::uint(balance));
            c.set(USDC, calldata("allowance(address,address)", &[addr_word(BUYER).unwrap(), addr_word(CONTRACT).unwrap()]), MockChain::uint(allowance));
            c
        };
        let none = |_: &MockChain| {};
        let try_open = |c: &MockChain, amount: u128| {
            let store = tmp("refuse");
            let cache = InfoCache::default();
            let txs = MockTxs { chain: c, sent: Mutex::new(vec![]), after: Box::new(none) };
            let r = block(channel_open(c, &txs, &signer, &store, &cache, &net, &listing, amount));
            let n = txs.sent.lock().unwrap().len();
            (r, n)
        };
        assert_eq!(try_open(&base(0, 9_000_000, 0), 5_000_001).0.err().as_deref(), Some("market_deposit_cap_exceeded"));
        assert_eq!(try_open(&base(0, 1_000, 0), 2_000_000).0.err().as_deref(), Some("market_insufficient_balance"));
        let closing = base(1, 9_000_000, 0);
        closing.channel(&id, BUYER, 1_000_000, 5, 1);
        let (r, sent) = try_open(&closing, 1_000_000);
        assert_eq!((r.err().as_deref(), sent), (Some("market_channel_closing"), 0));
        // Existing channel + enough allowance: a single topUp call, cap counts the existing deposit.
        let topup = base(1, 9_000_000, 9_000_000);
        topup.channel(&id, BUYER, 4_000_000, 0, 1);
        let after_id = id.clone();
        let store = tmp("topup");
        assert_eq!(try_open(&topup, 1_000_000).0.err().as_deref(), Some("market_channel_record_missing"));
        store.set_channel(&channel_key(&net, SELLER, BUYER), ChannelRec { channel_id: id.clone(), last_signed: "700".into(), failures: 3, failed_at: now_secs(), v: 1, listing: bound().into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
        let cache = InfoCache::default();
        let idle = MockTxs { chain: &topup, sent: Mutex::new(vec![]), after: Box::new(none) };
        assert_eq!(block(channel_open(&topup, &idle, &signer, &store, &cache, &net, &listing, 1_000_001)).err().as_deref(), Some("market_deposit_cap_exceeded"));
        let txs = MockTxs { chain: &topup, sent: Mutex::new(vec![]), after: Box::new(move |c| c.channel(&after_id, BUYER, 5_000_000, 0, 1)) };
        let out = block(channel_open(&topup, &txs, &signer, &store, &cache, &net, &listing, 1_000_000)).unwrap();
        assert_eq!((out["action"].as_str().unwrap(), out["depositAtomic"].as_str().unwrap()), ("topUp", "5000000"));
        let rec = store.channel(&channel_key(&net, SELLER, BUYER)).unwrap().unwrap();
        assert_eq!((rec.last_signed.as_str(), rec.failures), ("700", 0), "a top-up keeps what was signed");
        let sent = txs.sent.lock().unwrap();
        assert_eq!((sent[0].0.len(), &sent[0].0[0].1[..10]), (1, &calldata("topUp(bytes32,uint256)", &[])[..10]));
    }

    #[test]
    fn status_close_and_withdraw_follow_the_chain() {
        let (net, listing) = (net(), listing());
        let id = channel_id_for(BUYER, SELLER, USDC, 0).unwrap();
        let signer = MockSigner::new();
        let store = tmp("status");
        let cache = InfoCache::default();
        let chain = MockChain::new();
        chain.nonce(1);
        chain.set(CONTRACT, calldata("challengePeriod()", &[]), MockChain::uint(86_400));
        let status = |chain: &MockChain| {
            cache.clear();
            block(channel_status(chain, &signer, &store, &cache, &net, &listing)).unwrap()
        };
        chain.channel(&id, "0x0000000000000000000000000000000000000000", 0, 0, 0);
        assert_eq!(status(&chain)["status"], "none");
        chain.channel(&id, BUYER, 5_000, 0, 1);
        store.set_channel(&channel_key(&net, SELLER, BUYER), ChannelRec { channel_id: id.clone(), last_signed: "1500".into(), v: 1, listing: bound().into(), price_atomic: "10000".into(), ..Default::default() }).unwrap();
        let open = status(&chain);
        assert_eq!((open["status"].as_str().unwrap(), open["depositAtomic"].as_str().unwrap(), open["spentAtomic"].as_str().unwrap(), open["remainingAtomic"].as_str().unwrap()), ("open", "5000", "1500", "3500"));
        assert_eq!(open["channelId"], id);

        let txs = MockTxs { chain: &chain, sent: Mutex::new(vec![]), after: Box::new(|_| {}) };
        // Withdraw before a close request is refused.
        assert_eq!(block(channel_withdraw(&chain, &txs, &signer, &store, &cache, &net, &listing, 1_000_000)).err().as_deref(), Some("market_close_not_requested"));
        let out = block(channel_request_close(&chain, &txs, &signer, &store, &cache, &net, &listing)).unwrap();
        assert_eq!(out["status"], "closing");
        assert_eq!(&txs.sent.lock().unwrap()[0].0[0].1[..10], &calldata("requestClose(bytes32)", &[])[..10]);
        chain.channel(&id, BUYER, 5_000, 1_000, 1);
        let closing = status(&chain);
        assert_eq!((closing["status"].as_str().unwrap(), closing["withdrawableAt"].as_u64().unwrap()), ("closing", 87_400));
        assert_eq!(block(channel_request_close(&chain, &txs, &signer, &store, &cache, &net, &listing)).err().as_deref(), Some("market_channel_closing"));
        // Challenge still running.
        assert_eq!(block(channel_withdraw(&chain, &txs, &signer, &store, &cache, &net, &listing, 87_399)).err().as_deref(), Some("market_challenge_running"));
        let done = block(channel_withdraw(&chain, &txs, &signer, &store, &cache, &net, &listing, 87_400)).unwrap();
        assert_eq!((done["amountAtomic"].as_str().unwrap(), done["status"].as_str().unwrap()), ("5000", "closed"));
        assert!(store.channel(&channel_key(&net, SELLER, BUYER)).unwrap().is_none());
    }

    #[test]
    fn a_disabled_network_reports_unavailable_and_refuses_to_open() {
        let mut net = net();
        net.channel = "0x0000000000000000000000000000000000000000".into();
        let (store, cache, signer, chain) = (tmp("off"), InfoCache::default(), MockSigner::new(), MockChain::new());
        let status = block(channel_status(&chain, &signer, &store, &cache, &net, &listing())).unwrap();
        assert_eq!(status["status"], "unavailable");
        let txs = MockTxs { chain: &chain, sent: Mutex::new(vec![]), after: Box::new(|_| {}) };
        assert_eq!(block(channel_open(&chain, &txs, &signer, &store, &cache, &net, &listing(), 1)).err().as_deref(), Some("market_channel_unavailable"));
    }

    #[test]
    fn wait_mined_ends_with_pending_when_nothing_lands() {
        struct Never;
        impl Chain for Never {
            async fn call(&self, _: u64, _: &str, _: &str) -> Result<String, String> {
                Err("x".into())
            }
            async fn receipt_ok(&self, _: u64, _: &str) -> Result<Option<bool>, String> {
                Ok(None)
            }
        }
        assert_eq!(block(wait_mined(&Never, 1, "0x1", 3, Duration::ZERO)).err().as_deref(), Some("market_tx_pending"));
    }

    #[test]
    fn the_store_round_trips_and_keys_are_per_listing() {
        let store = tmp("store");
        let plan = PlanRec { token: "t".into(), expires_at: 5, quota: Some(3), price_atomic: "9".into(), purchased_at: 1 };
        store.set_plan("k", plan.clone()).unwrap();
        assert_eq!(store.plan("k").unwrap(), Some(plan));
        assert_eq!(store.plan("other").unwrap(), None);
        assert_ne!(channel_key(&net(), SELLER, BUYER), channel_key(&net(), SELLER, SELLER), "per wallet");
        // A record without a version comes from code that did not mark provisional ones.
        std::fs::write(store.dir.join("market-channels.json"), r#"{"channels":{"k":{"channelId":"0x1","lastSigned":"0"}}}"#).unwrap();
        assert!(!store.channel("k").unwrap().unwrap().usable());
        let a = listing();
        let mut b = listing();
        b.base_url = "https://api.other.com/v1/".into();
        assert_ne!(listing_key(&a), listing_key(&b));
        let mut c = listing();
        c.base_url = "HTTPS://API.EXAMPLE.COM/v1/".into();
        assert_eq!(listing_key(&a), listing_key(&c));
    }
}
