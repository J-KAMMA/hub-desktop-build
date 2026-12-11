//! hub-direct payments for the API market (seller kit 0.5.0, `apps/api-seller-kit`, commit ea323e174).
//!
//! The buyer's own wallet sends the token's `transferWithAuthorization` to the chain and pays its gas; no facilitator is
//! involved. The seller reads the transaction from its own RPC and serves the call when the header
//! `hub-direct-payment: base64(JSON{v:1, network, txHash, from, nonce, r[, plan]})` names a deep enough, successful
//! transaction that holds `AuthorizationUsed(from, nonce)` followed by `Transfer(from, payTo, value)`.
//!
//! The nonce is the gate-bound one (`market::bound_nonce`) and `r` is its fresh random secret: it is kept in the record
//! on this device, sent only to the seller's endpoint inside that header, and never logged.
//!
//! Money safety: the record (nonce, r, the exact request) is written BEFORE the transaction exists, and the transaction
//! hash is written before the transaction is broadcast. A record that holds a hash is never paid again: pending, 5xx and
//! 402 answers repeat the same request with the same header. Only the seller's `payment_reverted` (no money moved) frees
//! the request for a NEW payment with a new `r` and nonce.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::market::{
    amount_text, bound_nonce, clean_text, gate_binding_of, hex32, is_mainnet, network_label, parse_hex32, payment_words, split,
    Asset, AssetId, Exchange, Listing, Method, Mode, Network, Prefs, Settled, Signer, ZERO_ADDRESS,
};
use super::market_channel::{keccak, now_secs, Store, MAX_MONTHLY_ATOMIC};

pub const SCHEME: &str = "hub-direct";
pub const HEADER: &str = "hub-direct-payment";
/// `transferWithAuthorization(address,address,uint256,uint256,uint256,bytes32,uint8,bytes32,bytes32)`.
const TRANSFER_WITH_AUTHORIZATION: [u8; 4] = [0xe3, 0xee, 0x16, 0x0e];
/// The signed authorization is valid for this long, in seconds.
const VALID_SECONDS: i64 = 600;
/// The seller keeps a paid record this long (`extra.maxAgeSeconds`); a payment older than that is not served.
/// Used when the seller states no window.
const DEFAULT_AGE_SECONDS: i64 = 86_400;
/// The longest window a seller may state (kit 0.5.1 states 3 days; its records outlive the window).
const MAX_AGE_SECONDS: i64 = 7 * 86_400;
/// A wait asked for by the seller never exceeds this.
const MAX_WAIT_SECONDS: u64 = 30;
const PENDING_WAIT_SECONDS: u64 = 3;
const UNAVAILABLE_WAIT_SECONDS: u64 = 10;
const MAX_CALL_TRIES: u32 = 4;
const POLL_SECONDS: u64 = 3;
const MAX_POLLS: u32 = 60;
/// After the authorization ran out, an unused one can no longer be sent.
const EXPIRY_MARGIN_SECONDS: i64 = 600;
const MAX_CONFIRMATIONS: u64 = 64;
/// A native-pay quote must allow at least this long (the payment is valid for min(this window, `VALID_SECONDS`)).
const MIN_NATIVE_TIMEOUT_SECONDS: i64 = 60;

const STATE_PREPARED: &str = "prepared";
const STATE_SENT: &str = "sent";
const STATE_EXPIRED: &str = "expired_unserved";
const STATE_REFUSED: &str = "refused";

// ------------------------------------------------------------------ chain facts the flow needs

/// What the chain says about a transaction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TxState {
    /// Not found, or not mined yet.
    Pending,
    /// Mined and failed: this transaction moved nothing.
    Reverted,
    /// Mined and succeeded in `block`, whose timestamp is `time`.
    Mined { block: u64, time: u64 },
}

/// What the token says about one authorization (`authorizationState`).
#[derive(Clone, Debug, PartialEq)]
pub enum Auth {
    Unused,
    /// Used; the transaction that carries `AuthorizationUsed` when it was found in the recent blocks.
    UsedIn(Option<String>),
}

// ------------------------------------------------------------------ the offer

pub(super) struct Offer {
    pub req: crate::ai_client::Accepted,
    /// In the asset's own atomic units.
    pub amount: u128,
    /// The asset this entry pays in (USDC, JPYC or native AVAX).
    pub asset: Asset,
    gate_id: [u8; 32],
    min_confirmations: u64,
    max_age: i64,
    pub monthly: bool,
    pub quota: Option<u64>,
}

impl std::fmt::Debug for Offer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Offer").field("asset", &self.asset.id).field("amount", &self.amount).field("monthly", &self.monthly).finish()
    }
}

/// Judges the `hub-direct` entries of a quote like `market::judge` judges an `exact` one: the same network table, a table
/// asset (USDC, JPYC, native AVAX) that the listing also lists, the listed seller's splitter as payee and the caps. Returns
/// every acceptable offer in the user's fixed order (`prefs.order`), or only the chosen asset's offer when the user chose.
/// The order is never decided by price. `monthly` picks the monthly entry (extra.plan, USDC only) or the per-call ones.
/// `Ok(vec![])`: the quote has no such entry (the caller may use another scheme on a testnet). A malformed or non-matching
/// entry is an error unless another entry of the quote is acceptable; an entry that is not acceptable is never paid.
pub(super) fn judge_direct_offers(accepts: &Value, listing: &Listing, net: &Network, prefs: &Prefs, monthly: bool) -> Result<Vec<Offer>, String> {
    let Some(list) = accepts.as_array() else { return Ok(vec![]) };
    let mut offers: Vec<Offer> = Vec::new();
    let mut errors: Vec<(Option<AssetId>, String)> = Vec::new();
    for entry in list {
        if entry.get("scheme").and_then(Value::as_str) != Some(SCHEME) {
            continue;
        }
        let plan = entry.pointer("/extra/plan").filter(|p| !p.is_null());
        if plan.is_some() != monthly {
            continue;
        }
        if entry.get("network").and_then(Value::as_str) != Some(net.id.as_str()) {
            continue;
        }
        match judge_entry(entry, listing, net, prefs, monthly) {
            Ok(offer) => offers.push(offer),
            Err((id, error)) => errors.push((id, error)),
        }
    }
    if let Some(chosen) = prefs.chosen.filter(|_| !monthly) {
        // An explicit choice is never replaced by another asset.
        if let Some(pos) = offers.iter().position(|o| o.asset.id == chosen) {
            return Ok(vec![offers.swap_remove(pos)]);
        }
        let own = errors.into_iter().find(|(id, _)| *id == Some(chosen)).map(|(_, e)| e);
        return Err(own.unwrap_or_else(|| "market_asset_not_offered".to_owned()));
    }
    if offers.is_empty() {
        return match errors.into_iter().next() {
            Some((_, error)) => Err(error),
            None => Ok(vec![]),
        };
    }
    let order = prefs.ordered();
    offers.sort_by_key(|o| order.iter().position(|id| *id == o.asset.id).unwrap_or(usize::MAX));
    Ok(offers)
}

/// The first acceptable offer in the user's order (`Ok(None)`: no hub-direct entry).
#[cfg(test)]
pub(super) fn judge_direct(accepts: &Value, listing: &Listing, net: &Network, prefs: &Prefs, monthly: bool) -> Result<Option<Offer>, String> {
    Ok(judge_direct_offers(accepts, listing, net, prefs, monthly)?.into_iter().next())
}

/// The monthly entry (USDC only) or `None`.
pub(super) fn judge_direct_monthly(accepts: &Value, listing: &Listing, net: &Network) -> Result<Option<Offer>, String> {
    Ok(judge_direct_offers(accepts, listing, net, &Prefs::open(), true)?.into_iter().next())
}

type EntryError = (Option<AssetId>, String);

fn judge_entry(entry: &Value, listing: &Listing, net: &Network, prefs: &Prefs, monthly: bool) -> Result<Offer, EntryError> {
    let invalid = |id: Option<AssetId>| (id, "market_quote_invalid".to_owned());
    if monthly && entry.pointer("/extra/plan").and_then(Value::as_str) != Some("monthly") {
        return Err(invalid(None));
    }
    // The asset: only a token (or the zero address) of this network's table.
    let address = entry.get("asset").and_then(Value::as_str).unwrap_or("").to_lowercase();
    let Some(asset) = net.asset_at(&address) else { return Err((None, "market_asset_mismatch".into())) };
    let id = Some(asset.id);
    let fail = |e: &str| (id, e.to_owned());
    if monthly && asset.id != AssetId::Usdc {
        return Err(fail("market_asset_mismatch"));
    }
    // The method and the decimals the quote states must be the table's. An old entry without `method` is EIP-3009.
    match entry.pointer("/extra/method") {
        None | Some(Value::Null) if asset.method == Method::Eip3009 => {}
        Some(Value::String(m)) if m == asset.method.as_str() => {}
        _ => return Err(invalid(id)),
    }
    // The kit names the asset id as well (extra.assetId): it must agree with the address.
    if entry.pointer("/extra/assetId").is_some_and(|v| !v.is_null() && v.as_str() != Some(asset.id.as_str())) {
        return Err(invalid(id));
    }
    if let Some(decimals) = entry.pointer("/extra/decimals").filter(|d| !d.is_null()) {
        if decimals.as_u64() != Some(u64::from(asset.decimals)) {
            return Err(invalid(id));
        }
    }
    let req = match asset.method {
        Method::Eip3009 => {
            let mut as_exact = entry.clone();
            as_exact["scheme"] = json!("exact");
            let mut req = crate::ai_client::accepted_requirements(&as_exact).map_err(|_| invalid(id))?;
            req.raw = entry.clone();
            if req.domain_name != asset.name || req.domain_version != asset.version {
                return Err(invalid(id));
            }
            req
        }
        Method::NativePay => native_requirements(entry).ok_or_else(|| invalid(id))?,
    };
    let amount: u128 = req.amount.parse().map_err(|_| invalid(id))?;
    if amount == 0 || req.chain_id != net.chain_id {
        return Err(invalid(id));
    }
    if req.asset != asset.address {
        return Err(fail("market_asset_mismatch"));
    }
    if let Some(seller) = entry.pointer("/extra/seller") {
        if !seller.as_str().is_some_and(|s| s.to_lowercase() == listing.seller_address.to_lowercase()) {
            return Err(fail("market_seller_mismatch"));
        }
    }
    let mut quota = None;
    if monthly {
        if entry.pointer("/extra/periodDays").and_then(Value::as_u64) != Some(30) {
            return Err(invalid(id));
        }
        quota = match entry.pointer("/extra/quota") {
            None | Some(Value::Null) => None,
            Some(q) => Some(q.as_u64().filter(|q| *q >= 1 && *q <= 10_000_000).ok_or_else(|| invalid(id))?),
        };
        let listed = listing.monthly.as_ref().and_then(|m| m.price_atomic).map(u128::from);
        if amount > MAX_MONTHLY_ATOMIC || listed.is_some_and(|p| amount > p) {
            return Err(fail("market_over_listed_max"));
        }
    } else {
        // The listing must list this asset, and the amount stays within the listed maximum, the hard cap and the budget,
        // each in this asset's own units.
        let listed = listing.max_for(asset.id).ok_or_else(|| fail("market_asset_not_listed"))?;
        if amount > listed {
            return Err(fail("market_over_listed_max"));
        }
        if amount > asset.hard_cap {
            return Err(fail("market_over_hard_cap"));
        }
        if amount > prefs.budget(&asset) {
            return Err(fail("market_over_requested_max"));
        }
    }
    if req.pay_to != net.payee_for(&asset, &listing.seller_address).map_err(|e| (id, e))? {
        return Err(fail("market_payee_mismatch"));
    }
    // hub-direct is always gate-bound: without a well-formed binding nothing is signed.
    let gate_id = gate_binding_of(entry).map_err(|e| (id, e))?.ok_or_else(|| fail("market_gate_binding_invalid"))?;
    let min_confirmations = entry.pointer("/extra/minConfirmations").and_then(Value::as_u64).filter(|n| (1..=MAX_CONFIRMATIONS).contains(n)).ok_or_else(|| invalid(id))?;
    let max_age = match entry.pointer("/extra/maxAgeSeconds") {
        None | Some(Value::Null) => DEFAULT_AGE_SECONDS,
        Some(v) => v.as_i64().filter(|n| *n > 0 && *n <= MAX_AGE_SECONDS).ok_or_else(|| invalid(id))?,
    };
    if entry.pointer("/extra/header").is_some_and(|h| h.as_str() != Some(HEADER)) {
        return Err(invalid(id));
    }
    Ok(Offer { req, amount, asset, gate_id, min_confirmations, max_age, monthly, quota })
}

/// The fields of a native-pay entry (no EIP-712 domain: `name` and `version` stay empty).
fn native_requirements(entry: &Value) -> Option<crate::ai_client::Accepted> {
    let obj = entry.as_object()?;
    let network = obj.get("network")?.as_str().filter(|n| n.len() <= 20)?;
    let chain_id = network.strip_prefix("eip155:")?.parse::<u64>().ok()?;
    let amount = obj.get("amount")?.as_str().filter(|a| !a.is_empty() && a.len() <= 39 && a.bytes().all(|b| b.is_ascii_digit()))?;
    let timeout = obj.get("maxTimeoutSeconds")?.as_i64().filter(|t| *t >= MIN_NATIVE_TIMEOUT_SECONDS && *t <= 3_600)?;
    let address = |v: &Value| v.as_str().filter(|a| super::market::address_ok(a)).map(str::to_lowercase);
    Some(crate::ai_client::Accepted {
        raw: entry.clone(),
        network: network.to_owned(),
        chain_id,
        asset: address(obj.get("asset")?)?,
        amount: amount.to_owned(),
        pay_to: address(obj.get("payTo")?)?,
        timeout,
        domain_name: String::new(),
        domain_version: String::new(),
    })
}

/// The wallet's choice among acceptable offers (already in the user's order): the explicit one, or the first whose asset
/// the wallet holds enough of. Never the cheapest. When no asset is covered the call stops with
/// `market_insufficient_balance` (or the read error). A signer that cannot read balances leaves the order alone to decide.
pub(super) async fn pick_offer<S: Signer>(signer: &S, net: &Network, offers: Vec<Offer>, from: &str) -> Result<Offer, String> {
    let mut last: Option<String> = None;
    for offer in offers {
        match signer.direct_balance(net.chain_id, &offer.asset.address, from).await {
            Ok(balance) if balance >= offer.amount => return Ok(offer),
            Ok(_) => last = Some("market_insufficient_balance".into()),
            Err(e) if e == "market_direct_unavailable" => return Ok(offer),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| "market_insufficient_balance".to_owned()))
}

// ------------------------------------------------------------------ the record

/// One direct payment that is not finished. Lives in `market-direct.json` (its own file: the older pending file is
/// untouched). Every member has a default, so a record written by an older build still loads.
#[derive(Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DirectRec {
    pub id: String,
    /// "exact" or "monthly".
    pub kind: String,
    pub network: String,
    pub chain_id: u64,
    pub asset: String,
    /// "usdc", "jpyc" or "avax" (empty on a record written before JPYC and AVAX = USDC).
    pub asset_id: String,
    pub pay_to: String,
    pub from: String,
    pub amount: String,
    pub nonce: String,
    /// The secret of the gate-bound nonce. Never shown, never logged, sent only to the seller's endpoint.
    pub r: String,
    pub valid_before: i64,
    /// Written before the transaction is broadcast.
    pub tx_hash: Option<String>,
    /// Timestamp of the block that holds the transaction; 0 until known.
    pub block_time: i64,
    pub min_confirmations: u64,
    pub max_age: i64,
    /// The exact request, to repeat it: the payment header is derived from this record.
    pub method: String,
    pub url: String,
    pub body: Option<String>,
    /// "monthly" for a monthly entry.
    pub plan: Option<String>,
    pub quota: Option<u64>,
    pub state: String,
    pub created_at: i64,
}

impl std::fmt::Debug for DirectRec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectRec").field("kind", &self.kind).field("state", &self.state).field("tx_hash", &self.tx_hash).field("r", &"[hidden]").finish()
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct DirectFile {
    records: BTreeMap<String, DirectRec>,
}

static FILE_LOCK: Mutex<()> = Mutex::new(());
static IN_FLIGHT: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn path_of(store: &Store) -> PathBuf {
    store.dir.join("market-direct.json")
}

