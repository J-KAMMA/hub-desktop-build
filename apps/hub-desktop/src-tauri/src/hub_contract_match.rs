//! Another Hub's payment contract is trusted only when it is ours, byte for byte (owner decision 2026-12-12
//! 「中身の一致で確かめる」, docs/hub-cross-hub-checkout-2026-12-12/DESIGN.md).
//!
//! The runtime code is read with `eth_getCode` from two allowlisted public RPCs that must both answer the expected
//! chain id and return identical bytes. It must then equal the pinned runtime code of our contract
//! (`hub_contract_code.json`, generated from the Hardhat build by `scripts/pin-hub-contract-code.mjs`) with only the
//! compiler-listed immutable slots masked. Every slot of one immutable must hold the same word. The immutables are
//! then read out of the code and held to the same bounds as main-Hub checkout: the EIP-712 cache names this address
//! and chain, the fee recipient and other roles are real addresses, the purchase SBT is our SBT bound to this
//! contract, the escrow token is the order's token, the token is on the contract's allowlist, and the fee rate read
//! from both RPCs is the 1% rule. None of our contracts is a proxy, so a proxy never matches and is refused.
//! Any mismatch, RPC disagreement or failure fails closed.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{json, Value};
use sha3::{Digest, Keccak256};

use crate::agent_chain_check::ChainReader;

pub const V4: &str = "HubMarketplacePaymentV4";
pub const SBT: &str = "HubPurchaseCommitmentSBT";
pub const ESCROW_V2: &str = "HubGoodsEscrowV2";
/// The fee rule of main-Hub checkout: 1% (100 bps) of the fee base, never more.
pub const MAX_FEE_BPS: u64 = 100;
const MAX_CODE_BYTES: usize = 24 * 1024 + 1;

#[derive(Deserialize)]
struct PinFile { contracts: BTreeMap<String, PinEntry> }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PinEntry {
    code_length: usize,
    immutables: BTreeMap<String, Vec<usize>>,
    eip712: Option<Eip712>,
    masked_code: String,
}

#[derive(Deserialize, Clone)]
pub struct Eip712 { pub name: String, pub version: String }

pub struct Reference {
    pub code: Vec<u8>,
    pub immutables: BTreeMap<String, Vec<usize>>,
    pub eip712: Option<Eip712>,
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let body = text.strip_prefix("0x")?;
    if body.len() % 2 != 0 { return None; }
    (0..body.len()).step_by(2).map(|i| u8::from_str_radix(body.get(i..i + 2)?, 16).ok()).collect()
}

