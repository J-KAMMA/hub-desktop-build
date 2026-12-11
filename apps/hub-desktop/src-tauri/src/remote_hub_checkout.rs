//! Buying a digital product from ANOTHER Hub inside Hub Desktop (2026-12-12, owner request 「他のハブでも買えるようにして」;
//! docs/hub-cross-hub-checkout-2026-12-12/DESIGN.md).
//!
//! - Device account per origin: the same Account desktop protocol, but at that Hub's own origin, stored in its own OS-store
//!   entry (`remote-device-v1:<origin>`, the origin also written inside). The main Hub's entry is never read here, and the
//!   main Hub origin is refused, so its device key, assertions and identifiers never go to another Hub.
//! - Fixed paths only (`AccountVerb`, `CommerceVerb`), confined to that origin. No redirects, bounded bodies.
//! - Payment: a plain ERC-20 `transfer(payoutWallet, amount)` rebuilt here, or (owner decision 2026-12-12
//!   「中身の一致で確かめる」) that Hub's own HubMarketplacePaymentV4 (digital) or HubGoodsEscrowV2 (shipped goods), accepted
//!   only after `hub_contract_match` proves from two agreeing RPCs that its runtime code is ours byte for byte (immutables
//!   masked, then read and bounded: 1% fee rule, allowlisted token, SBT bound to it). The approval is for the exact amount and
//!   every calldata word is vetted before the one wallet confirmation, which names the seller Hub, contract, chain, amount
//!   and fee. No calldata from the window.
//! - Other-Hub data is untrusted: the order is re-vetted word by word and any mismatch fails closed.
//! - Link flow (2026-12-12, owner decision 「つなげるようにする」): the Hub's public capability doc
//!   (`/.well-known/hub-desktop`) names `account-v1` (Account desktop API) or `hub-local-v1` (the Hub-local device link in
//!   the AGPL package, `/api/desktop-link/v1`). Anything else fails closed. A Hub-local assertion is checked to be bound to
//!   that origin and is not forwarded anywhere.
//! - Physical goods (2026-12-12, owner decision 「買えるようにする」): only when that Hub advertises
//!   `commerce.deviceShippingAddress`. The address is typed on the device for that one order, shown back in a native
//!   confirmation naming the destination origin, sent only to that origin's Commerce, never stored or logged here.
//! - Orders survive restarts (`OrderBook`, one AES-GCM record per origin, key in the OS store; the access token is inside
//!   the ciphertext only).

use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::node_identity::NodeKey;

const SERVICE: &str = "com.jkamma.hub.desktop-account";
const SLOT_PREFIX: &str = "remote-device-v1:";
const ACCOUNT_MAX_BYTES: usize = 64 * 1024;
const CAPABILITY_MAX_BYTES: usize = 16 * 1024;
const COMMERCE_MAX_BYTES: usize = 2 * 1024 * 1024;
const COMMERCE_PREFIX: &str = "/shopping/api/commerce/api/v1";
const ACCOUNT_PREFIX: &str = "/account/api/v1";
const HUB_LOCAL_PREFIX: &str = "/api/desktop-link/v1";
const CAPABILITY_PATH: &str = "/.well-known/hub-desktop";
const HUB_LOCAL_PROOF_PREFIX: &str = "hub-local-desktop-proof-v1";
const TRANSFER_SELECTOR: &str = "a9059cbb";
const MAX_PENDING: usize = 20;
const MAX_KEPT_ORDERS: usize = 50;
const ZERO: &str = "0x0000000000000000000000000000000000000000";

// ------------------------------------------------------------------ link flow

/// How a Hub links a desktop device. Records saved before the capability doc existed used the Account flow.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum Flow {
    #[default]
    #[serde(rename = "account-v1")]
    Account,
    #[serde(rename = "hub-local-v1")]
    HubLocal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capability { pub flow: Flow, pub device_shipping_address: bool }

/// The Hub's public capability doc. It must name this very origin and a known flow; otherwise nothing is linked.
pub fn parse_capability(origin: &str, doc: &Value) -> Result<Capability, String> {
    let unsupported = || "remote_hub_link_unsupported".to_owned();
    if doc.get("version").and_then(Value::as_u64) != Some(1) || text(doc, "origin") != Some(origin) { return Err(unsupported()); }
    let flow = match text(doc, "deviceLink") { Some("account-v1") => Flow::Account, Some("hub-local-v1") => Flow::HubLocal, _ => return Err(unsupported()) };
    let device_shipping_address = doc.get("commerce").and_then(|c| c.get("deviceShippingAddress")).and_then(Value::as_bool) == Some(true);
    Ok(Capability { flow, device_shipping_address })
}

pub async fn fetch_capability(origin: &str) -> Result<Capability, String> {
    let response = client()?.get(format!("{origin}{CAPABILITY_PATH}")).send().await.map_err(|_| "remote_hub_unavailable")?;
    let (status, body) = bounded(response, CAPABILITY_MAX_BYTES).await?;
    if !(200..300).contains(&status) { return Err("remote_hub_link_unsupported".into()); }
    parse_capability(origin, &body)
}

/// The proof the device key signs. The Hub-local flow binds the origin into the message, so a proof for one Hub is not a
/// proof for another.
pub fn proof_message(flow: Flow, origin: &str, device_id: &str, challenge_id: &str, nonce: &str) -> String {
    match flow {
        Flow::Account => crate::desktop_account::proof_message(device_id, challenge_id, nonce),
        Flow::HubLocal => format!("{HUB_LOCAL_PROOF_PREFIX}\n{origin}\n{device_id}\n{challenge_id}\n{nonce}"),
    }
}

/// A Hub-local assertion must be issued by and for that origin, for the desktop purpose, about this device, and short-lived.
/// (Its signature is that Hub's own secret; the device cannot and need not check it. It is used only as a live-link check.)
pub fn hub_local_assertion_ok(assertion: &str, origin: &str, device_id: &str, now: i64) -> bool {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let parts: Vec<&str> = assertion.split('.').collect();
    if assertion.len() > 4096 || parts.len() != 3 { return false; }
    let Some(claims) = URL_SAFE_NO_PAD.decode(parts[1]).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return false };
    let (Some(iat), Some(exp)) = (claims.get("iat").and_then(Value::as_i64), claims.get("exp").and_then(Value::as_i64)) else { return false };
    text(&claims, "iss") == Some(origin) && text(&claims, "aud") == Some(origin) && text(&claims, "purpose") == Some("hub_local_desktop")
        && text(&claims, "sub") == Some(device_id) && exp > now && iat <= now + 30 && exp - iat <= 120
}

// ------------------------------------------------------------------ origins

/// Origins that belong to the main Hub. This module refuses them: the main Hub has its own account (`desktop_account.rs`).
pub fn main_origins() -> Vec<String> {
    let mut out = vec!["https://hub.jkamma.com".to_owned()];
    let configured = crate::hub_window::hub_url(std::env::var("HUB_APP_URL").ok().as_deref());
    for raw in [Some(configured), crate::commerce::commerce_base().ok()] {
        if let Some(origin) = raw.and_then(|r| reqwest::Url::parse(&r).ok()).map(|u| u.origin().ascii_serialization()) {
            if !out.contains(&origin) { out.push(origin); }
        }
    }
    out
}

/// A remote Hub origin: an added-Hub origin (`hub_network::origin`) that is not the main Hub.
pub fn remote_origin(raw: &str, mains: &[String]) -> Result<String, String> {
    let origin = crate::hub_network::origin(raw).map_err(|_| "remote_hub_origin_invalid".to_owned())?;
    if mains.iter().any(|main| main == &origin) { return Err("remote_hub_is_main".into()); }
    Ok(origin)
}

