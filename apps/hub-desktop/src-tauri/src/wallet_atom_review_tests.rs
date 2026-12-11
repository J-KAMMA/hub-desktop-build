//! Adversarial review tests for the Cosmos Hub device wallet. Child module of the ATOM wallet so private items are
//! reachable. The never-auto-approve guard forbids this file from naming wallet modules; doubles are local.
//! Failing items are #[ignore]d with the reason.

use super::*;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

const WORDS_12: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const TO: &str = "cosmos1l3c3rxd6gdw2jkq7kye3rywme926ersxy5zn37";

struct Store;
impl SeedStore for Store {
    fn get(&self) -> Result<Option<zeroize::Zeroizing<String>>, String> { Ok(Some(zeroize::Zeroizing::new(WORDS_12.to_owned()))) }
    fn set(&self, _: &str) -> Result<(), String> { Err("read_only".into()) }
    fn backed_up(&self) -> Result<bool, String> { Ok(true) }
    fn set_backed_up(&self, _: bool) -> Result<(), String> { Ok(()) }
}

/// Answers yes and bumps the node's account sequence while the dialog is open (another device sent meanwhile).
struct Ask<'a>(Mutex<Vec<String>>, Option<&'a AtomicU32>);
impl Confirm for Ask<'_> {
    async fn confirm(&self, _summary: &str, detail: &str) -> Result<bool, String> {
        self.0.lock().unwrap().push(detail.to_owned());
        if let Some(seq) = self.1 { seq.fetch_add(3, Ordering::SeqCst); }
        Ok(true)
    }
}
fn ask() -> Ask<'static> { Ask(Mutex::new(Vec::new()), None) }

fn block_on<F: std::future::Future>(f: F) -> F::Output { tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f) }

struct Node { sequence: AtomicU32, gas_first: u64, gas_second: u64, posts: Mutex<Vec<Vec<u8>>> }
impl Node { fn new() -> Self { Node { sequence: AtomicU32::new(7), gas_first: 80_000, gas_second: 82_000, posts: Mutex::new(Vec::new()) } } }
impl Net for Node {
    async fn get_json(&self, url: &str) -> Result<Value, String> {
        if url.contains("/node_info") { return Ok(json!({"default_node_info": {"network": CHAIN_ID}})); }
        if url.contains("/cosmos/auth/v1beta1/accounts/") {
            return Ok(json!({"account": {"@type": "/cosmos.auth.v1beta1.BaseAccount", "account_number": "99", "sequence": self.sequence.load(Ordering::SeqCst).to_string()}}));
        }
        if url.contains("/balances/") { return Ok(json!({"balance": {"denom": "uatom", "amount": "50000000"}})); }
        Err(format!("no_route:{url}"))
    }
    async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
        if url.ends_with("/simulate") { return Ok(json!({"gas_info": {"gas_used": (if url.contains("publicnode") { self.gas_first } else { self.gas_second }).to_string()}})); }
        let raw = B64.decode(body["tx_bytes"].as_str().unwrap()).unwrap();
        self.posts.lock().unwrap().push(raw.clone());
        Ok(json!({"tx_response": {"code": 0, "txhash": tx_hash(&raw)}}))
    }
    async fn post_text(&self, _url: &str, _body: &str) -> Result<String, String> { Err("unused".into()) }
}

/// Simulation says 600k gas; the code clamps the limit to MAX_GAS (500k) and still signs. On Cosmos an out-of-gas
/// DeliverTx keeps the fee, so the user pays for a transfer that cannot succeed. Expected: refuse when used*1.4 > MAX_GAS.
#[test]
fn review_simulated_gas_above_the_cap_is_refused_not_clamped() {
    let mut net = Node::new();
    net.gas_second = 600_000;
    let a = ask();
    let out = block_on(send(&net, &a, &Store, TO, "1000", None));
    assert!(out.is_err(), "signed with a gas limit below the simulated need");
    assert!(net.posts.lock().unwrap().is_empty());
}