fn hex(bytes: &[u8]) -> String { format!("0x{}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()) }

fn keccak(bytes: &[u8]) -> [u8; 32] { Keccak256::digest(bytes).into() }

/// The pinned references, parsed once. A broken pin leaves no reference, so every check fails closed.
pub fn reference(name: &str) -> Option<&'static Reference> {
    static PINS: OnceLock<BTreeMap<String, Reference>> = OnceLock::new();
    PINS.get_or_init(|| {
        let Ok(file) = serde_json::from_str::<PinFile>(include_str!("hub_contract_code.json")) else { return BTreeMap::new(); };
        file.contracts.into_iter().filter_map(|(name, entry)| {
            let code = decode_hex(&entry.masked_code).filter(|c| c.len() == entry.code_length)?;
            let fits = entry.immutables.values().flatten().all(|at| at + 32 <= code.len() && code[*at..at + 32].iter().all(|b| *b == 0));
            fits.then_some((name, Reference { code, immutables: entry.immutables, eip712: entry.eip712 }))
        }).collect()
    }).get(name)
}

/// EIP-1167 minimal proxy (`363d3d373d3d3d363d73<impl>5af43d82803e903d91602b57fd5bf3`).
pub fn is_minimal_proxy(code: &[u8]) -> bool {
    code.len() == 45 && code.starts_with(&[0x36, 0x3d, 0x3d, 0x37, 0x3d, 0x3d, 0x3d, 0x36, 0x3d, 0x73])
}

/// Compares deployed runtime code with the pinned reference, masking only the listed immutable slots, and returns
/// each immutable's word. One slot of an immutable that differs from its other slots is a mismatch.
pub fn match_code(reference: &Reference, code: &[u8]) -> Result<BTreeMap<String, [u8; 32]>, String> {
    if is_minimal_proxy(code) { return Err("remote_contract_proxy".into()); }
    if code.len() != reference.code.len() { return Err("remote_contract_mismatch".into()); }
    let mut masked = code.to_vec();
    let mut words = BTreeMap::new();
    for (name, offsets) in &reference.immutables {
        let mut value: Option<[u8; 32]> = None;
        for at in offsets {
            let word: [u8; 32] = code[*at..at + 32].try_into().map_err(|_| "remote_contract_mismatch")?;
            if value.is_some_and(|v| v != word) { return Err("remote_contract_mismatch".into()); }
            value = Some(word);
            masked[*at..at + 32].fill(0);
        }
        words.insert(name.clone(), value.ok_or("remote_contract_mismatch")?);
    }
    if masked != reference.code { return Err("remote_contract_mismatch".into()); }
    Ok(words)
}

pub fn word_address(word: &[u8; 32]) -> Option<String> {
    word[..12].iter().all(|b| *b == 0).then(|| hex(&word[12..]))
}

fn address_word(address: &str) -> Option<[u8; 32]> {
    let raw = decode_hex(address).filter(|b| b.len() == 20)?;
    let mut word = [0u8; 32];
    word[12..].copy_from_slice(&raw);
    Some(word)
}

fn u64_word(value: u64) -> [u8; 32] { let mut w = [0u8; 32]; w[24..].copy_from_slice(&value.to_be_bytes()); w }

/// OpenZeppelin ShortString: the bytes left-aligned, the length in the last byte (strings shorter than 32 bytes).
fn short_string(text: &str) -> Option<[u8; 32]> {
    let bytes = text.as_bytes();
    if bytes.len() >= 32 { return None; }
    let mut w = [0u8; 32];
    w[..bytes.len()].copy_from_slice(bytes);
    w[31] = bytes.len() as u8;
    Some(w)
}

/// The EIP-712 cache must be the one our constructor writes for this address on this chain.
pub fn check_eip712(reference: &Reference, words: &BTreeMap<String, [u8; 32]>, chain_id: u64, address: &str) -> Result<(), String> {
    let bad = || "remote_contract_mismatch".to_owned();
    let Some(domain) = &reference.eip712 else { return Ok(()); };
    let this = address_word(address).ok_or_else(bad)?;
    let hashed_name = keccak(domain.name.as_bytes());
    let hashed_version = keccak(domain.version.as_bytes());
    let type_hash = keccak(b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)");
    let mut encoded = Vec::with_capacity(160);
    for part in [type_hash, hashed_name, hashed_version, u64_word(chain_id), this] { encoded.extend_from_slice(&part); }
    let expected = [
        ("_cachedThis", this), ("_cachedChainId", u64_word(chain_id)), ("_hashedName", hashed_name), ("_hashedVersion", hashed_version),
        ("_name", short_string(&domain.name).ok_or_else(bad)?), ("_version", short_string(&domain.version).ok_or_else(bad)?),
        ("_cachedDomainSeparator", keccak(&encoded)),
    ];
    for (name, want) in expected {
        if words.get(name) != Some(&want) { return Err(bad()); }
    }
    Ok(())
}

fn role(words: &BTreeMap<String, [u8; 32]>, name: &str, contract: &str) -> Result<String, String> {
    let zero = "0x0000000000000000000000000000000000000000";
    words.get(name).and_then(word_address).filter(|a| a != zero && a != contract).ok_or_else(|| "remote_contract_mismatch".to_owned())
}

// ------------------------------------------------------------------ two RPCs that must agree

pub struct Rpc<'a, R: ChainReader> { pub reader: &'a R, pub hosts: [&'a str; 2], pub chain_id: u64 }

fn quantity(value: &Value) -> Option<u64> { u64::from_str_radix(value.as_str()?.strip_prefix("0x")?, 16).ok() }

impl<R: ChainReader> Rpc<'_, R> {
    async fn both(&self, method: &str, params: Value) -> Result<Value, String> {
        if self.hosts[0] == self.hosts[1] { return Err("remote_contract_rpc_unavailable".into()); }
        let mut answers = Vec::with_capacity(2);
        for host in self.hosts {
            let id = self.reader.call(host, "eth_chainId", json!([])).await.map_err(|_| "remote_contract_rpc_unavailable")?;
            if quantity(&id) != Some(self.chain_id) { return Err("remote_contract_rpc_unavailable".into()); }
            answers.push(self.reader.call(host, method, params.clone()).await.map_err(|_| "remote_contract_rpc_unavailable")?);
        }
        let normal = |v: &Value| v.as_str().map(str::to_ascii_lowercase);
        if normal(&answers[0]).is_none() || normal(&answers[0]) != normal(&answers[1]) { return Err("remote_contract_rpc_disagree".into()); }
        Ok(answers.swap_remove(0))
    }

    pub async fn code(&self, address: &str) -> Result<Vec<u8>, String> {
        let raw = self.both("eth_getCode", json!([address, "latest"])).await?;
        let code = raw.as_str().and_then(decode_hex).ok_or("remote_contract_rpc_unavailable")?;
        if code.is_empty() || code.len() > MAX_CODE_BYTES { return Err("remote_contract_mismatch".into()); }
        Ok(code)
    }

    async fn call_word(&self, to: &str, data: String) -> Result<[u8; 32], String> {
        let raw = self.both("eth_call", json!([{ "to": to, "data": data }, "latest"])).await?;
        let bytes = raw.as_str().and_then(decode_hex).filter(|b| b.len() == 32).ok_or("remote_contract_mismatch")?;
        Ok(bytes.try_into().map_err(|_| "remote_contract_mismatch")?)
    }

    async fn fee_bps(&self, to: &str, getter: &str) -> Result<u64, String> {
        let word = self.call_word(to, hex(&keccak(getter.as_bytes())[..4])).await?;
        if word[..24].iter().any(|b| *b != 0) { return Err("remote_contract_mismatch".into()); }
        let bps = u64::from_be_bytes(word[24..].try_into().map_err(|_| "remote_contract_mismatch")?);
        if bps > MAX_FEE_BPS { return Err("remote_contract_fee_exceeds_rule".into()); }
        Ok(bps)
    }
}

// ------------------------------------------------------------------ the two contracts Desktop pays through

/// What Desktop shows and enforces about another Hub's verified marketplace contract.
#[derive(Clone, Debug, PartialEq)]
pub struct MarketplaceFacts { pub address: String, pub chain_id: u64, pub sbt: String, pub fee_recipient: String, pub authorizer: String, pub fee_bps: u64 }

#[derive(Clone, Debug, PartialEq)]
pub struct EscrowFacts { pub address: String, pub chain_id: u64, pub token: String, pub fee_recipient: String, pub authorizer: String, pub fee_bps: u64 }

fn lower_address(address: &str) -> Result<String, String> {
    let a = address.to_ascii_lowercase();
    address_word(&a).map(|_| a).ok_or_else(|| "remote_contract_mismatch".to_owned())
}

/// HubMarketplacePaymentV4 at `address`, its purchase SBT, and that `token` is on its allowlist.
pub async fn verify_marketplace<R: ChainReader>(rpc: &Rpc<'_, R>, address: &str, token: &str) -> Result<MarketplaceFacts, String> {
    let address = lower_address(address)?;
    let reference = reference(V4).ok_or("remote_contract_mismatch")?;
    let words = match_code(reference, &rpc.code(&address).await?)?;
    check_eip712(reference, &words, rpc.chain_id, &address)?;
    let fee_recipient = role(&words, "feeRecipient", &address)?;
    let authorizer = role(&words, "authorizer", &address)?;
    let registry = role(&words, "settlementRegistry", &address)?;
    let sbt = role(&words, "sbt", &address)?;
    // The SBT is created by the constructor; a forged constructor could point at anything, so it is matched too.
    let sbt_words = match_code(reference_or_fail(SBT)?, &rpc.code(&sbt).await?)?;
    if sbt_words.get("payment").and_then(word_address).as_deref() != Some(address.as_str()) { return Err("remote_contract_mismatch".into()); }
    // The settlement registry only records; it holds no allowance. It must at least be a contract.
    rpc.code(&registry).await?;
    let fee_bps = rpc.fee_bps(&address, "HUB_FEE_BPS()").await?;
    let token_word = address_word(&lower_address(token)?).ok_or("remote_contract_mismatch")?;
    let selector = &keccak(b"allowedToken(address)")[..4];
    let allowed = rpc.call_word(&address, format!("{}{}", hex(selector), &hex(&token_word)[2..])).await?;
    if allowed != u64_word(1) { return Err("remote_contract_token_not_allowed".into()); }
    Ok(MarketplaceFacts { address, chain_id: rpc.chain_id, sbt, fee_recipient, authorizer, fee_bps })
}

/// HubGoodsEscrowV2 at `address`, whose single token must be `token`.
pub async fn verify_escrow<R: ChainReader>(rpc: &Rpc<'_, R>, address: &str, token: &str) -> Result<EscrowFacts, String> {
    let address = lower_address(address)?;
    let reference = reference_or_fail(ESCROW_V2)?;
    let words = match_code(reference, &rpc.code(&address).await?)?;
    check_eip712(reference, &words, rpc.chain_id, &address)?;
    let escrow_token = role(&words, "token", &address)?;
    if escrow_token != lower_address(token)? { return Err("remote_contract_token_not_allowed".into()); }
    let fee_recipient = role(&words, "feeRecipient", &address)?;
    let authorizer = role(&words, "commerceAuthorizer", &address)?;
    let fee_bps = rpc.fee_bps(&address, "FEE_BPS()").await?;
    Ok(EscrowFacts { address, chain_id: rpc.chain_id, token: escrow_token, fee_recipient, authorizer, fee_bps })
}

fn reference_or_fail(name: &str) -> Result<&'static Reference, String> { reference(name).ok_or_else(|| "remote_contract_mismatch".to_owned()) }

/// The two allowlisted public RPCs of a chain other-Hub payments may use (the wallet's own lists).
pub fn hosts_for(chain_id: u64) -> Option<[&'static str; 2]> {
    match chain_id {
        43_114 => crate::p2p_market_pins::MAINNET_PINS.iter().find(|p| p.chain_id == 43_114).map(|p| p.hosts),
        43_113 => Some(["https://api.avax-test.network/ext/bc/C/rpc", "https://avalanche-fuji-c-chain-rpc.publicnode.com"]),
        _ => None,
    }
}

#[cfg(test)]
#[path = "hub_contract_match_tests.rs"]
mod tests;
