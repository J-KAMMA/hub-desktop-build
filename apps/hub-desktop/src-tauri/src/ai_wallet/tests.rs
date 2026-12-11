//! Tests of the AI wallet's settings, caps, market signer and tool surface. The P2P verification has its own file (`p2p/tests.rs`).

use super::*;
use std::sync::Mutex;

use crate::agent_chain_check::ChainReader;
use crate::p2p_market as market_p2p;

pub(crate) const AI: &str = "0x00000000000000000000000000000000000a1a1a";
pub(crate) const FUJI_USDC: &str = "0x5425890298aed601595a70ab815c96711a31bc65";
pub(crate) const TODAY: &str = "2026-12-08";

pub(crate) fn pinned_key() -> String {
    token_key(43_113, market_p2p::default_pin().token).unwrap()
}

pub(crate) fn config_on(per_payment: u128, per_day: u128) -> Config {
    let pin = market_p2p::default_pin();
    let mut config = Config { on: true, ..Config::default() };
    config.caps.insert(pinned_key(), Cap { per_payment, per_day, symbol: pin.symbol.to_owned(), decimals: pin.decimals });
    config
}

/// A host that signs nothing real: it records what it was asked, and can be told to fail the nth send.
pub(crate) struct Fake {
    pub config: Mutex<Config>,
    pub address: String,
    pub sent: Mutex<Vec<(u64, String, String)>>,
    pub admitted: Mutex<Vec<(u64, String, u128)>>,
    pub signed: Mutex<Vec<Value>>,
    pub notes: Mutex<Vec<(String, u128)>>,
    pub orders: Mutex<Vec<Order>>,
    pub fail_send_at: Mutex<Option<usize>>,
}

impl Fake {
    pub(crate) fn new(config: Config) -> Fake {
        Fake { config: Mutex::new(config), address: AI.to_owned(), sent: Mutex::default(), admitted: Mutex::default(), signed: Mutex::default(), notes: Mutex::default(), orders: Mutex::default(), fail_send_at: Mutex::new(None) }
    }
}

impl Host for Fake {
    fn address(&self) -> Result<String, String> {
        Ok(self.address.clone())
    }
    fn config(&self) -> Config {
        self.config.lock().unwrap().clone()
    }
    fn admit(&self, chain_id: u64, token: &str, atomic: u128) -> Result<(), String> {
        let key = token_key(chain_id, token).ok_or("ai_token_invalid")?;
        let mut config = self.config.lock().unwrap();
        config.check(TODAY, &key, atomic).map_err(str::to_owned)?;
        config.record(TODAY, &key, atomic);
        self.admitted.lock().unwrap().push((chain_id, token.to_owned(), atomic));
        Ok(())
    }
    async fn send(&self, chain_id: u64, to: &str, data: &str) -> Result<String, String> {
        let mut sent = self.sent.lock().unwrap();
        let index = sent.len();
        sent.push((chain_id, to.to_owned(), data.to_owned()));
        if *self.fail_send_at.lock().unwrap() == Some(index) {
            return Err("rpc_unavailable".into());
        }
        Ok(format!("0x{index:064x}"))
    }
    fn sign_typed(&self, typed: &Value) -> Result<String, String> {
        self.signed.lock().unwrap().push(typed.clone());
        Ok("0xsigned".into())
    }
    fn note_payment(&self, symbol: &str, atomic: u128, _typed_like: &Value) {
        self.notes.lock().unwrap().push((symbol.to_owned(), atomic));
    }
    fn orders(&self) -> Vec<Order> {
        self.orders.lock().unwrap().clone()
    }
    fn save_order(&self, order: Order) -> Result<(), String> {
        let mut orders = self.orders.lock().unwrap();
        let next = with_order(orders.clone(), order);
        *orders = next;
        Ok(())
    }
    fn now_secs(&self) -> u64 {
        u64::try_from(chrono::Utc::now().timestamp()).unwrap()
    }
    fn today(&self) -> String {
        TODAY.to_owned()
    }
}

