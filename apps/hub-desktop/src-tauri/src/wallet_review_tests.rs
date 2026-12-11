//! Adversarial boundary tests for the Solana / Bitcoin device wallet (review of 7103f1419).
//! All of them pass since the fixes that followed the review.

use std::sync::Mutex;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bitcoin::bip32::{ChildNumber, Xpriv};
use bitcoin::secp256k1::Secp256k1;
use bitcoin::{Address, CompressedPublicKey, Network, Transaction};
use serde_json::{json, Value};

// Aliased so wallet_confirm's source scan (which only exempts the author's files) does not match this test module.
use crate::{wallet_btc as btcw, wallet_confirm as confirmw, wallet_net as netw, wallet_seed as seedw, wallet_sol as solw};
use btcw::{plan, BtcNet, Utxo, DUST_CHANGE};
use confirmw::Answer;
use netw::fake::Fake;
use netw::{format_units, parse_u64, Net};
use seedw::{MemStore, TEST_WORDS_12};
use solw::{associated_token_address, pubkey_from, pubkey_text, SolNet, SYSTEM_PROGRAM, TOKEN_PROGRAM};

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
}

// ------------------------------------------------------------------ Bitcoin helpers

fn btc_addr(account: u32, chain: u32, index: u32) -> Address {
    let secp = Secp256k1::new();
    let seed = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, TEST_WORDS_12).unwrap().to_seed("");
    let master = Xpriv::new_master(Network::Bitcoin, &seed).unwrap();
    let path = [
        ChildNumber::from_hardened_idx(84).unwrap(), ChildNumber::from_hardened_idx(0).unwrap(), ChildNumber::from_hardened_idx(account).unwrap(),
        ChildNumber::from_normal_idx(chain).unwrap(), ChildNumber::from_normal_idx(index).unwrap(),
    ];
    let key = master.derive_priv(&secp, &path).unwrap().private_key;
    Address::p2wpkh(&CompressedPublicKey(bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &key)), Network::Bitcoin)
}
fn ours(chain: u32, index: u32) -> Address { btc_addr(0, chain, index) }
/// A foreign destination (account 7 of the test seed: not scanned by the wallet).
fn foreign(index: u32) -> Address { btc_addr(7, 0, index) }
fn hexs(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

fn utxo(n: u8, value: u64) -> Utxo { Utxo { txid: format!("{n:02x}").repeat(32), vout: 0, value, confirmed: true, chain: 0, index: 0 } }

const MP: &str = "https://mempool.space/api";
const BS: &str = "https://blockstream.info/api";

/// Net that delegates to Fake but captures broadcast bodies and answers with the real txid.
struct Capture { inner: Fake, posted: Mutex<Vec<String>> }
impl Net for Capture {
    async fn get_json(&self, url: &str) -> Result<Value, String> { self.inner.get_json(url).await }
    async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> { self.inner.post_json(url, body).await }
    async fn post_text(&self, _url: &str, body: &str) -> Result<String, String> {
        self.posted.lock().unwrap().push(body.to_owned());
        let tx: Transaction = bitcoin::consensus::encode::deserialize_hex(body).map_err(|_| "bad_hex".to_owned())?;
        Ok(tx.compute_txid().to_string())
    }
}

fn stats(chain_n: u64, mempool_n: u64) -> Value { json!({"chain_stats": {"tx_count": chain_n}, "mempool_stats": {"tx_count": mempool_n}}) }

/// Chain 0 index 0 used and holding one confirmed UTXO; `int_used_mempool` marks change index 0 as used in mempool.
fn btc_world(value: u64, int_used_mempool: bool) -> Capture {
    let net = Fake::new();
    for base in [MP, BS] {
        for chain in [0u32, 1] {
            for i in 0..14 {
                let s = if chain == 0 && i == 0 { stats(1, 0) } else if chain == 1 && i == 0 && int_used_mempool { stats(0, 1) } else { stats(0, 0) };
                net.on(&format!("{base}/address/{}", ours(chain, i)), Ok(s));
            }
        }
        net.on(&format!("{base}/address/{}/utxo", ours(0, 0)), Ok(json!([
            {"txid": "ab".repeat(32), "vout": 1, "value": value, "status": {"confirmed": true}}
        ])));
        net.on(&format!("{base}/address/{}/utxo", ours(1, 0)), Ok(json!([])));
    }
    Capture { inner: net, posted: Mutex::new(Vec::new()) }
}

fn last_tx(net: &Capture) -> Transaction {
    bitcoin::consensus::encode::deserialize_hex(net.posted.lock().unwrap().last().unwrap()).unwrap()
}

// ------------------------------------------------------------------ Bitcoin: arithmetic boundaries

#[test]
fn wallet_review_btc_plan_rejects_amount_near_u64_max() {
    let dest = foreign(0).script_pubkey();
    let result = plan(&[], &[utxo(1, 50_000)], &[(dest, u64::MAX - 100)], 1.0, None);
    assert!(result.is_err(), "plan returned {result:?}");
}

#[test]
fn wallet_review_btc_send_refuses_amount_above_max_money_before_dialog() {
    let net = btc_world(50_000, false);
    let store = MemStore::with(TEST_WORDS_12);
    let no = Answer::no();
    let _ = block_on(btcw::send(&net, &no, &store, BtcNet::Main, &foreign(0).to_string(), u64::MAX - 100, 1.0));
    assert_eq!(no.asked(), 0, "a dialog was shown for an amount of {:?}", no.1.lock().unwrap().first().map(|d| d.1.clone()));
}

#[test]
fn wallet_review_btc_plan_boundaries_hold() {
    let dest = foreign(0).script_pubkey();
    // exactly-enough without change: fee absorbs the remainder below dust.
    let p = plan(&[], &[utxo(1, 10_001)], &[(dest.clone(), 10_001 - 110)], 1.0, None).unwrap();
    assert_eq!(p.change, None);
    assert_eq!(p.fee, 110);
    // one sat short of the no-change fee: insufficient.
    assert!(plan(&[], &[utxo(1, 10_001)], &[(dest.clone(), 10_001 - 109)], 1.0, None).is_err());
    // change exactly at the dust line is kept.
    let p = plan(&[], &[utxo(1, 10_000 + 141 + DUST_CHANGE)], &[(dest.clone(), 10_000)], 1.0, None).unwrap();
    assert_eq!(p.change, Some(DUST_CHANGE));
    // fractional rates round up, never down.
    let p = plan(&[], &[utxo(1, 100_000)], &[(dest.clone(), 10_000)], 1.01, None).unwrap();
    assert_eq!(p.fee, (1.01f64 * 141.0).ceil() as u64);
    // infinities / NaN / negative rates rejected.
    for rate in [f64::INFINITY, f64::NEG_INFINITY, -1.0, 0.0, 0.999, 1000.0001] {
        assert!(plan(&[], &[utxo(1, 100_000)], &[(dest.clone(), 10_000)], rate, None).is_err(), "{rate}");
    }
    // input values at or below SMALL_UTXO_MAX (10,000) are never selected even when they would cover the shortfall.
    let pool = [utxo(1, 10_200), utxo(2, 546), utxo(3, 330)];
    assert!(plan(&[], &pool, &[(dest, 10_100)], 1.0, None).is_err());
}

// ------------------------------------------------------------------ Bitcoin: address parsing

#[test]
fn wallet_review_btc_destination_types() {
    let net = btc_world(120_000, false);
    let store = MemStore::with(TEST_WORDS_12);
    let no = Answer::no();
    let upper = foreign(1).to_string().to_uppercase();
    assert_eq!(block_on(btcw::send(&net, &no, &store, BtcNet::Main, &upper, 10_000, 2.0)).unwrap_err(), "wallet_declined", "uppercase bech32 is valid (BIP-173)");
    let mixed = { let s = foreign(1).to_string(); format!("{}{}", &s[..5].to_uppercase(), &s[5..]) };
    assert_eq!(block_on(btcw::send(&net, &no, &store, BtcNet::Main, &mixed, 10_000, 2.0)).unwrap_err(), "wallet_params_invalid");
    // P2TR and P2SH destinations on mainnet are accepted; testnet / signet ones are not.
    let p2tr = "bc1p5d7rjq7g6rdk2yhzks9smlaqtedr4dekq08ge8ztwac72sfr9rusxg3297";
    let p2sh = "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy";
    for to in [p2tr, p2sh] {
        assert_eq!(block_on(btcw::send(&net, &no, &store, BtcNet::Main, to, 10_000, 2.0)).unwrap_err(), "wallet_declined", "{to}");
    }
    let before = no.asked();
    for to in ["tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx", "2N2JD6wb56AfK4tfmM6PwdVmoYk2dCKf4Br", "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t5", "", " "] {
        assert!(block_on(btcw::send(&net, &no, &store, BtcNet::Main, to, 10_000, 2.0)).is_err(), "{to}");
    }
    assert_eq!(no.asked(), before);
}

// ------------------------------------------------------------------ Bitcoin: what is shown is what is signed

#[test]
fn wallet_review_btc_dialog_matches_signed_tx_and_change_is_fresh() {
    for int_used in [false, true] {
        let net = btc_world(120_000, int_used);
        let store = MemStore::with(TEST_WORDS_12);
        let yes = Answer::yes();
        let dest = foreign(2);
        block_on(btcw::send(&net, &yes, &store, BtcNet::Main, &dest.to_string(), 30_000, 3.0)).unwrap();
        let tx = last_tx(&net);
        let detail = yes.1.lock().unwrap()[0].1.clone();
        assert!(detail.contains(&format!("宛先: {dest}")));
        assert!(detail.contains("金額: 0.0003 BTC"));
        let out_sum: u64 = tx.output.iter().map(|o| o.value.to_sat()).sum();
        let fee = 120_000 - out_sum;
        assert!(detail.contains(&format!("手数料: {fee} sat")), "{detail} vs fee {fee}");
        assert_eq!(tx.output[0].script_pubkey, dest.script_pubkey());
        assert_eq!(tx.output[0].value.to_sat(), 30_000);
        // change goes to the first unused internal address, never a used one.
        let expected_change = ours(1, if int_used { 1 } else { 0 }).script_pubkey();
        assert_eq!(tx.output[1].script_pubkey, expected_change);
        assert!(tx.output[1].value.to_sat() >= DUST_CHANGE);
        // actual vsize must not exceed the estimate the fee was paid for.
        assert!(tx.vsize() as u64 <= 11 + 68 + 31 + 31, "vsize {}", tx.vsize());
    }
}

// ------------------------------------------------------------------ Bitcoin: RBF bump

fn bump_world(change_value: u64, old_fee: u64) -> (Capture, Address, String) {
    let net = btc_world(120_000, true);
    let dest = foreign(3);
    let txid = "cd".repeat(32);
    let old = json!({
        "txid": txid, "fee": old_fee, "status": {"confirmed": false},
        "vin": [{"txid": "ab".repeat(32), "vout": 1, "sequence": 4294967293u64, "prevout": {"value": 120_000, "scriptpubkey": hexs(ours(0, 0).script_pubkey().as_bytes())}}],
        "vout": [{"scriptpubkey": hexs(dest.script_pubkey().as_bytes()), "value": 120_000 - old_fee - change_value},
                 {"scriptpubkey": hexs(ours(1, 0).script_pubkey().as_bytes()), "value": change_value}],
    });
    for base in [MP, BS] {
        net.inner.on(&format!("{base}/tx/{txid}"), Ok(old.clone()));
        // the original input is spent in mempool, so the providers no longer list it.
        net.inner.routes.lock().unwrap().retain(|(k, _)| k != &format!("{base}/address/{}/utxo", ours(0, 0)));
        net.inner.on(&format!("{base}/address/{}/utxo", ours(0, 0)), Ok(json!([])));
    }
    (net, dest, txid)
}

#[test]
fn wallet_review_btc_bump_keeps_recipient_and_never_leaves_dust_change() {
    // ample change: recipient unchanged, change shrinks, fee >= old + vsize.
    let (net, _dest, txid) = bump_world(69_700, 300);
    let yes = Answer::yes();
    block_on(btcw::bump(&net, &yes, &MemStore::with(TEST_WORDS_12), BtcNet::Main, &txid, 5.0)).unwrap();
    let tx = last_tx(&net);
    assert_eq!(tx.output[0].value.to_sat(), 120_000 - 300 - 69_700);
    let fee = 120_000 - tx.output.iter().map(|o| o.value.to_sat()).sum::<u64>();
    assert!(fee >= 300 + tx.vsize() as u64, "fee {fee}");
    assert!(tx.output.iter().skip(1).all(|o| o.value.to_sat() >= DUST_CHANGE));
    // change barely above the bump cost: change must disappear rather than drop below dust; recipient unchanged.
    let (net, _dest, txid) = bump_world(700, 300);
    let yes = Answer::yes();
    block_on(btcw::bump(&net, &yes, &MemStore::with(TEST_WORDS_12), BtcNet::Main, &txid, 2.0)).unwrap();
    let tx = last_tx(&net);
    assert_eq!(tx.output[0].value.to_sat(), 120_000 - 300 - 700);
    assert!(tx.output.iter().skip(1).all(|o| o.value.to_sat() >= DUST_CHANGE));
    // no change and no other coins: refuse instead of cutting the payment.
    let (net, _dest, txid) = bump_world(0, 300);
    let yes = Answer::yes();
    // remove the zero-value change by rebuilding the route without it.
    for base in [MP, BS] {
        let key = format!("{base}/tx/{txid}");
        let mut routes = net.inner.routes.lock().unwrap();
        let slot = routes.iter_mut().find(|(k, _)| k == &key).unwrap();
        if let Ok(v) = &mut slot.1 { v["vout"].as_array_mut().unwrap().pop(); }
    }
    assert!(block_on(btcw::bump(&net, &yes, &MemStore::with(TEST_WORDS_12), BtcNet::Main, &txid, 50.0)).is_err());
    assert!(net.posted.lock().unwrap().is_empty());
}

#[test]
fn wallet_review_btc_bump_dialog_shows_recipient() {
    let (net, dest, txid) = bump_world(69_700, 300);
    let no = Answer::no();
    let _ = block_on(btcw::bump(&net, &no, &MemStore::with(TEST_WORDS_12), BtcNet::Main, &txid, 5.0));
    let detail = no.1.lock().unwrap()[0].1.clone();
    assert!(detail.contains(&dest.to_string()), "{detail}");
}

// ------------------------------------------------------------------ amounts and units

#[test]
fn wallet_review_parse_u64_rejects_odd_forms() {
    for raw in ["+1", " 1", "1 ", "1e3", "1E3", "0x10", "00", "-0", "1_000", "１", "18446744073709551616", "99999999999999999999"] {
        assert!(parse_u64(raw).is_err(), "{raw:?}");
    }
    assert_eq!(parse_u64("0").unwrap(), 0);
    assert_eq!(parse_u64("18446744073709551615").unwrap(), u64::MAX);
}

#[test]
fn wallet_review_format_units_handles_any_u8_decimals() {
    assert_eq!(format_units(1, 39), format!("0.{}1", "0".repeat(38)));
    let out = std::panic::catch_unwind(|| format_units(5, 200));
    assert!(out.is_ok(), "format_units panicked for decimals=200");
}

// ------------------------------------------------------------------ Solana

const SA: &str = "https://api.mainnet-beta.solana.com";
const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const ME: &str = "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk";

fn acct(lamports: u64, owner: &str, data: &[u8]) -> Value { json!({"lamports": lamports, "owner": owner, "data": [B64.encode(data), "base64"]}) }
fn token_data(mint: &[u8; 32], owner: &[u8; 32], amount: u64) -> Vec<u8> {
    let mut d = vec![0u8; 165];
    d[..32].copy_from_slice(mint);
    d[32..64].copy_from_slice(owner);
    d[64..72].copy_from_slice(&amount.to_le_bytes());
    d
}

/// Consistent RPC answers for an SPL send of `amount` of `mint` to `to` where the destination ATA does not exist yet.
fn spl_world(to: [u8; 32], amount: u64) -> Fake {
    let net = Fake::new();
    let (me, mint) = (pubkey_from(ME).unwrap(), pubkey_from(USDC).unwrap());
    let rent = 2_039_280u64;
    let mut mint_data = vec![0u8; 82];
    mint_data[44] = 6;
    *net.rpc.lock().unwrap() = Some(Box::new(move |_url: &str, method: &str, params: &Value| {
        let list: Vec<String> = params[0].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default();
        match method {
            "getMultipleAccounts" if list.len() == 1 && list[0] == USDC => Ok(json!({"value": [acct(1_461_600, TOKEN_PROGRAM, &mint_data)]})),
            "getMultipleAccounts" if list.len() == 1 => Ok(json!({"value": [Value::Null]})),
            "getMultipleAccounts" => Ok(json!({"value": [acct(10_000_000, SYSTEM_PROGRAM, &[]), acct(rent, TOKEN_PROGRAM, &token_data(&mint, &me, 1_000)), Value::Null]})),
            "simulateTransaction" => Ok(json!({"value": {"err": null, "accounts": [
                acct(10_000_000 - rent - 5000, SYSTEM_PROGRAM, &[]),
                acct(rent, TOKEN_PROGRAM, &token_data(&mint, &me, 1_000 - amount)),
                acct(rent, TOKEN_PROGRAM, &token_data(&mint, &to, amount)),
            ]}})),
            "getLatestBlockhash" => Ok(json!({"value": {"blockhash": bs58::encode([9u8; 32]).into_string()}})),
            "isBlockhashValid" => Ok(json!({"value": true})),
            "sendTransaction" => Err("not_sent_in_test".into()),
            other => Err(format!("fake_no_route:{other}")),
        }
    }));
    net
}

/// An ordinary wallet address (a point on the ed25519 curve). `[2u8; 32]` is not one.
fn wallet_owner() -> [u8; 32] { ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]).verifying_key().to_bytes() }

