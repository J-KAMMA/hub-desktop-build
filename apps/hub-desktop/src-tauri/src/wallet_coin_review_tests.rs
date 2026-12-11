//! Adversarial review tests for the DOGE/LTC/BCH device wallet (commit f45584aa6).
//! Child module of the coin wallet so private items are reachable. Failing items are #[ignore]d with the reason.
//! It brings its own network, dialog and seed-store doubles so the auto-approve guard test (which forbids
//! other files from naming the wallet modules) keeps passing.

use super::*;
use bitcoin::bip32::DerivationPath;
use std::sync::Mutex;

const TEST_WORDS_12: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

struct Store;
impl SeedStore for Store {
    fn get(&self) -> Result<Option<zeroize::Zeroizing<String>>, String> { Ok(Some(zeroize::Zeroizing::new(TEST_WORDS_12.to_owned()))) }
    fn set(&self, _: &str) -> Result<(), String> { Err("read_only".into()) }
    fn backed_up(&self) -> Result<bool, String> { Ok(true) }
    fn set_backed_up(&self, _: bool) -> Result<(), String> { Ok(()) }
}

struct Ask(bool, Mutex<Vec<(String, String)>>);
impl Ask {
    fn yes() -> Self { Ask(true, Mutex::new(Vec::new())) }
    fn asked(&self) -> usize { self.1.lock().unwrap().len() }
}
impl Confirm for Ask {
    async fn confirm(&self, summary: &str, detail: &str) -> Result<bool, String> {
        self.1.lock().unwrap().push((summary.to_owned(), detail.to_owned()));
        Ok(self.0)
    }
}

/// GET routes by exact URL; posts are recorded and answered with the txid of the posted hex.
struct Mock { routes: Mutex<Vec<(String, Value)>>, log: Mutex<Vec<String>>, posted: Mutex<Vec<String>> }
impl Mock {
    fn new() -> Self { Mock { routes: Mutex::new(Vec::new()), log: Mutex::new(Vec::new()), posted: Mutex::new(Vec::new()) } }
    fn on(&self, url: &str, value: Value) { self.routes.lock().unwrap().push((url.to_owned(), value)); }
}
impl Net for Mock {
    async fn get_json(&self, url: &str) -> Result<Value, String> {
        self.log.lock().unwrap().push(url.to_owned());
        self.routes.lock().unwrap().iter().find(|(k, _)| k == url).map(|(_, v)| v.clone()).ok_or_else(|| format!("no_route:{url}"))
    }
    async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
        self.log.lock().unwrap().push(url.to_owned());
        let raw = body["tx"].as_str().unwrap_or_default().to_owned();
        self.posted.lock().unwrap().push(raw.clone());
        let tx: Transaction = bitcoin::consensus::encode::deserialize_hex(&raw).map_err(|_| "bad".to_owned())?;
        Ok(json!({"tx": {"hash": tx.compute_txid().to_string()}}))
    }
    async fn post_text(&self, url: &str, body: &str) -> Result<String, String> {
        self.log.lock().unwrap().push(url.to_owned());
        self.posted.lock().unwrap().push(body.to_owned());
        let tx: Transaction = bitcoin::consensus::encode::deserialize_hex(body).map_err(|_| "bad".to_owned())?;
        let txid = tx.compute_txid().to_string();
        Ok(if url.contains("/api/v2/sendtx") { json!({"result": txid}).to_string() } else { txid })
    }
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
}

fn keys(coin: Coin) -> CoinKeys {
    let mnemonic = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, TEST_WORDS_12).unwrap();
    CoinKeys::new(&mnemonic.to_seed(""), coin).unwrap()
}

fn unhex(text: &str) -> Vec<u8> { (0..text.len() / 2).map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap()).collect() }
fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

fn utxo(value: u64) -> Utxo { Utxo { txid: "ab".repeat(32), vout: 0, value, confirmed: true, chain: 0, index: 0 } }

// ------------------------------------------------------------ derivation