/// bitcoin::bech32::decode accepts Bech32m checksums too; the Cosmos SDK only accepts Bech32. The simulate call would
/// reject such a recipient before the dialog, so this is a parse-layer gap, not a loss path.
#[test]
fn review_bech32m_checksum_is_refused() {
    let (_, data) = bech32::decode(TO).unwrap();
    let m = bech32::encode::<bech32::Bech32m>(bech32::Hrp::parse_unchecked("cosmos"), &data).unwrap();
    assert_ne!(m, TO);
    assert!(parse_address(&m).is_err(), "{m}");
}

/// is_control only covers Cc. Bidi overrides (Cf, U+202E) and zero-width characters pass into the dialog and the signed memo,
/// so an exchange deposit tag can be shown reversed / visually different from the bytes signed.
#[test]
fn review_memo_format_characters_are_refused() {
    assert!(parse_memo(Some("12\u{202E}34")).is_err());
    assert!(parse_memo(Some("1234\u{200B}")).is_err());
}

#[test]
fn review_memo_limit_is_bytes_not_chars_and_newlines_are_refused() {
    assert!(parse_memo(Some(&"日".repeat(85))).is_ok()); // 255 bytes
    assert!(parse_memo(Some(&"日".repeat(86))).is_err()); // 258 bytes
    assert!(parse_memo(Some(&"x".repeat(256))).is_ok());
    assert!(parse_memo(Some("a\nb")).is_err());
    // Trimming happens before both display and signing (same string).
    assert_eq!(parse_memo(Some("  42  ")).unwrap(), "42");
}

#[test]
fn review_other_hrps_and_lengths_are_refused() {
    let (_, data) = bech32::decode(TO).unwrap();
    for hrp in ["cosmosvaloper", "cosmosvalcons", "cosmospub", "osmo", "terra", "celestia", "inj"] {
        let other = bech32::encode::<bech32::Bech32>(bech32::Hrp::parse_unchecked(hrp), &data).unwrap();
        assert!(parse_address(&other).is_err(), "{other}");
    }
    let long = bech32::encode::<bech32::Bech32>(bech32::Hrp::parse_unchecked("cosmos"), &[1u8; 32]).unwrap();
    assert!(parse_address(&long).is_err(), "32-byte module/ICA accounts are refused (fail closed)");
}

#[test]
fn review_amount_strings_are_strict() {
    let net = Node::new();
    let a = ask();
    for bad in ["+1", "01", " 1", "1e3", "-1", "", "1267650600228229401496703205376", "１"] {
        assert_eq!(block_on(send(&net, &a, &Store, TO, bad, None)).unwrap_err(), "wallet_params_invalid", "{bad:?}");
    }
    assert!(a.0.lock().unwrap().is_empty());
}

/// Another send lands while the dialog is open: the signature must carry the fresh sequence, and the body/fee shown
/// in the dialog must be exactly what is signed.
#[test]
fn review_sequence_moved_during_the_dialog_is_reread_and_body_unchanged() {
    let net = Node::new();
    let a = Ask(Mutex::new(Vec::new()), Some(&net.sequence));
    block_on(send(&net, &a, &Store, TO, "1500000", Some("tag 42"))).unwrap();
    let raw = net.posts.lock().unwrap()[0].clone();
    let key = derive(&seed_bytes(&Store).unwrap().0).unwrap();
    let from = address_of(&public_bytes(&key));
    let body = tx_body(&from, TO, 1_500_000, "tag 42");
    let auth = auth_info(&public_bytes(&key), 10, 114_800, 574);
    let signature = sign_tx(&key, &body, &auth, 99);
    assert_eq!(raw, tx_raw(&body, &auth, &signature), "sequence 10 after the bump; fee 574 uatom as shown");
    assert!(a.0.lock().unwrap()[0].contains("0.000574 ATOM"));
}

/// Gas numbers near u64::MAX must not wrap into a small limit (release builds do not trap on overflow).
#[test]
fn review_absurd_simulated_gas_is_refused() {
    let mut net = Node::new();
    net.gas_first = u64::MAX / 2;
    let a = ask();
    assert!(block_on(send(&net, &a, &Store, TO, "1000", None)).is_err());
}