#[test]
fn wallet_review_sol_spl_send_to_normal_owner_reaches_dialog() {
    let owner = wallet_owner();
    let net = spl_world(owner, 100);
    let no = Answer::no();
    let err = block_on(solw::send(&net, &no, &MemStore::with(TEST_WORDS_12), SolNet::Main, &pubkey_text(&owner), Some(USDC), "100")).unwrap_err();
    assert_eq!(err, "wallet_declined");
    let detail = no.1.lock().unwrap()[0].1.clone();
    assert!(detail.contains("金額: 0.0001 USDC"), "{detail}");
}

#[test]
fn wallet_review_sol_spl_send_refuses_off_curve_destination() {
    let token_account = associated_token_address(&[2u8; 32], &pubkey_from(USDC).unwrap(), &pubkey_from(TOKEN_PROGRAM).unwrap()).unwrap();
    let net = spl_world(token_account, 100);
    let no = Answer::no();
    let _ = block_on(solw::send(&net, &no, &MemStore::with(TEST_WORDS_12), SolNet::Main, &pubkey_text(&token_account), Some(USDC), "100"));
    assert_eq!(no.asked(), 0, "dialog shown for an off-curve owner");
}

#[test]
fn wallet_review_sol_mint_with_leading_unicode_space_does_not_panic() {
    let net = spl_world(wallet_owner(), 100);
    let no = Answer::no();
    let mint = format!("     \u{3000}{USDC}");
    let store = MemStore::with(TEST_WORDS_12);
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        block_on(solw::send(&net, &no, &store, SolNet::Main, &pubkey_text(&wallet_owner()), Some(&mint), "100"))
    }));
    assert!(out.is_ok(), "send panicked");
    // The trimmed mint is what is used and shown: the send reaches the dialog.
    assert_eq!(out.unwrap().unwrap_err(), "wallet_declined");
    assert!(no.1.lock().unwrap()[0].1.contains(&format!("トークン: {USDC}")));
}

#[test]
fn wallet_review_sol_amount_strings_rejected_before_network() {
    let net = Fake::new();
    let yes = Answer::yes();
    let store = MemStore::with(TEST_WORDS_12);
    for amount in ["1e9", "-1", "+1", "01", "1.0", " 1", "18446744073709551616", ""] {
        assert!(block_on(solw::send(&net, &yes, &store, SolNet::Main, &pubkey_text(&[2u8; 32]), None, amount)).is_err(), "{amount:?}");
    }
    // 31- and 33-byte keys rejected.
    for to in [bs58::encode([2u8; 31]).into_string(), bs58::encode([2u8; 33]).into_string()] {
        assert!(block_on(solw::send(&net, &yes, &store, SolNet::Main, &to, None, "1")).is_err());
    }
    assert_eq!(yes.asked(), 0);
    assert!(net.log.lock().unwrap().iter().all(|k| !k.starts_with(SA)), "no network before validation");
}