fn id_ok(s: &str) -> bool { !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') }

// ------------------------------------------------------------------ fixed paths

pub enum AccountVerb<'a> { Begin, Poll(&'a str), Challenge(&'a str), Assertion }
pub enum CommerceVerb<'a> { Product(&'a str), Order, Submit(&'a str) }

#[cfg(test)]
pub fn account_url(origin: &str, verb: AccountVerb) -> Result<String, String> { link_url(origin, Flow::Account, verb) }

/// The four fixed link paths: under `/account/api/v1/desktop` (Account flow) or `/api/desktop-link/v1` (Hub-local flow).
pub fn link_url(origin: &str, flow: Flow, verb: AccountVerb) -> Result<String, String> {
    let tail = match verb {
        AccountVerb::Begin => "device-requests".to_owned(),
        AccountVerb::Poll(id) if id_ok(id) => format!("device-requests/{id}"),
        AccountVerb::Challenge(id) if id_ok(id) => format!("devices/{id}/challenges"),
        AccountVerb::Assertion => "assertions".to_owned(),
        _ => return Err("remote_hub_params_invalid".into()),
    };
    Ok(match flow {
        Flow::Account => format!("{origin}{ACCOUNT_PREFIX}/desktop/{tail}"),
        Flow::HubLocal => format!("{origin}{HUB_LOCAL_PREFIX}/{tail}"),
    })
}

pub fn commerce_url(origin: &str, verb: CommerceVerb) -> Result<String, String> {
    let tail = match verb {
        CommerceVerb::Product(id) if id_ok(id) => format!("products/{id}"),
        CommerceVerb::Order => "orders".to_owned(),
        CommerceVerb::Submit(id) if canonical_uuid(id) => format!("orders/{id}/submit"),
        _ => return Err("remote_hub_params_invalid".into()),
    };
    Ok(format!("{origin}{COMMERCE_PREFIX}/{tail}"))
}

fn approval_url(origin: &str, flow: Flow, request_id: &str) -> Result<String, String> {
    if !id_ok(request_id) { return Err("remote_account_state_invalid".into()); }
    Ok(match flow {
        Flow::Account => format!("{origin}/account/desktop?request={request_id}"),
        Flow::HubLocal => format!("{origin}/settings/desktop-link?request={request_id}"),
    })
}

/// The approval page of a pending link, built from the stored request (never from the window).
pub fn approval_target(store: &dyn Store, origin: &str) -> Result<String, String> {
    let device = load(store, origin)?.ok_or("remote_account_not_pending")?;
    let pending = device.pending.filter(|p| device.device_id.is_none() && pending_active(p, chrono::Utc::now())).ok_or("remote_account_not_pending")?;
    approval_url(origin, device.flow, &pending.request_id)
}

fn canonical_uuid(value: &str) -> bool { uuid::Uuid::parse_str(value).is_ok_and(|id| id.to_string() == value) }

// ------------------------------------------------------------------ per-origin store

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pending { pub request_id: String, pub poll_secret: String, pub user_code: String, pub expires_at: String }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteDevice {
    pub origin: String, pub private_key_pkcs8: String, pub device_id: Option<String>, pub pending: Option<Pending>,
    #[serde(default)]
    pub flow: Flow,
    /// Whether that Hub advertised buyer-typed shipping addresses when linked (display only; re-checked live before ordering).
    #[serde(default)]
    pub ships: bool,
}

pub trait Store: Sync {
    fn get(&self, slot: &str) -> Result<Option<String>, String>;
    fn set(&self, slot: &str, value: &str) -> Result<(), String>;
    fn delete(&self, slot: &str) -> Result<(), String>;
}

pub struct KeyringStore;
impl KeyringStore {
    fn entry(slot: &str) -> Result<keyring::Entry, String> {
        if !slot.starts_with(SLOT_PREFIX) { return Err("credential_store_unavailable".into()); }
        keyring::Entry::new(SERVICE, slot).map_err(|_| "credential_store_unavailable".into())
    }
}
impl Store for KeyringStore {
    fn get(&self, slot: &str) -> Result<Option<String>, String> {
        match Self::entry(slot)?.get_password() { Ok(v) => Ok(Some(v)), Err(keyring::Error::NoEntry) => Ok(None), Err(_) => Err("credential_store_unavailable".into()) }
    }
    fn set(&self, slot: &str, value: &str) -> Result<(), String> {
        let entry = Self::entry(slot)?;
        entry.set_password(value).map_err(|_| "credential_store_unavailable".to_owned())?;
        // A fake store that accepts writes and forgets them is refused.
        if entry.get_password().ok().as_deref() != Some(value) { return Err("credential_store_unavailable".into()); }
        Ok(())
    }
    fn delete(&self, slot: &str) -> Result<(), String> {
        match Self::entry(slot)?.delete_credential() { Ok(()) | Err(keyring::Error::NoEntry) => Ok(()), Err(_) => Err("credential_store_unavailable".into()) }
    }
}

/// The OS-store entry name for one remote origin. Never the main Hub's `device-key-v1`.
pub fn slot_for(origin: &str) -> String { format!("{SLOT_PREFIX}{origin}") }

pub fn load(store: &dyn Store, origin: &str) -> Result<Option<RemoteDevice>, String> {
    let Some(text) = store.get(&slot_for(origin))? else { return Ok(None) };
    let device: RemoteDevice = serde_json::from_str(&text).map_err(|_| "remote_account_state_invalid".to_owned())?;
    // The record names its own origin; a record that names another origin is never used.
    if device.origin != origin { return Err("remote_account_state_invalid".into()); }
    Ok(Some(device))
}

pub fn save(store: &dyn Store, device: &RemoteDevice) -> Result<(), String> {
    let text = serde_json::to_string(device).map_err(|_| "remote_account_state_invalid".to_owned())?;
    store.set(&slot_for(&device.origin), &text)
}

pub fn forget(store: &dyn Store, origin: &str) -> Result<(), String> { store.delete(&slot_for(origin)) }

fn pending_active(p: &Pending, now: chrono::DateTime<chrono::Utc>) -> bool {
    chrono::DateTime::parse_from_rfc3339(&p.expires_at).map(|e| e > now).unwrap_or(false)
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Status { pub origin: String, pub state: &'static str, pub user_code: Option<String>, pub expires_at: Option<String>, pub shipping_address: bool }

pub fn status_of(device: Option<&RemoteDevice>, origin: &str, now: chrono::DateTime<chrono::Utc>) -> Status {
    let ships = device.is_some_and(|d| d.ships);
    let base = |state| Status { origin: origin.to_owned(), state, user_code: None, expires_at: None, shipping_address: ships };
    match device {
        None => base("signed_out"),
        Some(d) if d.device_id.is_some() => base("registered"),
        Some(RemoteDevice { pending: Some(p), .. }) if pending_active(p, now) => Status { origin: origin.to_owned(), state: "pending", user_code: Some(p.user_code.clone()), expires_at: Some(p.expires_at.clone()), shipping_address: ships },
        Some(_) => base("expired"),
    }
}

// ------------------------------------------------------------------ network

fn client() -> Result<reqwest::Client, String> {
    crate::anon_http::shared_client(crate::tor_net::Dest::Hub, std::time::Duration::from_secs(12), true).map_err(|_| "remote_hub_unavailable".to_owned())
}

async fn bounded(response: reqwest::Response, max: usize) -> Result<(u16, Value), String> {
    let status = response.status().as_u16();
    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "remote_hub_unavailable")? {
        if bytes.len() + chunk.len() > max { return Err("remote_hub_response_too_large".into()); }
        bytes.extend_from_slice(&chunk);
    }
    Ok((status, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
}

fn error_code(body: &Value, fallback: &str) -> String {
    body.get("error").and_then(Value::as_str)
        .filter(|c| !c.is_empty() && c.len() <= 64 && c.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
        .unwrap_or(fallback).to_owned()
}

async fn account_send(request: reqwest::RequestBuilder) -> Result<Value, String> {
    let response = request.send().await.map_err(|_| "remote_hub_unavailable")?;
    let (status, body) = bounded(response, ACCOUNT_MAX_BYTES).await?;
    if !(200..300).contains(&status) { return Err(error_code(&body, "remote_account_request_failed")); }
    Ok(body)
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> { v.get(key).and_then(Value::as_str) }

pub async fn begin(store: &dyn Store, origin: &str, label: &str) -> Result<Status, String> {
    let now = chrono::Utc::now();
    if let Some(existing) = load(store, origin)? {
        if existing.device_id.is_some() || existing.pending.as_ref().is_some_and(|p| pending_active(p, now)) { return Ok(status_of(Some(&existing), origin, now)); }
    }
    // The flow comes from that Hub's capability doc, fetched now; neither flow advertised fails closed.
    let capability = fetch_capability(origin).await?;
    let flow = capability.flow;
    let key = NodeKey::create();
    let label: String = label.trim().chars().filter(|c| !c.is_control()).take(48).collect();
    let body = json!({ "publicKey": key.public_jwk(), "label": if label.is_empty() { "Hub Desktop".into() } else { label } });
    let created = account_send(client()?.post(link_url(origin, flow, AccountVerb::Begin)?).json(&body)).await?;
    let pending = Pending {
        request_id: text(&created, "requestId").filter(|s| id_ok(s)).ok_or("remote_account_response_invalid")?.to_owned(),
        poll_secret: text(&created, "pollSecret").filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)).ok_or("remote_account_response_invalid")?.to_owned(),
        user_code: text(&created, "userCode").filter(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit())).ok_or("remote_account_response_invalid")?.to_owned(),
        expires_at: text(&created, "expiresAt").filter(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok()).ok_or("remote_account_response_invalid")?.to_owned(),
    };
    let device = RemoteDevice { origin: origin.to_owned(), private_key_pkcs8: key.to_pkcs8_pem().map_err(|_| "remote_account_key_invalid")?, device_id: None, pending: Some(pending), flow, ships: capability.device_shipping_address };
    save(store, &device)?;
    Ok(status_of(Some(&device), origin, now))
}

pub async fn poll(store: &dyn Store, origin: &str) -> Result<Status, String> {
    let now = chrono::Utc::now();
    let Some(mut device) = load(store, origin)? else { return Ok(status_of(None, origin, now)) };
    let Some(pending) = device.pending.clone().filter(|p| device.device_id.is_none() && pending_active(p, now)) else { return Ok(status_of(Some(&device), origin, now)) };
    let polled = account_send(client()?.get(link_url(origin, device.flow, AccountVerb::Poll(&pending.request_id))?).header("authorization", format!("Desktop-Poll {}", pending.poll_secret))).await?;
    if text(&polled, "status") == Some("approved") {
        let id = text(&polled, "deviceId").filter(|s| id_ok(s)).ok_or("remote_account_response_invalid")?;
        device.device_id = Some(id.to_owned());
        device.pending = None;
        save(store, &device)?;
    }
    Ok(status_of(Some(&device), origin, now))
}

/// A live check that this device is still linked at that Hub: its Account (or, on a Hub-local link, the Hub itself) issues
/// an assertion for the device key. The assertion is not forwarded anywhere (that Hub's Commerce orders take none, like
/// the main Hub's). The capability doc is re-read so a Hub that changed its flow is not used with the old one.
pub async fn verify_linked(store: &dyn Store, origin: &str) -> Result<Capability, String> {
    let device = load(store, origin)?.ok_or("desktop_not_connected")?;
    let device_id = device.device_id.clone().ok_or("desktop_not_connected")?;
    let capability = fetch_capability(origin).await?;
    if capability.flow != device.flow { return Err("desktop_not_connected".into()); }
    let key = NodeKey::from_pkcs8_pem(&device.private_key_pkcs8).map_err(|_| "desktop_not_connected")?;
    let challenge = match account_send(client()?.post(link_url(origin, device.flow, AccountVerb::Challenge(&device_id))?)).await {
        Ok(v) => v,
        Err(code) if code == "not_found" => { forget(store, origin)?; return Err("desktop_not_connected".into()); }
        Err(code) => return Err(code),
    };
    let (Some(challenge_id), Some(nonce)) = (text(&challenge, "challengeId"), text(&challenge, "challenge")) else { return Err("remote_account_response_invalid".into()) };
    let message = proof_message(device.flow, origin, &device_id, challenge_id, nonce);
    let issued = account_send(client()?.post(link_url(origin, device.flow, AccountVerb::Assertion)?).json(&json!({ "deviceId": device_id, "challengeId": challenge_id, "signature": key.sign(&message) }))).await?;
    let ok = match (device.flow, text(&issued, "assertion")) {
        (Flow::Account, Some(a)) => a.len() <= 4096 && a.split('.').count() == 3,
        (Flow::HubLocal, Some(a)) => hub_local_assertion_ok(a, origin, &device_id, chrono::Utc::now().timestamp()),
        _ => false,
    };
    if ok { Ok(capability) } else { Err("remote_account_response_invalid".into()) }
}

// ------------------------------------------------------------------ payment shape

/// (chain, token, symbol, decimals). A chain is usable only while the main-Hub checkout allows it (`purchase_checkout::market_in`).
const ASSETS: &[(u64, &str, &str, u32)] = &[
    (43_114, "0xe7c3d8c9a439fede00d2600032d5db0be71c3c29", "JPYC", 18),
    (43_114, "0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e", "USDC", 6),
    (43_113, "0x5425890298aed601595a70ab815c96711a31bc65", "USDC", 6),
    // The Fuji test JPYC that our Fuji marketplace and goods escrow take (deployments/avalanche-fuji).
    (43_113, "0xd0a8511c75715e633f5f2cebf2556bd305322bd4", "JPYC", 18),
];

pub fn payment_asset(mainnet: Option<(&'static str, &'static str)>, chain_id: u64, token: &str) -> Option<(&'static str, u32)> {
    crate::purchase_checkout::market_in(mainnet, chain_id).ok()?;
    ASSETS.iter().find(|(c, t, _, _)| *c == chain_id && *t == token).map(|(_, _, s, d)| (*s, *d))
}

/// Digital, or shipped goods (seller shipping or 3PL). Pickup is not offered from another Hub.
pub fn is_physical(product: &Value) -> Option<bool> {
    match text(product, "fulfillmentType") { Some("digital") => Some(false), Some("seller_shipping" | "platform_3pl") => Some(true), _ => None }
}

/// The first allowlisted seller token price of a digital product: (chain, token, amount). Commerce's token-price path is
/// digital-only; shipped goods use `pick_physical`.
pub fn pick_price(mainnet: Option<(&'static str, &'static str)>, product: &Value) -> Option<(u64, &'static str, u128)> {
    if is_physical(product)? { return None; }
    let prices = product.get("tokenPrices")?.as_array()?;
    ASSETS.iter().filter(|(c, t, _, _)| payment_asset(mainnet, *c, t).is_some()).find_map(|(chain, token, _, _)| {
        let entry = prices.iter().find(|p| p.get("chainId").and_then(Value::as_u64) == Some(*chain) && text(p, "tokenAddress").map(str::to_ascii_lowercase).as_deref() == Some(*token))?;
        let amount = text(entry, "amountAtomic")?.parse::<u128>().ok().filter(|a| *a > 0)?;
        Some((*chain, *token, amount))
    })
}

/// Shipped goods pay in JPYC through the seller Hub's goods escrow (its single token). The order is priced by that Hub in
/// JPY (`priceJpyc`, 1 JPYC = 1 JPY); the item price is the floor the order may not come in below (shipping and tax on top).
/// Returns (chain, token, symbol, floor) on the first chain main-Hub checkout allows.
pub fn pick_physical(mainnet: Option<(&'static str, &'static str)>, product: &Value) -> Option<(u64, &'static str, &'static str, u128)> {
    if !is_physical(product)? { return None; }
    let price = product.get("priceJpyc")?.as_u64().filter(|p| *p > 0)?;
    ASSETS.iter().find(|(c, t, s, _)| *s == "JPYC" && payment_asset(mainnet, *c, t).is_some())
        .and_then(|(c, t, s, d)| u128::from(price).checked_mul(10u128.checked_pow(*d)?).map(|floor| (*c, *t, *s, floor)))
}

fn address_ok(a: &str) -> bool { a.len() == 42 && a.starts_with("0x") && a[2..].bytes().all(|b| b.is_ascii_hexdigit()) }

pub fn transfer_data(to: &str, amount: u128) -> Result<String, String> {
    if !address_ok(to) { return Err("remote_purchase_params_invalid".into()); }
    Ok(format!("0x{TRANSFER_SELECTOR}{:0>64}{:064x}", to[2..].to_ascii_lowercase(), amount))
}

/// `amount` is the re-read price. A digital order pays exactly that; a shipped order pays at least that (shipping and tax
/// on top, shown in full in the confirmation) and must carry the product's fulfilment type.
pub struct Expect<'a> { pub product_id: &'a str, pub chain_id: u64, pub token: &'a str, pub wallet: &'a str, pub amount: u128, pub fulfillment: Option<&'a str> }

#[derive(Debug, PartialEq)]
pub struct Vetted { pub order_id: String, pub access_token: String, pub recipient: String, pub expires_at: String, pub amount: u128 }

/// The other Hub's order must be exactly a plain transfer of the expected amount to the seller. Anything else fails closed.
pub fn vet_order(order: &Value, e: &Expect) -> Result<Vetted, String> {
    let bad = || "remote_purchase_mismatch".to_owned();
    let lower = |k: &str| text(order, k).map(str::to_ascii_lowercase);
    let order_id = text(order, "id").filter(|id| canonical_uuid(id)).ok_or_else(bad)?;
    let access_token = text(order, "accessToken").filter(|t| !t.is_empty() && t.len() <= 4096 && !t.chars().any(char::is_control)).ok_or_else(bad)?;
    let expires_at = text(order, "expiresAt").filter(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok()).ok_or_else(bad)?;
    let recipient = lower("payoutWallet").filter(|a| address_ok(a)).ok_or_else(bad)?;
    let absent = |k: &str| order.get(k).is_none_or(Value::is_null);
    let amount = text(order, "amountAtomic").filter(|v| v.bytes().all(|b| b.is_ascii_digit()) && !v.starts_with('0')).and_then(|v| v.parse::<u128>().ok()).ok_or_else(bad)?;
    let amount_ok = match e.fulfillment {
        None => amount == e.amount,
        Some(kind) => amount >= e.amount && text(order, "fulfillmentType") == Some(kind),
    };
    if !amount_ok
        || text(order, "status") != Some("awaiting_payment")
        || text(order, "productId") != Some(e.product_id)
        || order.get("quantity").and_then(Value::as_u64) != Some(1)
        || order.get("chainId").and_then(Value::as_u64) != Some(e.chain_id)
        || text(order, "assetKind") != Some("erc20")
        || lower("tokenContract").as_deref() != Some(e.token)
        || text(order, "valueAtomic").is_some_and(|v| v != "0")
        || text(order, "gasPayer") == Some("merchant")
        || lower("buyerWallet").as_deref() != Some(e.wallet)
        || !absent("marketplacePayment") || !absent("escrow") || !absent("approval")
        || lower("paymentDestination").as_deref() != Some(recipient.as_str())
        || recipient == ZERO || recipient == e.wallet || recipient == e.token
        || lower("transferData") != Some(transfer_data(&recipient, amount)?)
    { return Err(bad()); }
    Ok(Vetted { order_id: order_id.to_owned(), access_token: access_token.to_owned(), recipient, expires_at: expires_at.to_owned(), amount })
}

pub fn format_amount(amount: u128, decimals: u32) -> String {
    let scale = 10u128.pow(decimals);
    let (whole, frac) = (amount / scale, amount % scale);
    if frac == 0 { return whole.to_string(); }
    let frac = format!("{frac:0>width$}", width = decimals as usize);
    format!("{whole}.{}", frac.trim_end_matches('0'))
}

fn plain_title(product: &Value) -> String {
    let t: String = text(product, "title").unwrap_or("").chars().filter(|c| !c.is_control()).take(80).collect();
    if t.trim().is_empty() { "—".into() } else { t.trim().to_owned() }
}

/// What the confirmation dialog shows first (Rust-built; the window cannot change it).
pub fn confirm_summary(origin: &str, title: &str, recipient: &str, amount: u128, symbol: &str, decimals: u32) -> String {
    format!("出品Hub {origin}\n{title}\n受取人 {recipient}\n金額 {} {symbol}", format_amount(amount, decimals))
}

// ------------------------------------------------------------------ that Hub's own (verified) contracts

/// A payment through a verified contract: the exact-amount approval and the contract call, both vetted.
#[derive(Debug, PartialEq)]
pub struct ContractPay { pub vetted: Vetted, pub contract: String, pub approval_data: String, pub pay_data: String, pub fee: u128, pub fee_recipient: String }

fn fee_of(base: u128, bps: u64) -> Option<u128> { base.checked_mul(u128::from(bps)).map(|v| v / 10_000) }

/// The referral rule both contracts enforce, checked before signing: none means rate 0; otherwise a third party whose share
/// and the 1% fee together stay within the fee base.
fn referral_ok(referrer: &str, bps: u128, base: u128, fee: u128, parties: &[&str]) -> bool {
    if referrer == ZERO { return bps == 0; }
    bps <= 10_000 && !parties.contains(&referrer) && base.checked_mul(bps).is_some_and(|r| fee + r / 10_000 <= base)
}

/// A digital order paid through that Hub's HubMarketplacePaymentV4, which `hub_contract_match` verified as `facts`. The word
/// checks of main-Hub checkout (`purchase_checkout::vet_order`: payer, seller, asset, exact amount, commitment, holder,
/// exact-amount approval to this contract) run unchanged; on top, the seller and payer are not the fee recipient and the
/// advertised fee rate is the verified one.
pub fn vet_marketplace(order: &Value, expect: &crate::purchase_checkout::Expect, facts: &crate::hub_contract_match::MarketplaceFacts) -> Result<ContractPay, String> {
    let bad = || "remote_purchase_mismatch".to_owned();
    if expect.market.payment != facts.address || expect.market.sbt != facts.sbt || expect.market.chain_id != facts.chain_id { return Err(bad()); }
    let payment = order.get("marketplacePayment").ok_or_else(bad)?;
    if payment.get("feeBps").is_some_and(|f| f.as_u64() != Some(facts.fee_bps)) || !order.get("escrow").is_none_or(Value::is_null) { return Err(bad()); }
    let v = crate::purchase_checkout::vet_order(order, expect).map_err(|_| bad())?;
    let words = crate::purchase_checkout::pay_words(&v.pay_data).ok_or_else(bad)?;
    let seller = crate::purchase_checkout::word_address(&words[2]).ok_or_else(bad)?;
    let fee_base = crate::purchase_checkout::word_u128(&words[5]).ok_or_else(bad)?;
    let referrer = crate::purchase_checkout::word_address(&words[8]).ok_or_else(bad)?;
    let referral_bps = crate::purchase_checkout::word_u128(&words[9]).ok_or_else(bad)?;
    let fee = fee_of(fee_base, facts.fee_bps).ok_or_else(bad)?;
    if [seller.as_str(), expect.wallet].contains(&facts.fee_recipient.as_str())
        || !referral_ok(&referrer, referral_bps, fee_base, fee, &[expect.wallet, &seller, &facts.fee_recipient])
        || lower_text(order, "paymentDestination").is_some_and(|d| d != facts.address)
    { return Err(bad()); }
    let expires_at = text(order, "expiresAt").filter(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok()).ok_or_else(bad)?;
    let amount = v.amount_atomic.parse::<u128>().map_err(|_| bad())?;
    Ok(ContractPay {
        vetted: Vetted { order_id: v.order_id, access_token: v.access_token, recipient: seller, expires_at: expires_at.to_owned(), amount },
        contract: facts.address.clone(), approval_data: v.approval_data, pay_data: v.pay_data, fee, fee_recipient: facts.fee_recipient.clone(),
    })
}

fn lower_text(v: &Value, key: &str) -> Option<String> { text(v, key).map(str::to_ascii_lowercase) }

/// HubGoodsEscrowV2 `fund(CreationAuthorization, signature)`: 10 words, the signature offset, its length 65, 96 bytes.
const ESCROW_FUND_SIGNATURE: &str = "fund((bytes32,address,address,address,uint128,uint128,address,uint16,uint256,uint48),bytes)";

fn escrow_fund_words(data: &str) -> Option<Vec<String>> {
    use sha3::{Digest, Keccak256};
    let selector: String = Keccak256::digest(ESCROW_FUND_SIGNATURE.as_bytes())[..4].iter().map(|b| format!("{b:02x}")).collect();
    let body = data.strip_prefix("0x")?;
    if body.len() != (4 + 32 * 11 + 32 + 96) * 2 || !body.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) || !body.starts_with(&selector) { return None; }
    let words: Vec<String> = (0..11).map(|i| body[8 + i * 64..8 + (i + 1) * 64].to_owned()).collect();
    if words[10] != format!("{:064x}", 32 * 11) || body[8 + 11 * 64..8 + 12 * 64] != format!("{:064x}", 65) { return None; }
    Some(words)
}

/// A shipped-goods order held by that Hub's HubGoodsEscrowV2, verified as `facts`. The buyer funds exactly the order amount
/// (at least the item price), the seller is the payout wallet, the token is the escrow's, the approval is for that amount to
/// that escrow, and the 1% fee plus any referral stay within the signed fee base.
pub fn vet_escrow(order: &Value, e: &Expect, facts: &crate::hub_contract_match::EscrowFacts) -> Result<ContractPay, String> {
    let bad = || "remote_purchase_mismatch".to_owned();
    let order_id = text(order, "id").filter(|id| canonical_uuid(id)).ok_or_else(bad)?;
    let access_token = text(order, "accessToken").filter(|t| !t.is_empty() && t.len() <= 4096 && !t.chars().any(char::is_control)).ok_or_else(bad)?;
    let expires_at = text(order, "expiresAt").filter(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok()).ok_or_else(bad)?;
    let seller = lower_text(order, "payoutWallet").filter(|a| address_ok(a)).ok_or_else(bad)?;
    let amount = text(order, "amountAtomic").filter(|v| v.bytes().all(|b| b.is_ascii_digit()) && !v.starts_with('0')).and_then(|v| v.parse::<u128>().ok()).ok_or_else(bad)?;
    let escrow = order.get("escrow").filter(|v| v.is_object()).ok_or_else(bad)?;
    let approval = escrow.get("approval").ok_or_else(bad)?;
    let absent = |k: &str| order.get(k).is_none_or(Value::is_null);
    if e.fulfillment.is_none() || text(order, "fulfillmentType") != e.fulfillment || amount < e.amount
        || text(order, "status") != Some("awaiting_payment")
        || text(order, "productId") != Some(e.product_id)
        || order.get("quantity").and_then(Value::as_u64) != Some(1)
        || order.get("chainId").and_then(Value::as_u64) != Some(e.chain_id) || e.chain_id != facts.chain_id
        || text(order, "assetKind") != Some("erc20")
        || lower_text(order, "tokenContract").as_deref() != Some(e.token) || e.token != facts.token
        || text(order, "valueAtomic").is_some_and(|v| v != "0")
        || text(order, "gasPayer") == Some("merchant")
        || lower_text(order, "buyerWallet").as_deref() != Some(e.wallet)
        || !absent("marketplacePayment") || !absent("refundablePayment")
        || lower_text(order, "paymentDestination").as_deref() != Some(facts.address.as_str())
        || lower_text(escrow, "contractAddress").as_deref() != Some(facts.address.as_str())
        || escrow.get("goods").and_then(Value::as_bool) != Some(true)
        || lower_text(approval, "tokenContract").as_deref() != Some(e.token)
        || lower_text(approval, "data") != Some(crate::purchase_checkout::approve_data(&facts.address, amount))
        || [ZERO, e.wallet, e.token, facts.fee_recipient.as_str(), facts.address.as_str()].contains(&seller.as_str())
        || e.wallet == facts.fee_recipient
    { return Err(bad()); }
    let pay_data = lower_text(order, "transferData").ok_or_else(bad)?;
    if text(order, "transferData") != Some(pay_data.as_str()) { return Err(bad()); }
    let w = escrow_fund_words(&pay_data).ok_or_else(bad)?;
    let word_address = crate::purchase_checkout::word_address;
    let word_u128 = crate::purchase_checkout::word_u128;
    // contractId, buyer, seller, token, amount, feeBaseAmount, referrer, referralBps, nonce, deadline
    let fee_base = word_u128(&w[5]).ok_or_else(bad)?;
    let referrer = word_address(&w[6]).ok_or_else(bad)?;
    let referral_bps = word_u128(&w[7]).ok_or_else(bad)?;
    let fee = fee_of(fee_base, facts.fee_bps).ok_or_else(bad)?;
    if w[0].bytes().all(|b| b == b'0')
        || word_address(&w[1]).as_deref() != Some(e.wallet)
        || word_address(&w[2]).as_deref() != Some(seller.as_str())
        || word_address(&w[3]).as_deref() != Some(e.token)
        || word_u128(&w[4]) != Some(amount)
        || fee_base == 0 || fee_base > amount
        || !referral_ok(&referrer, referral_bps, fee_base, fee, &[e.wallet, &seller, &facts.fee_recipient])
    { return Err(bad()); }
    Ok(ContractPay {
        vetted: Vetted { order_id: order_id.to_owned(), access_token: access_token.to_owned(), recipient: seller, expires_at: expires_at.to_owned(), amount },
        contract: facts.address.clone(), approval_data: crate::purchase_checkout::approve_data(&facts.address, amount), pay_data, fee, fee_recipient: facts.fee_recipient.clone(),
    })
}

/// The confirmation of a contract payment (Rust-built; the wallet dialog puts network, chain id and, on mainnets,
/// 「本物のお金が動きます」 above it).
#[allow(clippy::too_many_arguments)]
pub fn contract_summary(origin: &str, title: &str, kind: &str, contract: &str, chain_id: u64, amount: u128, fee: u128, fee_recipient: &str, symbol: &str, decimals: u32) -> String {
    let what = if kind == "escrow" { "エスクロー（受け取りまで預かり）" } else { "支払いの契約" };
    format!("出品Hub {origin}\n{title}\n{what} {contract}\nチェーン {chain_id}（中身が本物と一致）\n金額 {} {symbol}\n手数料 {} {symbol}（1%以内）→ {fee_recipient}\n承認は今回の金額だけ",
        format_amount(amount, decimals), format_amount(fee, decimals))
}

// ------------------------------------------------------------------ shipping address (typed for one order)

/// A shipping address the user typed on this device for one order. It goes only to that order's Hub Commerce, is never
/// saved by this module, never logged, and never sent with a digital order.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShippingAddress {
    pub name: String,
    pub postal_code: String,
    pub country: String,
    pub region: String,
    pub locality: String,
    pub line1: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line2: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
}

fn plain_field(value: &str, max: usize) -> bool {
    let t = value.trim();
    !t.is_empty() && t.chars().count() <= max && t == value
        && !value.chars().any(|c| c.is_control() || matches!(c as u32, 0x202a..=0x202e | 0x2066..=0x2069 | 0x200e | 0x200f))
}

impl ShippingAddress {
    pub fn validate(&self) -> Result<(), String> {
        let bad = || "remote_purchase_address_invalid".to_owned();
        if !(plain_field(&self.name, 80) && plain_field(&self.region, 80) && plain_field(&self.locality, 80) && plain_field(&self.line1, 120)) { return Err(bad()); }
        if !(self.country.len() == 2 && self.country.bytes().all(|b| b.is_ascii_uppercase())) { return Err(bad()); }
        if !(plain_field(&self.postal_code, 16) && self.postal_code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b' ' || b == b'-')) { return Err(bad()); }
        if self.line2.as_deref().is_some_and(|v| !plain_field(v, 120)) { return Err(bad()); }
        if self.phone.as_deref().is_some_and(|v| !(plain_field(v, 24) && v.bytes().all(|b| b.is_ascii_digit() || b"+-() ".contains(&b)))) { return Err(bad()); }
        Ok(())
    }
}