#[test]
fn review_derivation_paths_match_full_path_derivation() {
    let mnemonic = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, TEST_WORDS_12).unwrap();
    let seed = mnemonic.to_seed("");
    let secp = Secp256k1::new();
    let master = Xpriv::new_master(Network::Bitcoin, &seed).unwrap();
    for (coin, path) in [(Coin::Doge, "m/44'/3'/0'/0/5"), (Coin::Ltc, "m/84'/2'/0'/1/2"), (Coin::Bch, "m/44'/145'/0'/0/0")] {
        let path = DerivationPath::from_str(path).unwrap();
        let child = master.derive_priv(&secp, &path).unwrap();
        let expect = CompressedPublicKey(bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &child.private_key));
        let (chain, index) = match coin { Coin::Doge => (0, 5), Coin::Ltc => (1, 2), Coin::Bch => (0, 0) };
        assert_eq!(keys(coin).public(chain, index).unwrap(), expect, "{coin:?}");
    }
    // BCH must not reuse BTC's coin type 0 (replay / cross-wallet key reuse).
    let btc0 = master.derive_priv(&secp, &DerivationPath::from_str("m/44'/0'/0'/0/0").unwrap()).unwrap();
    assert_ne!(keys(Coin::Bch).public(0, 0).unwrap().0, bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &btc0.private_key));
}

// ------------------------------------------------------------ addresses

const BTC_P2PKH: &str = "1BpEi6DfDAUFd7GtittLSdBeYJvcoaVggu";
const BTC_P2SH: &str = "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy";
const BTC_BECH32: &str = "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu";
const BTC_TAPROOT: &str = "bc1p5d7rjq7g6rdk2yhzks9smlaqtedr4dekq08ge8ztwac72sfr9rusxg3297";

#[test]
fn review_btc_bech32_and_p2pkh_refused_everywhere() {
    for coin in [Coin::Doge, Coin::Ltc, Coin::Bch] {
        assert!(parse_destination(coin, BTC_BECH32).is_err(), "{coin:?} bech32");
        assert!(parse_destination(coin, BTC_TAPROOT).is_err(), "{coin:?} taproot");
    }
    assert!(parse_destination(Coin::Doge, BTC_P2PKH).is_err());
    assert!(parse_destination(Coin::Ltc, BTC_P2PKH).is_err());
    assert!(parse_destination(Coin::Doge, BTC_P2SH).is_err());
}

#[test]
fn review_ltc_refuses_btc_p2sh_address() {
    assert!(parse_destination(Coin::Ltc, BTC_P2SH).is_err());
}

#[test]
fn review_bch_refuses_btc_legacy_addresses() {
    assert!(parse_destination(Coin::Bch, BTC_P2PKH).is_err());
    assert!(parse_destination(Coin::Bch, BTC_P2SH).is_err());
}

#[test]
fn review_cashaddr_edges() {
    let hash: [u8; 20] = unhex("76a04053bda0a88bda5177b86a15c3b29f559873").try_into().unwrap();
    let good = "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a";
    assert_eq!(parse_destination(Coin::Bch, good).unwrap(), p2pkh(hash));
    assert_eq!(parse_destination(Coin::Bch, &good.to_ascii_uppercase()).unwrap(), p2pkh(hash));
    assert_eq!(parse_destination(Coin::Bch, "QPM2QSZNHKS23Z7629MMS6S4CWEF74VCWVY22GDX6A").unwrap(), p2pkh(hash));
    assert_eq!(parse_destination(Coin::Bch, &format!("  {good}\n")).unwrap(), p2pkh(hash));
    assert_eq!(parse_destination(Coin::Bch, "bitcoincash:ppm2qsznhks23z7629mms6s4cwef74vcwvn0h829pq").unwrap(), p2sh(hash));
    // mixed case in prefix or body, bad checksum, wrong prefix, empty body, colon only, embedded space
    for bad in [
        "Bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a",
        "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6A",
        "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6c",
        "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6",
        "bchtest:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a",
        "bitcoincash:",
        ":qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a",
        "bitcoincash: qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a",
        "bitcoincash:bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a",
        "",
    ] {
        assert!(parse_destination(Coin::Bch, bad).is_err(), "{bad:?}");
    }
    // type 2+ and non-160-bit size codes are refused even with a valid checksum.
    let mut payload = vec![2u8 << 3];
    payload.extend_from_slice(&hash);
    let data = convert_bits(&payload, 8, 5, true).unwrap();
    let mut values: Vec<u8> = CASH_PREFIX.bytes().map(|b| b & 0x1f).collect();
    values.push(0);
    values.extend_from_slice(&data);
    values.extend_from_slice(&[0u8; 8]);
    let checksum = cash_polymod(&values);
    let mut text = String::new();
    for d in &data { text.push(CASH_CHARSET[*d as usize] as char); }
    for i in 0..8 { text.push(CASH_CHARSET[((checksum >> (5 * (7 - i))) & 0x1f) as usize] as char); }
    assert!(cashaddr_decode(&text).is_err(), "type 2");
    // own-address roundtrip at several indexes
    let k = keys(Coin::Bch);
    for i in [0u32, 1, 19] {
        let a = k.address(0, i).unwrap();
        assert_eq!(parse_destination(Coin::Bch, a.strip_prefix("bitcoincash:").unwrap()).unwrap(), k.script(0, i).unwrap());
    }
}