/// A missing file is empty; one that cannot be read or understood stops direct payments and is never written over.
fn load(store: &Store) -> Result<DirectFile, String> {
    let unavailable = || "market_store_unavailable".to_owned();
    match std::fs::read(path_of(store)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| unavailable()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DirectFile::default()),
        Err(_) => Err(unavailable()),
    }
}

fn save(store: &Store, file: &DirectFile) -> Result<(), String> {
    let unavailable = || "market_store_unavailable".to_owned();
    std::fs::create_dir_all(&store.dir).map_err(|_| unavailable())?;
    let path = path_of(store);
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec(file).map_err(|_| unavailable())?;
    let mut handle = std::fs::File::create(&tmp).map_err(|_| unavailable())?;
    std::io::Write::write_all(&mut handle, &bytes).and_then(|()| handle.sync_all()).map_err(|_| unavailable())?;
    drop(handle);
    std::fs::rename(&tmp, &path).map_err(|_| unavailable())
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn recorded(store: &Store, key: &str) -> Result<Option<DirectRec>, String> {
    let _g = lock();
    Ok(load(store)?.records.get(key).cloned())
}

/// Stores a new record; another one for the same request refuses it.
fn put_new(store: &Store, key: &str, rec: DirectRec) -> Result<(), String> {
    let _g = lock();
    let mut file = load(store)?;
    if file.records.contains_key(key) {
        return Err("market_payment_unresolved".into());
    }
    file.records.insert(key.to_owned(), rec);
    save(store, &file)
}

fn update(store: &Store, key: &str, id: &str, change: impl FnOnce(&mut DirectRec)) -> Result<(), String> {
    let _g = lock();
    let mut file = load(store)?;
    let rec = file.records.get_mut(key).filter(|r| r.id == id).ok_or("market_payment_unresolved")?;
    change(rec);
    save(store, &file)
}

/// Removes exactly this record.
pub(super) fn clear(store: &Store, key: &str, id: &str) -> Result<(), String> {
    let _g = lock();
    let mut file = load(store)?;
    if file.records.get(key).is_some_and(|r| r.id == id) {
        file.records.remove(key);
        save(store, &file)?;
    }
    Ok(())
}

/// Every record, for tests.
#[cfg(test)]
fn all(store: &Store) -> Vec<DirectRec> {
    load(store).unwrap().records.into_values().collect()
}

/// Every record with its key (the live tests replay a finished payment from a snapshot).
#[cfg(test)]
pub(super) fn test_records(store: &Store) -> Vec<(String, DirectRec)> {
    load(store).unwrap().records.into_iter().collect()
}

#[cfg(test)]
pub(super) fn test_put(store: &Store, key: &str, rec: DirectRec) {
    put_new(store, key, rec).unwrap();
}

#[cfg(test)]
pub(super) async fn test_rpc(chain_id: u64, method: &str, params: Value) -> Result<Value, String> {
    rpc(chain_id, method, params).await
}

/// One call at a time per request: two would both look for a record, find none and pay twice.
struct Entered(String);

impl Drop for Entered {
    fn drop(&mut self) {
        if let Some(set) = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            set.remove(&self.0);
        }
    }
}

fn enter(store: &Store, key: &str) -> Result<Entered, String> {
    let name = format!("{}|{key}", store.dir.display());
    let mut guard = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.get_or_insert_with(HashSet::new).insert(name.clone()) {
        return Err("market_payment_in_progress".into());
    }
    Ok(Entered(name))
}

// ------------------------------------------------------------------ pieces of the payment

/// The header the seller reads. Derived from the record only, so a repeat sends the same text.
pub(super) fn header_of(rec: &DirectRec) -> Result<String, String> {
    let tx = rec.tx_hash.as_deref().ok_or("market_payment_unresolved")?;
    let mut value = json!({ "v": 1, "network": rec.network, "txHash": tx, "from": rec.from, "nonce": rec.nonce, "r": rec.r });
    if let Some(plan) = &rec.plan {
        value["plan"] = json!(plan);
    }
    // A 0.5.x seller knows no `asset` and reads USDC; JPYC and AVAX name theirs.
    if !rec.asset_id.is_empty() && rec.asset_id != AssetId::Usdc.as_str() {
        value["asset"] = json!(rec.asset_id);
    }
    Ok(B64.encode(value.to_string()))
}

fn word_u128(value: u128) -> [u8; 32] {
    let mut word = [0u8; 32];
    word[16..].copy_from_slice(&value.to_be_bytes());
    word
}

fn word_address(address: &str) -> Result<[u8; 32], String> {
    let digits = address.strip_prefix("0x").filter(|d| d.len() == 40 && d.bytes().all(|b| b.is_ascii_hexdigit())).ok_or("market_quote_invalid")?;
    let mut word = [0u8; 32];
    for i in 0..20 {
        word[12 + i] = u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).map_err(|_| "market_quote_invalid")?;
    }
    Ok(word)
}

/// `transferWithAuthorization(from, to, value, validAfter, validBefore, nonce, v, r, s)` for the 65-byte signature
/// `r || s || v`. The token also has a variant that only the payee may send; that one is never used.
pub(super) fn transfer_calldata(from: &str, to: &str, value: u128, valid_after: u128, valid_before: i64, nonce: &[u8; 32], signature: &str) -> Result<String, String> {
    let bad = || "market_direct_signature_invalid".to_owned();
    let digits = signature.strip_prefix("0x").filter(|d| d.len() == 130 && d.bytes().all(|b| b.is_ascii_hexdigit())).ok_or_else(bad)?;
    let bytes: Vec<u8> = (0..65).map(|i| u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).map_err(|_| bad())).collect::<Result<_, _>>()?;
    let v = match bytes[64] {
        0 | 1 => bytes[64] + 27,
        27 | 28 => bytes[64],
        _ => return Err(bad()),
    };
    let mut data = Vec::with_capacity(4 + 9 * 32);
    data.extend_from_slice(&TRANSFER_WITH_AUTHORIZATION);
    data.extend_from_slice(&word_address(from)?);
    data.extend_from_slice(&word_address(to)?);
    data.extend_from_slice(&word_u128(value));
    data.extend_from_slice(&word_u128(valid_after));
    data.extend_from_slice(&word_u128(u128::try_from(valid_before).map_err(|_| "market_quote_invalid")?));
    data.extend_from_slice(nonce);
    data.extend_from_slice(&word_u128(u128::from(v)));
    data.extend_from_slice(&bytes[..32]);
    data.extend_from_slice(&bytes[32..64]);
    Ok(format!("0x{}", data.iter().map(|b| format!("{b:02x}")).collect::<String>()))
}

/// The one thing that may be signed without a prompt for hub-direct: this exact authorization, to this payee, on this
/// network's USDC. The user then approves the transaction that carries it (amount and gas are shown there).
pub(super) fn validate_direct_typed(typed: &Value, chain_id: u64, asset: &str, pay_to: &str, now: i64) -> Result<(), String> {
    let refused = || "market_direct_signature_refused".to_owned();
    let expected_types = json!({
        "EIP712Domain": [
            { "name": "name", "type": "string" }, { "name": "version", "type": "string" },
            { "name": "chainId", "type": "uint256" }, { "name": "verifyingContract", "type": "address" }
        ],
        "TransferWithAuthorization": [
            { "name": "from", "type": "address" }, { "name": "to", "type": "address" }, { "name": "value", "type": "uint256" },
            { "name": "validAfter", "type": "uint256" }, { "name": "validBefore", "type": "uint256" }, { "name": "nonce", "type": "bytes32" }
        ]
    });
    let chain = typed.pointer("/domain/chainId").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
    let text = |p: &str| typed.pointer(p).and_then(Value::as_str).map(str::to_lowercase);
    let valid_before: i64 = typed.pointer("/message/validBefore").and_then(Value::as_str).and_then(|s| s.parse().ok()).ok_or_else(refused)?;
    let ok = typed.get("primaryType").and_then(Value::as_str) == Some("TransferWithAuthorization")
        && typed.get("types") == Some(&expected_types)
        && chain == Some(chain_id)
        && text("/domain/verifyingContract").as_deref() == Some(asset)
        && text("/message/to").as_deref() == Some(pay_to)
        && typed.pointer("/message/validAfter").and_then(Value::as_str) == Some("0")
        && valid_before > now
        && valid_before <= now + 3_600
        && text("/message/nonce").and_then(|n| parse_hex32(&n)).is_some();
    if ok { Ok(()) } else { Err(refused()) }
}

pub(super) fn native_symbol(chain_id: u64) -> &'static str {
    if chain_id == 84532 { "ETH" } else { "AVAX" }
}

/// What the transaction confirmation says (the wallet adds the network, the token contract, the call data and the gas cap).
/// The maximum charge is stated in the asset's own unit with exact decimals. There is no conversion line, no comparison and
/// no hint about where to get an asset.
pub(super) fn direct_summary(listing: &Listing, offer: &Offer, net: &Network, from: &str, call: &str) -> String {
    let (fee, seller) = split(offer.amount);
    let symbol = offer.asset.symbol;
    let decimals = offer.asset.decimals;
    let label = if is_mainnet(net) { format!("本番ネットワーク・本物の {symbol}") } else { network_label(net).to_owned() };
    let head = if is_mainnet(net) { format!("【本物の {symbol} が実際に支払われます。テスト用ではありません】\n") } else { String::new() };
    let how = match offer.asset.method {
        Method::Eip3009 => format!("あなたのウォレットから {symbol} を直接送ります。中継のサービスは使いません。"),
        Method::NativePay => format!("あなたのウォレットから {symbol} を、売り手のスプリッターの支払い関数へ直接送ります。中継のサービスは使いません。"),
    };
    let gas = match offer.asset.method {
        Method::Eip3009 => format!("この送金の手数料（ガス代）は、あなたのウォレットから {} で支払います。{symbol} とは別にかかります。", native_symbol(net.chain_id)),
        Method::NativePay => format!("ガス代は、支払う額とは別に {} でかかります。", native_symbol(net.chain_id)),
    };
    format!(
        "AI市場への支払い（{label}）\n{head}{how}\n提供者: {}\n呼び出し: {}\n最大の請求額: {} {symbol}（原子単位 {}）\n支払い先（スプリッター）: {}\n内訳: Hub手数料 1% = {} {symbol} / 売り手 {} への分配 = {} {symbol}\n送る側: {from}\nガス代: {gas}",
        clean_text(&listing.provider_name, 80),
        clean_text(call, 200),
        amount_text(offer.amount, decimals),
        offer.amount,
        offer.req.pay_to,
        amount_text(fee, decimals),
        listing.seller_address.to_lowercase(),
        amount_text(seller, decimals),
    )
}

// ------------------------------------------------------------------ native AVAX: the splitter's pay(ref, validBefore)

/// `pay(bytes32,uint256)` of AiEndpointSplitterV2 (the only call a native payment may make).
fn pay_selector() -> [u8; 4] {
    let h = keccak(b"pay(bytes32,uint256)");
    [h[0], h[1], h[2], h[3]]
}

/// `pay(ref, validBefore)`: the selector and two words.
pub(super) fn native_pay_calldata(reference: &[u8; 32], valid_before: i64) -> Result<String, String> {
    let mut data = Vec::with_capacity(4 + 64);
    data.extend_from_slice(&pay_selector());
    data.extend_from_slice(reference);
    data.extend_from_slice(&word_u128(u128::try_from(valid_before).map_err(|_| "market_quote_invalid")?));
    Ok(format!("0x{}", data.iter().map(|b| format!("{b:02x}")).collect::<String>()))
}

/// The one native transaction that may be sent: exactly `pay(ref, validBefore)` to this seller's splitter on this chain,
/// carrying exactly the price, with a non-zero ref and a `validBefore` that lies in the future and no later than the quote's
/// `maxTimeoutSeconds` from now. Anything else (another function, another recipient, another value) is refused.
#[allow(clippy::too_many_arguments)]
pub(super) fn validate_native_tx(chain_id: u64, expected_chain: u64, to: &str, splitter: &str, value: u128, amount: u128, data: &str, now: i64, max_timeout: i64) -> Result<(), String> {
    let refused = || "market_direct_signature_refused".to_owned();
    let digits = data.strip_prefix("0x").filter(|d| d.len() == 2 * (4 + 64) && d.bytes().all(|b| b.is_ascii_hexdigit())).ok_or_else(refused)?;
    let bytes: Vec<u8> = (0..4 + 64).map(|i| u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).map_err(|_| refused())).collect::<Result<_, _>>()?;
    let valid_before = u128::from_be_bytes(bytes[4 + 32 + 16..4 + 64].try_into().map_err(|_| refused())?);
    let high_zero = bytes[4 + 32..4 + 32 + 16].iter().all(|b| *b == 0);
    let ok = chain_id == expected_chain
        && to.eq_ignore_ascii_case(splitter)
        && bytes[..4] == pay_selector()
        && bytes[4..36].iter().any(|b| *b != 0)
        && value == amount
        && amount > 0
        && high_zero
        && i64::try_from(valid_before).is_ok_and(|v| v > now && v <= now.saturating_add(max_timeout));
    if ok { Ok(()) } else { Err(refused()) }
}

fn wait_of(seconds: Option<u64>, default: u64) -> u64 {
    seconds.unwrap_or(default).clamp(1, MAX_WAIT_SECONDS)
}

// ------------------------------------------------------------------ the flow

