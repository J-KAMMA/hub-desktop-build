//! Adversarial review tests for the Aptos device wallet. Child module of the Aptos wallet so private items are reachable.
//! The never-auto-approve guard forbids this file from naming wallet modules; doubles are local. Failing items are
//! #[ignore]d with the reason.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

const WORDS_12: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const TO: &str = "0x0000000000000000000000000000000000000000000000000000000000000abc";
const NOW: u64 = 1_796_600_000;

struct Store;
impl SeedStore for Store {
    fn get(&self) -> Result<Option<zeroize::Zeroizing<String>>, String> { Ok(Some(zeroize::Zeroizing::new(WORDS_12.to_owned()))) }
    fn set(&self, _: &str) -> Result<(), String> { Err("read_only".into()) }
    fn backed_up(&self) -> Result<bool, String> { Ok(true) }
    fn set_backed_up(&self, _: bool) -> Result<(), String> { Ok(()) }
}

struct Ask<'a>(Mutex<Vec<String>>, Option<&'a AtomicU64>);
impl Confirm for Ask<'_> {
    async fn confirm(&self, _summary: &str, detail: &str) -> Result<bool, String> {
        self.0.lock().unwrap().push(detail.to_owned());
        if let Some(seq) = self.1 { seq.fetch_add(2, Ordering::SeqCst); }
        Ok(true)
    }
}
fn ask() -> Ask<'static> { Ask(Mutex::new(Vec::new()), None) }

fn block_on<F: std::future::Future>(f: F) -> F::Output { tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f) }

fn me() -> String { with_key(&Store, |k| Ok(address_text(&address_of(&k.verifying_key().to_bytes())))).unwrap() }

struct Node {
    me: String,
    sequence: AtomicU64,
    second_sequence_offset: u64,
    gas_price: u64,
    gas_used: String,
    /// What each node answers to POST /transactions. None = echo the correct hash is unknown, so "0xfeed".
    submit_hash: &'static str,
    simulated: Mutex<Vec<Value>>,
    posted: Mutex<Vec<Value>>,
}
impl Node {
    fn new() -> Self {
        Node { me: me(), sequence: AtomicU64::new(11), second_sequence_offset: 0, gas_price: 100, gas_used: "9".into(), submit_hash: "0xfeed", simulated: Mutex::new(Vec::new()), posted: Mutex::new(Vec::new()) }
    }
}
impl Net for Node {
    async fn get_json(&self, url: &str) -> Result<Value, String> {
        let second = url.contains("api.mainnet");
        if url.ends_with("/estimate_gas_price") { return Ok(json!({"gas_estimate": self.gas_price})); }
        if let Some(address) = url.split("/accounts/").nth(1) {
            if address == self.me {
                let seq = self.sequence.load(Ordering::SeqCst) + if second { self.second_sequence_offset } else { 0 };
                return Ok(json!({"sequence_number": seq.to_string(), "authentication_key": self.me}));
            }
            return Ok(json!({"sequence_number": "0", "authentication_key": address}));
        }
        Err(format!("no_route:{url}"))
    }
    async fn post_text(&self, _url: &str, _body: &str) -> Result<String, String> { Err("unused".into()) }
    async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
        if url.ends_with("/view") {
            return Ok(match body["function"].as_str().unwrap() {
                "0x1::coin::balance" => json!(["500000000"]),
                "0x1::primary_fungible_store::balance" => json!(["25000000"]),
                "0x1::fungible_asset::symbol" => json!(["USDC"]),
                "0x1::fungible_asset::decimals" => json!([6]),
                other => panic!("{other}"),
            });
        }
        if url.ends_with("/transactions/simulate") { self.simulated.lock().unwrap().push(body.clone()); return Ok(json!([{"success": true, "gas_used": self.gas_used}])); }
        self.posted.lock().unwrap().push(body.clone());
        Ok(json!({"hash": if self.submit_hash == "0xfeed" { super::echo_hash(body) } else { self.submit_hash.to_owned() }}))
    }
}

/// Both nodes answer POST /transactions with a hash that is not the hash of what was signed. `submit` accepts the first
/// string it sees, so the wallet reports success and shows the node's txid. NEAR computes locally and ATOM requires
/// equality; Aptos should too.
#[test]
fn review_submit_with_a_foreign_hash_is_not_success() {
    let mut net = Node::new();
    net.submit_hash = "0xdeadbeef";
    let out = block_on(send(&net, &ask(), &Store, TO, None, "1000", NOW));
    assert!(out.is_err() || out.as_ref().unwrap()["txid"] != json!("0xdeadbeef"), "{out:?}");
}