#[test]
fn review_doge_and_ltc_version_bytes() {
    let hash = [7u8; 20];
    let b58 = |v: u8| { let mut p = vec![v]; p.extend_from_slice(&hash); bitcoin::base58::encode_check(&p) };
    assert_eq!(parse_destination(Coin::Doge, &b58(0x1e)).unwrap(), p2pkh(hash));
    assert_eq!(parse_destination(Coin::Doge, &b58(0x16)).unwrap(), p2sh(hash));
    for v in [0x00u8, 0x05, 0x30, 0x32, 0x71, 0xc4, 0x9e] { assert!(parse_destination(Coin::Doge, &b58(v)).is_err(), "doge v{v:#x}"); }
    assert_eq!(parse_destination(Coin::Ltc, &b58(0x30)).unwrap(), p2pkh(hash));
    assert_eq!(parse_destination(Coin::Ltc, &b58(0x32)).unwrap(), p2sh(hash));
    for v in [0x00u8, 0x1e, 0x16, 0x6f, 0x3a, 0xc4] { assert!(parse_destination(Coin::Ltc, &b58(v)).is_err(), "ltc v{v:#x}"); }
    // LTC bech32: upper ok, mixed refused, testnet hrp refused, v1 refused, 32-byte v0 is P2WSH.
    let hrp = bech32::Hrp::parse("ltc").unwrap();
    let a = bech32::segwit::encode_v0(hrp, &hash).unwrap();
    let mixed = format!("LTC1{}", &a[4..]);
    assert!(parse_destination(Coin::Ltc, &mixed).is_err());
    let t = bech32::segwit::encode_v0(bech32::Hrp::parse("tltc").unwrap(), &hash).unwrap();
    assert!(parse_destination(Coin::Ltc, &t).is_err());
    let v1 = bech32::segwit::encode_v1(hrp, &[9u8; 32]).unwrap();
    assert!(parse_destination(Coin::Ltc, &v1).is_err());
    let w = bech32::segwit::encode_v0(hrp, &[9u8; 32]).unwrap();
    assert!(parse_destination(Coin::Ltc, &w).unwrap().is_p2wsh());
}

// ------------------------------------------------------------ BCH sighash against a published vector

/// BIP-143 native P2WPKH example (input 1, 6 BTC). BCH's FORKID digest is the BIP-143 preimage with
/// nHashType 0x41. Anchor on the published sigHash with rust-bitcoin's encoder, then swap the type field.
#[test]
fn review_bch_sighash_matches_bip143_published_preimage_with_forkid() {
    let tx: Transaction = bitcoin::consensus::encode::deserialize_hex("0100000002fff7f7881a8099afa6940d42d1e7f6362bec38171ea3edf433541db4e4ad969f0000000000eeffffffef51e1b804cc89d182d279655c3aa89e815b1b309fe287d9b2b55d57b90ec68a0100000000ffffffff02202cb206000000001976a9148280b37df378db99f66f85c95a783a76ac7a6d5988ac9093510d000000001976a9143bde42dbee7e4dbe6a21b2d50ce2f0167faa815988ac11000000").unwrap();
    let script_code = ScriptBuf::from_bytes(unhex("76a9141d0f172a0ecb48aee1be1f2687d2963ae33f71a188ac"));
    let mut preimage: Vec<u8> = Vec::new();
    SighashCache::new(&tx).segwit_v0_encode_signing_data_to(&mut preimage, 1, &script_code, Amount::from_sat(600_000_000), EcdsaSighashType::All).unwrap();
    assert_eq!(hex(&sha256d::Hash::hash(&preimage).to_byte_array()), "c37af31116d1b27caf68aae9e3ac82f1477929014d5b917657d0eb49478cb670", "published BIP-143 sigHash");
    let n = preimage.len();
    preimage[n - 4..].copy_from_slice(&0x41u32.to_le_bytes());
    assert_eq!(bch_sighash(&tx, 1, &script_code, 600_000_000), sha256d::Hash::hash(&preimage).to_byte_array());
    // and the amount really is committed
    assert_ne!(bch_sighash(&tx, 1, &script_code, 600_000_000), bch_sighash(&tx, 1, &script_code, 600_000_001));
}