/// A scripted chain: both pinned hosts answer `eth_chainId`; `eth_call` answers are picked by the 4-byte selector, per host
/// (an empty answer is a host that is down).
pub(crate) struct Chain {
    pub chain: [&'static str; 2],
    pub answers: Mutex<Vec<(String, [String; 2])>>,
}

impl Chain {
    pub(crate) fn new() -> Chain {
        Chain { chain: ["0xa869", "0xa869"], answers: Mutex::default() }
    }
    pub(crate) fn answer(&self, selector: String, both: &str) {
        self.set(selector, [both, both]);
    }
    pub(crate) fn set(&self, selector: String, per_host: [&str; 2]) {
        let mut answers = self.answers.lock().unwrap();
        answers.retain(|(s, _)| *s != selector);
        answers.push((selector, [per_host[0].to_owned(), per_host[1].to_owned()]));
    }
}

impl ChainReader for Chain {
    async fn call(&self, host: &str, method: &str, params: Value) -> Result<Value, String> {
        let index = market_p2p::default_pin().hosts.iter().position(|h| *h == host).ok_or("unknown_host")?;
        match method {
            "eth_chainId" => Ok(json!(self.chain[index])),
            "eth_call" => {
                let data = params[0]["data"].as_str().unwrap_or_default();
                let answers = self.answers.lock().unwrap();
                let (_, per_host) = answers.iter().find(|(selector, _)| data.starts_with(selector.as_str())).ok_or("unscripted")?;
                if per_host[index].is_empty() { Err("down".into()) } else { Ok(json!(per_host[index])) }
            }
            _ => Err("unscripted".into()),
        }
    }
}

pub(crate) fn sel(data: String) -> String {
    data[..10].to_owned()
}

pub(crate) fn word(n: u128) -> String {
    format!("{n:064x}")
}

fn market_typed(from: &str, value: &str) -> Value {
    json!({
        "types": { "EIP712Domain": [], "TransferWithAuthorization": [] },
        "primaryType": "TransferWithAuthorization",
        "domain": { "name": "USD Coin", "version": "2", "chainId": 43113, "verifyingContract": FUJI_USDC },
        "message": { "from": from, "to": "0x1234567890abcdef1234567890abcdef12345678", "value": value, "validAfter": "0", "validBefore": "9999999999", "nonce": "0x00" }
    })
}

fn block<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(future)
}

fn usdc_config(per_payment: u128, per_day: u128) -> Config {
    let mut config = Config { on: true, ..Config::default() };
    config.caps.insert(token_key(43_113, FUJI_USDC).unwrap(), Cap { per_payment, per_day, symbol: "USDC".into(), decimals: 6 });
    config
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ai-wallet-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir.join("wallet-ai.json")
}

// ------------------------------------------------------------------ settings

#[test]
fn the_default_is_off_with_no_caps_and_a_file_that_cannot_be_read_gives_the_default() {
    let fresh = Config::default();
    assert!(!fresh.on && fresh.caps.is_empty() && fresh.listing_price_cap == 0 && fresh.listing_count_cap == DEFAULT_LISTING_COUNT_CAP && fresh.actor.is_empty());
    for bad in ["", "{", "[]", r#"{"v":2}"#, r#"{"v":1,"on":true}"#, r#"{"v":1,"on":"yes","caps":{},"listingPriceCap":"0","listingCountCap":5,"actor":"","day":"","spent":{}}"#] {
        assert_eq!(Config::parse(bad), Config::default(), "{bad}");
    }
    // one malformed cap drops the whole file: nothing is guessed
    let broken = json!({ "v": 1, "on": true, "caps": { "43113:0xnothex": { "perPayment": "1", "perDay": "1", "symbol": "X", "decimals": 6 } }, "listingPriceCap": "0", "listingCountCap": 5, "actor": "", "day": "", "spent": {} });
    assert_eq!(Config::parse(&broken.to_string()), Config::default());
    let http = json!({ "v": 1, "on": true, "caps": {}, "listingPriceCap": "0", "listingCountCap": 5, "actor": "http://hub.example/u/me", "day": "", "spent": {} });
    assert_eq!(Config::parse(&http.to_string()), Config::default(), "an actor URL must be https");
}

#[test]
fn settings_survive_a_round_trip_and_the_day_rolls_over() {
    let mut config = config_on(100, 250);
    config.actor = "https://hub.example/users/maki".into();
    config.listing_price_cap = 77;
    config.record(TODAY, &pinned_key(), 40);
    let again = Config::parse(&config.to_json().to_string());
    assert_eq!(again, config);
    assert_eq!(again.spent_today(TODAY, &pinned_key()), 40);
    assert_eq!(again.spent_today("2026-12-09", &pinned_key()), 0, "another day starts at 0");
}