/// What `pay` tells the doubt resolver, as soon as it exists. A token payment is an EIP-3009 authorization: its nonce and
/// `validBefore` are noted before the wallet signs, so the chain can later prove it used or dead. A native payment is a
/// transaction: its hash at the broadcast, its sender nonce once the node tells it.
pub(super) enum Noted<'a> {
    Auth { nonce: &'a str, valid_before: i64 },
    Tx { hash: &'a str, nonce: Option<u64> },
}

/// Pays one call or plan with hub-direct, then waits, calls the endpoint and returns its answer. The caller has
/// already looked for (and resumed) an unfinished payment of this request. `keep_until_done`: the record stays after a
/// 2xx until the caller has what the answer carries (a monthly token) and clears it itself.
#[allow(clippy::too_many_arguments)]
pub(super) async fn pay<X: Exchange, S: Signer>(
    x: &X,
    signer: &S,
    store: &Store,
    listing: &Listing,
    net: &Network,
    offer: &Offer,
    key: &str,
    label: &str,
    from: &str,
    keep_until_done: bool,
    note: Option<&(dyn Fn(Noted<'_>) + Sync)>,
) -> Result<Settled<X::Out>, String> {
    let _entered = enter(store, key)?;
    if recorded(store, key)?.is_some() {
        return Err("market_payment_unresolved".into()); // one unfinished payment per request
    }
    if !signer.from_address().await?.eq_ignore_ascii_case(from) {
        return Err("market_wallet_changed".into());
    }
    let r: [u8; 32] = rand::random();
    let nonce = bound_nonce(offer.req.chain_id, &offer.req.asset, &offer.req.pay_to, &offer.gate_id, &r)?;
    let nonce_bytes = parse_hex32(&nonce).ok_or("market_gate_binding_invalid")?;
    let native = offer.asset.method == Method::NativePay;
    let now = now_secs();
    let valid_before = now + if native { VALID_SECONDS.min(offer.req.timeout) } else { VALID_SECONDS };
    let data = if native {
        // AVAX: no signature at all; the transaction itself is the payment. Check it is exactly pay(ref, validBefore) before
        // anything is stored or shown.
        // The splitter must exist and belong to this seller before anything is stored or shown (a pay() to an address without
        // code succeeds and the buyer is never served).
        signer.direct_native_ready(net.chain_id, &offer.req.pay_to, &listing.seller_address).await?;
        let data = native_pay_calldata(&nonce_bytes, valid_before)?;
        validate_native_tx(net.chain_id, offer.req.chain_id, &offer.req.pay_to, &offer.req.pay_to, offer.amount, offer.amount, &data, now, offer.req.timeout)?;
        data
    } else {
        let typed = crate::ai_client::payment_typed_data(&offer.req, from, &nonce, valid_before);
        if let Some(note) = note {
            note(Noted::Auth { nonce: &nonce, valid_before }); // before the signature exists
        }
        let signature = signer.sign_direct(&typed, offer.req.chain_id, &offer.req.asset, &offer.req.pay_to)?;
        transfer_calldata(from, &offer.req.pay_to, offer.amount, 0, valid_before, &nonce_bytes, &signature)?
    };
    let (method, url, body) = x.identity();
    let rec = DirectRec {
        id: uuid::Uuid::new_v4().simple().to_string(),
        kind: if offer.monthly { "monthly" } else { "exact" }.to_owned(),
        network: net.id.clone(),
        chain_id: net.chain_id,
        asset: offer.req.asset.clone(),
        asset_id: offer.asset.id.as_str().to_owned(),
        pay_to: offer.req.pay_to.clone(),
        from: from.to_owned(),
        amount: offer.amount.to_string(),
        nonce,
        r: hex32(&r),
        valid_before,
        tx_hash: None,
        block_time: 0,
        min_confirmations: offer.min_confirmations,
        max_age: offer.max_age,
        method,
        url,
        body: (!body.is_empty()).then_some(body),
        plan: offer.monthly.then(|| "monthly".to_owned()),
        quota: offer.quota,
        state: STATE_PREPARED.to_owned(),
        created_at: now_secs(),
    };
    put_new(store, key, rec.clone())?; // before the transaction exists
    let summary = direct_summary(listing, offer, net, from, label);
    let persist = |hash: &str| {
        if let (Some(note), true) = (note, native) {
            note(Noted::Tx { hash, nonce: None }); // the doubt resolver can find the transaction even if the app dies right after the broadcast
        }
        update(store, key, &rec.id, |r| {
            r.tx_hash = Some(hash.to_owned());
            r.state = STATE_SENT.to_owned();
        })
    };
    let sent = if native {
        signer.send_native(net.chain_id, &offer.req.pay_to, offer.amount, &data, &summary, &persist).await
    } else {
        signer.send_direct(net.chain_id, &offer.req.asset, &data, &summary, offer.asset.symbol, &persist).await
    };
    if let (Some(note), true) = (note, native) {
        // The node knows the transaction by now: its account nonce is what proves a replaced transaction later. Best effort.
        let known = recorded(store, key)?.filter(|r| r.id == rec.id).and_then(|r| r.tx_hash);
        if let Some(tx) = known.or_else(|| sent.as_ref().ok().cloned()) {
            for attempt in 0..3 {
                if let Ok(n) = signer.direct_tx_nonce(net.chain_id, &tx).await {
                    note(Noted::Tx { hash: &tx, nonce: Some(n) });
                    break;
                }
                if attempt < 2 {
                    signer.direct_wait(2).await;
                }
            }
        }
    }
    let hash = match sent {
        Ok(hash) => hash,
        Err(error) => {
            // A hash on record means the broadcast may have happened: the payment stays and is followed up.
            let held = recorded(store, key)?.is_some_and(|r| r.id == rec.id && r.tx_hash.is_some());
            if held {
                return Err("market_payment_unresolved".into());
            }
            clear(store, key, &rec.id)?; // nothing was sent: the user declined, or the gas was missing
            return Err(error);
        }
    };
    let mut current = recorded(store, key)?.filter(|r| r.id == rec.id).ok_or("market_payment_unresolved")?;
    if current.tx_hash.is_none() {
        let lower = hash.to_lowercase();
        update(store, key, &rec.id, |r| {
            r.tx_hash = Some(lower.clone());
            r.state = STATE_SENT.to_owned();
        })?;
        current.tx_hash = Some(lower);
    }
    drive(x, signer, store, key, current, keep_until_done).await
}

/// An unfinished direct payment of this request: its transaction is followed up and the same request is repeated with
/// the same header. Never pays again. `Ok(None)`: there is nothing to resume (a record that never reached the chain is
/// dropped), so a new payment is possible.
pub(super) async fn resume<X: Exchange, S: Signer>(
    x: &X,
    signer: &S,
    store: &Store,
    key: &str,
    pay_again: bool,
    keep_until_done: bool,
) -> Result<Option<Settled<X::Out>>, String> {
    let Some(rec) = recorded(store, key)? else { return Ok(None) };
    let _entered = enter(store, key)?;
    if matches!(rec.state.as_str(), STATE_EXPIRED | STATE_REFUSED) {
        if pay_again {
            clear(store, key, &rec.id)?;
            return Ok(None);
        }
        return Err(if rec.state == STATE_EXPIRED { "market_payment_expired_unserved" } else { "market_payment_rejected" }.into());
    }
    // The hash is stored before the transaction is broadcast: without one nothing was sent.
    if rec.tx_hash.is_none() {
        clear(store, key, &rec.id)?;
        return Ok(None);
    }
    drive(x, signer, store, key, rec, keep_until_done).await.map(Some)
}

fn finish_state(store: &Store, key: &str, id: &str, state: &str, error: &str) -> String {
    let _ = update(store, key, id, |r| r.state = state.to_owned());
    error.to_owned()
}

/// Wait for the confirmations, then ask the endpoint. The record stays until the call has been answered.
async fn drive<X: Exchange, S: Signer>(x: &X, signer: &S, store: &Store, key: &str, mut rec: DirectRec, keep_until_done: bool) -> Result<Settled<X::Out>, String> {
    let mut switches = 0u8;
    'outer: loop {
        let tx = rec.tx_hash.clone().ok_or("market_payment_unresolved")?;
        let mut polls = 0u32;
        // ---- deep enough
        loop {
            match signer.direct_receipt(rec.chain_id, &tx).await {
                Ok(TxState::Mined { block, time }) => {
                    if rec.block_time == 0 {
                        rec.block_time = i64::try_from(time).unwrap_or(0);
                        let seen = rec.block_time;
                        update(store, key, &rec.id, |r| r.block_time = seen)?;
                    }
                    if let Ok((head, _)) = signer.direct_head(rec.chain_id).await {
                        if head.saturating_add(1) >= block.saturating_add(rec.min_confirmations) {
                            break;
                        }
                    }
                }
                Ok(TxState::Reverted) => match other_transaction(signer, store, key, &rec, &tx, switches).await? {
                    Some(next) => {
                        rec.tx_hash = Some(next);
                        rec.block_time = 0;
                        switches += 1;
                        continue 'outer;
                    }
                    None => return Err("market_payment_unresolved".into()),
                },
                Ok(TxState::Pending) | Err(_) => {
                    // Not found long after the authorization ran out: if it was never used, no money moved.
                    if now_secs() > rec.valid_before + EXPIRY_MARGIN_SECONDS {
                        match authorization(signer, &rec).await {
                            Ok(Auth::Unused) => {
                                clear(store, key, &rec.id)?;
                                return Err("market_payment_reverted".into());
                            }
                            Ok(Auth::UsedIn(Some(next))) if next.to_lowercase() != tx.to_lowercase() && switches < 2 => {
                                update(store, key, &rec.id, |r| {
                                    r.tx_hash = Some(next.clone());
                                    r.block_time = 0;
                                })?;
                                rec.tx_hash = Some(next);
                                rec.block_time = 0;
                                switches += 1;
                                continue 'outer;
                            }
                            _ => {}
                        }
                    }
                }
            }
            polls += 1;
            if polls >= MAX_POLLS {
                return Err("market_payment_unresolved".into());
            }
            signer.direct_wait(POLL_SECONDS).await;
        }
        // ---- the seller serves a payment only within maxAgeSeconds of its block
        if now_secs() > rec.block_time + rec.max_age {
            return Err(finish_state(store, key, &rec.id, STATE_EXPIRED, "market_payment_expired_unserved"));
        }
        // ---- the same request, the same header, as often as the seller asks
        let header = header_of(&rec)?;
        let mut tries = 0u32;
        loop {
            let out = match x.send(Some((HEADER, &header, None))).await {
                Ok(out) => out,
                Err(_) => {
                    tries += 1;
                    if tries >= MAX_CALL_TRIES {
                        return Err("market_payment_unresolved".into());
                    }
                    signer.direct_wait(UNAVAILABLE_WAIT_SECONDS).await;
                    continue;
                }
            };
            let status = X::status(&out);
            if (200..300).contains(&status) {
                if !keep_until_done {
                    let _ = clear(store, key, &rec.id);
                }
                return Ok(Settled { out, mode: Mode::Exact, paid: rec.amount.parse().unwrap_or(0), asset: AssetId::parse(&rec.asset_id).unwrap_or(AssetId::Usdc), remaining: None });
            }
            if (300..400).contains(&status) {
                return Err("market_redirect_refused".into());
            }
            let (_, error) = payment_words(X::payment_status(&out), &X::body(&out));
            match error.as_str() {
                // delivered before: the payment is finished
                "already_served" => {
                    clear(store, key, &rec.id)?;
                    return Err("market_payment_done_no_reply".into());
                }
                // the transaction failed and nothing else used the authorization: no money moved
                "payment_reverted" => {
                    clear(store, key, &rec.id)?;
                    return Err("market_payment_reverted".into());
                }
                "payment_in_another_transaction" => match authorization(signer, &rec).await {
                    Ok(Auth::UsedIn(Some(next))) if switches < 2 && next.to_lowercase() != tx.to_lowercase() => {
                        update(store, key, &rec.id, |r| {
                            r.tx_hash = Some(next.clone());
                            r.block_time = 0;
                        })?;
                        rec.tx_hash = Some(next);
                        rec.block_time = 0;
                        switches += 1;
                        continue 'outer;
                    }
                    _ => return Err("market_payment_unresolved".into()),
                },
                // kit 0.6.0: the seller does not know the asset of the header, or a monthly plan was asked for a non-USDC asset
                "payment_asset_unknown" => return Err(finish_state(store, key, &rec.id, STATE_REFUSED, "market_payment_asset_unknown")),
                "payment_plan_unknown" => return Err(finish_state(store, key, &rec.id, STATE_REFUSED, "market_payment_plan_unknown")),
                "payment_too_old" => return Err(finish_state(store, key, &rec.id, STATE_EXPIRED, "market_payment_expired_unserved")),
                "payment_header_invalid" | "payment_header_too_large" | "payment_for_another_gate" | "payment_wrong_network"
                | "payment_not_in_transaction" | "payment_already_used" | "not_the_same_request" => {
                    return Err(finish_state(store, key, &rec.id, STATE_REFUSED, "market_payment_rejected"));
                }
                _ => {}
            }
            // payment_pending, chain_unavailable, payment_in_progress, any 5xx, and a 402 that is none of the above: the
            // payment stays, the request is repeated. A 402 never means "pay again" for this scheme.
            tries += 1;
            if tries >= MAX_CALL_TRIES {
                return Err("market_payment_unresolved".into());
            }
            let default = if error == "payment_pending" { PENDING_WAIT_SECONDS } else { UNAVAILABLE_WAIT_SECONDS };
            signer.direct_wait(wait_of(X::retry_after(&out), default)).await;
        }
    }
}

/// Whether this payment's authorization (EIP-3009) or ref (native AVAX) was used, and by which transaction.
async fn authorization<S: Signer>(signer: &S, rec: &DirectRec) -> Result<Auth, String> {
    if rec.asset == ZERO_ADDRESS {
        signer.direct_native_state(rec.chain_id, &rec.pay_to, &rec.from, &rec.nonce).await
    } else {
        signer.direct_authorization(rec.chain_id, &rec.asset, &rec.from, &rec.nonce).await
    }
}

/// The transaction failed. Another one may have used the authorization (someone else sent the signed bytes): then that
/// one is followed (`Some`). An authorization that no transaction used moved no money: the record goes and a new payment
/// is possible (`Err("market_payment_reverted")`). Anything unclear leaves the payment where it is (`None`).
async fn other_transaction<S: Signer>(signer: &S, store: &Store, key: &str, rec: &DirectRec, tx: &str, switches: u8) -> Result<Option<String>, String> {
    match authorization(signer, &rec).await {
        Ok(Auth::Unused) => {
            clear(store, key, &rec.id)?;
            Err("market_payment_reverted".into())
        }
        Ok(Auth::UsedIn(Some(next))) if switches < 2 && next.to_lowercase() != tx.to_lowercase() => {
            update(store, key, &rec.id, |r| {
                r.tx_hash = Some(next.clone());
                r.block_time = 0;
            })?;
            Ok(Some(next))
        }
        _ => Ok(None),
    }
}

// ------------------------------------------------------------------ the real chain reads (RPC)

fn endpoints(chain_id: u64) -> Vec<String> {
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

async fn rpc_at(endpoint: &str, method: &str, params: Value) -> Result<Value, String> {
    let client = crate::anon_http::shared_client(crate::tor_net::Dest::Rpc, Duration::from_secs(20), false).map_err(|_| "rpc_unavailable".to_owned())?;
    let response = client.post(endpoint).json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })).send().await.map_err(|_| "rpc_unreachable".to_owned())?;
    let body: Value = response.json().await.map_err(|_| "rpc_bad_response".to_owned())?;
    if body.get("error").is_some() {
        return Err("rpc_error".into());
    }
    body.get("result").cloned().ok_or_else(|| "rpc_bad_response".to_owned())
}

fn quantity(value: &Value) -> Option<u64> {
    u64::from_str_radix(value.as_str()?.strip_prefix("0x")?, 16).ok()
}