/// What the native confirmation shows before the address leaves the device: the destination Hub origin first.
pub fn address_confirm_text(origin: &str, title: &str, a: &ShippingAddress) -> String {
    let mut lines = vec![format!("送り先のHub {origin}"), "この住所は、このHubの販売者にだけ送ります。".to_owned(), title.to_owned(), a.name.clone(),
        format!("{} {} {} {}", a.postal_code, a.country, a.region, a.locality), a.line1.clone()];
    if let Some(l2) = &a.line2 { lines.push(l2.clone()); }
    if let Some(p) = &a.phone { lines.push(p.clone()); }
    lines.join("\n")
}

/// The order body Rust sends. The address is added only for a shipped product and only when that Hub advertised it.
/// How the order names its payment: a digital product by the seller's token price (with the device's purchase
/// commitment: holder, inner), shipped goods by currency (Commerce prices them in JPY and converts).
pub enum PayWith<'a> { Token(&'a str, Option<(&'a str, &'a str)>), Currency(&'a str) }

pub fn order_body(product_id: &str, wallet: &str, billing_country: &str, chain_id: u64, pay_with: PayWith, physical: bool,
    capability: &Capability, address: Option<&ShippingAddress>, carrier: Option<&str>) -> Result<Value, String> {
    let mut body = json!({ "productId": product_id, "quantity": 1, "buyerWallet": wallet, "billingCountry": billing_country,
        "customerType": "consumer", "paymentChainId": chain_id });
    match (pay_with, physical) {
        (PayWith::Token(token, commitment), false) => {
            body["paymentToken"] = json!(token);
            if let Some((holder, inner)) = commitment { body["purchaseCommitment"] = json!({ "inner": inner, "holder": holder }); }
        }
        (PayWith::Currency(symbol), true) => body["paymentCurrency"] = json!(symbol),
        _ => return Err("remote_purchase_params_invalid".into()),
    }
    match (physical, address) {
        (false, None) => { if carrier.is_some() { return Err("remote_purchase_params_invalid".into()); } }
        (false, Some(_)) => return Err("remote_purchase_params_invalid".into()),
        (true, _) if !capability.device_shipping_address => return Err("remote_purchase_physical_unsupported".into()),
        (true, None) => return Err("remote_purchase_address_required".into()),
        (true, Some(a)) => {
            a.validate()?;
            body["shippingAddress"] = serde_json::to_value(a).map_err(|_| "remote_purchase_address_invalid")?;
            if let Some(c) = carrier {
                if !id_ok(c) { return Err("remote_purchase_params_invalid".into()); }
                body["shippingCarrierId"] = json!(c);
            }
        }
    }
    Ok(body)
}

// ------------------------------------------------------------------ orders kept on the device

/// One order of another Hub, kept across restarts. Serialized only inside the encrypted per-origin record.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingPay {
    pub origin: String, pub order_id: String, pub product_id: String, pub chain_id: u64, pub token: String, pub recipient: String,
    #[serde(with = "amount_text")]
    pub amount: u128,
    pub access_token: String, pub title: String, pub expires_ms: i64, pub created_ms: i64,
    /// `awaiting_payment`, `paid` (sent, Hub not yet told), `submitted`.
    pub state: String,
    #[serde(default)]
    pub transaction_hash: Option<String>,
    /// Absent: a plain transfer to `recipient`. Present: that Hub's verified contract payment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<KeptContractPay>,
}

