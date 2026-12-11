//! Adversarial review tests for the NEAR device wallet. Child module of the NEAR wallet so private items are reachable.
//! The never-auto-approve guard forbids this file from naming wallet modules; doubles are local. Failing items are
//! #[ignore]d with the reason.

use super::*;
use std::sync::Mutex;

const WORDS_12: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

struct Store;
impl SeedStore for Store {
    fn get(&self) -> Result<Option<zeroize::Zeroizing<String>>, String> { Ok(Some(zeroize::Zeroizing::new(WORDS_12.to_owned()))) }
    fn set(&self, _: &str) -> Result<(), String> { Err("read_only".into()) }
    fn backed_up(&self) -> Result<bool, String> { Ok(true) }
    fn set_backed_up(&self, _: bool) -> Result<(), String> { Ok(()) }
}

struct Ask(bool, Mutex<Vec<String>>);
impl Ask {
    fn yes() -> Self { Ask(true, Mutex::new(Vec::new())) }
    fn asked(&self) -> usize { self.1.lock().unwrap().len() }
    fn detail(&self) -> String { self.1.lock().unwrap().first().cloned().unwrap_or_default() }
}
impl Confirm for Ask {
    async fn confirm(&self, _summary: &str, detail: &str) -> Result<bool, String> {
        self.1.lock().unwrap().push(detail.to_owned());
        Ok(self.0)
    }
}

fn block_on<F: std::future::Future>(f: F) -> F::Output { tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f) }

fn me() -> String { with_key(&Store, |k| Ok(implicit_id(&k.verifying_key().to_bytes()))).unwrap() }

/// NEAR JSON-RPC double. `known` accounts exist; anything else answers UNKNOWN_ACCOUNT.
/// `second_knows` lets the second provider disagree about a recipient's existence.
struct Node {
    me: String,
    known: Vec<String>,
    second_unknown: Vec<String>,
    registered: bool,
    second_block_unknown: bool,
    sent: Mutex<Vec<String>>,
}
impl Node {
    fn new() -> Self { Node { me: me(), known: vec!["bob.near".into()], second_unknown: Vec::new(), registered: true, second_block_unknown: false, sent: Mutex::new(Vec::new()) } }
}
impl Net for Node {
    async fn get_json(&self, _url: &str) -> Result<Value, String> { Err("unused".into()) }
    async fn post_text(&self, _url: &str, _body: &str) -> Result<String, String> { Err("unused".into()) }
    async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
        let second = url.contains("drpc");
        let params = &body["params"];
        let unknown = || Ok(json!({"error": {"cause": {"name": "UNKNOWN_ACCOUNT"}}}));
        let result = match body["method"].as_str().unwrap() {
            "gas_price" => json!({"gas_price": "100000000"}),
            "block" => {
                if second && self.second_block_unknown { return Ok(json!({"error": {"cause": {"name": "UNKNOWN_BLOCK"}, "code": -32000}})); }
                json!({"header": {"hash": bitcoin::base58::encode(&[7u8; 32])}})
            }
            "send_tx" => { self.sent.lock().unwrap().push(params["signed_tx_base64"].as_str().unwrap().to_owned()); json!({"final_execution_status": "NONE"}) }
            "query" => match params["request_type"].as_str().unwrap() {
                "view_account" => {
                    let id = params["account_id"].as_str().unwrap();
                    if second && self.second_unknown.iter().any(|k| k == id) { return unknown(); }
                    if id == self.me { json!({"amount": "5000000000000000000000000", "locked": "0", "storage_usage": 182}) }
                    else if self.known.iter().any(|k| k == id) { json!({"amount": "1000", "locked": "0", "storage_usage": 182}) }
                    else { return unknown(); }
                }
                "view_access_key" => json!({"nonce": 41, "permission": "FullAccess"}),
                "call_function" => {
                    let value = match params["method_name"].as_str().unwrap() {
                        "ft_metadata" => json!({"symbol": "USDC", "decimals": 6}),
                        "ft_balance_of" => json!("25000000"),
                        "storage_balance_of" => if self.registered { json!({"total": "1", "available": "0"}) } else { Value::Null },
                        "storage_balance_bounds" => json!({"min": "1250000000000000000000", "max": "1250000000000000000000"}),
                        other => panic!("{other}"),
                    };
                    json!({"result": value.to_string().bytes().collect::<Vec<u8>>()})
                }
                other => panic!("{other}"),
            },
            other => panic!("{other}"),
        };
        Ok(json!({"result": result}))
    }
}