/// Like the other market reads: only an endpoint whose `eth_chainId` is this chain answers.
async fn rpc(chain_id: u64, method: &str, params: Value) -> Result<Value, String> {
    let mut last = "rpc_unreachable".to_owned();
    for endpoint in endpoints(chain_id) {
        match rpc_at(&endpoint, "eth_chainId", json!([])).await {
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
        match rpc_at(&endpoint, method, params.clone()).await {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
    }
    Err(last)
}

pub(super) async fn chain_receipt(chain_id: u64, tx: &str) -> Result<TxState, String> {
    let receipt = rpc(chain_id, "eth_getTransactionReceipt", json!([tx])).await?;
    if receipt.is_null() {
        return Ok(TxState::Pending);
    }
    if receipt["transactionHash"].as_str().map(str::to_lowercase) != Some(tx.to_lowercase()) {
        return Err("rpc_bad_response".into());
    }
    if receipt["status"].as_str() != Some("0x1") {
        return Ok(TxState::Reverted);
    }
    let block = quantity(&receipt["blockNumber"]).ok_or("rpc_bad_response")?;
    let header = rpc(chain_id, "eth_getBlockByNumber", json!([format!("0x{block:x}"), false])).await?;
    if header.is_null() || header["hash"] != receipt["blockHash"] {
        return Ok(TxState::Pending); // replaced
    }
    Ok(TxState::Mined { block, time: quantity(&header["timestamp"]).ok_or("rpc_bad_response")? })
}

/// The sender nonce of a transaction the node knows (pending or mined); used to follow up a payment that may be replaced.
pub(super) async fn chain_tx_nonce(chain_id: u64, tx: &str) -> Result<u64, String> {
    let value = rpc(chain_id, "eth_getTransactionByHash", json!([tx])).await?;
    if value.is_null() || value["hash"].as_str().map(str::to_lowercase) != Some(tx.to_lowercase()) {
        return Err("rpc_bad_response".into());
    }
    quantity(&value["nonce"]).ok_or_else(|| "rpc_bad_response".to_owned())
}

pub(super) async fn chain_head(chain_id: u64) -> Result<(u64, u64), String> {
    let block = rpc(chain_id, "eth_getBlockByNumber", json!(["latest", false])).await?;
    quantity(&block["number"]).zip(quantity(&block["timestamp"])).ok_or_else(|| "rpc_bad_response".to_owned())
}

const AUTHORIZATION_STATE: &str = "0xe94a0102";
const AUTHORIZATION_USED: &str = "0x98de503528ee59b575ef0c0a2576a82497bfc029a5685b209e9ec333479b10a5";
/// Recent blocks searched for the transaction that used an authorization: 4 windows of 1000 (public RPCs limit a range).
// Public Avalanche RPCs answer eth_getLogs for at most 100 blocks per request (Fuji measured 2026-11-27).
const LOG_WINDOW: u64 = 100;
const LOG_WINDOWS: u64 = 40;

pub(super) async fn chain_authorization(chain_id: u64, asset: &str, from: &str, nonce: &str) -> Result<Auth, String> {
    let from_word = format!("0x{:0>64}", from.trim_start_matches("0x").to_lowercase());
    let nonce_word = format!("0x{}", nonce.trim_start_matches("0x").to_lowercase());
    let data = format!("{AUTHORIZATION_STATE}{}{}", &from_word[2..], &nonce_word[2..]);
    let state = rpc(chain_id, "eth_call", json!([{ "to": asset, "data": data }, "latest"])).await?;
    let state = state.as_str().filter(|s| s.len() == 66 && s.starts_with("0x") && s[2..].bytes().all(|b| b.is_ascii_hexdigit())).ok_or("rpc_bad_response")?;
    if state[2..].bytes().all(|b| b == b'0') {
        return Ok(Auth::Unused);
    }
    Ok(Auth::UsedIn(find_log(chain_id, asset, [AUTHORIZATION_USED.to_owned(), from_word, nonce_word]).await?))
}

/// The transaction of the newest log of `address` with these three topics in the recent blocks (4000 blocks in windows of 100;
/// public RPCs limit a range).
async fn find_log(chain_id: u64, address: &str, topics: [String; 3]) -> Result<Option<String>, String> {
    let (head, _) = chain_head(chain_id).await?;
    let mut to = head;
    for _ in 0..LOG_WINDOWS {
        let first = to.saturating_sub(LOG_WINDOW - 1);
        let filter = json!([{ "address": address, "fromBlock": format!("0x{first:x}"), "toBlock": format!("0x{to:x}"), "topics": topics }]);
        let logs = rpc(chain_id, "eth_getLogs", filter).await?;
        if let Some(hash) = matching_log(&logs, address, &topics) {
            return Ok(Some(hash));
        }
        if first == 0 {
            break;
        }
        to = first - 1;
    }
    Ok(None)
}

/// The transaction of the first log that really is the one asked for: emitted by `address` itself and carrying exactly these
/// topics. A log of another contract (or with other topics) is never accepted, whatever the node's filter returned.
pub(super) fn matching_log(logs: &Value, address: &str, topics: &[String; 3]) -> Option<String> {
    logs.as_array()?.iter().find_map(|log| {
        let from_contract = log["address"].as_str().is_some_and(|a| a.eq_ignore_ascii_case(address));
        let found: Vec<String> = log["topics"].as_array()?.iter().filter_map(|t| t.as_str().map(str::to_lowercase)).collect();
        let same = found.len() == 3 && found.iter().zip(topics.iter()).all(|(a, b)| *a == b.to_lowercase());
        if from_contract && same { log["transactionHash"].as_str().map(str::to_lowercase) } else { None }
    })
}

/// The wallet's balance of `asset`: a token's `balanceOf`, or the native balance for the zero address.
pub(super) async fn chain_balance(chain_id: u64, asset: &str, from: &str) -> Result<u128, String> {
    let bad = || "rpc_bad_response".to_owned();
    if asset == ZERO_ADDRESS {
        let v = rpc(chain_id, "eth_getBalance", json!([from, "latest"])).await?;
        return u128::from_str_radix(v.as_str().and_then(|s| s.strip_prefix("0x")).ok_or_else(bad)?, 16).map_err(|_| bad());
    }
    let data = format!("0x70a08231{:0>64}", from.trim_start_matches("0x").to_lowercase());
    let v = rpc(chain_id, "eth_call", json!([{ "to": asset, "data": data }, "latest"])).await?;
    let hex = v.as_str().and_then(|s| s.strip_prefix("0x")).filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).ok_or_else(bad)?;
    if hex[..32].bytes().any(|b| b != b'0') {
        return Ok(u128::MAX);
    }
    u128::from_str_radix(&hex[32..], 16).map_err(|_| bad())
}

/// The splitter has code and `seller()` is the listed seller. An address without code is `market_splitter_not_deployed`.
pub(super) async fn chain_splitter_ready(chain_id: u64, splitter: &str, seller: &str) -> Result<(), String> {
    let code = rpc(chain_id, "eth_getCode", json!([splitter, "latest"])).await?;
    let code = code.as_str().ok_or("rpc_bad_response")?;
    if code.trim_start_matches("0x").is_empty() {
        return Err("market_splitter_not_deployed".into());
    }
    let selector = hex32(&keccak(b"seller()"))[2..10].to_owned();
    let answer = rpc(chain_id, "eth_call", json!([{ "to": splitter, "data": format!("0x{selector}") }, "latest"])).await?;
    splitter_seller_matches(answer.as_str().ok_or("rpc_bad_response")?, seller)
}

/// Judges the `seller()` answer: empty = no splitter, another address = mismatch, anything malformed = bad response.
pub(super) fn splitter_seller_matches(answer: &str, seller: &str) -> Result<(), String> {
    let body = answer.strip_prefix("0x").unwrap_or(answer);
    if body.is_empty() {
        return Err("market_splitter_not_deployed".into());
    }
    if body.len() != 64 || !body.bytes().all(|b| b.is_ascii_hexdigit()) || body[..24].bytes().any(|b| b != b'0') {
        return Err("market_chain_bad_response".into());
    }
    if format!("0x{}", body[24..].to_lowercase()) != seller.to_lowercase() {
        return Err("market_splitter_mismatch".into());
    }
    Ok(())
}

/// `refUsed(from, ref)` of the splitter and, when used, the transaction whose `Paid(from, ref, amount)` carries it.
pub(super) async fn chain_native_state(chain_id: u64, splitter: &str, from: &str, reference: &str) -> Result<Auth, String> {
    let from_word = format!("0x{:0>64}", from.trim_start_matches("0x").to_lowercase());
    let ref_word = format!("0x{}", reference.trim_start_matches("0x").to_lowercase());
    let selector = hex32(&keccak(b"refUsed(address,bytes32)"))[2..10].to_owned();
    let data = format!("0x{selector}{}{}", &from_word[2..], &ref_word[2..]);
    let used = rpc(chain_id, "eth_call", json!([{ "to": splitter, "data": data }, "latest"])).await?;
    let used = used.as_str().filter(|s| s.len() == 66 && s.starts_with("0x") && s[2..].bytes().all(|b| b.is_ascii_hexdigit())).ok_or("rpc_bad_response")?;
    if used[2..].bytes().all(|b| b == b'0') {
        return Ok(Auth::Unused);
    }
    let paid = hex32(&keccak(b"Paid(address,bytes32,uint256)"));
    Ok(Auth::UsedIn(find_log(chain_id, splitter, [paid, from_word, ref_word]).await?))
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::byok::market::{builtin_networks, splitter_for, request_with, ApiReply, ApiRequest, ApiTransport, ListedMonthly, Listing, Pay};
    use crate::byok::market_channel::{InfoCache, NoChain, PayPlans};
    use std::sync::Mutex;

    const SELLER: &str = "0x1234567890abcdef1234567890abcdef12345678";
    const FACTORY_FUJI: &str = "0xfec216a319e9938cc61e2cf7f0836f09cd98cdd9";
    const FUJI_USDC: &str = "0x5425890298aed601595a70ab815c96711a31bc65";
    const BUYER: &str = "0x9999999999999999999999999999999999999999";
    const GATE_ID: &str = "0xabababababababababababababababababababababababababababababababab";
    const R: &str = "0x0101010101010101010101010101010101010101010101010101010101010101";
    const PAY_TO: &str = "0x2222222222222222222222222222222222222222";
    const MAIN_USDC: &str = "0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e";
    const SIGNATURE: &str = "0x1111111111111111111111111111111111111111111111111111111111111111222222222222222222222222222222222222222222222222222222222222222201";

    fn block<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }
    fn nets() -> Vec<Network> {
        builtin_networks()
    }
    fn fuji() -> Network {
        nets().into_iter().find(|n| n.chain_id == 43113).unwrap()
    }
    fn splitter() -> String {
        splitter_for(FACTORY_FUJI, SELLER).unwrap()
    }
    fn listing() -> Listing {
        Listing {
            id: Some("lst_1".into()),
            provider_name: "Example".into(),
            base_url: "https://api.example.com/v1".into(),
            network: "eip155:43113".into(),
            max_price_atomic: 10_000,
            prices: vec![],
            payee_address: splitter(),
            seller_address: SELLER.into(),
            prepaid: None,
            monthly: Some(ListedMonthly { price_atomic: Some(5_000_000), quota: None, period_days: Some(30) }),
        }
    }
    fn direct_entry(over: Value) -> Value {
        let mut base = json!({
            "scheme": "hub-direct", "network": "eip155:43113", "amount": "2500", "asset": FUJI_USDC, "payTo": splitter(),
            "maxTimeoutSeconds": 300,
            "extra": { "name": "USD Coin", "version": "2", "seller": SELLER,
                "gateBinding": { "v": 1, "gateId": GATE_ID, "required": true }, "minConfirmations": 1, "maxAgeSeconds": 86400, "header": HEADER }
        });
        for (k, v) in over.as_object().cloned().unwrap_or_default() {
            base[k] = v;
        }
        base
    }
    fn monthly_entry() -> Value {
        let mut entry = direct_entry(json!({ "amount": "5000000" }));
        for (k, v) in [("plan", json!("monthly")), ("periodDays", json!(30)), ("quota", Value::Null)] {
            entry["extra"][k] = v;
        }
        entry
    }
    fn exact_entry() -> Value {
        json!({ "scheme": "exact", "network": "eip155:43113", "amount": "2500", "asset": FUJI_USDC, "payTo": splitter(),
            "maxTimeoutSeconds": 300, "extra": { "name": "USD Coin", "version": "2" } })
    }
    fn reply(status: u16, body: Value) -> ApiReply {
        ApiReply { status, payment_required: None, payment_response: None, payment_status: None, content_type: Some("application/json".into()), body: body.to_string().into_bytes(), truncated: false, subscription: None, retry_after: None }
    }
    fn quote(entries: Vec<Value>) -> ApiReply {
        let q = json!({ "x402Version": 2, "accepts": entries });
        ApiReply { payment_required: Some(B64.encode(q.to_string())), ..reply(402, Value::Null) }
    }
    fn served() -> ApiReply {
        ApiReply { payment_response: Some(B64.encode(json!({ "success": true, "transaction": format!("0x{}", "ab".repeat(32)) }).to_string())), ..reply(200, json!({ "ok": 1 })) }
    }
    fn answer(status: u16, error: &str) -> ApiReply {
        reply(status, json!({ "error": error }))
    }
    fn pending() -> ApiReply {
        ApiReply { retry_after: Some(3), payment_status: Some("unclear".into()), ..answer(402, "payment_pending") }
    }

    struct Api {
        replies: Mutex<Vec<ApiReply>>,
        headers: Mutex<Vec<Option<String>>>,
        names: Mutex<Vec<Option<&'static str>>>,
    }
    impl Api {
        fn new(mut replies: Vec<ApiReply>) -> Api {
            replies.reverse();
            Api { replies: Mutex::new(replies), headers: Mutex::new(vec![]), names: Mutex::new(vec![]) }
        }
        /// The payment headers that were sent, in order (the unpaid first request has none).
        fn sent(&self) -> Vec<String> {
            self.headers.lock().unwrap().iter().flatten().cloned().collect()
        }
    }
    impl ApiTransport for Api {
        async fn send(&self, _: &str, _: &str, _: Option<&str>, pay: Pay<'_>) -> Result<ApiReply, String> {
            self.names.lock().unwrap().push(pay.map(|(n, _, _)| n));
            self.headers.lock().unwrap().push(pay.map(|(_, v, _)| v.to_owned()));
            self.replies.lock().unwrap().pop().ok_or_else(|| "mock_exhausted".to_owned())
        }
    }

    /// A wallet that signs and sends in memory. `events` is the order in which things happened.
    struct Wallet {
        dir: PathBuf,
        events: Mutex<Vec<String>>,
        calldata: Mutex<Vec<String>>,
        summaries: Mutex<Vec<String>>,
        send_error: Option<&'static str>,
        receipts: Mutex<Vec<TxState>>,
        auth: Mutex<Vec<Auth>>,
        waits: Mutex<Vec<u64>>,
        seen_in_store: Mutex<Vec<(bool, bool)>>,
        /// The answer to the splitter-readiness check before a native payment.
        native_ready: Result<(), &'static str>,
        /// `(value, to, calldata)` of each native transaction sent.
        natives: Mutex<Vec<(u128, String, String)>>,
        native_state: Mutex<Vec<Auth>>,
        /// Wallet balances by asset address; empty = the signer cannot read balances.
        balances: Vec<(String, u128)>,
    }
    impl Wallet {
        fn new(dir: &PathBuf) -> Wallet {
            Wallet {
                dir: dir.clone(),
                events: Mutex::new(vec![]),
                calldata: Mutex::new(vec![]),
                summaries: Mutex::new(vec![]),
                send_error: None,
                receipts: Mutex::new(vec![TxState::Mined { block: 100, time: now_secs() as u64 }]),
                auth: Mutex::new(vec![]),
                waits: Mutex::new(vec![]),
                seen_in_store: Mutex::new(vec![]),
                native_ready: Ok(()),
                natives: Mutex::new(vec![]),
                native_state: Mutex::new(vec![]),
                balances: vec![],
            }
        }
        fn count(&self, what: &str) -> usize {
            self.events.lock().unwrap().iter().filter(|e| e.as_str() == what).count()
        }
    }
    impl Signer for Wallet {
        async fn from_address(&self) -> Result<String, String> {
            Ok(BUYER.into())
        }
        async fn sign(&self, _: &str, _: &Value) -> Result<String, String> {
            Err("test_exact_signing_not_expected".into())
        }
        fn sign_direct(&self, typed: &Value, chain_id: u64, asset: &str, pay_to: &str) -> Result<String, String> {
            validate_direct_typed(typed, chain_id, asset, pay_to, now_secs())?;
            self.events.lock().unwrap().push("sign".into());
            Ok(SIGNATURE.into())
        }
        async fn send_direct(&self, _chain_id: u64, _to: &str, data: &str, summary: &str, _symbol: &str, persist: &(dyn Fn(&str) -> Result<(), String> + Sync)) -> Result<String, String> {
            let before = all(&Store::new(self.dir.clone()));
            // the record is on disk before the transaction exists, and has no hash yet
            self.seen_in_store.lock().unwrap().push((before.len() == 1, before.first().is_some_and(|r| r.tx_hash.is_none())));
            if let Some(error) = self.send_error {
                return Err(error.into());
            }
            let hash = format!("0x{:064x}", 0xa000 + self.events.lock().unwrap().len());
            persist(&hash)?;
            self.events.lock().unwrap().push("broadcast".into());
            self.calldata.lock().unwrap().push(data.to_owned());
            self.summaries.lock().unwrap().push(summary.to_owned());
            Ok(hash)
        }
        async fn direct_receipt(&self, _: u64, _: &str) -> Result<TxState, String> {
            let mut list = self.receipts.lock().unwrap();
            Ok(if list.len() > 1 { list.remove(0) } else { list[0] })
        }
        async fn direct_head(&self, _: u64) -> Result<(u64, u64), String> {
            Ok((105, now_secs() as u64))
        }
        async fn direct_authorization(&self, _: u64, _: &str, _: &str, _: &str) -> Result<Auth, String> {
            let mut list = self.auth.lock().unwrap();
            if list.len() > 1 { Ok(list.remove(0)) } else { list.first().cloned().ok_or_else(|| "rpc_unreachable".to_owned()) }
        }
        async fn direct_wait(&self, seconds: u64) {
            self.waits.lock().unwrap().push(seconds);
        }
        async fn send_native(&self, chain_id: u64, to: &str, value: u128, data: &str, summary: &str, persist: &(dyn Fn(&str) -> Result<(), String> + Sync)) -> Result<String, String> {
            let before = all(&Store::new(self.dir.clone()));
            self.seen_in_store.lock().unwrap().push((before.len() == 1, before.first().is_some_and(|r| r.tx_hash.is_none())));
            // the same check the real flow makes before it sends: exactly pay(ref, validBefore) to the splitter with the price
            let amount = before.first().and_then(|r| r.amount.parse::<u128>().ok()).unwrap_or(0);
            validate_native_tx(chain_id, chain_id, to, to, value, amount, data, now_secs(), 3_600)?;
            let hash = format!("0x{:064x}", 0xb000 + self.natives.lock().unwrap().len());
            persist(&hash)?;
            self.events.lock().unwrap().push("native_broadcast".into());
            self.natives.lock().unwrap().push((value, to.to_owned(), data.to_owned()));
            self.summaries.lock().unwrap().push(summary.to_owned());
            Ok(hash)
        }
        async fn direct_native_ready(&self, _: u64, _: &str, _: &str) -> Result<(), String> {
            self.native_ready.map_err(str::to_owned)
        }
        async fn direct_native_state(&self, _: u64, _: &str, _: &str, _: &str) -> Result<Auth, String> {
            let mut list = self.native_state.lock().unwrap();
            if list.len() > 1 { Ok(list.remove(0)) } else { list.first().cloned().ok_or_else(|| "rpc_unreachable".to_owned()) }
        }
        async fn direct_balance(&self, _: u64, asset: &str, _: &str) -> Result<u128, String> {
            if self.balances.is_empty() {
                return Err("market_direct_unavailable".into());
            }
            Ok(self.balances.iter().find(|(a, _)| a == asset).map_or(0, |(_, v)| *v))
        }
    }

    fn temp() -> PathBuf {
        std::env::temp_dir().join(format!("hub-market-direct-{}", uuid::Uuid::new_v4()))
    }
    fn get(pay_again: bool) -> ApiRequest {
        ApiRequest { method: "GET".into(), path: "/x".into(), query: None, json_body: None, max_atomic: 10_000, prefs: None, pay_again }
    }
    fn call(w: &Wallet, t: &Api, dir: &PathBuf, pay_again: bool) -> Result<crate::byok::market::ApiOutcome, String> {
        let store = Store::new(dir.clone());
        let cache = InfoCache::default();
        let plans = PayPlans { chain: &NoChain, store: &store, cache: &cache };
        block(request_with(&nets(), t, w, Some(&plans), &listing(), &get(pay_again)))
    }
    fn header_json(header: &str) -> Value {
        serde_json::from_slice(&B64.decode(header).unwrap()).unwrap()
    }

    #[test]
    fn the_gate_bound_nonce_equals_the_seller_kits_vector() {
        // The kit's gate-binding.mjs boundNonce, run for these inputs (the exact path pins the same values).
        let (gate_id, r) = (parse_hex32(GATE_ID).unwrap(), parse_hex32(R).unwrap());
        assert_eq!(bound_nonce(43113, FUJI_USDC, PAY_TO, &gate_id, &r).unwrap(), "0x39ef6cf703d917ecdc50be22dc976f34a265288c64cb62e7110ab98adf443b0f");
        assert_eq!(bound_nonce(43114, MAIN_USDC, PAY_TO, &gate_id, &r).unwrap(), "0x7302d988d741cab8b0286f95c15fb95f9ac22bd845c2859fc2454162463d41b3");
    }

    #[test]
    fn the_call_is_transfer_with_authorization_with_v_r_s_and_never_the_payee_only_variant() {
        let selector = |text: &str| hex32(&keccak(text.as_bytes()))[..10].to_owned();
        assert_eq!(selector("transferWithAuthorization(address,address,uint256,uint256,uint256,bytes32,uint8,bytes32,bytes32)"), "0xe3ee160e");
        assert_eq!(hex32(&TRANSFER_WITH_AUTHORIZATION), "0xe3ee160e");
        let nonce = parse_hex32(R).unwrap();
        let data = transfer_calldata(BUYER, PAY_TO, 2500, 0, 1_900_000_000, &nonce, SIGNATURE).unwrap();
        assert!(data.starts_with("0xe3ee160e"));
        assert_eq!(data.len(), 2 + 2 * (4 + 9 * 32));
        // from, to, value, validAfter, validBefore, nonce, v, r, s
        let words: Vec<&str> = (0..9).map(|i| &data[10 + 64 * i..10 + 64 * (i + 1)]).collect();
        assert_eq!(&words[0][24..], &BUYER[2..]);
        assert_eq!(&words[1][24..], &PAY_TO[2..]);
        assert!(words[2].ends_with(&format!("{:x}", 2500)));
        assert_eq!(words[3], "0".repeat(64));
        assert_eq!(words[5], &R[2..]);
        // v = 27 + the recovery id (1) = 0x1c
        assert_eq!(words[6], format!("{}1c", "0".repeat(62)));
        assert_eq!(words[7], "11".repeat(32));
        assert_eq!(words[8], "22".repeat(32));
        let receive = selector("receiveWithAuthorization(address,address,uint256,uint256,uint256,bytes32,uint8,bytes32,bytes32)");
        assert_ne!(receive, "0xe3ee160e");
        assert!(!data.starts_with(&receive));
        assert!(!include_str!("market_direct.rs").split("mod tests {").next().unwrap().contains("receiveWith"));
        assert!(transfer_calldata(BUYER, PAY_TO, 1, 0, 1, &nonce, "0x12").is_err());
    }

    #[test]
    fn only_the_exact_authorization_to_the_payee_is_signed_silently() {
        let req = crate::ai_client::accepted_requirements(&exact_entry()).unwrap();
        let typed = crate::ai_client::payment_typed_data(&req, BUYER, R, now_secs() + 600);
        assert!(validate_direct_typed(&typed, 43113, FUJI_USDC, &splitter(), now_secs()).is_ok());
        assert!(validate_direct_typed(&typed, 43114, FUJI_USDC, &splitter(), now_secs()).is_err(), "another chain");
        assert!(validate_direct_typed(&typed, 43113, MAIN_USDC, &splitter(), now_secs()).is_err(), "another token");
        assert!(validate_direct_typed(&typed, 43113, FUJI_USDC, PAY_TO, now_secs()).is_err(), "another payee");
        let mut long = typed.clone();
        long["message"]["validBefore"] = json!((now_secs() + 99_999).to_string());
        assert!(validate_direct_typed(&long, 43113, FUJI_USDC, &splitter(), now_secs()).is_err());
        let mut other = typed.clone();
        other["primaryType"] = json!("Permit");
        assert!(validate_direct_typed(&other, 43113, FUJI_USDC, &splitter(), now_secs()).is_err());
    }

    #[test]
    fn the_entry_is_judged_like_an_exact_one() {
        let judge = |entry: Value, cap: u128| judge_direct(&json!([entry]), &listing(), &fuji(), &Prefs::with_usdc(cap), false).map(|o| o.is_some());
        assert_eq!(judge(direct_entry(json!({})), 10_000), Ok(true));
        assert_eq!(judge(direct_entry(json!({ "payTo": PAY_TO })), 10_000), Err("market_payee_mismatch".into()));
        assert_eq!(judge(direct_entry(json!({ "asset": MAIN_USDC })), 10_000), Err("market_asset_mismatch".into()));
        assert_eq!(judge(direct_entry(json!({ "amount": "10001" })), 20_000), Err("market_over_listed_max".into()));
        assert_eq!(judge(direct_entry(json!({})), 2_000), Err("market_over_requested_max".into()));
        assert_eq!(judge(direct_entry(json!({ "network": "eip155:84532" })), 10_000), Ok(false), "another network is just not this one");
        // an exact entry is not a hub-direct one, and a monthly entry is never the per-call price
        assert_eq!(judge(exact_entry(), 10_000), Ok(false));
        assert_eq!(judge(monthly_entry(), 10_000), Ok(false));
        assert!(judge_direct(&json!([monthly_entry()]), &listing(), &fuji(), &Prefs::open(), true).unwrap().is_some());
        // no, or a malformed, gate binding: nothing is signed
        let mut none = direct_entry(json!({}));
        none["extra"].as_object_mut().unwrap().remove("gateBinding");
        assert_eq!(judge(none, 10_000), Err("market_gate_binding_invalid".into()));
        let mut bad = direct_entry(json!({}));
        bad["extra"]["gateBinding"] = json!({ "v": 1, "gateId": "0x12" });
        assert_eq!(judge(bad, 10_000), Err("market_gate_binding_invalid".into()));
    }

    #[test]
    fn production_pays_only_with_hub_direct_and_the_closed_switch_still_refuses_first() {
        // mainnet: an exact entry is never paid
        let main = nets().into_iter().find(|n| n.chain_id == 43114).unwrap();
        let on_main = Listing { network: "eip155:43114".into(), ..listing() };
        let exact_on_main = json!([{ "scheme": "exact", "network": "eip155:43114", "amount": "2500", "asset": MAIN_USDC, "payTo": PAY_TO,
            "maxTimeoutSeconds": 300, "extra": { "name": "USDC", "version": "2" } }]);
        assert_eq!(crate::byok::market::judge(&exact_on_main, &on_main, &main, &nets(), 10_000).err(), Some("market_direct_required".to_owned()));
        let mut monthly_on_main = exact_on_main.clone();
        monthly_on_main[0]["extra"]["plan"] = json!("monthly");
        assert_eq!(crate::byok::market_plan::judge_monthly(&monthly_on_main, &on_main, &main).err(), Some("market_direct_required".to_owned()));
        // and while the switch is closed nothing is even asked (with the switch on, the checks above are what remain)
        if crate::byok::market::MAINNET_ENABLED {
            return;
        }
        let dir = temp();
        let (w, t) = (Wallet::new(&dir), Api::new(vec![quote(vec![direct_entry(json!({ "network": "eip155:43114" }))])]));
        let store = Store::new(dir.clone());
        let cache = InfoCache::default();
        let plans = PayPlans { chain: &NoChain, store: &store, cache: &cache };
        let error = block(request_with(&nets(), &t, &w, Some(&plans), &on_main, &get(false))).unwrap_err();
        assert_eq!(error, "market_mainnet_disabled");
        assert!(t.headers.lock().unwrap().is_empty() && w.events.lock().unwrap().is_empty());
        assert!(all(&store).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_record_is_on_disk_before_the_transaction_and_the_hash_before_the_broadcast() {
        let dir = temp();
        let w = Wallet::new(&dir);
        let t = Api::new(vec![quote(vec![exact_entry(), direct_entry(json!({}))]), served()]);
        let out = call(&w, &t, &dir, false).unwrap();
        assert_eq!(out.payment_mode, "exact");
        assert_eq!(out.paid_atomic, "2500");
        // at send time: one record, no hash yet
        assert_eq!(*w.seen_in_store.lock().unwrap(), vec![(true, true)]);
        // the direct entry was preferred to the facilitator one, and signed silently once
        assert_eq!(w.count("sign"), 1);
        assert_eq!(w.count("broadcast"), 1);
        assert!(w.calldata.lock().unwrap()[0].starts_with("0xe3ee160e"));
        assert!(all(&Store::new(dir.clone())).is_empty(), "served: the record is done");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_confirmation_names_the_usdc_and_says_the_user_pays_the_gas_in_avax() {
        let dir = temp();
        let w = Wallet::new(&dir);
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))]), served()]);
        call(&w, &t, &dir, false).unwrap();
        let text = w.summaries.lock().unwrap()[0].clone();
        assert!(text.contains("0.0025 USDC"), "{text}");
        assert!(text.contains("ガス代") && text.contains("AVAX") && text.contains("あなたのウォレット"), "{text}");
        assert!(text.contains(&splitter()), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_header_has_the_kits_shape_and_the_monthly_one_adds_the_plan() {
        let dir = temp();
        let w = Wallet::new(&dir);
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))]), served()]);
        call(&w, &t, &dir, false).unwrap();
        assert_eq!(t.names.lock().unwrap().iter().flatten().copied().collect::<Vec<_>>(), vec![HEADER]);
        let value = header_json(&t.sent()[0]);
        assert_eq!(value.as_object().unwrap().len(), 6, "{value}");
        assert_eq!(value["v"], 1);
        assert_eq!(value["network"], "eip155:43113");
        assert_eq!(value["from"], BUYER);
        let hex32_ok = |k: &str| value[k].as_str().is_some_and(|s| parse_hex32(s).is_some());
        assert!(hex32_ok("txHash") && hex32_ok("nonce") && hex32_ok("r"));
        // the nonce is the bound one for this r
        let nonce = bound_nonce(43113, FUJI_USDC, &splitter(), &parse_hex32(GATE_ID).unwrap(), &parse_hex32(value["r"].as_str().unwrap()).unwrap()).unwrap();
        assert_eq!(value["nonce"], nonce);
        assert!(value.get("plan").is_none());
        let rec = DirectRec { tx_hash: Some(format!("0x{}", "ab".repeat(32))), plan: Some("monthly".into()), r: format!("0x{}", "77".repeat(32)), ..Default::default() };
        assert_eq!(header_json(&header_of(&rec).unwrap())["plan"], "monthly");
        assert!(!format!("{rec:?}").contains("7777"), "r is never printed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_and_unavailable_answers_repeat_the_same_header_and_never_pay_again() {
        let dir = temp();
        let w = Wallet::new(&dir);
        let unavailable = ApiReply { retry_after: Some(10), ..answer(503, "chain_unavailable") };
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))]), pending(), unavailable, answer(502, "upstream_failed"), served()]);
        call(&w, &t, &dir, false).unwrap();
        let sent = t.sent();
        assert_eq!(sent.len(), 4);
        assert!(sent.iter().all(|h| h == &sent[0]), "the same header every time");
        assert_eq!(w.count("broadcast"), 1, "paid once");
        assert_eq!(*w.waits.lock().unwrap(), vec![3, 10, 10]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A followed-up earlier payment is a payment of a past call: the run's ledger counts it in the asset it was paid in, whatever
    /// the new call reserved, and never mislabels it in the reservation's asset.
    #[test]
    fn a_followed_up_payment_is_counted_in_its_own_asset_and_never_mislabelled() {
        use crate::run_budget::{Hold, RunBudget};
        let unresolved = || {
            let dir = temp();
            let w = Wallet::new(&dir);
            let t = Api::new(vec![quote(vec![direct_entry(json!({}))]), pending(), pending(), pending(), pending()]);
            assert_eq!(call(&w, &t, &dir, false).unwrap_err(), "market_payment_unresolved");
            (w, dir)
        };
        let budget = || {
            let caps = [("USDC".to_owned(), 100_000u128), ("JPYC".to_owned(), 100_000u128)].into_iter().collect();
            RunBudget::open(&temp(), caps).unwrap()
        };
        let resume = |w: &Wallet, dir: &PathBuf, hold: &Hold<'_>| {
            let store = Store::new(dir.clone());
            let cache = InfoCache::default();
            let plans = PayPlans { chain: &NoChain, store: &store, cache: &cache };
            let t2 = Api::new(vec![served()]);
            block(crate::byok::market::request_run(&nets(), &t2, w, Some(&plans), &listing(), &get(false), Some(hold))).unwrap()
        };
        // 1. the same asset, inside the reservation: settled at what was paid
        let (w, dir) = unresolved();
        let b = budget();
        let hold = Hold::reserve(&b, "USDC", 5_000).unwrap();
        let out = resume(&w, &dir, &hold);
        assert_eq!((out.paid_atomic.as_str(), out.paid_asset.as_str()), ("2500", "usdc"));
        hold.finish_ok(out.paid_atomic.parse().unwrap());
        assert_eq!(b.remaining()["USDC"], 100_000 - 2_500);
        // 2. the same asset above the reservation: still counted in full
        let (w, dir2) = unresolved();
        let b = budget();
        let hold = Hold::reserve(&b, "USDC", 1_000).unwrap();
        let out = resume(&w, &dir2, &hold);
        hold.finish_ok(out.paid_atomic.parse().unwrap());
        assert_eq!(b.remaining()["USDC"], 100_000 - 2_500);
        // 3. another asset than the reservation: recorded in USDC, the JPYC reservation goes back untouched
        let (w, dir3) = unresolved();
        let b = budget();
        let hold = Hold::reserve(&b, "JPYC", 5_000).unwrap();
        let out = resume(&w, &dir3, &hold);
        hold.finish_ok(out.paid_atomic.parse().unwrap());
        assert_eq!((b.remaining()["USDC"], b.remaining()["JPYC"]), (100_000 - 2_500, 100_000), "never counted as JPYC");
        assert_eq!(b.summary()["USDC"]["settled"], "2500");
        for d in [dir, dir2, dir3] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn an_unresolved_token_payment_leaves_its_authorization_for_the_doubt_resolver_and_no_transaction() {
        use crate::run_budget::{doubts_in, Hold, RunBudget, LEDGER_FILE};
        let dir = temp();
        let run = temp();
        let w = Wallet::new(&dir);
        let caps = [("USDC".to_owned(), 100_000u128)].into_iter().collect();
        let b = RunBudget::open(&run, caps).unwrap();
        let hold = Hold::reserve(&b, "USDC", 5_000).unwrap();
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))]), pending(), pending(), pending(), pending()]);
        let store = Store::new(dir.clone());
        let cache = InfoCache::default();
        let plans = PayPlans { chain: &NoChain, store: &store, cache: &cache };
        let error = block(crate::byok::market::request_run(&nets(), &t, &w, Some(&plans), &listing(), &get(false), Some(&hold))).unwrap_err();
        assert_eq!(error, "market_payment_unresolved");
        hold.finish_err(&error);
        let doubts = doubts_in(&run.join(LEDGER_FILE));
        assert_eq!(doubts.len(), 1);
        let v = doubts[0].voucher.clone().expect("the authorization is on record");
        assert!(doubts[0].direct.is_none(), "a token payment is proved on the token, never by the transaction's value");
        let rec = all(&store).into_iter().next().expect("the payment record stays");
        assert_eq!((v.nonce.as_str(), v.valid_before, v.from.as_str()), (rec.nonce.as_str(), rec.valid_before, rec.from.as_str()));
        assert_eq!((v.token.as_str(), v.pay_to.as_str(), v.chain_id), (rec.asset.to_lowercase().as_str(), rec.pay_to.as_str(), rec.chain_id));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&run);
    }

    #[test]
    fn a_wait_is_the_sellers_retry_after_but_never_more_than_thirty_seconds() {
        assert_eq!(wait_of(Some(999), 3), 30);
        assert_eq!(wait_of(Some(0), 3), 1);
        assert_eq!(wait_of(None, 10), 10);
    }

    #[test]
    fn a_payment_that_stays_pending_is_kept_and_followed_up_never_paid_again() {
        let dir = temp();
        let w = Wallet::new(&dir);
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))]), pending(), pending(), pending(), pending()]);
        assert_eq!(call(&w, &t, &dir, false).unwrap_err(), "market_payment_unresolved");
        let kept = all(&Store::new(dir.clone()));
        assert_eq!(kept.len(), 1);
        assert!(kept[0].tx_hash.is_some());
        // the same request again resumes: the same header, no second transaction, no new signature
        let t2 = Api::new(vec![served()]);
        let out = call(&w, &t2, &dir, false).unwrap();
        assert_eq!(out.paid_atomic, "2500");
        assert_eq!(w.count("broadcast"), 1);
        assert_eq!(w.count("sign"), 1);
        assert_eq!(t2.sent()[0], t.sent()[0]);
        assert_eq!(t2.headers.lock().unwrap().len(), 1, "a resume asks nothing before the payment");
        assert!(all(&Store::new(dir.clone())).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reverted_payment_moved_no_money_and_the_next_call_pays_with_a_new_r_and_nonce() {
        let dir = temp();
        let w = Wallet::new(&dir);
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))]), answer(402, "payment_reverted"), quote(vec![direct_entry(json!({}))]), served()]);
        assert_eq!(call(&w, &t, &dir, false).unwrap_err(), "market_payment_reverted");
        assert!(all(&Store::new(dir.clone())).is_empty(), "failed, and free to retry");
        call(&w, &t, &dir, false).unwrap();
        assert_eq!(w.count("broadcast"), 2);
        let sent = t.sent();
        let (a, b) = (header_json(&sent[0]), header_json(&sent[1]));
        assert_ne!(a["r"], b["r"]);
        assert_ne!(a["nonce"], b["nonce"]);
        assert_ne!(a["txHash"], b["txHash"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reverted_transaction_frees_the_payment_only_when_no_other_transaction_used_the_authorization() {
        let other = format!("0x{}", "cd".repeat(32));
        let dir = temp();
        let w = Wallet::new(&dir);
        *w.receipts.lock().unwrap() = vec![TxState::Reverted];
        *w.auth.lock().unwrap() = vec![Auth::UsedIn(Some(other.clone()))];
        // the other transaction is followed (it is a reverted one again here, so the payment stays)
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))])]);
        assert_eq!(call(&w, &t, &dir, false).unwrap_err(), "market_payment_unresolved");
        assert_eq!(all(&Store::new(dir.clone()))[0].tx_hash.as_deref(), Some(other.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
        // nothing used it: no money moved, free to pay anew
        let dir = temp();
        let w = Wallet::new(&dir);
        *w.receipts.lock().unwrap() = vec![TxState::Reverted];
        *w.auth.lock().unwrap() = vec![Auth::Unused];
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))])]);
        assert_eq!(call(&w, &t, &dir, false).unwrap_err(), "market_payment_reverted");
        assert!(all(&Store::new(dir.clone())).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn another_transaction_that_used_the_authorization_is_followed_with_its_hash() {
        let dir = temp();
        let w = Wallet::new(&dir);
        let other = format!("0x{}", "cd".repeat(32));
        *w.auth.lock().unwrap() = vec![Auth::UsedIn(Some(other.clone()))];
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))]), answer(402, "payment_in_another_transaction"), served()]);
        call(&w, &t, &dir, false).unwrap();
        let sent = t.sent();
        assert_eq!(sent.len(), 2);
        assert_eq!(header_json(&sent[1])["txHash"], other.as_str());
        assert_eq!(header_json(&sent[0])["r"], header_json(&sent[1])["r"]);
        assert_eq!(w.count("broadcast"), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_already_served_payment_is_finished_and_its_record_goes() {
        let dir = temp();
        let w = Wallet::new(&dir);
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))]), ApiReply { payment_status: Some("settled".into()), ..answer(409, "already_served") }]);
        assert_eq!(call(&w, &t, &dir, false).unwrap_err(), "market_payment_done_no_reply");
        assert!(all(&Store::new(dir.clone())).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refusal_keeps_the_record_and_never_asks_for_a_new_payment() {
        let dir = temp();
        let w = Wallet::new(&dir);
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))]), answer(402, "payment_for_another_gate")]);
        assert_eq!(call(&w, &t, &dir, false).unwrap_err(), "market_payment_rejected");
        assert_eq!(call(&w, &Api::new(vec![]), &dir, false).unwrap_err(), "market_payment_rejected");
        assert_eq!(w.count("broadcast"), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn past_the_sellers_age_the_payment_is_reported_unserved_and_not_paid_again_by_itself() {
        let dir = temp();
        let w = Wallet::new(&dir);
        *w.receipts.lock().unwrap() = vec![TxState::Mined { block: 100, time: (now_secs() - 90_000) as u64 }];
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))])]);
        assert_eq!(call(&w, &t, &dir, false).unwrap_err(), "market_payment_expired_unserved");
        assert_eq!(t.headers.lock().unwrap().len(), 1, "the endpoint was not asked for the payment");
        assert_eq!(call(&w, &Api::new(vec![]), &dir, false).unwrap_err(), "market_payment_expired_unserved");
        assert_eq!(w.count("broadcast"), 1);
        // only a request by the user frees it
        let t3 = Api::new(vec![quote(vec![direct_entry(json!({}))]), served()]);
        *w.receipts.lock().unwrap() = vec![TxState::Mined { block: 100, time: now_secs() as u64 }];
        call(&w, &t3, &dir, true).unwrap();
        assert_eq!(w.count("broadcast"), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_gas_stops_before_anything_is_sent_and_leaves_nothing_to_resume() {
        let dir = temp();
        let mut w = Wallet::new(&dir);
        w.send_error = Some("market_gas_insufficient");
        let t = Api::new(vec![quote(vec![direct_entry(json!({}))])]);
        assert_eq!(call(&w, &t, &dir, false).unwrap_err(), "market_gas_insufficient");
        assert_eq!(w.count("broadcast"), 0);
        assert!(all(&Store::new(dir.clone())).is_empty());
        assert!(t.sent().is_empty(), "no payment header was ever sent");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_store_means_no_hub_direct_payment() {
        let dir = temp();
        let (w, t) = (Wallet::new(&dir), Api::new(vec![quote(vec![direct_entry(json!({}))])]));
        let error = block(crate::byok::market::request(&nets(), &t, &w, &listing(), &get(false))).unwrap_err();
        assert_eq!(error, "market_store_unavailable");
        assert_eq!(w.count("sign"), 0);
    }

    #[test]
    fn an_old_record_without_the_new_members_still_loads_and_a_broken_file_stops_payments() {
        let dir = temp();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("market-direct.json"), r#"{"records":{"k":{"id":"x","txHash":"0xaa","nonce":"0x01"}}}"#).unwrap();
        let store = Store::new(dir.clone());
        let rec = recorded(&store, "k").unwrap().unwrap();
        assert_eq!((rec.id.as_str(), rec.tx_hash.as_deref(), rec.min_confirmations), ("x", Some("0xaa"), 0));
        std::fs::write(dir.join("market-direct.json"), b"{broken").unwrap();
        assert_eq!(recorded(&store, "k").unwrap_err(), "market_store_unavailable");
        assert_eq!(std::fs::read(dir.join("market-direct.json")).unwrap(), b"{broken", "never written over");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_monthly_plan_pays_the_monthly_entry_with_the_plan_header_and_keeps_the_token() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let dir = temp();
        let w = Wallet::new(&dir);
        let now = now_secs();
        let payload = json!({ "v": 1, "seller": SELLER, "buyer": BUYER, "resource": "https://api.example.com", "network": "eip155:43113", "expiresAt": now + 30 * 86_400, "quota": null });
        let token = format!("{}.sig", URL_SAFE_NO_PAD.encode(payload.to_string()));
        let granted = ApiReply { subscription: Some(token), ..served() };
        let t = Api::new(vec![quote(vec![direct_entry(json!({})), monthly_entry()]), granted]);
        let store = Store::new(dir.clone());
        let cache = InfoCache::default();
        let plans = PayPlans { chain: &NoChain, store: &store, cache: &cache };
        let done = block(crate::byok::market_plan::monthly_subscribe(&nets(), &t, &w, &plans, &listing(), None, now, false)).unwrap();
        assert_eq!(done["status"], "ok");
        assert_eq!(done["paidAtomic"], "5000000");
        assert_eq!(header_json(&t.sent()[0])["plan"], "monthly");
        assert!(store.plan(&crate::byok::market_channel::listing_key(&listing())).unwrap().is_some());
        assert!(all(&store).is_empty());
        assert!(w.summaries.lock().unwrap()[0].contains("月額プラン"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_testnet_quote_with_only_the_facilitator_scheme_is_paid_as_before() {
        let dir = temp();
        let w = Wallet::new(&dir);
        let t = Api::new(vec![quote(vec![exact_entry()])]);
        // the test wallet refuses the old way: it was asked to confirm and sign, so the exact path was taken
        assert_eq!(call(&w, &t, &dir, false).unwrap_err(), "test_exact_signing_not_expected");
        assert_eq!(w.count("broadcast"), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------------------------------------------------------------ USDC, JPYC and native AVAX

    use crate::byok::market::{amount_text, AssetId, ListedPrice, Prefs};

    const JPYC: &str = "0xe7c3d8c9a439fede00d2600032d5db0be71c3c29";
    const EURC_FUJI: &str = "0x5e44db7996c682e92a960b65ac713a54ad815c6b";
    const EURC_MAIN: &str = "0xc891eb4cbdeff6e073e859e987815ed1505c2acd";
    const V2_FACTORY: &str = "0x00000000000000000000000000000000000f4c72";
    const V2_HASH: &str = "0x1111111111111111111111111111111111111111111111111111111111111111";
    const OTHER_SELLER: &str = "0x5555555555555555555555555555555555555555";
    const E18: u128 = 1_000_000_000_000_000_000;

    /// Fuji with a V2 factory configured (the built-in tables keep it at zero until it is deployed).
    fn v2_net() -> Network {
        Network { factory_v2: V2_FACTORY.into(), init_hash_v2: V2_HASH.into(), ..fuji() }
    }
    fn v2_splitter() -> String {
        v2_net().payee_of(SELLER).unwrap()
    }
    fn prices(list: &[(&str, &str, &str)]) -> Vec<ListedPrice> {
        list.iter().map(|(a, p, m)| ListedPrice { asset: (*a).into(), price_atomic: p.parse().unwrap(), max_price_atomic: m.parse().unwrap() }).collect()
    }
    fn v2_listing(list: &[(&str, &str, &str)]) -> Listing {
        Listing { prices: prices(list), max_price_atomic: 0, payee_address: v2_splitter(), ..listing() }
    }
    /// One hub-direct entry per asset, payTo = the V2 splitter, as kit 0.6.0 states it.
    fn asset_entry(id: &str, amount: &str, over: Value) -> Value {
        let mut base = json!({
            "scheme": "hub-direct", "network": "eip155:43113", "amount": amount, "payTo": v2_splitter(), "maxTimeoutSeconds": 300,
            "extra": { "seller": SELLER, "gateBinding": { "v": 1, "gateId": GATE_ID, "required": true }, "minConfirmations": 1, "maxAgeSeconds": 86400, "header": HEADER }
        });
        let (asset, extra) = match id {
            "usdc" => (FUJI_USDC, json!({ "assetId": "usdc", "method": "eip3009", "decimals": 6, "name": "USD Coin", "version": "2" })),
            "jpyc" => (JPYC, json!({ "assetId": "jpyc", "method": "eip3009", "decimals": 18, "name": "JPY Coin", "version": "1" })),
            "eurc" => (EURC_FUJI, json!({ "assetId": "eurc", "method": "eip3009", "decimals": 6, "name": "EUR Coin", "version": "2" })),
            _ => ("0x0000000000000000000000000000000000000000", json!({ "assetId": "avax", "method": "native-pay", "decimals": 18 })),
        };
        base["asset"] = json!(asset);
        for (k, v) in extra.as_object().unwrap() {
            base["extra"][k] = v.clone();
        }
        for (k, v) in over.as_object().cloned().unwrap_or_default() {
            if k == "extra" {
                for (ek, ev) in v.as_object().unwrap() {
                    base["extra"][ek] = ev.clone();
                }
            } else {
                base[k] = v;
            }
        }
        base
    }
    fn all_prices() -> Listing {
        v2_listing(&[("usdc", "2500", "100000000"), ("jpyc", "500000000000000000", "15000000000000000000000"), ("avax", "125000000000000", "10000000000000000000")])
    }
    fn judge_one(entry: Value, l: &Listing, prefs: &Prefs) -> Result<Option<Offer>, String> {
        judge_direct(&json!([entry]), l, &v2_net(), prefs, false)
    }
    fn open() -> Prefs {
        Prefs::open()
    }

    #[test]
    fn each_asset_is_judged_against_its_own_table_entry() {
        let l = all_prices();
        let usdc = judge_one(asset_entry("usdc", "2500", json!({})), &l, &open()).unwrap().unwrap();
        assert_eq!((usdc.asset.id, usdc.amount), (AssetId::Usdc, 2500));
        let jpyc = judge_one(asset_entry("jpyc", "500000000000000000", json!({})), &l, &open()).unwrap().unwrap();
        assert_eq!((jpyc.asset.id, jpyc.amount, jpyc.asset.decimals), (AssetId::Jpyc, E18 / 2, 18));
        let avax = judge_one(asset_entry("avax", "125000000000000", json!({})), &l, &open()).unwrap().unwrap();
        assert_eq!((avax.asset.id, avax.asset.method), (AssetId::Avax, Method::NativePay));
        assert_eq!(avax.req.asset, "0x0000000000000000000000000000000000000000");
    }

    #[test]
    fn a_wrong_asset_is_refused() {
        let l = all_prices();
        // a token that is not in the table, even with a table symbol's name and domain
        let other = asset_entry("jpyc", "1", json!({ "asset": "0x3333333333333333333333333333333333333333" }));
        assert_eq!(judge_one(other, &l, &open()).unwrap_err(), "market_asset_mismatch");
        // mainnet USDC on Fuji
        assert_eq!(judge_one(asset_entry("usdc", "2500", json!({ "asset": MAIN_USDC })), &l, &open()).unwrap_err(), "market_asset_mismatch");
        // the entry names one asset id and carries another asset's address
        let mixed = asset_entry("jpyc", "1", json!({ "extra": { "assetId": "usdc" } }));
        assert_eq!(judge_one(mixed, &l, &open()).unwrap_err(), "market_quote_invalid");
        // in the table but not in the listing
        let only_usdc = v2_listing(&[("usdc", "2500", "100000000")]);
        assert_eq!(judge_one(asset_entry("jpyc", "1", json!({})), &only_usdc, &open()).unwrap_err(), "market_asset_not_listed");
        assert_eq!(judge_one(asset_entry("avax", "1", json!({})), &only_usdc, &open()).unwrap_err(), "market_asset_not_listed");
        // an AVAX entry claiming to be an EIP-3009 token, and a JPYC entry claiming to be native
        assert_eq!(judge_one(asset_entry("avax", "1", json!({ "extra": { "method": "eip3009", "name": "x", "version": "1" } })), &l, &open()).unwrap_err(), "market_quote_invalid");
        assert_eq!(judge_one(asset_entry("jpyc", "1", json!({ "extra": { "method": "native-pay" } })), &l, &open()).unwrap_err(), "market_quote_invalid");
        // wrong decimals
        assert_eq!(judge_one(asset_entry("jpyc", "1", json!({ "extra": { "decimals": 6 } })), &l, &open()).unwrap_err(), "market_quote_invalid");
    }

    #[test]
    fn jpyc_with_domain_version_2_is_refused() {
        let l = all_prices();
        let v2 = asset_entry("jpyc", "500000000000000000", json!({ "extra": { "version": "2" } }));
        assert_eq!(judge_one(v2, &l, &open()).unwrap_err(), "market_quote_invalid");
        let name = asset_entry("jpyc", "500000000000000000", json!({ "extra": { "name": "JPYC" } }));
        assert_eq!(judge_one(name, &l, &open()).unwrap_err(), "market_quote_invalid");
    }

    #[test]
    fn an_amount_over_the_listed_max_the_hard_cap_or_the_budget_is_refused_in_its_own_unit() {
        let l = all_prices();
        // over the listing's maximum
        let over = (15_000 * E18 + 1).to_string();
        assert_eq!(judge_one(asset_entry("jpyc", &over, json!({})), &l, &open()).unwrap_err(), "market_over_listed_max");
        // over the hard cap while the listing (built by hand, past the check) lists more: JPYC 15,000, AVAX 10, USDC 100
        let big = v2_listing(&[("usdc", "1", "1000000000"), ("jpyc", "1", "999999999999999999999999"), ("avax", "1", "999999999999999999999")]);
        let mut wide = Prefs::open();
        wide.set_budget(AssetId::Jpyc, u128::MAX);
        wide.set_budget(AssetId::Avax, u128::MAX);
        assert_eq!(judge_one(asset_entry("jpyc", &over, json!({})), &big, &wide).unwrap_err(), "market_over_hard_cap");
        assert_eq!(judge_one(asset_entry("avax", &(10 * E18 + 1).to_string(), json!({})), &big, &wide).unwrap_err(), "market_over_hard_cap");
        assert_eq!(judge_one(asset_entry("usdc", "100000001", json!({})), &big, &wide).unwrap_err(), "market_over_hard_cap");
        // exactly at the cap is fine once the budget allows it, and the default budget is below it
        assert_eq!(judge_one(asset_entry("jpyc", &(15_000 * E18).to_string(), json!({})), &big, &Prefs::open()).unwrap_err(), "market_over_requested_max");
        assert!(judge_one(asset_entry("jpyc", &(15_000 * E18).to_string(), json!({})), &big, &wide).unwrap().is_some());
        // the listing check refuses a listed maximum above the cap
        let bad = v2_listing(&[("jpyc", "1", "999999999999999999999999")]);
        assert_eq!(crate::byok::market::check_listing(&bad, &[v2_net()]).err(), Some("market_listing_invalid".to_owned()));
    }

    #[test]
    fn budgets_are_per_asset_and_never_pooled() {
        let l = all_prices();
        let mut prefs = Prefs::open();
        prefs.set_budget(AssetId::Jpyc, E18 / 10); // 0.1 JPYC: less than the 0.5 asked
        prefs.set_budget(AssetId::Avax, 10 * E18); // ample
        assert_eq!(judge_one(asset_entry("jpyc", "500000000000000000", json!({})), &l, &prefs).unwrap_err(), "market_over_requested_max");
        assert!(judge_one(asset_entry("avax", "125000000000000", json!({})), &l, &prefs).unwrap().is_some(), "AVAX's ample budget does not rescue JPYC, and JPYC's small one does not stop AVAX");
        // no default budget is above its cap
        for id in AssetId::ALL {
            let asset = v2_net().asset(id).unwrap();
            assert!(Prefs::with_usdc(0).budget(&asset) <= asset.hard_cap);
        }
        let caps: Vec<u128> = AssetId::ALL.iter().map(|id| v2_net().asset(*id).unwrap().hard_cap).collect();
        assert_eq!(caps, vec![100_000_000, 15_000 * E18, 10 * E18, 100_000_000]);
        // a budget above the cap is clamped to it
        let mut huge = Prefs::open();
        huge.set_budget(AssetId::Avax, u128::MAX);
        assert_eq!(huge.budget(&v2_net().asset(AssetId::Avax).unwrap()), 10 * E18);
    }

    #[test]
    fn a_jpyc_price_beyond_u64_is_read_exactly() {
        // 2e19 > u64::MAX (about 1.8e19), 15,000 JPYC is 1.5e22
        let raw = json!({ "providerName": "p", "baseUrl": "https://api.example.com", "network": "eip155:43113", "payeeAddress": v2_splitter(),
            "sellerAddress": SELLER, "maxPriceAtomic": 0, "prices": [{ "asset": "jpyc", "priceAtomic": "20000000000000000000", "maxPriceAtomic": "15000000000000000000000" }] });
        let l: Listing = serde_json::from_value(raw).unwrap();
        assert_eq!(l.max_for(AssetId::Jpyc), Some(15_000 * E18));
        assert_eq!(l.prices[0].price_atomic, 20_000_000_000_000_000_000);
        let offer = judge_one(asset_entry("jpyc", "20000000000000000000", json!({})), &l, &Prefs::open()).unwrap();
        assert_eq!(offer.unwrap().amount, 20_000_000_000_000_000_000);
        // a float in the legacy field is refused
        assert!(serde_json::from_value::<Listing>(json!({ "providerName": "p", "baseUrl": "x", "network": "n", "maxPriceAtomic": 1.5, "payeeAddress": "a", "sellerAddress": "b" })).is_err());
    }

    #[test]
    fn jpyc_and_avax_need_a_v2_factory_and_the_v1_splitter_is_never_their_payee() {
        let l = all_prices();
        // the built-in Fuji table has no V2 factory yet: they fail closed
        let built_in = fuji();
        assert!(!built_in.v2_on());
        let v1_listing = Listing { payee_address: splitter(), ..l.clone() };
        let e = judge_direct(&json!([asset_entry("jpyc", "1", json!({ "payTo": splitter() }))]), &v1_listing, &built_in, &open(), false);
        assert_eq!(e.err(), Some("market_factory_unset".to_owned()));
        // with V2 configured, the V1 splitter as payTo is a mismatch
        let e = judge_one(asset_entry("avax", "125000000000000", json!({ "payTo": splitter() })), &l, &open());
        assert_eq!(e.err(), Some("market_payee_mismatch".to_owned()));
        // mainnet: the V2 factory is set (2026-11-29), and MAINNET_ASSETS opens JPYC, EURC and AVAX there
        let main = nets().into_iter().find(|n| n.chain_id == 43114).unwrap();
        assert!(main.v2_on());
        assert!(main.payee_for(&main.table_asset(AssetId::Avax).unwrap(), SELLER).is_ok());
        assert!(main.asset(AssetId::Jpyc).is_some() && main.asset(AssetId::Avax).is_some() && main.asset(AssetId::Eurc).is_some());
        assert!(main.table_asset(AssetId::Eurc).is_some() && nets().iter().find(|n| n.chain_id == 84532).unwrap().asset(AssetId::Avax).is_none());
    }

    #[test]
    fn the_asset_is_chosen_by_the_users_order_never_by_price() {
        // JPYC's and AVAX's numbers are far "cheaper" than USDC's: the order still wins
        let l = v2_listing(&[("usdc", "9000000", "100000000"), ("jpyc", "1", "1000"), ("avax", "1", "1000")]);
        let entries = json!([asset_entry("avax", "1", json!({})), asset_entry("jpyc", "1", json!({})), asset_entry("usdc", "9000000", json!({}))]);
        let order = |prefs: &Prefs| judge_direct_offers(&entries, &l, &v2_net(), prefs, false).unwrap().iter().map(|o| o.asset.id).collect::<Vec<_>>();
        assert_eq!(order(&Prefs::open()), vec![AssetId::Usdc, AssetId::Jpyc, AssetId::Avax], "the default order is USDC, JPYC, AVAX");
        let mut avax_first = Prefs::open();
        avax_first.order = vec![AssetId::Avax, AssetId::Jpyc, AssetId::Usdc];
        assert_eq!(order(&avax_first), vec![AssetId::Avax, AssetId::Jpyc, AssetId::Usdc]);
        // an explicit choice returns only that asset and is never replaced by another
        let mut chosen = Prefs::open();
        chosen.chosen = Some(AssetId::Jpyc);
        assert_eq!(order(&chosen), vec![AssetId::Jpyc]);
        let usdc_only = json!([asset_entry("usdc", "9000000", json!({}))]);
        assert_eq!(judge_direct_offers(&usdc_only, &l, &v2_net(), &chosen, false).err(), Some("market_asset_not_offered".to_owned()));
        // a wallet that holds only AVAX pays in AVAX although USDC comes first; one that holds nothing stops
        let w = Wallet { balances: vec![("0x0000000000000000000000000000000000000000".into(), 5)], ..Wallet::new(&temp()) };
        let offers = judge_direct_offers(&entries, &l, &v2_net(), &Prefs::open(), false).unwrap();
        assert_eq!(block(pick_offer(&w, &v2_net(), offers, BUYER)).unwrap().asset.id, AssetId::Avax);
        let w = Wallet { balances: vec![(FUJI_USDC.into(), 0)], ..Wallet::new(&temp()) };
        let offers = judge_direct_offers(&entries, &l, &v2_net(), &Prefs::open(), false).unwrap();
        assert_eq!(block(pick_offer(&w, &v2_net(), offers, BUYER)).err(), Some("market_insufficient_balance".to_owned()));
    }

    #[test]
    fn the_ui_settings_are_read_strictly() {
        use crate::byok::market::prefs_from_ui;
        let ok = prefs_from_ui(2500, Some(&json!({ "jpyc": "1000", "avax": "5" })), Some("avax"), Some(&["avax".to_owned(), "jpyc".to_owned(), "usdc".to_owned()])).unwrap();
        assert_eq!(ok.chosen, Some(AssetId::Avax));
        assert_eq!(ok.order, vec![AssetId::Avax, AssetId::Jpyc, AssetId::Usdc]);
        // a JSON number cannot carry 18 decimals; unknown asset ids and repeats are refused
        assert!(prefs_from_ui(1, Some(&json!({ "jpyc": 1000 })), None, None).is_err());
        assert!(prefs_from_ui(1, Some(&json!({ "doge": "1" })), None, None).is_err());
        assert!(prefs_from_ui(1, None, Some("doge"), None).is_err());
        assert!(prefs_from_ui(1, None, None, Some(&["usdc".to_owned(), "usdc".to_owned()])).is_err());
        assert!(prefs_from_ui(1, Some(&json!({ "jpyc": "0" })), None, None).is_err());
    }

    #[test]
    fn amounts_are_shown_in_their_own_unit_with_exact_decimals_and_no_conversion() {
        assert_eq!(amount_text(E18 / 2, 18), "0.5");
        assert_eq!(amount_text(125_000_000_000_000, 18), "0.000125");
        assert_eq!(amount_text(15_000 * E18, 18), "15000");
        assert_eq!(amount_text(1, 18), "0.000000000000000001");
        assert_eq!(amount_text(10_000, 6), "0.01");
        assert_eq!(amount_text(20_000_000_000_000_000_000, 18), "20");
        // the confirmation of each asset: own unit, own decimals, gas wording, and no conversion anywhere
        let l = all_prices();
        for (id, amount, symbol, needle) in [("usdc", "2500", "USDC", "0.0025 USDC"), ("jpyc", "500000000000000000", "JPYC", "0.5 JPYC"), ("avax", "125000000000000", "AVAX", "0.000125 AVAX")] {
            let offer = judge_one(asset_entry(id, amount, json!({})), &l, &open()).unwrap().unwrap();
            let text = direct_summary(&l, &offer, &v2_net(), BUYER, "GET /x");
            assert!(text.contains(needle), "{text}");
            assert!(text.contains(&format!("原子単位 {amount}")) && text.contains("最大の請求額") && text.contains(&format!("{symbol}（原子単位")));
            assert!(text.contains("ガス代") && text.contains("AVAX"));
            for banned in ["≈", "USD換算", "円換算", "換算", "どこで", "入手", "購入"] {
                assert!(!text.contains(banned), "{banned} in {text}");
            }
        }
        // the 1% split is shown in the same unit
        let avax = judge_one(asset_entry("avax", "125000000000000", json!({})), &l, &open()).unwrap().unwrap();
        let text = direct_summary(&l, &avax, &v2_net(), BUYER, "GET /x");
        assert!(text.contains("Hub手数料 1% = 0.00000125 AVAX") && text.contains("= 0.00012375 AVAX"), "{text}");
        // mainnet says the real asset
        let main = Network { factory_v2: V2_FACTORY.into(), init_hash_v2: V2_HASH.into(), ..nets().into_iter().find(|n| n.chain_id == 43114).unwrap() };
        let text = direct_summary(&l, &avax, &main, BUYER, "GET /x");
        assert!(text.contains("本物の AVAX が実際に支払われます"), "{text}");
    }

    // ---- the native transaction

    fn native_data(valid_before: i64) -> String {
        native_pay_calldata(&parse_hex32(R).unwrap(), valid_before).unwrap()
    }

    #[test]
    fn only_pay_ref_valid_before_to_the_splitter_with_the_price_may_be_sent() {
        let (now, sp) = (now_secs(), v2_splitter());
        let ok = |to: &str, value: u128, data: &str, chain: u64| validate_native_tx(chain, 43113, to, &sp, value, 1000, data, now, 300);
        let data = native_data(now + 200);
        assert!(ok(&sp, 1000, &data, 43113).is_ok());
        assert!(ok(PAY_TO, 1000, &data, 43113).is_err(), "another recipient");
        assert!(ok(&sp, 1001, &data, 43113).is_err(), "more than the price");
        assert!(ok(&sp, 999, &data, 43113).is_err(), "less than the price");
        assert!(ok(&sp, 1000, &data, 43114).is_err(), "another chain");
        // an expired validBefore, and one beyond the quote's window
        assert!(ok(&sp, 1000, &native_data(now - 1), 43113).is_err());
        assert!(ok(&sp, 1000, &native_data(now), 43113).is_err());
        assert!(ok(&sp, 1000, &native_data(now + 301), 43113).is_err());
        // another function of the splitter, and a zero ref
        let distribute = format!("0x{}{}{:064x}", &hex32(&keccak(b"distributeNative()"))[2..10], R.trim_start_matches("0x"), now + 200);
        assert!(ok(&sp, 1000, &distribute, 43113).is_err());
        let zero_ref = native_pay_calldata(&[0u8; 32], now + 200).unwrap();
        assert!(ok(&sp, 1000, &zero_ref, 43113).is_err());
        assert!(ok(&sp, 1000, &format!("{data}00"), 43113).is_err(), "trailing bytes");
        assert!(validate_native_tx(43113, 43113, &sp, &sp, 0, 0, &data, now, 300).is_err(), "no zero payments");
        assert_eq!(&data[..10], format!("0x{}", &hex32(&keccak(b"pay(bytes32,uint256)"))[2..10]));
    }

    #[test]
    fn a_paid_event_from_a_contract_that_is_not_the_splitter_is_not_the_payment() {
        let paid = hex32(&keccak(b"Paid(address,bytes32,uint256)"));
        let from_word = format!("0x{:0>64}", BUYER.trim_start_matches("0x"));
        let topics = [paid.clone(), from_word.clone(), R.to_owned()];
        let sp = v2_splitter();
        let log = |address: &str, t: &[String]| json!({ "address": address, "topics": t, "transactionHash": format!("0x{}", "cd".repeat(32)) });
        let good = json!([log(&sp, &topics)]);
        assert_eq!(matching_log(&good, &sp, &topics), Some(format!("0x{}", "cd".repeat(32))));
        // the same event from another contract (a look-alike that emits Paid) is refused
        assert_eq!(matching_log(&json!([log(PAY_TO, &topics)]), &sp, &topics), None);
        // the splitter's log of another payer or another ref
        let other_payer = [paid.clone(), format!("0x{:0>64}", SELLER.trim_start_matches("0x")), R.to_owned()];
        assert_eq!(matching_log(&json!([log(&sp, &other_payer)]), &sp, &topics), None);
        let other_ref = [paid, from_word, format!("0x{}", "02".repeat(32))];
        assert_eq!(matching_log(&json!([log(&sp, &other_ref)]), &sp, &topics), None);
        // one right log among wrong ones is found
        assert!(matching_log(&json!([log(PAY_TO, &topics), log(&sp, &topics)]), &sp, &topics).is_some());
    }

    fn call_v2(w: &Wallet, t: &Api, dir: &PathBuf, l: &Listing, prefs: Prefs, pay_again: bool) -> Result<crate::byok::market::ApiOutcome, String> {
        let store = Store::new(dir.clone());
        let cache = InfoCache::default();
        let plans = PayPlans { chain: &NoChain, store: &store, cache: &cache };
        let req = ApiRequest { prefs: Some(prefs), ..get(pay_again) };
        block(request_with(&[v2_net()], t, w, Some(&plans), l, &req))
    }

    #[test]
    fn a_splitter_without_code_or_with_another_seller_is_refused_before_anything_is_sent() {
        // an address with no code answers "0x" to seller()
        assert_eq!(splitter_seller_matches("0x", SELLER).err(), Some("market_splitter_not_deployed".to_owned()));
        assert_eq!(splitter_seller_matches("", SELLER).err(), Some("market_splitter_not_deployed".to_owned()));
        assert_eq!(splitter_seller_matches(&format!("0x{:0>64}", OTHER_SELLER.trim_start_matches("0x")), SELLER).err(), Some("market_splitter_mismatch".to_owned()));
        assert_eq!(splitter_seller_matches("0x12", SELLER).err(), Some("market_chain_bad_response".to_owned()));
        assert!(splitter_seller_matches(&format!("0x{:0>64}", SELLER.trim_start_matches("0x")), SELLER).is_ok());
        // the flow: payTo has no code -> nothing recorded, nothing signed, nothing sent
        let dir = temp();
        let w = Wallet { native_ready: Err("market_splitter_not_deployed"), ..Wallet::new(&dir) };
        let t = Api::new(vec![quote(vec![asset_entry("avax", "125000000000000", json!({}))])]);
        let error = call_v2(&w, &t, &dir, &all_prices(), Prefs::open(), false).unwrap_err();
        assert_eq!(error, "market_splitter_not_deployed");
        assert_eq!(w.count("native_broadcast"), 0);
        assert!(all(&Store::new(dir.clone())).is_empty());
        assert!(t.sent().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_avax_payment_records_before_it_sends_and_names_the_asset_and_the_ref_in_its_header() {
        let dir = temp();
        let w = Wallet::new(&dir);
        let t = Api::new(vec![quote(vec![asset_entry("avax", "125000000000000", json!({}))]), served()]);
        let out = call_v2(&w, &t, &dir, &all_prices(), Prefs::open(), false).unwrap();
        assert_eq!((out.payment_mode.as_str(), out.paid_atomic.as_str(), out.paid_asset.as_str()), ("exact", "125000000000000", "avax"));
        // no EIP-3009 signature, one native transaction carrying exactly the price to the splitter
        assert_eq!(w.count("sign"), 0);
        let natives = w.natives.lock().unwrap().clone();
        assert_eq!(natives.len(), 1);
        assert_eq!((natives[0].0, natives[0].1.as_str()), (125_000_000_000_000, v2_splitter().as_str()));
        assert!(natives[0].2.starts_with(&format!("0x{}", &hex32(&keccak(b"pay(bytes32,uint256)"))[2..10])));
        // the record was on disk before the send, without a hash
        assert_eq!(*w.seen_in_store.lock().unwrap(), vec![(true, true)]);
        // the header: asset id "avax", and the ref in `nonce` (the same ref the transaction carries)
        let header = header_json(&t.sent()[0]);
        assert_eq!(header["asset"], "avax");
        assert_eq!(header["nonce"].as_str().unwrap().trim_start_matches("0x"), &natives[0].2[10..74]);
        assert!(header["r"].as_str().is_some() && header["txHash"].as_str().is_some());
        // the confirmation said AVAX in its own unit
        assert!(w.summaries.lock().unwrap()[0].contains("0.000125 AVAX"));
        assert!(all(&Store::new(dir.clone())).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_jpyc_payment_signs_with_the_jpy_coin_domain_and_the_header_names_jpyc() {
        let dir = temp();
        let w = Wallet::new(&dir);
        let t = Api::new(vec![quote(vec![asset_entry("jpyc", "500000000000000000", json!({}))]), served()]);
        let out = call_v2(&w, &t, &dir, &all_prices(), Prefs::open(), false).unwrap();
        assert_eq!((out.paid_atomic.as_str(), out.paid_asset.as_str()), ("500000000000000000", "jpyc"));
        assert_eq!((w.count("sign"), w.count("broadcast")), (1, 1));
        assert!(w.calldata.lock().unwrap()[0].starts_with("0xe3ee160e"));
        assert_eq!(header_json(&t.sent()[0])["asset"], "jpyc");
        // USDC keeps the 0.5.x header (no asset field)
        let dir2 = temp();
        let (w2, t2) = (Wallet::new(&dir2), Api::new(vec![quote(vec![asset_entry("usdc", "2500", json!({}))]), served()]));
        call_v2(&w2, &t2, &dir2, &all_prices(), Prefs::open(), false).unwrap();
        assert!(header_json(&t2.sent()[0]).get("asset").is_none());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn the_typed_data_of_a_jpyc_authorization_is_checked_against_the_asset_not_usd_coin() {
        let offer = judge_one(asset_entry("jpyc", "500000000000000000", json!({})), &all_prices(), &open()).unwrap().unwrap();
        let typed = crate::ai_client::payment_typed_data(&offer.req, BUYER, R, now_secs() + 600);
        assert_eq!(typed["domain"]["name"], "JPY Coin");
        assert_eq!(typed["domain"]["version"], "1");
        assert!(validate_direct_typed(&typed, 43113, JPYC, &v2_splitter(), now_secs()).is_ok());
        assert!(validate_direct_typed(&typed, 43113, FUJI_USDC, &v2_splitter(), now_secs()).is_err(), "signed for another token");
        // an expired or too-far validBefore is refused here too
        let mut late = typed.clone();
        late["message"]["validBefore"] = json!((now_secs() + 99_999).to_string());
        assert!(validate_direct_typed(&late, 43113, JPYC, &v2_splitter(), now_secs()).is_err());
        let mut past = typed;
        past["message"]["validBefore"] = json!((now_secs() - 1).to_string());
        assert!(validate_direct_typed(&past, 43113, JPYC, &v2_splitter(), now_secs()).is_err());
    }

    #[test]
    fn a_used_ref_is_never_paid_again_and_a_crash_after_the_broadcast_is_followed_up() {
        let dir = temp();
        let store = Store::new(dir.clone());
        // a payment that was broadcast (hash on record) whose answer never arrived
        let w = Wallet::new(&dir);
        let t = Api::new(vec![quote(vec![asset_entry("avax", "125000000000000", json!({}))]), pending(), pending(), pending(), pending()]);
        let first = call_v2(&w, &t, &dir, &all_prices(), Prefs::open(), false);
        assert_eq!(first.unwrap_err(), "market_payment_unresolved");
        assert_eq!(w.count("native_broadcast"), 1);
        let rec = all(&store).pop().unwrap();
        assert!(rec.tx_hash.is_some() && rec.asset == "0x0000000000000000000000000000000000000000" && rec.asset_id == "avax");
        // the same request again resumes: the same header, no second send
        let w2 = Wallet::new(&dir);
        let t2 = Api::new(vec![quote(vec![asset_entry("avax", "125000000000000", json!({}))]), served()]);
        let done = call_v2(&w2, &t2, &dir, &all_prices(), Prefs::open(), false).unwrap();
        assert_eq!(done.paid_asset, "avax");
        assert_eq!(w2.count("native_broadcast"), 0, "the ref was used: nothing is sent again");
        assert_eq!(header_json(&t2.sent()[0])["nonce"], header_json(&t.sent()[0])["nonce"]);
        // a reverted transaction whose ref was used by another transaction is followed, not repaid
        let dir3 = temp();
        let w3 = Wallet::new(&dir3);
        *w3.receipts.lock().unwrap() = vec![TxState::Reverted, TxState::Mined { block: 100, time: now_secs() as u64 }];
        *w3.native_state.lock().unwrap() = vec![Auth::UsedIn(Some(format!("0x{}", "ee".repeat(32))))];
        let t3 = Api::new(vec![quote(vec![asset_entry("avax", "125000000000000", json!({}))]), served()]);
        assert!(call_v2(&w3, &t3, &dir3, &all_prices(), Prefs::open(), false).is_ok());
        assert_eq!(w3.count("native_broadcast"), 1);
        // a reverted transaction whose ref was never used moved nothing: the record goes
        let dir4 = temp();
        let w4 = Wallet::new(&dir4);
        *w4.receipts.lock().unwrap() = vec![TxState::Reverted];
        *w4.native_state.lock().unwrap() = vec![Auth::Unused];
        let t4 = Api::new(vec![quote(vec![asset_entry("avax", "125000000000000", json!({}))])]);
        assert_eq!(call_v2(&w4, &t4, &dir4, &all_prices(), Prefs::open(), false).unwrap_err(), "market_payment_reverted");
        assert!(all(&Store::new(dir4.clone())).is_empty());
        for d in [dir, dir3, dir4] {
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn the_kits_new_refusals_end_the_payment_with_their_own_codes() {
        for (kit, ours) in [("payment_asset_unknown", "market_payment_asset_unknown"), ("payment_plan_unknown", "market_payment_plan_unknown")] {
            let dir = temp();
            let w = Wallet::new(&dir);
            let t = Api::new(vec![quote(vec![asset_entry("jpyc", "500000000000000000", json!({}))]), answer(402, kit)]);
            assert_eq!(call_v2(&w, &t, &dir, &all_prices(), Prefs::open(), false).unwrap_err(), ours);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_monthly_plan_is_usdc_only() {
        let l = all_prices();
        let entry = |id: &str, amount: &str| {
            let mut e = asset_entry(id, amount, json!({}));
            for (k, v) in [("plan", json!("monthly")), ("periodDays", json!(30)), ("quota", Value::Null)] {
                e["extra"][k] = v;
            }
            e
        };
        assert!(judge_direct(&json!([entry("usdc", "5000000")]), &l, &v2_net(), &open(), true).unwrap().is_some());
        assert_eq!(judge_direct(&json!([entry("jpyc", "1")]), &l, &v2_net(), &open(), true).err(), Some("market_asset_mismatch".to_owned()));
        assert_eq!(judge_direct(&json!([entry("avax", "1")]), &l, &v2_net(), &open(), true).err(), Some("market_asset_mismatch".to_owned()));
    }

    #[test]
    fn usage_is_not_summed_across_assets() {
        assert_eq!(crate::byok::market::usage_paid("usdc", "2500"), "2500");
        assert_eq!(crate::byok::market::usage_paid("", "2500"), "2500");
        assert_eq!(crate::byok::market::usage_paid("jpyc", "500000000000000000"), "0");
        assert_eq!(crate::byok::market::usage_paid("avax", "1"), "0");
    }

    fn eurc_listing() -> Listing {
        v2_listing(&[("usdc", "2500", "100000000"), ("eurc", "2500000", "100000000")])
    }

    #[test]
    fn eurc_is_paid_like_usdc_with_the_network_s_own_domain_name() {
        let l = eurc_listing();
        let offer = judge_one(asset_entry("eurc", "2500000", json!({})), &l, &open()).unwrap().unwrap();
        assert_eq!((offer.asset.id, offer.amount, offer.asset.decimals, offer.asset.method), (AssetId::Eurc, 2_500_000, 6, Method::Eip3009));
        assert_eq!(offer.req.asset, EURC_FUJI);
        // the typed data carries "EUR Coin" / "2" on Fuji and is checked against the token
        let typed = crate::ai_client::payment_typed_data(&offer.req, BUYER, R, now_secs() + 600);
        assert_eq!((typed["domain"]["name"].as_str(), typed["domain"]["version"].as_str()), (Some("EUR Coin"), Some("2")));
        assert!(validate_direct_typed(&typed, 43113, EURC_FUJI, &v2_splitter(), now_secs()).is_ok());
        // mainnet: its own address and its own name
        let main = Network { factory_v2: V2_FACTORY.into(), init_hash_v2: V2_HASH.into(), ..nets().into_iter().find(|n| n.chain_id == 43114).unwrap() };
        let eurc = main.table_asset(AssetId::Eurc).unwrap();
        assert_eq!((eurc.address.as_str(), eurc.name.as_str(), eurc.version.as_str()), (EURC_MAIN, "Euro Coin", "2"));
        // each payment is shown in EURC, 6 places, with no conversion
        let text = direct_summary(&l, &offer, &v2_net(), BUYER, "GET /x");
        assert!(text.contains("2.5 EURC") && text.contains("Hub手数料 1% = 0.025 EURC") && !text.contains("換算"), "{text}");
    }

    #[test]
    fn a_wrong_eurc_domain_name_is_refused() {
        let l = eurc_listing();
        // mainnet's name on Fuji, a USDC name, and a wrong version
        for over in [json!({ "extra": { "name": "Euro Coin" } }), json!({ "extra": { "name": "USD Coin" } }), json!({ "extra": { "name": "EURC" } }), json!({ "extra": { "version": "1" } })] {
            assert_eq!(judge_one(asset_entry("eurc", "2500000", over), &l, &open()).unwrap_err(), "market_quote_invalid");
        }
        // and Fuji's name on mainnet
        let main = Network { factory_v2: V2_FACTORY.into(), init_hash_v2: V2_HASH.into(), ..nets().into_iter().find(|n| n.chain_id == 43114).unwrap() };
        let on_main = Listing { network: "eip155:43114".into(), payee_address: main.payee_of(SELLER).unwrap(), ..l.clone() };
        let entry = json!({ "scheme": "hub-direct", "network": "eip155:43114", "amount": "2500000", "asset": EURC_MAIN, "payTo": main.payee_of(SELLER).unwrap(), "maxTimeoutSeconds": 300,
            "extra": { "assetId": "eurc", "method": "eip3009", "decimals": 6, "name": "EUR Coin", "version": "2", "seller": SELLER,
                "gateBinding": { "v": 1, "gateId": GATE_ID, "required": true }, "minConfirmations": 1, "maxAgeSeconds": 86400, "header": HEADER } });
        // mainnet EURC is open (2026-11-29): Fuji's "EUR Coin" is the wrong domain there, mainnet's "Euro Coin" passes
        assert_eq!(judge_direct(&json!([entry.clone()]), &on_main, &main, &open(), false).unwrap_err(), "market_quote_invalid");
        let mut right = entry;
        right["extra"]["name"] = json!("Euro Coin");
        assert!(judge_direct(&json!([right]), &on_main, &main, &open(), false).is_ok());
        // the other network's EURC token address is a wrong asset
        let mut other = asset_entry("eurc", "2500000", json!({ "asset": EURC_MAIN }));
        other["extra"]["name"] = json!("Euro Coin");
        assert_eq!(judge_one(other, &l, &open()).unwrap_err(), "market_asset_mismatch");
    }

    #[test]
    fn eurc_has_its_own_cap_and_budget_and_is_never_pooled() {
        let l = v2_listing(&[("eurc", "1", "999999999999")]);
        let over = judge_one(asset_entry("eurc", "100000001", json!({})), &l, &open());
        assert_eq!(over.unwrap_err(), "market_over_hard_cap", "100 EURC is the cap");
        let ok = judge_one(asset_entry("eurc", "10000000", json!({})), &l, &open()).unwrap();
        assert!(ok.is_some(), "the default budget is 10 EURC");
        assert_eq!(judge_one(asset_entry("eurc", "10000001", json!({})), &l, &open()).unwrap_err(), "market_over_requested_max");
        let mut prefs = Prefs::open();
        prefs.set_budget(AssetId::Usdc, 1);
        prefs.set_budget(AssetId::Eurc, 50_000_000);
        assert!(judge_one(asset_entry("eurc", "40000000", json!({})), &l, &prefs).unwrap().is_some(), "USDC's tiny budget does not touch EURC's");
        let mut huge = Prefs::open();
        huge.set_budget(AssetId::Eurc, u128::MAX);
        assert_eq!(huge.budget(&v2_net().asset(AssetId::Eurc).unwrap()), 100_000_000);
        // the default order has EURC last
        assert_eq!(*AssetId::DEFAULT_ORDER.last().unwrap(), AssetId::Eurc);
    }
}