/// The vetted contract payment of a kept order. Re-verified (bytecode and calldata) before it is sent.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeptContractPay {
    /// `marketplace` (digital, HubMarketplacePaymentV4) or `escrow` (shipped goods, HubGoodsEscrowV2).
    pub kind: String,
    pub address: String,
    pub approval_data: String,
    pub pay_data: String,
    #[serde(with = "amount_text")]
    pub fee: u128,
    pub fee_recipient: String,
    /// The purchase-ledger index of a digital purchase (its purchase proof), marked paid after the payment.
    #[serde(default)]
    pub purchase_index: Option<u32>,
}

mod amount_text {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(v: &u128, s: S) -> Result<S::Ok, S::Error> { s.serialize_str(&v.to_string()) }
    pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<u128, D::Error> { String::deserialize(d)?.parse().map_err(serde::de::Error::custom) }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrderBook { pub origin: String, pub orders: Vec<PendingPay> }

pub trait OrderStore: Sync {
    fn read(&self, origin: &str) -> Result<Option<OrderBook>, String>;
    fn write(&self, book: &OrderBook) -> Result<(), String>;
}

/// The record id of an origin: a hash in UUID form (the store's id shape), so the file name says nothing about which Hub it is.
pub fn book_id(origin: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("remote-hub-orders-v1\n{origin}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Uuid::from_bytes(bytes).to_string()
}

/// The existing encrypted device store (AES-256-GCM, key in the OS store), its own folder and key.
pub struct EncryptedOrders(pub crate::checkpoint::CheckpointStore);
impl EncryptedOrders {
    pub fn system() -> Result<Self, String> { crate::checkpoint::CheckpointStore::with_key("remote-hub-orders", "remote-hub-orders-key-v1").map(Self) }
}
impl OrderStore for EncryptedOrders {
    fn read(&self, origin: &str) -> Result<Option<OrderBook>, String> { self.0.load_optional_bounded(&book_id(origin), 512 * 1024) }
    fn write(&self, book: &OrderBook) -> Result<(), String> { self.0.save(&book_id(&book.origin), book) }
}

static BOOK_LOCK: Mutex<()> = Mutex::new(());

fn read_book(store: &dyn OrderStore, origin: &str) -> Result<OrderBook, String> {
    let book = store.read(origin)?.unwrap_or_else(|| OrderBook { origin: origin.to_owned(), orders: Vec::new() });
    // A record that names another origin is never used.
    if book.origin != origin || book.orders.iter().any(|o| o.origin != origin) { return Err("remote_purchase_state_invalid".into()); }
    Ok(book)
}

/// Keeps a new order. Expired unpaid orders are dropped; at most `MAX_PENDING` unpaid and `MAX_KEPT_ORDERS` in all.
pub fn hold(store: &dyn OrderStore, pay: PendingPay) -> Result<(), String> {
    let _guard = BOOK_LOCK.lock().map_err(|_| "remote_purchase_unavailable")?;
    let mut book = read_book(store, &pay.origin)?;
    let now = chrono::Utc::now().timestamp_millis();
    book.orders.retain(|o| o.order_id != pay.order_id && (o.state != "awaiting_payment" || o.expires_ms > now));
    if book.orders.iter().filter(|o| o.state == "awaiting_payment").count() >= MAX_PENDING { return Err("remote_purchase_busy".into()); }
    book.orders.push(pay);
    book.orders.sort_by_key(|o| std::cmp::Reverse(o.created_ms));
    book.orders.truncate(MAX_KEPT_ORDERS);
    store.write(&book)
}

/// An order is found only in the record of the origin that created it.
pub fn find(store: &dyn OrderStore, origin: &str, order_id: &str) -> Result<PendingPay, String> {
    let _guard = BOOK_LOCK.lock().map_err(|_| "remote_purchase_unavailable")?;
    read_book(store, origin)?.orders.into_iter().find(|o| o.order_id == order_id).ok_or_else(|| "remote_purchase_unknown".to_owned())
}

/// Moves an order forward. States only advance: awaiting_payment -> paid -> submitted.
pub fn advance(store: &dyn OrderStore, origin: &str, order_id: &str, state: &str, hash: Option<&str>) -> Result<(), String> {
    let rank = |s: &str| match s { "awaiting_payment" => 0, "paid" => 1, "submitted" => 2, _ => -1 };
    if rank(state) < 1 { return Err("remote_purchase_state_invalid".into()); }
    let _guard = BOOK_LOCK.lock().map_err(|_| "remote_purchase_unavailable")?;
    let mut book = read_book(store, origin)?;
    let order = book.orders.iter_mut().find(|o| o.order_id == order_id).ok_or("remote_purchase_unknown")?;
    if rank(state) <= rank(&order.state) { return Err("remote_purchase_state_invalid".into()); }
    order.state = state.to_owned();
    if let Some(h) = hash { order.transaction_hash = Some(h.to_owned()); }
    store.write(&book)
}

/// What the window may see of the kept orders: never the access token.
pub fn list_view(store: &dyn OrderStore, origin: &str) -> Result<Vec<Value>, String> {
    let _guard = BOOK_LOCK.lock().map_err(|_| "remote_purchase_unavailable")?;
    let now = chrono::Utc::now().timestamp_millis();
    Ok(read_book(store, origin)?.orders.iter().map(|o| {
        let decimals = ASSETS.iter().find(|(c, t, _, _)| *c == o.chain_id && *t == o.token).map(|(_, _, s, d)| (*s, *d));
        let state = if o.state == "awaiting_payment" && o.expires_ms <= now { "expired" } else { o.state.as_str() };
        json!({ "origin": o.origin, "orderId": o.order_id, "productId": o.product_id, "title": o.title, "chainId": o.chain_id, "token": o.token,
            "symbol": decimals.map(|d| d.0), "amount": decimals.map(|d| format_amount(o.amount, d.1)), "recipient": o.recipient,
            "state": state, "transactionHash": o.transaction_hash, "createdMs": o.created_ms,
            "contract": o.contract.as_ref().map(|c| c.address.clone()), "kind": o.contract.as_ref().map_or("transfer", |c| c.kind.as_str()) })
    }).collect())
}

// ------------------------------------------------------------------ checkout

/// The product, and whether that Hub's Commerce itself says it takes a typed address for it (self-hosted intake mode).
pub async fn read_product(origin: &str, product_id: &str) -> Result<(Value, bool), String> {
    let response = client()?.get(commerce_url(origin, CommerceVerb::Product(product_id))?).send().await.map_err(|_| "remote_hub_unavailable")?;
    let (status, body) = bounded(response, COMMERCE_MAX_BYTES).await?;
    parse_product(status, &body, product_id)
}

pub fn parse_product(status: u16, body: &Value, product_id: &str) -> Result<(Value, bool), String> {
    let product = body.get("product").cloned().ok_or("remote_purchase_unavailable")?;
    if !(200..300).contains(&status) || text(&product, "id") != Some(product_id) { return Err("remote_purchase_unavailable".into()); }
    let takes_address = body.get("checkout").and_then(|c| c.get("deviceShippingAddress")).and_then(Value::as_bool) == Some(true);
    Ok((product, takes_address))
}

/// Asks the user, natively, before the address leaves the device. The window cannot answer this.
async fn confirm_address(app: &tauri::AppHandle, text: String) -> Result<(), String> {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.dialog().message(text).title("配送先を送る").kind(MessageDialogKind::Info)
        .buttons(MessageDialogButtons::OkCancelCustom("送る".into(), "キャンセル".into()))
        .show(move |ok| { let _ = sender.send(ok); });
    if receiver.await.unwrap_or(false) { Ok(()) } else { Err("wallet_user_rejected".into()) }
}

/// `purchase_checkout::Market` holds `&'static` addresses (pinned rows). A verified other-Hub contract address is interned
/// once; at most 64 distinct addresses per run.
fn intern(address: &str) -> Result<&'static str, String> {
    static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().map_err(|_| "remote_purchase_unavailable")?;
    if let Some(found) = seen.iter().find(|a| **a == address) { return Ok(found); }
    if seen.len() >= 64 { return Err("remote_purchase_busy".into()); }
    let leaked: &'static str = Box::leak(address.to_owned().into_boxed_str());
    seen.push(leaked);
    Ok(leaked)
}

/// The device's purchase proof for a digital order (one-time holder and inner secret, from the purchase ledger).
pub struct DigitalProof<'a> { pub holder: &'a str, pub inner: &'a str }

pub struct Ordered { pub pay: PendingPay, pub symbol: &'static str, pub decimals: u32, pub physical: bool, pub sbt: Option<String> }

pub type HostsFor<'a> = &'a (dyn Fn(u64) -> Option<[&'static str; 2]> + Sync);

/// Posts the order to that Hub's Commerce and vets the answer. Shared by the app and the local end-to-end harness.
/// A contract answer is accepted only after `hub_contract_match` verified the contract over the chain's two RPCs.
#[allow(clippy::too_many_arguments)]
pub async fn order_and_vet<R: crate::agent_chain_check::ChainReader>(reader: &R, hosts_for: HostsFor<'_>, mainnet: Option<(&'static str, &'static str)>,
    origin: &str, product_id: &str, product: &Value, commerce_takes_address: bool, wallet: &str, billing_country: &str,
    capability: &Capability, address: Option<&ShippingAddress>, carrier: Option<&str>, proof: Option<DigitalProof<'_>>) -> Result<Ordered, String> {
    let physical = is_physical(product).ok_or("remote_purchase_no_price")?;
    if physical && !(capability.device_shipping_address && commerce_takes_address) { return Err("remote_purchase_physical_unsupported".into()); }
    let (chain_id, token, symbol, floor) = if physical {
        pick_physical(mainnet, product).ok_or("remote_purchase_no_price")?
    } else {
        let (c, t, a) = pick_price(mainnet, product).ok_or("remote_purchase_no_price")?;
        (c, t, payment_asset(mainnet, c, t).ok_or("remote_purchase_no_price")?.0, a)
    };
    let (_, decimals) = payment_asset(mainnet, chain_id, token).ok_or("remote_purchase_no_price")?;
    let pay_with = if physical { PayWith::Currency(symbol) } else { PayWith::Token(token, proof.as_ref().map(|p| (p.holder, p.inner))) };
    let body = order_body(product_id, wallet, billing_country, chain_id, pay_with, physical, capability, address, carrier)?;
    let response = client()?.post(commerce_url(origin, CommerceVerb::Order)?)
        .header("origin", origin).header("idempotency-key", uuid::Uuid::new_v4().to_string()).json(&body)
        .send().await.map_err(|_| "remote_hub_unavailable")?;
    drop(body);
    let (status, reply) = bounded(response, COMMERCE_MAX_BYTES).await?;
    if !(200..300).contains(&status) { return Err(error_code(&reply, "remote_purchase_failed")); }
    let order = reply.get("order").ok_or("remote_purchase_mismatch")?;
    let fulfillment = if physical { text(product, "fulfillmentType") } else { None };
    let expect = Expect { product_id, chain_id, token, wallet, amount: floor, fulfillment };
    let present = |k: &str| order.get(k).is_some_and(|v| !v.is_null());
    let hosts = hosts_for(chain_id).ok_or("remote_contract_rpc_unavailable")?;
    let rpc = crate::hub_contract_match::Rpc { reader, hosts, chain_id };
    let title = plain_title(product);
    let mut sbt = None;
    let (vetted, contract) = if present("escrow") {
        if !physical { return Err("remote_purchase_mismatch".into()); }
        let at = order["escrow"].get("contractAddress").and_then(Value::as_str).ok_or("remote_purchase_mismatch")?;
        let facts = crate::hub_contract_match::verify_escrow(&rpc, at, token).await?;
        let paid = vet_escrow(order, &expect, &facts)?;
        let kept = KeptContractPay { kind: "escrow".into(), address: paid.contract, approval_data: paid.approval_data, pay_data: paid.pay_data, fee: paid.fee, fee_recipient: paid.fee_recipient, purchase_index: None };
        (paid.vetted, Some(kept))
    } else if present("marketplacePayment") {
        let proof = proof.as_ref().filter(|_| !physical).ok_or("remote_purchase_mismatch")?;
        let at = order["marketplacePayment"].get("contractAddress").and_then(Value::as_str).ok_or("remote_purchase_mismatch")?;
        let facts = crate::hub_contract_match::verify_marketplace(&rpc, at, token).await?;
        let market = crate::purchase_checkout::Market { chain_id, payment: intern(&facts.address)?, sbt: intern(&facts.sbt)? };
        let commitment = remote_commitment(origin, product_id, &market, proof.inner)?;
        let pc = crate::purchase_checkout::Expect { market, product_id, token, wallet, holder: proof.holder, commitment: &commitment, price: floor };
        let paid = vet_marketplace(order, &pc, &facts)?;
        sbt = Some(facts.sbt.clone());
        let kept = KeptContractPay { kind: "marketplace".into(), address: paid.contract, approval_data: paid.approval_data, pay_data: paid.pay_data, fee: paid.fee, fee_recipient: paid.fee_recipient, purchase_index: None };
        (paid.vetted, Some(kept))
    } else {
        (vet_order(order, &expect)?, None)
    };
    let expires_ms = chrono::DateTime::parse_from_rfc3339(&vetted.expires_at).map(|d| d.timestamp_millis()).map_err(|_| "remote_purchase_mismatch")?;
    let pay = PendingPay { origin: origin.to_owned(), order_id: vetted.order_id, product_id: product_id.to_owned(), chain_id, token: token.to_owned(),
        recipient: vetted.recipient, amount: vetted.amount, access_token: vetted.access_token, title, expires_ms,
        created_ms: chrono::Utc::now().timestamp_millis(), state: "awaiting_payment".into(), transaction_hash: None, contract };
    Ok(Ordered { pay, symbol, decimals, physical, sbt })
}

/// The commitment that Hub's Commerce must have put in the payment: its SBT, this origin's product key, the device's inner.
pub fn remote_commitment(origin: &str, product_id: &str, market: &crate::purchase_checkout::Market, inner: &str) -> Result<String, String> {
    crate::purchase_checkout::commitment_at(origin, product_id, market, inner)
}

pub async fn place_order(app: &tauri::AppHandle, origin: &str, product_id: &str, billing_country: &str,
    address: Option<ShippingAddress>, carrier: Option<String>) -> Result<Value, String> {
    if !id_ok(product_id) || billing_country.len() != 2 || !billing_country.bytes().all(|b| b.is_ascii_uppercase()) { return Err("remote_purchase_params_invalid".into()); }
    if let Some(a) = &address { a.validate()?; }
    let capability = verify_linked(&KeyringStore, origin).await?;
    let mainnet = crate::p2p_market_pins::MAINNET_MARKET;
    let (product, takes_address) = read_product(origin, product_id).await?;
    let physical = is_physical(&product).ok_or("remote_purchase_no_price")?;
    let wallet = crate::desktop_wallet::wallet_address()?.to_ascii_lowercase();
    let title = plain_title(&product);
    let hosts: HostsFor = &crate::hub_contract_match::hosts_for;
    let ordered = if physical {
        if !(capability.device_shipping_address && takes_address) { return Err("remote_purchase_physical_unsupported".into()); }
        let a = address.as_ref().ok_or("remote_purchase_address_required")?;
        confirm_address(app, address_confirm_text(origin, &title, a)).await?;
        order_and_vet(&crate::agent_chain_check::RpcReader, hosts, mainnet, origin, product_id, &product, takes_address, &wallet, billing_country,
            &capability, Some(a), carrier.as_deref(), None).await?
    } else {
        // The purchase proof (HubPurchaseCommitmentSBT) of main-Hub checkout: a ledger index gives the one-time holder and
        // inner; the record's SBT is bound once that Hub's contract is verified.
        let (chain_id, _, _) = pick_price(mainnet, &product).ok_or("remote_purchase_no_price")?;
        let pending = crate::purchase_checkout::Market { chain_id, payment: ZERO, sbt: ZERO };
        let mut at_least = 0u32;
        let mut placed = None;
        for _ in 0..5 {
            let begun = crate::purchase_checkout::begin_device(&pending, product_id, &title, origin, at_least)?;
            match order_and_vet(&crate::agent_chain_check::RpcReader, hosts, mainnet, origin, product_id, &product, takes_address, &wallet, billing_country,
                &capability, None, None, Some(DigitalProof { holder: &begun.holder, inner: &begun.inner })).await {
                Ok(mut ordered) => {
                    if let (Some(sbt), Some(kept)) = (ordered.sbt.as_deref(), ordered.pay.contract.as_mut()) {
                        crate::purchase_checkout::bind_remote_order(&crate::purchase_checkout::FileLedger, begun.index, sbt, &ordered.pay.order_id)?;
                        kept.purchase_index = Some(begun.index);
                    }
                    placed = Some(ordered);
                    break;
                }
                Err(error) if error == "purchase_holder_reused" => { at_least = begun.index + 1; }
                Err(error) => return Err(error),
            }
        }
        placed.ok_or("purchase_holder_reused")?
    };
    let Ordered { pay, symbol, decimals, physical, .. } = ordered;
    let view = json!({ "origin": origin, "orderId": pay.order_id, "title": title, "chainId": pay.chain_id, "token": pay.token, "symbol": symbol,
        "amount": format_amount(pay.amount, decimals), "recipient": pay.recipient, "expiresAt": chrono::DateTime::from_timestamp_millis(pay.expires_ms).map(|d| d.to_rfc3339()),
        "physical": physical, "contract": pay.contract.as_ref().map(|c| c.address.clone()), "kind": pay.contract.as_ref().map_or("transfer", |c| c.kind.as_str()),
        "fee": pay.contract.as_ref().map(|c| format_amount(c.fee, decimals)) });
    hold(&EncryptedOrders::system()?, pay)?;
    Ok(view)
}

async fn submit(origin: &str, pay: &PendingPay, hash: &str) -> bool {
    async {
        let response = client()?.post(commerce_url(origin, CommerceVerb::Submit(&pay.order_id))?)
            .header("origin", origin).bearer_auth(&pay.access_token).json(&json!({ "transactionHash": hash }))
            .send().await.map_err(|_| "remote_hub_unavailable")?;
        let (status, _) = bounded(response, COMMERCE_MAX_BYTES).await?;
        Ok::<bool, String>((200..300).contains(&status))
    }.await.unwrap_or(false)
}

/// Before a kept contract payment is sent: the contract is verified again (live, two RPCs) and the kept calldata is the
/// same exact-amount approval and the same vetted call, so a tampered or stale record cannot redirect funds.
pub async fn recheck_kept<R: crate::agent_chain_check::ChainReader>(reader: &R, hosts: [&str; 2], pay: &PendingPay, wallet: &str) -> Result<(), String> {
    let kept = pay.contract.as_ref().ok_or("remote_purchase_mismatch")?;
    let rpc = crate::hub_contract_match::Rpc { reader, hosts, chain_id: pay.chain_id };
    let fee_recipient = match kept.kind.as_str() {
        "marketplace" => crate::hub_contract_match::verify_marketplace(&rpc, &kept.address, &pay.token).await?.fee_recipient,
        "escrow" => crate::hub_contract_match::verify_escrow(&rpc, &kept.address, &pay.token).await?.fee_recipient,
        _ => return Err("remote_purchase_mismatch".into()),
    };
    let payer_ok = match kept.kind.as_str() {
        "marketplace" => crate::purchase_checkout::pay_words(&kept.pay_data).and_then(|w| crate::purchase_checkout::word_address(&w[1])).as_deref() == Some(wallet),
        _ => escrow_fund_words(&kept.pay_data).and_then(|w| crate::purchase_checkout::word_address(&w[1])).as_deref() == Some(wallet),
    };
    if fee_recipient != kept.fee_recipient || kept.approval_data != crate::purchase_checkout::approve_data(&kept.address, pay.amount) || !payer_ok {
        return Err("remote_purchase_mismatch".into());
    }
    Ok(())
}

async fn mined(chain_id: u64, hash: String) -> Result<(), String> {
    use crate::byok::market_channel::{wait_mined, RpcChain};
    wait_mined(&RpcChain, chain_id, &hash, 45, std::time::Duration::from_secs(2)).await
}

pub async fn pay(app: &tauri::AppHandle, origin: &str, order_id: &str) -> Result<Value, String> {
    let store = EncryptedOrders::system()?;
    let pay = find(&store, origin, order_id)?;
    if pay.origin != origin || pay.state != "awaiting_payment" { return Err("remote_purchase_unknown".into()); }
    if pay.expires_ms <= chrono::Utc::now().timestamp_millis() { return Err("remote_purchase_expired".into()); }
    let token = ASSETS.iter().find(|(c, t, _, _)| *c == pay.chain_id && *t == pay.token).map(|(_, t, _, _)| *t).ok_or("remote_purchase_no_price")?;
    let (symbol, decimals) = payment_asset(crate::p2p_market_pins::MAINNET_MARKET, pay.chain_id, token).ok_or("remote_purchase_no_price")?;
    // Declined, switch required or fee unavailable: nothing was sent and the kept order stays payable.
    let hash = match &pay.contract {
        None => {
            let data = transfer_data(&pay.recipient, pay.amount)?;
            let summary = confirm_summary(origin, &pay.title, &pay.recipient, pay.amount, symbol, decimals);
            crate::desktop_wallet::send_contract_confirmed(app, pay.chain_id, token, "0x0", &data, &summary).await?
        }
        Some(kept) => {
            let wallet = crate::desktop_wallet::wallet_address()?.to_ascii_lowercase();
            let hosts = crate::hub_contract_match::hosts_for(pay.chain_id).ok_or("remote_contract_rpc_unavailable")?;
            recheck_kept(&crate::agent_chain_check::RpcReader, hosts, &pay, &wallet).await?;
            let summary = contract_summary(origin, &pay.title, &kept.kind, &kept.address, pay.chain_id, pay.amount, kept.fee, &kept.fee_recipient, symbol, decimals);
            let calls = [(token.to_owned(), kept.approval_data.clone()), (kept.address.clone(), kept.pay_data.clone())];
            let chain_id = pay.chain_id;
            let hashes = crate::desktop_wallet::send_contract_sequence_confirmed(app, chain_id, &calls, &summary, move |hash| mined(chain_id, hash)).await?;
            hashes.last().cloned().ok_or("remote_purchase_mismatch")?
        }
    };
    advance(&store, origin, order_id, "paid", Some(&hash))?;
    if let Some(index) = pay.contract.as_ref().and_then(|c| c.purchase_index) { let _ = crate::purchase_checkout::record_order(index, order_id, true); }
    let submitted = submit(origin, &pay, &hash).await;
    if submitted { let _ = advance(&store, origin, order_id, "submitted", None); }
    Ok(json!({ "transactionHash": hash, "submitted": submitted }))
}

/// Tells that Hub again about a payment that was sent but not reported (for example after a restart). Sends nothing on chain.
pub async fn resubmit(origin: &str, order_id: &str) -> Result<Value, String> {
    let store = EncryptedOrders::system()?;
    let pay = find(&store, origin, order_id)?;
    let hash = pay.transaction_hash.clone().filter(|_| pay.state == "paid").ok_or("remote_purchase_state_invalid")?;
    let submitted = submit(origin, &pay, &hash).await;
    if submitted { advance(&store, origin, order_id, "submitted", None)?; }
    Ok(json!({ "transactionHash": hash, "submitted": submitted }))
}

#[cfg(test)]
#[path = "remote_hub_checkout_tests.rs"]
mod tests;

/// Local end-to-end run (ignored; `apps/hub-desktop/scripts/cross-hub-e2e.mjs`): this module against a real Commerce and anvil.
#[cfg(test)]
#[path = "remote_hub_checkout_e2e_tests.rs"]
mod e2e;
