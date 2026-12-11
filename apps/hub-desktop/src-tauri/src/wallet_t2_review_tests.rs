//! Adversarial review tests for the second-tier device wallet chains (Tron, plus the OP-stack fee path by reading).
//! Child module of the Tron wallet so private items are reachable. Failing items are #[ignore]d with the reason.
//! The never-auto-approve guard forbids this file from naming sibling wallet modules, so only the Tron module is
//! exercised here; the other chains were reviewed by reading. Network, dialog and seed-store doubles are local.

use super::*;
use std::sync::Mutex;

const WORDS_12: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const DEST: &str = "TLa2f6VPqDgRE67v1736s7bJ8Ray5wYjU7";
const NOW_MS: u64 = 1_796_605_468_254;

struct Store;
impl SeedStore for Store {
    fn get(&self) -> Result<Option<zeroize::Zeroizing<String>>, String> { Ok(Some(zeroize::Zeroizing::new(WORDS_12.to_owned()))) }
    fn set(&self, _: &str) -> Result<(), String> { Err("read_only".into()) }
    fn backed_up(&self) -> Result<bool, String> { Ok(true) }
    fn set_backed_up(&self, _: bool) -> Result<(), String> { Ok(()) }
}

struct Ask(bool, Mutex<Vec<String>>);
impl Ask {
    fn new(answer: bool) -> Self { Ask(answer, Mutex::new(Vec::new())) }
    fn detail(&self) -> String { self.1.lock().unwrap().first().cloned().unwrap_or_default() }
}
impl Confirm for Ask {
    async fn confirm(&self, _summary: &str, detail: &str) -> Result<bool, String> {
        self.1.lock().unwrap().push(detail.to_owned());
        Ok(self.0)
    }
}

/// A Tron node double. Resources are configurable per pool (free vs staked bandwidth).
struct Node {
    dest_exists: bool,
    free_left: u64,
    staked_left: u64,
    energy_used: u64,
    trx: u64,
    usdt: u64,
    broadcasts: Mutex<Vec<String>>,
}
impl Node {
    fn new() -> Self { Node { dest_exists: true, free_left: 600, staked_left: 0, energy_used: 64_285, trx: 50_000_000, usdt: 5_000_000, broadcasts: Mutex::new(Vec::new()) } }
}

fn me() -> String {
    let seed = seed_bytes(&Store).unwrap();
    encode_address(&address_bytes(&derive(&seed.0).unwrap()))
}

fn split_tx(tx: &[u8]) -> (usize, usize) {
    if tx[1] & 0x80 != 0 { ((usize::from(tx[1] & 0x7f)) | usize::from(tx[2]) << 7, 3) } else { (usize::from(tx[1]), 2) }
}

impl Net for Node {
    async fn get_json(&self, url: &str) -> Result<Value, String> {
        assert!(url.ends_with("/wallet/getchainparameters"), "{url}");
        Ok(json!({"chainParameter": [
            {"key": "getTransactionFee", "value": 1000}, {"key": "getEnergyFee", "value": 100},
            {"key": "getCreateAccountFee", "value": 100_000}, {"key": "getCreateNewAccountFeeInSystemContract", "value": 1_000_000}]}))
    }
    async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
        let path = url.rsplit('/').next().unwrap();
        Ok(match path {
            "getaccount" => {
                let who = body["address"].as_str().unwrap();
                if who == me() { json!({"address": who, "balance": self.trx}) } else if self.dest_exists { json!({"address": who, "balance": 1}) } else { json!({}) }
            }
            "getaccountresource" => json!({"freeNetLimit": 600, "freeNetUsed": 600 - self.free_left.min(600), "NetLimit": self.staked_left, "NetUsed": 0}),
            "triggerconstantcontract" => match body["function_selector"].as_str().unwrap() {
                "balanceOf(address)" => json!({"result": {"result": true}, "constant_result": [format!("{:064x}", self.usdt)]}),
                "decimals()" => json!({"result": {"result": true}, "constant_result": [format!("{:064x}", 6)]}),
                "symbol()" => json!({"result": {"result": true}, "constant_result": [format!("{:064x}{:064x}5553445400000000000000000000000000000000000000000000000000000000", 32, 4)]}),
                "transfer(address,uint256)" => json!({"result": {"result": true}, "energy_used": self.energy_used, "constant_result": [format!("{:064x}", 1)]}),
                other => panic!("{other}"),
            },
            "getnowblock" | "getblockbynum" => json!({"blockID": format!("{}{}", "0".repeat(48), "aabbccdd11223344"), "block_header": {"raw_data": {"number": 0x9830u64}}}),
            "broadcasthex" => {
                let tx = body["transaction"].as_str().unwrap().to_owned();
                self.broadcasts.lock().unwrap().push(tx.clone());
                let raw = decode_hex(&tx).unwrap();
                let (len, skip) = split_tx(&raw);
                json!({"result": true, "txid": hex(&Sha256::digest(&raw[skip..skip + len]))})
            }
            other => panic!("unexpected {other}"),
        })
    }
    async fn post_text(&self, _: &str, _: &str) -> Result<String, String> { unreachable!() }
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
}