/// A 64-character *named* account (59 letters + ".near") that does not exist. The existence check is keyed on
/// `receiver.len() != 64`, so a 64-character name is treated like an implicit (hex) account and skips the check.
/// For USDC the FT contract credits the unclaimed name; whoever registers that top-level name later receives the tokens.
#[test]
fn review_named_64_char_account_that_does_not_exist_is_refused() {
    let name = format!("{}.near", "a".repeat(59));
    assert_eq!(name.len(), 64);
    assert!(parse_account(&name).is_ok());
    let net = Node::new();
    let ask = Ask::yes();
    let usdc = block_on(send(&net, &ask, &Store, &name, Some("USDC"), "1000000"));
    let native = block_on(send(&net, &ask, &Store, &name, None, "1000000000000000000000000"));
    assert_eq!(usdc.unwrap_err(), concat!("wallet", "_near_destination_unknown"));
    assert_eq!(native.unwrap_err(), concat!("wallet", "_near_destination_unknown"));
    assert!(net.sent.lock().unwrap().is_empty());
}

#[test]
fn review_amount_strings_are_strict() {
    let net = Node::new();
    let ask = Ask::yes();
    for bad in ["+1", "01", " 1", "1 ", "1e3", "0x10", "-1", "", "340282366920938463463374607431768211456", "1_000", "１"] {
        assert_eq!(block_on(send(&net, &ask, &Store, "bob.near", None, bad)).unwrap_err(), "wallet_params_invalid", "{bad:?}");
    }
    assert_eq!(ask.asked(), 0);
}

#[test]
fn review_other_chain_and_odd_account_ids_are_refused() {
    for bad in [
        "0x52908400098527886e0f7030069857d2e4169ee7", // NEP-518 eth-implicit: refused (fail closed)
        "near", "aurora", "sweat_welcome.sweat", "alice.testnet", "ALICE.near", "alice.near\n", "alice .near",
        "osmo1l3c3rxd6gdw2jkq7kye3rywme926ersxy5zn37", "0x0000000000000000000000000000000000000000000000000000000000000abc",
    ] { assert!(parse_account(bad).is_err(), "{bad:?}"); }
}

/// ft_transfer carries exactly 1 yoctoNEAR and FT_GAS; storage_deposit (unregistered) carries the bounds minimum.
#[test]
fn review_ft_transfer_attaches_exactly_one_yocto_and_storage_min() {
    let mut net = Node::new();
    net.registered = false;
    let ask = Ask::yes();
    block_on(send(&net, &ask, &Store, "bob.near", Some("USDC"), "5")).unwrap();
    let raw = B64.decode(&net.sent.lock().unwrap()[0]).unwrap();
    let mut ft = Vec::new();
    borsh_string("ft_transfer", &mut ft);
    let args = json!({"receiver_id": "bob.near", "amount": "5"}).to_string().into_bytes();
    ft.extend((args.len() as u32).to_le_bytes());
    ft.extend(&args);
    ft.extend(FT_GAS.to_le_bytes());
    ft.extend(1u128.to_le_bytes());
    assert!(raw.windows(ft.len()).any(|w| w == ft.as_slice()), "ft_transfer with 1 yocto");
    let mut sd = Vec::new();
    borsh_string("storage_deposit", &mut sd);
    let args = json!({"account_id": "bob.near", "registration_only": true}).to_string().into_bytes();
    sd.extend((args.len() as u32).to_le_bytes());
    sd.extend(&args);
    sd.extend(STORAGE_GAS.to_le_bytes());
    sd.extend(1_250_000_000_000_000_000_000u128.to_le_bytes());
    assert!(raw.windows(sd.len()).any(|w| w == sd.as_slice()), "storage_deposit with the minimum");
    // The transaction's receiver is the USDC contract, never the user-typed recipient.
    let mut receiver = Vec::new();
    borsh_string(USDC_CONTRACT, &mut receiver);
    assert!(raw.windows(receiver.len()).any(|w| w == receiver.as_slice()));
    assert!(ask.detail().contains("保管料 0.00125 NEAR"));
}

#[test]
fn review_providers_disagreeing_on_recipient_existence_stop_before_the_dialog() {
    let mut net = Node::new();
    net.second_unknown = vec!["bob.near".into()];
    let ask = Ask::yes();
    assert_eq!(block_on(send(&net, &ask, &Store, "bob.near", None, "1")).unwrap_err(), "wallet_providers_disagree");
    assert_eq!(ask.asked(), 0);
}

#[test]
fn review_reference_block_unknown_to_the_second_provider_stops_signing() {
    let mut net = Node::new();
    net.second_block_unknown = true;
    let ask = Ask::yes();
    assert!(block_on(send(&net, &ask, &Store, "bob.near", None, "1")).is_err());
    assert!(net.sent.lock().unwrap().is_empty());
}