// ------------------------------------------------------------ dust, fee units, overflow

#[test]
fn review_doge_fee_units_and_dust_match_dogecoin_core() {
    // Dogecoin Core 1.14.9: RECOMMENDED_MIN_TX_FEE = COIN/100, DEFAULT_MIN_RELAY_TX_FEE = that/10 per kB,
    // soft dust = COIN/100 (each output below it adds COIN/100 to the min fee). No kB rounding in CFeeRate::GetFee.
    let min_relay_per_byte = (100_000_000u64 / 100 / 10) as f64 / 1000.0;
    assert_eq!(DOGE_SHAPE.min_rate, min_relay_per_byte);
    assert!(DOGE_SHAPE.min_payment >= 1_000_000 && DOGE_SHAPE.dust_change >= 1_000_000);
    // a plan at the min rate pays at least the relay minimum for its size
    let plan = plan_with(&DOGE_SHAPE, &[], &[utxo(900_000_000)], &[(p2pkh([1; 20]), 100_000_000)], DOGE_SHAPE.min_rate, None).unwrap();
    assert!(plan.fee >= plan.vsize * 100);
    // Blockbook DOGE/kB string -> sat/B
    assert_eq!("0.01".parse::<f64>().unwrap() * 1e5, 1000.0);
}

/// Litecoin Core (0.21.4 and master) DUST_RELAY_TX_FEE = 30,000 lit/kB:
/// P2WPKH output dust = (31 + 67) * 30 = 2,940; P2PKH = (34 + 148) * 30 = 5,460.
#[test]
fn review_ltc_dust_follows_litecoin_core() {
    let to = ScriptBuf::new_p2wpkh(&WPubkeyHash::from_byte_array([1; 20]));
    assert!(plan_with(&LTC_SHAPE, &[], &[utxo(1_000_000)], &[(to.clone(), 1_000)], 1.0, None).is_err(), "1,000-lit payment is dust");
    // change of ~1,000 lits must be folded into the fee, not emitted
    let fee_with_change = (11 + 68 + 31 + 31) as u64;
    let plan = plan_with(&LTC_SHAPE, &[], &[utxo(100_000 + fee_with_change + 1_000)], &[(to, 100_000)], 1.0, None).unwrap();
    assert!(plan.change.is_none_or(|c| c >= 2_940), "dust change {:?}", plan.change);
}

#[test]
fn review_overflow_and_rate_bounds() {
    for shape in [&DOGE_SHAPE, &LTC_SHAPE, &BCH_SHAPE] {
        let to = p2pkh([1; 20]);
        for rate in [f64::NAN, f64::INFINITY, -1.0, 0.0, shape.min_rate - 0.5, shape.max_rate + 1.0] {
            assert!(plan_with(shape, &[], &[utxo(shape.max_money)], &[(to.clone(), shape.min_payment)], rate, None).is_err(), "rate {rate}");
        }
        assert!(plan_with(shape, &[], &[utxo(shape.max_money)], &[(to.clone(), u64::MAX)], shape.min_rate, None).is_err());
        assert!(plan_with(shape, &[], &[utxo(shape.max_money)], &[(to.clone(), shape.max_money), (to.clone(), shape.max_money)], shape.min_rate, None).is_err());
        // many max-size UTXOs: summing must not wrap
        let pool: Vec<Utxo> = (0..200u32).map(|i| Utxo { vout: i, ..utxo(shape.max_money) }).collect();
        let r = plan_with(shape, &[], &pool, &[(to.clone(), shape.max_money)], shape.min_rate, None);
        if let Ok(plan) = r {
            let total: u128 = plan.inputs.iter().map(|u| u.value as u128).sum();
            assert_eq!(total, shape.max_money as u128 + plan.fee as u128 + plan.change.unwrap_or(0) as u128);
            assert!(plan.fee <= shape.max_fee_sat);
        }
        // max fee cap holds at max rate
        if let Ok(plan) = plan_with(shape, &[], &pool[..5], &[(to.clone(), shape.min_payment)], shape.max_rate, None) { assert!(plan.fee <= shape.max_fee_sat); }
    }
}