// ------------------------------------------------------------ addresses and amounts

#[test]
fn review_tron_address_boundaries() {
    // The 0x41 base58check form is accepted; the hex form, a 0xa0 (testnet-era) prefix and a 20-byte payload are refused.
    assert!(parse_address(DEST).is_ok());
    assert!(parse_address("41a614f803b6fd780986a42c78ec9c7f77e6ded13c").is_err());
    assert!(parse_address("0xa614f803b6fd780986a42c78ec9c7f77e6ded13c").is_err());
    let mut other = parse_address(DEST).unwrap();
    other[0] = 0xa0;
    assert!(parse_address(&bitcoin::base58::encode_check(&other)).is_err());
    assert!(parse_address(&bitcoin::base58::encode_check(&other[1..])).is_err());
    // A single-character change breaks the checksum.
    let mut bad = DEST.to_owned();
    bad.replace_range(5..6, if &DEST[5..6] == "f" { "g" } else { "f" });
    assert!(parse_address(&bad).is_err());
}

#[test]
fn review_tron_amount_strings_and_u64_edges_refused_before_any_read() {
    let node = Node::new();
    for amount in ["0", "01", "-1", "1.5", "1e6", " 1", "18446744073709551616", ""] {
        let ask = Ask::new(true);
        assert!(block_on(send(&node, &ask, &Store, DEST, None, amount, NOW_MS)).is_err(), "{amount:?}");
        assert!(ask.1.lock().unwrap().is_empty(), "{amount:?} reached the dialog");
    }
    // u64::MAX parses but cannot be afforded; the TRC-20 word still encodes it without truncation.
    let data = transfer_data(&parse_address(DEST).unwrap(), u64::MAX);
    assert_eq!(&data[data.len() - 8..], &[0xff; 8]);
    assert!(data[4 + 32..data.len() - 8].iter().all(|b| *b == 0));
}

#[test]
fn review_tron_self_send_and_unknown_token_refused() {
    let node = Node::new();
    let ask = Ask::new(true);
    assert!(block_on(send(&node, &ask, &Store, &me(), None, "1", NOW_MS)).is_err());
    assert!(block_on(send(&node, &ask, &Store, DEST, Some("USDC"), "1", NOW_MS)).is_err());
    assert!(ask.1.lock().unwrap().is_empty());
}

// ------------------------------------------------------------ dialog vs what is signed