#[test]
fn a_payment_is_refused_unless_the_switch_is_on_the_chain_allowed_a_cap_set_and_both_limits_hold() {
    let key = pinned_key();
    let mut config = config_on(100, 250);
    assert_eq!(config.check(TODAY, &key, 100), Ok(()));
    config.on = false;
    assert_eq!(config.check(TODAY, &key, 1), Err("ai_wallet_off"), "the switch off refuses everything at once");
    config.on = true;
    assert_eq!(config.check(TODAY, &key, 101), Err("ai_over_payment_cap"));
    assert_eq!(config.check(TODAY, &key, 0), Err("ai_amount_invalid"));
    assert_eq!(config.check(TODAY, "43113:0x0000000000000000000000000000000000000001", 1), Err("ai_no_cap"));
    // a chain outside the allowed list is refused even with a cap on file
    config.caps.insert("1:0x0000000000000000000000000000000000000001".into(), Cap { per_payment: 5, per_day: 5, symbol: "X".into(), decimals: 6 });
    assert_eq!(config.check(TODAY, "1:0x0000000000000000000000000000000000000001", 1), Err("ai_chain_not_allowed"));
    // the day's limit counts what was already recorded, per token
    config.record(TODAY, &key, 100);
    config.record(TODAY, &key, 100);
    assert_eq!(config.check(TODAY, &key, 51), Err("ai_over_day_cap"));
    assert_eq!(config.check(TODAY, &key, 50), Ok(()));
    assert_eq!(config.check("2026-12-09", &key, 100), Ok(()), "a new day");
    // the limits never sum across tokens
    assert_eq!(config.check(TODAY, "43113:0x0000000000000000000000000000000000000001", 1), Err("ai_no_cap"));
}