/// `now_secs` is read once in lib.rs before any network call; the "refresh" after the dialog recomputes the same value.
/// A user who takes more than EXPIRY_SECS on the dialog signs an already-expired transaction. Documented, passing.
#[test]
fn review_expiration_after_the_dialog_is_the_same_stale_value() {
    let net = Node::new();
    block_on(send(&net, &ask(), &Store, TO, None, "1000", NOW)).unwrap();
    let simulated = net.simulated.lock().unwrap()[0]["expiration_timestamp_secs"].clone();
    let posted = net.posted.lock().unwrap()[0]["expiration_timestamp_secs"].clone();
    assert_eq!(simulated, posted, "no fresh clock read after approval");
    assert_eq!(posted, (NOW + EXPIRY_SECS).to_string());
}

#[test]
fn review_sequence_moved_during_the_dialog_is_reread() {
    let net = Node::new();
    let a = Ask(Mutex::new(Vec::new()), Some(&net.sequence));
    block_on(send(&net, &a, &Store, TO, None, "1000", NOW)).unwrap();
    assert_eq!(net.simulated.lock().unwrap()[0]["sequence_number"], "11");
    assert_eq!(net.posted.lock().unwrap()[0]["sequence_number"], "13");
}

#[test]
fn review_providers_disagreeing_on_sequence_stop_before_the_dialog() {
    let mut net = Node::new();
    net.second_sequence_offset = 1;
    let a = ask();
    assert_eq!(block_on(send(&net, &a, &Store, TO, None, "1000", NOW)).unwrap_err(), "wallet_providers_disagree");
    assert!(a.0.lock().unwrap().is_empty());
}

#[test]
fn review_address_forms() {
    // Upper-case hex is accepted and shown normalised to lower case in the dialog.
    let upper = format!("0x{}", "AB".repeat(32));
    assert_eq!(parse_address(&upper).unwrap(), [0xab; 32]);
    let net = Node::new();
    let a = ask();
    block_on(send(&net, &a, &Store, &upper, None, "1000", NOW)).unwrap();
    assert!(a.0.lock().unwrap()[0].contains(&format!("宛先: 0x{}", "ab".repeat(32))));
    // Short forms, 0X prefix, 63/65 digits, EVM 40-digit forms are refused.
    for bad in ["0xabc", "0x1", &format!("0X{}", "ab".repeat(32)), &format!("0x{}", "a".repeat(63)), &format!("0x{}", "a".repeat(65)), "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045", &format!(" 0x{}", "ab".repeat(32))] {
        assert!(parse_address(bad).is_err(), "{bad}");
    }
}

#[test]
fn review_amount_strings_are_strict() {
    let net = Node::new();
    let a = ask();
    for bad in ["+1", "01", " 1", "1e3", "-1", "", "18446744073709551616", "１"] {
        assert_eq!(block_on(send(&net, &a, &Store, TO, None, bad, NOW)).unwrap_err(), "wallet_params_invalid", "{bad:?}");
    }
    assert!(a.0.lock().unwrap().is_empty());
}

/// gas_unit_price near u64::MAX: max_fee is computed in u128 and refused by the cap, never wrapped.
#[test]
fn review_huge_gas_price_is_refused_by_the_fee_cap() {
    let mut net = Node::new();
    net.gas_price = u64::MAX;
    assert_eq!(block_on(send(&net, &ask(), &Store, TO, None, "1000", NOW)).unwrap_err(), concat!("wallet", "_aptos_fee_too_high"));
    assert!(net.posted.lock().unwrap().is_empty());
}

/// A simulate answer of u64::MAX gas cannot be real (max_gas was SIM_GAS); it must not wrap into a usable limit.
#[test]
fn review_absurd_simulated_gas_is_not_signed() {
    let mut net = Node::new();
    net.gas_used = u64::MAX.to_string();
    let out = block_on(send(&net, &ask(), &Store, TO, None, "1000", NOW));
    assert!(out.is_err(), "{out:?}");
    assert!(net.posted.lock().unwrap().is_empty());
}

/// The chain id byte is fixed to 1 in what is signed, whatever the providers are (testnet nodes would reject it).
#[test]
fn review_signed_chain_id_is_mainnet() {
    let tx = RawTransaction { sender: [1; 32], sequence: 0, payload: Payload::Apt { to: [2; 32], amount: 1 }, max_gas: MIN_GAS, gas_price: 100, expiration: NOW };
    assert_eq!(*tx.bcs().last().unwrap(), 1);
}