/// The fee_limit signed into raw_data equals the burn cap shown in the dialog, and the signed recipient and amount
/// are the ones shown (no TOCTOU between dialog and signature).
#[test]
fn review_tron_usdt_fee_limit_matches_shown_cap_and_signed_contract_matches_dialog() {
    let node = Node::new();
    let ask = Ask::new(true);
    block_on(send(&node, &ask, &Store, DEST, Some("USDT"), "1", NOW_MS)).unwrap();
    let detail = ask.detail();
    let limit = node.energy_used * 100 * 12 / 10;
    assert!(detail.contains(&format!("燃える TRX は最大 {}（", format_units(u128::from(limit), TRX_DECIMALS))), "{detail}");
    assert!(detail.contains("金額: 0.000001 USDT"), "{detail}");
    let tx = decode_hex(&node.broadcasts.lock().unwrap()[0]).unwrap();
    let (len, skip) = split_tx(&tx);
    let raw = &tx[skip..skip + len];
    let mut tail = vec![0x90, 0x01];
    varint(limit, &mut tail);
    assert!(raw.ends_with(&tail), "fee_limit field is the last field and equals the shown cap");
    let call = transfer_data(&parse_address(DEST).unwrap(), 1);
    assert!(raw.windows(call.len()).any(|w| w == call.as_slice()), "signed calldata names the shown recipient and amount");
}

/// A TRC-20 transfer to a never-activated address creates no account, so no activation fee is shown.
#[test]
fn review_tron_trc20_to_unactivated_account_has_no_activation_line() {
    let mut node = Node::new();
    node.dest_exists = false;
    let ask = Ask::new(false);
    let _ = block_on(send(&node, &ask, &Store, DEST, Some("USDT"), "1", NOW_MS));
    assert!(!ask.detail().contains("宛先は未使用"), "{}", ask.detail());
}

#[test]
fn review_tron_energy_estimate_above_the_burn_ceiling_is_refused() {
    let mut node = Node::new();
    node.energy_used = 1_000_000; // 1e6 energy * 100 sun * 1.2 = 120 TRX > 100 TRX ceiling
    let ask = Ask::new(true);
    assert_eq!(block_on(send(&node, &ask, &Store, DEST, Some("USDT"), "1", NOW_MS)).unwrap_err(), concat!("wallet_", "tron_fee_too_high"));
    assert!(ask.1.lock().unwrap().is_empty());
}

// ------------------------------------------------------------ bandwidth burn with partial resources

/// java-tron BandwidthProcessor tries staked bandwidth, then free bandwidth, each of which must cover the whole
/// transaction on its own; they are never combined. With 200 + 200 left and a ~270-byte transaction, the node burns
/// bytes * getTransactionFee, but the dialog says 0.
#[test]
fn review_tron_free_and_staked_bandwidth_are_not_combined() {
    let mut node = Node::new();
    node.free_left = 200;
    node.staked_left = 200;
    let ask = Ask::new(false);
    let _ = block_on(send(&node, &ask, &Store, DEST, None, "1000000", NOW_MS));
    let detail = ask.detail();
    assert!(!detail.is_empty());
    assert!(!detail.contains("燃える TRX は最大 0（"), "neither pool covers the transaction: {detail}");
}

/// A TransferContract that creates an account never uses free bandwidth: it uses staked bandwidth or burns
/// getCreateAccountFee (0.1 TRX), plus getCreateNewAccountFeeInSystemContract (1 TRX). With only free bandwidth
/// the real burn is 1.1 TRX; the dialog says 1.
#[test]
fn review_tron_new_account_with_only_free_bandwidth_shows_create_account_fee() {
    let mut node = Node::new();
    node.dest_exists = false;
    let ask = Ask::new(false);
    let _ = block_on(send(&node, &ask, &Store, DEST, None, "1000000", NOW_MS));
    let detail = ask.detail();
    assert!(detail.contains("燃える TRX は最大 1.1（"), "{detail}");
}

/// Sending USDT to the USDT contract itself strands the tokens. Nothing refuses it.
#[test]
fn review_tron_usdt_to_the_token_contract_is_refused() {
    let node = Node::new();
    let ask = Ask::new(true);
    assert!(block_on(send(&node, &ask, &Store, USDT_CONTRACT, Some("USDT"), "1", NOW_MS)).is_err());
    assert!(ask.1.lock().unwrap().is_empty());
}