#[test]
fn admission_writes_the_spend_before_signing_and_a_refusal_writes_nothing() {
    let path = temp("admit");
    save_config(&path, &config_on(100, 150)).unwrap();
    let key = pinned_key();
    assert_eq!(admit_at(&path, TODAY, &key, 100), Ok(()));
    assert_eq!(admit_at(&path, TODAY, &key, 100), Err("ai_over_day_cap".to_owned()));
    assert_eq!(admit_at(&path, TODAY, &key, 101), Err("ai_over_payment_cap".to_owned()));
    assert_eq!(load_config(&path).spent_today(TODAY, &key), 100, "only the admitted payment is on file");
    let mut off = load_config(&path);
    off.on = false;
    save_config(&path, &off).unwrap();
    assert_eq!(admit_at(&path, TODAY, &key, 1), Err("ai_wallet_off".to_owned()));
    assert_eq!(load_config(&path).spent_today(TODAY, &key), 100);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn caps_are_set_only_for_an_allowed_chain_and_a_token_the_wallet_knows() {
    let pin = market_p2p::default_pin();
    let key = pinned_key();
    let mut config = Config::default();
    assert_eq!(set_cap_in(&mut config, 43_113, &key, 10, 20), Ok(()));
    assert_eq!(config.caps[&key].symbol, pin.symbol);
    assert_eq!(config.caps[&key].decimals, pin.decimals);
    assert_eq!(set_cap_in(&mut config, 43_113, &key, 30, 20), Err("ai_cap_invalid".to_owned()), "the day's limit is at least the payment's");
    let unknown = "43113:0x0000000000000000000000000000000000000001";
    assert_eq!(set_cap_in(&mut config, 43_113, unknown, 1, 1), Err("ai_token_unknown".to_owned()));
    // Avalanche C-Chain is allowed (2026-12-09), but only for a token the pinned rows or the market know; a Fuji token is not one.
    let mainnet_fuji_token = token_key(43_114, FUJI_USDC).unwrap();
    assert_eq!(set_cap_in(&mut config, 43_114, &mainnet_fuji_token, 1, 1), Err("ai_token_unknown".to_owned()));
    let mainnet_pin = market_p2p::pin_for(43_114).expect("the generated mainnet row is filled");
    let mainnet_key = token_key(43_114, mainnet_pin.token).unwrap();
    assert_eq!(set_cap_in(&mut config, 43_114, &mainnet_key, 10, 20), Ok(()), "the pinned mainnet token takes a cap");
    assert_eq!(config.caps[&mainnet_key].symbol, mainnet_pin.symbol);
    assert_eq!(config.check(TODAY, &mainnet_key, 11), Err("ai_wallet_off"), "the switch stays off by default");
    config.on = true;
    assert_eq!(config.check(TODAY, &mainnet_key, 11), Err("ai_over_payment_cap"), "the per-payment cap holds on mainnet");
    assert_eq!(config.check(TODAY, &mainnet_key, 10), Ok(()));
    config.on = false;
    // any other chain is still refused, with or without a cap on file
    let ethereum = token_key(1, FUJI_USDC).unwrap();
    assert_eq!(set_cap_in(&mut config, 1, &ethereum, 1, 1), Err("ai_chain_not_allowed".to_owned()));
    assert!(chain_allowed(43_113) && chain_allowed(43_114) && !chain_allowed(1) && !chain_allowed(43_112));
    // the market's Fuji USDC is known too
    assert_eq!(set_cap_in(&mut config, 43_113, &token_key(43_113, FUJI_USDC).unwrap(), 5, 9), Ok(()));
    assert_eq!(config.caps[&token_key(43_113, FUJI_USDC).unwrap()].symbol, "USDC");
    // 0 removes
    assert_eq!(set_cap_in(&mut config, 43_113, &key, 0, 0), Ok(()));
    assert!(!config.caps.contains_key(&key));
}

// ------------------------------------------------------------------ the market signer

#[test]
fn an_x402_payment_from_the_ai_account_is_counted_and_signed_only_inside_the_caps() {
    let host = Fake::new(usdc_config(1_000, 1_500));
    let signer = AiSigner { host: &host };
    let key = token_key(43_113, FUJI_USDC).unwrap();
    assert_eq!(block(signer.sign("", &market_typed(AI, "1000"))), Ok("0xsigned".to_owned()));
    assert_eq!(host.notes.lock().unwrap().as_slice(), [("USDC".to_owned(), 1_000)]);
    assert_eq!(host.config().spent_today(TODAY, &key), 1_000);
    // over the per-payment cap, over the rest of the day: refused, nothing signed, nothing counted
    assert_eq!(block(signer.sign("", &market_typed(AI, "1001"))), Err("ai_over_payment_cap".to_owned()));
    assert_eq!(block(signer.sign("", &market_typed(AI, "501"))), Err("ai_over_day_cap".to_owned()));
    assert_eq!(host.signed.lock().unwrap().len(), 1);
    assert_eq!(host.config().spent_today(TODAY, &key), 1_000);
}

#[test]
fn the_market_signer_refuses_everything_that_is_not_a_payment_of_the_ai_account() {
    let host = Fake::new(usdc_config(1_000, 1_500));
    let signer = AiSigner { host: &host };
    // another payer, another primary type, a token the market does not know, a permit, a chain that is not a market network
    let other = market_typed("0x1111111111111111111111111111111111111111", "5");
    assert_eq!(block(signer.sign("", &other)), Err("ai_signature_refused".to_owned()));
    let mut wrong_type = market_typed(AI, "5");
    wrong_type["primaryType"] = json!("Mail");
    assert_eq!(block(signer.sign("", &wrong_type)), Err("ai_signature_refused".to_owned()));
    let mut unknown_token = market_typed(AI, "5");
    unknown_token["domain"]["verifyingContract"] = json!("0x0000000000000000000000000000000000000001");
    assert_eq!(block(signer.sign("", &unknown_token)), Err("ai_signature_refused".to_owned()));
    let mut permit = market_typed(AI, "5");
    permit["primaryType"] = json!("Permit");
    assert_eq!(block(signer.sign("", &permit)), Err("ai_signature_refused".to_owned()));
    let mut elsewhere = market_typed(AI, "5");
    elsewhere["domain"]["chainId"] = json!(999_999);
    assert_eq!(block(signer.sign("", &elsewhere)), Err("ai_signature_refused".to_owned()));
    // a voucher that is not the canonical one
    assert!(block(signer.sign_voucher("", &market_typed(AI, "5"), 43_113, "0x0000000000000000000000000000000000000002", 5)).is_err());
    // hub-direct and native payments keep the trait's refusals
    assert_eq!(signer.sign_direct(&market_typed(AI, "5"), 43_113, FUJI_USDC, "0x1234567890abcdef1234567890abcdef12345678"), Err("market_direct_unavailable".to_owned()));
    assert_eq!(block(signer.send_direct(43_113, FUJI_USDC, "0x", "", "USDC", &|_| Ok(()))), Err("market_direct_unavailable".to_owned()));
    assert_eq!(block(signer.send_native(43_113, AI, 1, "0x", "", &|_| Ok(()))), Err("market_direct_unavailable".to_owned()));
    assert_eq!(signer.sign_silent(&market_typed(AI, "5"), 43_113, AI), Err("market_silent_signing_unavailable".to_owned()));
    assert!(host.signed.lock().unwrap().is_empty());
    assert!(host.admitted.lock().unwrap().is_empty());
}

#[test]
fn the_market_signer_does_nothing_while_the_switch_is_off() {
    let mut config = usdc_config(1_000, 1_500);
    config.on = false;
    let host = Fake::new(config);
    assert_eq!(block(AiSigner { host: &host }.sign("", &market_typed(AI, "5"))), Err("ai_wallet_off".to_owned()));
    assert!(host.signed.lock().unwrap().is_empty());
}

#[test]
fn payer_ai_is_the_only_payer_a_market_call_may_name() {
    assert_eq!(split_payer(json!({ "listing": "x", "payer": "ai" })).unwrap(), (json!({ "listing": "x" }), true));
    assert_eq!(split_payer(json!({ "listing": "x" })).unwrap(), (json!({ "listing": "x" }), false));
    assert_eq!(split_payer(json!({ "payer": "main" })), Err("market_request_invalid".to_owned()));
    assert_eq!(split_payer(json!({ "payer": 1 })), Err("market_request_invalid".to_owned()));
}

// ------------------------------------------------------------------ orders, tools, errors

#[test]
fn the_order_list_has_one_row_per_escrow_and_keeps_a_delivered_mark() {
    let id = format!("0x{}", "ab".repeat(32));
    let order = |delivered: bool| Order { chain_id: 43_113, escrow_id: id.clone(), role: "seller".into(), listing_id: "0123456789abcdef0123456789abcdef".into(), revision: 1, delivered };
    let first = with_order(Vec::new(), order(true));
    let again = with_order(first, order(false));
    assert_eq!(again.len(), 1);
    assert!(again[0].delivered, "a later add of the same order never clears the delivered mark");
    let parsed = parse_orders(&orders_json(&again).to_string());
    assert_eq!(parsed, again);
    assert!(parse_orders(r#"[{"chainId":43113,"escrowId":"0x12","role":"seller"}]"#).is_empty(), "a bad row is dropped");
}

#[test]
fn the_tools_are_exactly_the_p2p_set_and_none_is_a_raw_sign_send_or_approve() {
    let defs = tool_defs();
    let names: Vec<&str> = defs.as_array().unwrap().iter().filter_map(|d| d["name"].as_str()).collect();
    assert_eq!(names, TOOL_NAMES);
    for name in TOOL_NAMES {
        assert!(name.starts_with("p2p_"));
        assert!(!["sign", "send", "approve", "transfer", "swap", "bridge", "_raw", "raw_"].iter().any(|bad| name.contains(bad)), "{name}");
    }
    for def in defs.as_array().unwrap() {
        assert_eq!(def["inputSchema"]["additionalProperties"], false, "{}", def["name"]);
    }
    // the model-visible schema of p2p_act offers no release, reclaim or approval
    let act = defs.as_array().unwrap().iter().find(|d| d["name"] == "p2p_act").unwrap();
    assert_eq!(act["inputSchema"]["properties"]["action"]["enum"], json!(["confirm", "refundBySeller", "withdraw"]));
}

#[test]
fn a_tool_answers_with_a_stable_code_and_never_with_chain_or_wallet_text() {
    assert_eq!(stable_error("ai_over_day_cap"), "ai_over_day_cap");
    assert_eq!(stable_error("p2p_chain_disagree"), "p2p_chain_disagree");
    assert_eq!(stable_error("wallet_chain_switch_required:43113"), "wallet_chain_switch_required");
    assert_eq!(stable_error("rpc:0x00000000000000000000000000000000000a1a1a is not funded"), "market_unavailable");
    assert_eq!(stable_error("credential_store_unavailable"), "market_unavailable");
}

#[test]
fn nothing_in_the_ai_wallet_logs_or_names_a_key() {
    for code in [include_str!("../ai_wallet.rs"), include_str!("p2p.rs")] {
        for logger in ["println!", "eprintln!", "tracing::", "log::", "dbg!"] {
            assert!(!code.contains(logger), "{logger}");
        }
        assert!(!code.contains("private_key") && !code.contains("secret_bytes") && !code.contains("to_seed"), "no key material is handled here");
    }
}