// ------------------------------------------------------------ providers

#[test]
fn review_provider_value_above_supply_and_bad_shapes_refused() {
    let net = Mock::new();
    let b = "https://blockbook.doge.zelcore.io";
    net.on(&format!("{b}/api/v2/utxo/A1"), json!([{"txid": "ab".repeat(32), "vout": 0, "value": (DOGE_SHAPE.max_money + 1).to_string(), "confirmations": 3}]));
    net.on(&format!("{b}/api/v2/utxo/A2"), json!([{"txid": "ab".repeat(32), "vout": 0, "value": "-5", "confirmations": 3}]));
    net.on(&format!("{b}/api/v2/utxo/A3"), json!([{"txid": "zz", "vout": 0, "value": "5", "confirmations": 3}]));
    net.on(&format!("{b}/api/v2/utxo/A4"), json!([{"txid": "ab".repeat(32), "vout": 4294967296u64, "value": "5", "confirmations": 3}]));
    net.on(&format!("{b}/api/v2/utxo/A5"), json!({"error": "x"}));
    for a in ["A1", "A2", "A3", "A4", "A5"] {
        assert!(block_on(Provider::Blockbook(b).utxos(&net, a, DOGE_SHAPE.max_money)).is_err(), "{a}");
    }
    // Same UTXO, one provider says unconfirmed: sets differ -> disagree.
    let c = "https://api.blockcypher.com/v1/doge/main";
    net.on(&format!("{b}/api/v2/utxo/B"), json!([{"txid": "ab".repeat(32), "vout": 0, "value": "500000000", "confirmations": 0}]));
    net.on(&format!("{c}/addrs/B?unspentOnly=true&limit=500"), json!({"txrefs": [{"tx_hash": "ab".repeat(32), "tx_output_n": 0, "value": 500_000_000u64, "confirmations": 1}]}));
    let x = block_on(Provider::Blockbook(b).utxos(&net, "B", u64::MAX));
    let y = block_on(Provider::BlockCypher(c).utxos(&net, "B", u64::MAX));
    assert_eq!(agree(x, y).unwrap_err(), "wallet_providers_disagree");
    // Fee estimators answering garbage are refused.
    for (i, v) in [json!({"result": "-1"}), json!({"result": "0"}), json!({"result": "NaN"}), json!({"result": "inf"}), json!({})].into_iter().enumerate() {
        let base: &'static str = Box::leak(format!("https://f{i}.example").into_boxed_str());
        net.on(&format!("{base}/api/v2/estimatefee/6"), v);
        assert!(block_on(Provider::Blockbook(base).fee_rate(&net)).is_err(), "fee case {i}");
    }
}

/// DOGE send where the change would be dust: the dialog's fee must equal the signed fee, change is dropped.
#[test]
fn review_doge_dialog_fee_equals_signed_fee_without_change() {
    let k = keys(Coin::Doge);
    let fake = Mock::new();
    let [Provider::Blockbook(bb), Provider::Dogechain(dg)] = Coin::Doge.providers() else { panic!("provider layout changed") };
    let [Provider::Blockbook(_), Provider::BlockCypher(bc)] = Coin::Doge.writers() else { panic!("writer layout changed") };
    let value = 300_000_000u64;
    let prev = Transaction {
        version: Version::ONE, lock_time: LockTime::ZERO,
        input: vec![TxIn { previous_output: OutPoint { txid: Txid::from_str(&"cd".repeat(32)).unwrap(), vout: 0 }, script_sig: ScriptBuf::new(), sequence: Sequence::MAX, witness: Witness::new() }],
        output: vec![TxOut { value: Amount::from_sat(1_000), script_pubkey: p2pkh([9; 20]) }, TxOut { value: Amount::from_sat(value), script_pubkey: k.script(0, 0).unwrap() }],
    };
    let (prev_id, prev_hex) = (prev.compute_txid().to_string(), bitcoin::consensus::encode::serialize_hex(&prev));
    for chain in [0u32, 1] {
        for i in 0..(GAP + 2) {
            let used = (chain == 0 && i == 0) as u64;
            let a = k.address(chain, i).unwrap();
            fake.on(&format!("{bb}/api/v2/address/{a}?details=basic"), json!({"txs": used, "unconfirmedTxs": 0}));
            fake.on(&format!("{dg}/address/transactions/{a}/1"), json!({"success": 1, "transactions": if used == 1 { vec![json!({"hash": "x"})] } else { vec![] }}));
            fake.on(&format!("{dg}/address/balance/{a}"), json!({"success": 1, "unconfirmed": "0.00000000"}));
        }
    }
    let a0 = k.address(0, 0).unwrap();
    let _ = bc;
    fake.on(&format!("{bb}/api/v2/utxo/{a0}"), json!([{"txid": prev_id, "vout": 1, "value": value.to_string(), "confirmations": 3}]));
    fake.on(&format!("{bb}/api/v2/tx/{prev_id}"), json!({"hex": prev_hex}));
    fake.on(&format!("{dg}/address/unspent/{a0}/1"), json!({"success": 1, "unspent_outputs": [{"tx_hash": prev_id, "tx_output_n": 1, "value": value, "confirmations": 3, "tx_hex": prev_hex}]}));
    let internal = k.address(1, 0).unwrap();
    fake.on(&format!("{bb}/api/v2/utxo/{internal}"), json!([]));
    fake.on(&format!("{dg}/address/unspent/{internal}/1"), json!({"success": 1, "unspent_outputs": []}));
    let net = fake;
    let yes = Ask::yes();
    let store = Store;
    // leaves 300M - 299.5M = 500,000 for fee+change: below soft dust 1,000,000 -> no change output
    let amount = 299_500_000u64;
    block_on(send(&net, &yes, &store, Coin::Doge, &k.address(0, 4).unwrap(), amount, 100.0)).unwrap();
    let posted = net.posted.lock().unwrap();
    let tx: Transaction = bitcoin::consensus::encode::deserialize_hex(&posted[0]).unwrap();
    assert_eq!(tx.output.len(), 1);
    let fee = value - tx.output[0].value.to_sat();
    let detail = &yes.1.lock().unwrap()[0].1;
    assert!(detail.contains(&format!("手数料: {} DOGE", format_units(fee as u128, 8))), "{detail}");
    assert!(detail.contains("ネットワーク: Dogecoin") && detail.contains("金額: 2.995 DOGE"), "{detail}");
}

#[test]
fn review_send_refuses_cross_chain_destination_before_any_network_call() {
    let net = Mock::new();
    let store = Store;
    let yes = Ask::yes();
    for (coin, to) in [(Coin::Doge, BTC_P2PKH), (Coin::Ltc, BTC_BECH32), (Coin::Bch, BTC_BECH32), (Coin::Doge, "ltc1qjmxnz78nmc8nq77wuxh25n2es7rzm5c2rkk4wh")] {
        assert!(block_on(send(&net, &yes, &store, coin, to, 10_000_000, 100.0)).is_err(), "{coin:?} {to}");
    }
    assert_eq!(yes.asked(), 0);
    assert!(net.log.lock().unwrap().is_empty(), "no provider contacted");
}

/// BIP-173: decoders must accept all-uppercase (QR codes use it). The UI regex is case-insensitive, so an
/// uppercase LTC1Q... reaches Rust and is refused: segwit::decode keeps the HRP's case and the code compares to "ltc".
#[test]
fn review_ltc_accepts_uppercase_bech32() {
    let hash = [7u8; 20];
    let a = bech32::segwit::encode_v0(bech32::Hrp::parse("ltc").unwrap(), &hash).unwrap();
    assert_eq!(parse_destination(Coin::Ltc, &a.to_ascii_uppercase()).unwrap(), ScriptBuf::new_p2wpkh(&WPubkeyHash::from_byte_array(hash)));
}
