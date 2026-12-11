//! 端末ウォレットのビットコイン（BIP-84、P2WPKH）。仕様: docs/hub-desktop-wallet/SOL_BTC.md。
//! 鍵は wallet_seed の24語から端末の中で導き、サーバーへは出さない。残高・UTXO・手数料・履歴は
//! Esplora 形式の公開 API を2つ（mempool.space と blockstream.info）で照合し、割れたら送金しない。
//! 送るのは確認済み（1承認以上）の UTXO だけ。Ordinals 等は扱わないので、自動選択は 10,000 sat 以下の出力を使わず残す
//! （インスクリプション・ルーンの載る出力は 330・546・600・10,000 sat が多い。2026-12-07 所有者決定。外部の索引は使わない）。

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use bitcoin::bip32::{ChildNumber, Xpriv};
use bitcoin::hashes::Hash;
use bitcoin::secp256k1::{All, Message, Secp256k1, SecretKey};
use bitcoin::sighash::{EcdsaSighashType, SighashCache};
use bitcoin::{absolute::LockTime, transaction::Version, Address, Amount, CompressedPublicKey, Network, OutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Txid, Witness};
use serde_json::{json, Value};

use crate::wallet_confirm::{dialog_text, Confirm};
use crate::wallet_net::{agree, format_units, Net};
use crate::wallet_seed::{seed_bytes, SeedStore};

/// アドレスを探すとき、使われた形跡が無いものがこれだけ続いたら打ち切る。
const GAP: u32 = 10;
/// 546 sat 未満のおつりは作らず手数料へ入れる（P2WPKH 出力のダスト基準より広く取る）。
pub const DUST_CHANGE: u64 = 546;
/// 受け手への出力の下限。
pub const MIN_PAYMENT: u64 = 546;
/// 自動選択に使わない少額の上限（この値以下は使わない）。インスクリプション・ルーンの載る出力は 330・546・600・10,000 sat が多い。
pub const SMALL_UTXO_MAX: u64 = 10_000;
/// 全供給量（21,000,000 BTC）。これを超える金額は存在しないので、入力でも出力でも拒む。
pub const MAX_MONEY: u64 = 2_100_000_000_000_000;

/// UTXO の選び方を決める、コインごとの数字（BTC の P2WPKH、ライトコイン、旧形式の P2PKH など）。
/// ドージコイン・ライトコイン・ビットコインキャッシュも同じ `plan_with` を通る（wallet_coin.rs）。
pub struct Shape {
    pub input_vb: u64,
    pub overhead_vb: u64,
    pub change_vb: u64,
    pub dust_change: u64,
    pub min_payment: u64,
    pub min_rate: f64,
    pub max_rate: f64,
    pub max_fee_sat: u64,
    pub max_money: u64,
    /// この値以下の出力は自動選択に使わず残す（インスクリプション等の載りうる少額）。0 なら除外なし。
    pub small_max: u64,
}

pub const BTC_SHAPE: Shape = Shape {
    input_vb: 68, overhead_vb: 11, change_vb: 31, dust_change: DUST_CHANGE, min_payment: MIN_PAYMENT,
    min_rate: 1.0, max_rate: 1000.0, max_fee_sat: 1_000_000, max_money: MAX_MONEY, small_max: SMALL_UTXO_MAX,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BtcNet { Main, Signet }

impl BtcNet {
    fn network(self) -> Network { match self { BtcNet::Main => Network::Bitcoin, BtcNet::Signet => Network::Signet } }
    fn coin(self) -> u32 { match self { BtcNet::Main => 0, BtcNet::Signet => 1 } }
    pub fn mainnet(self) -> bool { self == BtcNet::Main }
    fn bases(self) -> [&'static str; 2] {
        match self {
            BtcNet::Main => ["https://mempool.space/api", "https://blockstream.info/api"],
            BtcNet::Signet => ["https://mempool.space/signet/api", "https://blockstream.info/signet/api"],
        }
    }
    pub fn label(self) -> &'static str { match self { BtcNet::Main => "Bitcoin", BtcNet::Signet => "Bitcoin signet（試験網）" } }
}

/// 試験網は開発者設定がオンのときだけ。
pub fn parse_net(name: Option<&str>, developer: bool) -> Result<BtcNet, String> {
    match name {
        None | Some("main") | Some("mainnet") => Ok(BtcNet::Main),
        Some("signet") | Some("test") if developer => Ok(BtcNet::Signet),
        _ => Err("wallet_network_unsupported".into()),
    }
}

// ------------------------------------------------------------------ 鍵

struct Keys { account: Xpriv, secp: Secp256k1<All>, net: BtcNet }

impl Keys {
    fn new(seed: &[u8], net: BtcNet) -> Result<Keys, String> {
        let secp = Secp256k1::new();
        let mut master = Xpriv::new_master(net.network(), seed).map_err(|_| "wallet_derive_failed".to_owned())?;
        let path = [
            ChildNumber::from_hardened_idx(84), ChildNumber::from_hardened_idx(net.coin()), ChildNumber::from_hardened_idx(0),
        ];
        let path = path.into_iter().collect::<Result<Vec<_>, _>>().map_err(|_| "wallet_derive_failed".to_owned())?;
        let account = master.derive_priv(&secp, &path).map_err(|_| "wallet_derive_failed".to_owned());
        master.private_key.non_secure_erase();
        Ok(Keys { account: account?, secp, net })
    }

    fn secret(&self, chain: u32, index: u32) -> Result<SecretKey, String> {
        let path = [ChildNumber::from_normal_idx(chain), ChildNumber::from_normal_idx(index)];
        let path = path.into_iter().collect::<Result<Vec<_>, _>>().map_err(|_| "wallet_derive_failed".to_owned())?;
        let mut child = self.account.derive_priv(&self.secp, &path).map_err(|_| "wallet_derive_failed".to_owned())?;
        let key = child.private_key;
        child.private_key.non_secure_erase();
        Ok(key)
    }

    fn public(&self, chain: u32, index: u32) -> Result<CompressedPublicKey, String> {
        let mut secret = self.secret(chain, index)?;
        let public = bitcoin::secp256k1::PublicKey::from_secret_key(&self.secp, &secret);
        secret.non_secure_erase();
        Ok(CompressedPublicKey(public))
    }

    fn address(&self, chain: u32, index: u32) -> Result<Address, String> {
        Ok(Address::p2wpkh(&self.public(chain, index)?, self.net.network()))
    }

    fn script(&self, chain: u32, index: u32) -> Result<ScriptBuf, String> {
        Ok(self.address(chain, index)?.script_pubkey())
    }
}

impl Drop for Keys {
    fn drop(&mut self) { self.account.private_key.non_secure_erase(); }
}

fn keys_from(store: &dyn SeedStore, net: BtcNet) -> Result<Keys, String> {
    let seed = seed_bytes(store)?;
    Keys::new(&seed.0, net)
}

/// 取り込みの確かめ用: 本番網の最初の受け取りアドレス（`m/84'/0'/0'/0/0`）。網には出ない。
pub fn first_receive_address(store: &dyn SeedStore) -> Result<String, String> {
    Ok(keys_from(store, BtcNet::Main)?.address(0, 0)?.to_string())
}

// ------------------------------------------------------------------ 読み取り

async fn get_both<N: Net>(net: &N, bases: [&str; 2], path: &str) -> (Result<Value, String>, Result<Value, String>) {
    let first = net.get_json(&format!("{}{path}", bases[0])).await;
    let second = net.get_json(&format!("{}{path}", bases[1])).await;
    (first, second)
}

pub(crate) fn address_used(value: &Value) -> Result<bool, String> {
    let count = |key: &str| value.get(key).and_then(|s| s.get("tx_count")).and_then(Value::as_u64).ok_or_else(|| "rpc_bad_response".to_owned());
    Ok(count("chain_stats")? + count("mempool_stats")? > 0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Utxo { pub txid: String, pub vout: u32, pub value: u64, pub confirmed: bool, pub chain: u32, pub index: u32 }

pub(crate) fn parse_utxos(value: &Value, chain: u32, index: u32) -> Result<Vec<Utxo>, String> {
    let mut out = Vec::new();
    for item in value.as_array().ok_or("rpc_bad_response")? {
        let txid = item.get("txid").and_then(Value::as_str).ok_or("rpc_bad_response")?;
        Txid::from_str(txid).map_err(|_| "rpc_bad_response".to_owned())?;
        out.push(Utxo {
            txid: txid.to_owned(),
            vout: item.get("vout").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or("rpc_bad_response")?,
            value: item.get("value").and_then(Value::as_u64).filter(|v| *v <= MAX_MONEY).ok_or("rpc_bad_response")?,
            confirmed: item.get("status").and_then(|s| s.get("confirmed")).and_then(Value::as_bool).ok_or("rpc_bad_response")?,
            chain, index,
        });
    }
    out.sort_by(|a, b| (&a.txid, a.vout).cmp(&(&b.txid, b.vout)));
    Ok(out)
}

pub struct Scan { pub ext_used: Vec<u32>, pub next_ext: u32, pub int_used: Vec<u32>, pub next_int: u32 }

async fn scan_chain<N: Net>(net: &N, btc: BtcNet, keys: &Keys, chain: u32) -> Result<(Vec<u32>, u32), String> {
    let (mut used, mut gap, mut index) = (Vec::new(), 0u32, 0u32);
    while gap < GAP {
        let address = keys.address(chain, index)?;
        let (a, b) = get_both(net, btc.bases(), &format!("/address/{address}")).await;
        if agree(a.and_then(|v| address_used(&v)), b.and_then(|v| address_used(&v)))? { used.push(index); gap = 0; } else { gap += 1; }
        index += 1;
    }
    let next = used.last().map_or(0, |last| last + 1);
    Ok((used, next))
}

async fn scan<N: Net>(net: &N, btc: BtcNet, keys: &Keys) -> Result<Scan, String> {
    let (ext_used, next_ext) = scan_chain(net, btc, keys, 0).await?;
    let (int_used, next_int) = scan_chain(net, btc, keys, 1).await?;
    Ok(Scan { ext_used, next_ext, int_used, next_int })
}

async fn utxos<N: Net>(net: &N, btc: BtcNet, keys: &Keys, scan: &Scan) -> Result<Vec<Utxo>, String> {
    let mut all = Vec::new();
    for (chain, used) in [(0u32, &scan.ext_used), (1u32, &scan.int_used)] {
        for index in used {
            let address = keys.address(chain, *index)?;
            let (a, b) = get_both(net, btc.bases(), &format!("/address/{address}/utxo")).await;
            all.extend(agree(a.and_then(|v| parse_utxos(&v, chain, *index)), b.and_then(|v| parse_utxos(&v, chain, *index)))?);
        }
    }
    Ok(all)
}

pub async fn account<N: Net>(net: &N, store: &dyn SeedStore, btc: BtcNet) -> Result<Value, String> {
    let keys = keys_from(store, btc)?;
    let scan = scan(net, btc, &keys).await?;
    Ok(json!({
        "receive": keys.address(0, scan.next_ext)?.to_string(),
        "next": keys.address(0, scan.next_ext + 1)?.to_string(),
        "network": if btc.mainnet() { "main" } else { "signet" },
    }))
}

pub async fn balance<N: Net>(net: &N, store: &dyn SeedStore, btc: BtcNet) -> Result<Value, String> {
    let keys = keys_from(store, btc)?;
    let scan = scan(net, btc, &keys).await?;
    let all = utxos(net, btc, &keys, &scan).await?;
    let sum = |confirmed: bool| all.iter().filter(|u| u.confirmed == confirmed).map(|u| u.value).sum::<u64>();
    Ok(json!({ "confirmed": sum(true), "pending": sum(false) }))
}

fn fee_tiers(value: &Value) -> Result<[f64; 3], String> {
    let map = value.as_object().ok_or("rpc_bad_response")?;
    let at = |target: &str| map.get(target).and_then(Value::as_f64).filter(|rate| rate.is_finite() && *rate > 0.0).ok_or_else(|| "rpc_bad_response".to_owned());
    Ok([at("144")?.max(1.0), at("6")?.max(1.0), at("2")?.max(1.0)])
}

/// 手数料の見積もり（sat/vB）。値は提供元ごとに揺れるので、高いほうを取る。どちらかが答えないときは止める。
pub async fn fees<N: Net>(net: &N, btc: BtcNet) -> Result<Value, String> {
    let (a, b) = get_both(net, btc.bases(), "/fee-estimates").await;
    let (a, b) = (a.and_then(|v| fee_tiers(&v))?, b.and_then(|v| fee_tiers(&v))?);
    let pick = |i: usize| a[i].max(b[i]).ceil();
    let (slow, normal, fast) = (pick(0), pick(1).max(pick(0)), pick(2).max(pick(1)).max(pick(0)));
    Ok(json!({ "slow": slow, "normal": normal, "fast": fast }))
}

fn tx_net(value: &Value, ours: &HashSet<String>) -> Result<i64, String> {
    let mut net = 0i64;
    for input in value.get("vin").and_then(Value::as_array).ok_or("rpc_bad_response")? {
        if let Some(prevout) = input.get("prevout").filter(|p| !p.is_null()) {
            let script = prevout.get("scriptpubkey").and_then(Value::as_str).ok_or("rpc_bad_response")?;
            if ours.contains(script) { net -= prevout.get("value").and_then(Value::as_i64).ok_or("rpc_bad_response")?; }
        }
    }
    for output in value.get("vout").and_then(Value::as_array).ok_or("rpc_bad_response")? {
        let script = output.get("scriptpubkey").and_then(Value::as_str).ok_or("rpc_bad_response")?;
        if ours.contains(script) { net += output.get("value").and_then(Value::as_i64).ok_or("rpc_bad_response")?; }
    }
    Ok(net)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HistoryItem { txid: String, net: i64, confirmed: bool, time: u64 }

fn history_items(lists: Vec<Value>, ours: &HashSet<String>) -> Result<Vec<HistoryItem>, String> {
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for list in lists {
        for tx in list.as_array().ok_or("rpc_bad_response")? {
            let txid = tx.get("txid").and_then(Value::as_str).ok_or("rpc_bad_response")?.to_owned();
            if !seen.insert(txid.clone()) { continue; }
            let status = tx.get("status").ok_or("rpc_bad_response")?;
            items.push(HistoryItem {
                net: tx_net(tx, ours)?,
                confirmed: status.get("confirmed").and_then(Value::as_bool).ok_or("rpc_bad_response")?,
                time: status.get("block_time").and_then(Value::as_u64).unwrap_or(0),
                txid,
            });
        }
    }
    items.sort_by(|a, b| a.confirmed.cmp(&b.confirmed).then(b.time.cmp(&a.time)).then(a.txid.cmp(&b.txid)));
    items.truncate(20);
    Ok(items)
}

fn our_scripts(keys: &Keys, scan: &Scan) -> Result<HashMap<String, (u32, u32)>, String> {
    let mut map = HashMap::new();
    for (chain, used, next) in [(0u32, &scan.ext_used, scan.next_ext), (1u32, &scan.int_used, scan.next_int)] {
        for index in used.iter().copied().chain(std::iter::once(next)) {
            map.insert(hex(keys.script(chain, index)?.as_bytes()), (chain, index));
        }
    }
    Ok(map)
}

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

pub async fn history<N: Net>(net: &N, store: &dyn SeedStore, btc: BtcNet) -> Result<Value, String> {
    let keys = keys_from(store, btc)?;
    let scan = scan(net, btc, &keys).await?;
    let scripts = our_scripts(&keys, &scan)?;
    let ours: HashSet<String> = scripts.keys().cloned().collect();
    let (mut first, mut second) = (Vec::new(), Vec::new());
    for (chain, used) in [(0u32, &scan.ext_used), (1u32, &scan.int_used)] {
        for index in used {
            let (a, b) = get_both(net, btc.bases(), &format!("/address/{}/txs", keys.address(chain, *index)?)).await;
            first.push(a?);
            second.push(b?);
        }
    }
    let items = agree(history_items(first, &ours), history_items(second, &ours))?;
    Ok(Value::Array(items.into_iter().map(|i| json!({"txid": i.txid, "netSat": i.net, "confirmed": i.confirmed, "time": i.time})).collect()))
}

// ------------------------------------------------------------------ UTXO の選び方

#[derive(Debug)]
pub struct Plan { pub inputs: Vec<Utxo>, pub payments: Vec<(ScriptBuf, u64)>, pub change: Option<u64>, pub fee: u64, pub vsize: u64 }

fn output_vbytes(script: &bitcoin::Script) -> u64 { 8 + 1 + script.len() as u64 }

fn fee_for(rate: f64, vsize: u64, floor_fee: Option<u64>) -> u64 {
    let by_rate = (rate * vsize as f64).ceil() as u64;
    // 置き換え（BIP-125）は、前の手数料に自分の大きさ×1 sat/vB を足した額以上が要る。
    floor_fee.map_or(by_rate, |floor| by_rate.max(floor.saturating_add(vsize)))
}

/// 使ってよい UTXO。確認済みだけ。small_max 以下の少額は使わない。入力の費用に見合わない少額も使わない。
fn eligible(shape: &Shape, utxo: &Utxo, rate: f64, small_max: u64) -> bool {
    utxo.confirmed && utxo.value > small_max && utxo.value > (rate * shape.input_vb as f64).ceil() as u64
}

/// `fixed` は必ず使う入力（手数料の上乗せでは元の入力）。足りなければ `pool` から大きい順に足す。
/// 546 sat 未満のおつりは作らず、手数料に入れる。
pub fn plan(fixed: &[Utxo], pool: &[Utxo], payments: &[(ScriptBuf, u64)], rate: f64, floor_fee: Option<u64>) -> Result<Plan, String> {
    plan_with(&BTC_SHAPE, fixed, pool, payments, rate, floor_fee)
}

pub fn plan_with(shape: &Shape, fixed: &[Utxo], pool: &[Utxo], payments: &[(ScriptBuf, u64)], rate: f64, floor_fee: Option<u64>) -> Result<Plan, String> {
    match plan_inner(shape, shape.small_max, fixed, pool, payments, rate, floor_fee) {
        // 少額も使えば足りるときは、残高不足ではなく「使える分が足りない」と伝える。少額へは落とさない。
        Err(e) if e == "wallet_btc_insufficient_funds" && shape.small_max > 0 => {
            let widened = plan_inner(shape, 0, fixed, pool, payments, rate, floor_fee);
            Err(if widened.is_ok() { "wallet_btc_insufficient_spendable".into() } else { e })
        }
        other => other,
    }
}

fn plan_inner(shape: &Shape, small_max: u64, fixed: &[Utxo], pool: &[Utxo], payments: &[(ScriptBuf, u64)], rate: f64, floor_fee: Option<u64>) -> Result<Plan, String> {
    if !(rate.is_finite() && (shape.min_rate..=shape.max_rate).contains(&rate)) { return Err("wallet_btc_fee_rate_invalid".into()); }
    if payments.is_empty() || payments.iter().any(|(_, value)| *value < shape.min_payment) { return Err("wallet_btc_amount_too_small".into()); }
    // 全供給量を超える額・合計は存在しない。桁あふれの前に断る。
    let pay_sum = payments.iter().try_fold(0u64, |sum, (_, value)| sum.checked_add(*value).filter(|total| *total <= shape.max_money && *value <= shape.max_money))
        .ok_or_else(|| "wallet_btc_amount_too_large".to_owned())?;
    let pay_vbytes: u64 = payments.iter().map(|(s, _)| output_vbytes(s)).sum();
    let mut candidates: Vec<&Utxo> = pool.iter().filter(|u| eligible(shape, u, rate, small_max) && !fixed.iter().any(|f| f.txid == u.txid && f.vout == u.vout)).collect();
    candidates.sort_by(|a, b| b.value.cmp(&a.value).then((&a.txid, a.vout).cmp(&(&b.txid, b.vout))));
    let mut candidates = candidates.into_iter();
    let mut chosen: Vec<Utxo> = fixed.to_vec();
    loop {
        let total: u64 = chosen.iter().try_fold(0u64, |sum, u| sum.checked_add(u.value)).ok_or_else(|| "wallet_params_invalid".to_owned())?;
        let n = chosen.len() as u64;
        if n > 0 {
            let vsize_change = shape.overhead_vb + shape.input_vb * n + pay_vbytes + shape.change_vb;
            let fee_change = fee_for(rate, vsize_change, floor_fee);
            if total >= pay_sum.saturating_add(fee_change) && total - pay_sum - fee_change >= shape.dust_change {
                let fee = fee_change;
                if fee > shape.max_fee_sat { return Err("wallet_btc_fee_too_high".into()); }
                return Ok(Plan { inputs: chosen, payments: payments.to_vec(), change: Some(total - pay_sum - fee), fee, vsize: vsize_change });
            }
            let vsize_plain = shape.overhead_vb + shape.input_vb * n + pay_vbytes;
            let fee_plain = fee_for(rate, vsize_plain, floor_fee);
            if total >= pay_sum.saturating_add(fee_plain) {
                // おつりが 546 sat 未満になる分は、手数料に入れる。
                let fee = total - pay_sum;
                if fee > shape.max_fee_sat { return Err("wallet_btc_fee_too_high".into()); }
                return Ok(Plan { inputs: chosen, payments: payments.to_vec(), change: None, fee, vsize: vsize_plain });
            }
        }
        match candidates.next() {
            Some(next) => chosen.push(next.clone()),
            None => return Err("wallet_btc_insufficient_funds".into()),
        }
    }
}

// ------------------------------------------------------------------ 組み立てと署名（非公開）

fn assemble(keys: &Keys, plan: &Plan, change_script: &ScriptBuf) -> Result<Transaction, String> {
    let mut tx = Transaction {
        version: Version::TWO,
        lock_time: LockTime::ZERO,
        input: plan.inputs.iter().map(|u| Ok(TxIn {
            previous_output: OutPoint { txid: Txid::from_str(&u.txid).map_err(|_| "wallet_params_invalid".to_owned())?, vout: u.vout },
            script_sig: ScriptBuf::new(),
            // RBF を有効にする。手数料の上乗せ（bump）がこの印に頼る。
            sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
            witness: Witness::new(),
        })).collect::<Result<Vec<_>, String>>()?,
        output: plan.payments.iter().map(|(script, value)| TxOut { value: Amount::from_sat(*value), script_pubkey: script.clone() }).collect(),
    };
    if let Some(change) = plan.change {
        tx.output.push(TxOut { value: Amount::from_sat(change), script_pubkey: change_script.clone() });
    }
    let mut cache = SighashCache::new(&mut tx);
    let mut witnesses = Vec::new();
    for (i, input) in plan.inputs.iter().enumerate() {
        let mut secret = keys.secret(input.chain, input.index)?;
        let public = keys.public(input.chain, input.index)?;
        let script = keys.script(input.chain, input.index)?;
        let digest = cache.p2wpkh_signature_hash(i, &script, Amount::from_sat(input.value), EcdsaSighashType::All)
            .map_err(|_| "wallet_sign_failed".to_owned())?;
        let message = Message::from_digest(digest.to_byte_array());
        let signature = bitcoin::ecdsa::Signature { signature: keys.secp.sign_ecdsa(&message, &secret), sighash_type: EcdsaSighashType::All };
        secret.non_secure_erase();
        witnesses.push(Witness::p2wpkh(&signature, &public.0));
    }
    for (i, witness) in witnesses.into_iter().enumerate() {
        *cache.witness_mut(i).ok_or("wallet_sign_failed")? = witness;
    }
    Ok(tx)
}

async fn broadcast<N: Net>(net: &N, btc: BtcNet, tx: &Transaction) -> Result<String, String> {
    let expected = tx.compute_txid().to_string();
    let raw = bitcoin::consensus::encode::serialize_hex(tx);
    let mut last = "rpc_unreachable".to_owned();
    let mut accepted = false;
    for base in btc.bases() {
        match net.post_text(&format!("{base}/tx"), &raw).await {
            Ok(text) if text.trim() == expected => accepted = true,
            Ok(_) => last = "rpc_bad_response".to_owned(),
            Err(error) => last = error,
        }
    }
    if accepted { Ok(expected) } else { Err(last) }
}

fn parse_destination(to: &str, btc: BtcNet) -> Result<ScriptBuf, String> {
    let address = to.trim().parse::<Address<bitcoin::address::NetworkUnchecked>>().map_err(|_| "wallet_params_invalid".to_owned())?;
    Ok(address.require_network(btc.network()).map_err(|_| "wallet_params_invalid".to_owned())?.script_pubkey())
}

fn rate_text(rate: f64) -> String { if rate.fract() == 0.0 { format!("{rate:.0}") } else { format!("{rate:.1}") } }

/// 送金。計画を立て、ネイティブの確認ダイアログで承認されたときだけ署名して送る。
pub async fn send<N: Net, C: Confirm>(net: &N, confirm: &C, store: &dyn SeedStore, btc: BtcNet, to: &str, amount_sat: u64, fee_rate: f64) -> Result<Value, String> {
    if amount_sat > MAX_MONEY { return Err("wallet_btc_amount_too_large".into()); }
    let keys = keys_from(store, btc)?;
    let destination = parse_destination(to, btc)?;
    let scan = scan(net, btc, &keys).await?;
    let pool = utxos(net, btc, &keys, &scan).await?;
    let plan = plan(&[], &pool, &[(destination, amount_sat)], fee_rate, None)?;
    let change_script = keys.script(1, scan.next_int)?;
    let mut extra = vec![format!("入力 {} 件", plan.inputs.len())];
    if plan.change.is_none() { extra.push("少額のおつりは手数料に入ります".to_owned()); }
    let (summary, detail) = dialog_text(
        "ビットコインを送ります", btc.label(), btc.mainnet(), to.trim(),
        &format!("{} BTC", format_units(amount_sat as u128, 8)),
        &format!("{} sat（{} sat/vB）", plan.fee, rate_text(fee_rate)), &extra,
    );
    if !confirm.confirm(&summary, &detail).await? { return Err("wallet_declined".into()); }
    let tx = assemble(&keys, &plan, &change_script)?;
    let txid = broadcast(net, btc, &tx).await?;
    Ok(json!({ "txid": txid }))
}

#[derive(Debug, PartialEq, Eq)]
struct TxInfo { inputs: Vec<(String, u32, u64, String, bool)>, outputs: Vec<(String, u64)>, fee: u64, confirmed: bool }

fn parse_tx_info(value: &Value) -> Result<TxInfo, String> {
    let mut inputs = Vec::new();
    for input in value.get("vin").and_then(Value::as_array).ok_or("rpc_bad_response")? {
        let prevout = input.get("prevout").filter(|p| !p.is_null()).ok_or("rpc_bad_response")?;
        inputs.push((
            input.get("txid").and_then(Value::as_str).ok_or("rpc_bad_response")?.to_owned(),
            input.get("vout").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or("rpc_bad_response")?,
            prevout.get("value").and_then(Value::as_u64).ok_or("rpc_bad_response")?,
            prevout.get("scriptpubkey").and_then(Value::as_str).ok_or("rpc_bad_response")?.to_owned(),
            input.get("sequence").and_then(Value::as_u64).ok_or("rpc_bad_response")? < 0xffff_fffe,
        ));
    }
    let mut outputs = Vec::new();
    for output in value.get("vout").and_then(Value::as_array).ok_or("rpc_bad_response")? {
        outputs.push((
            output.get("scriptpubkey").and_then(Value::as_str).ok_or("rpc_bad_response")?.to_owned(),
            output.get("value").and_then(Value::as_u64).ok_or("rpc_bad_response")?,
        ));
    }
    Ok(TxInfo {
        inputs, outputs,
        fee: value.get("fee").and_then(Value::as_u64).ok_or("rpc_bad_response")?,
        confirmed: value.get("status").and_then(|s| s.get("confirmed")).and_then(Value::as_bool).ok_or("rpc_bad_response")?,
    })
}

/// 手数料の上乗せ（RBF）。元の取引が未確認で、入力がすべて自分の鍵のものに限る。支払い先は変えず、おつりを減らして手数料を増やす。
pub async fn bump<N: Net, C: Confirm>(net: &N, confirm: &C, store: &dyn SeedStore, btc: BtcNet, txid: &str, fee_rate: f64) -> Result<Value, String> {
    Txid::from_str(txid).map_err(|_| "wallet_params_invalid".to_owned())?;
    let keys = keys_from(store, btc)?;
    let (a, b) = get_both(net, btc.bases(), &format!("/tx/{txid}")).await;
    let info = agree(a.and_then(|v| parse_tx_info(&v)), b.and_then(|v| parse_tx_info(&v)))?;
    if info.confirmed { return Err("wallet_btc_already_confirmed".into()); }
    if info.inputs.is_empty() || info.inputs.iter().any(|input| !input.4) { return Err("wallet_btc_not_replaceable".into()); }
    let scan = scan(net, btc, &keys).await?;
    let scripts = our_scripts(&keys, &scan)?;
    let mut fixed = Vec::new();
    for (input_txid, vout, value, script, _) in &info.inputs {
        let (chain, index) = *scripts.get(script).ok_or("wallet_btc_not_replaceable")?;
        fixed.push(Utxo { txid: input_txid.clone(), vout: *vout, value: *value, confirmed: true, chain, index });
    }
    let mut payments = Vec::new();
    let mut change_script = None;
    for (script, value) in &info.outputs {
        match scripts.get(script) {
            Some((1, _)) => change_script = Some(ScriptBuf::from_hex(script).map_err(|_| "rpc_bad_response".to_owned())?),
            _ => payments.push((ScriptBuf::from_hex(script).map_err(|_| "rpc_bad_response".to_owned())?, *value)),
        }
    }
    if payments.is_empty() { return Err("wallet_btc_not_replaceable".into()); }
    let pool = utxos(net, btc, &keys, &scan).await?;
    let new_plan = plan(&fixed, &pool, &payments, fee_rate, Some(info.fee))?;
    let change_script = match change_script { Some(script) => script, None => keys.script(1, scan.next_int)? };
    // 支払い先は1件ずつ、アドレスと金額を見せる。表示できない出力があれば止める。
    let mut shown = Vec::new();
    for (script, value) in &payments {
        let address = Address::from_script(script, btc.network()).map_err(|_| "wallet_btc_not_replaceable".to_owned())?;
        shown.push((address.to_string(), *value));
    }
    let to_text = shown.iter().map(|(address, _)| address.as_str()).collect::<Vec<_>>().join(", ");
    let total = shown.iter().try_fold(0u64, |sum, (_, value)| sum.checked_add(*value)).ok_or("wallet_params_invalid")?;
    let mut extra = Vec::new();
    if shown.len() > 1 {
        for (i, (address, value)) in shown.iter().enumerate() {
            extra.push(format!("支払い {}: {address} {} BTC", i + 1, format_units(*value as u128, 8)));
        }
    }
    let (summary, detail) = dialog_text(
        "手数料を上乗せします", btc.label(), btc.mainnet(), &to_text,
        &format!("{} BTC", format_units(total as u128, 8)),
        &format!("旧 {} sat → 新 {} sat（{} sat/vB）", info.fee, new_plan.fee, rate_text(fee_rate)), &extra,
    );
    if !confirm.confirm(&summary, &detail).await? { return Err("wallet_declined".into()); }
    let tx = assemble(&keys, &new_plan, &change_script)?;
    let new_txid = broadcast(net, btc, &tx).await?;
    Ok(json!({ "txid": new_txid }))
}

#[cfg(test)]
mod wallet_btc_tests {
    use super::*;
    use crate::wallet_confirm::Answer;
    use crate::wallet_net::fake::Fake;
    use crate::wallet_seed::{MemStore, TEST_WORDS_12};
    use serde_json::json;

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    fn keys(net: BtcNet) -> Keys {
        let mnemonic = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, TEST_WORDS_12).unwrap();
        Keys::new(&mnemonic.to_seed(""), net).unwrap()
    }

    #[test]
    fn wallet_btc_bip84_spec_vectors() {
        // BIP-84 の試験ベクトル（abandon ... about, account 0）。
        let k = keys(BtcNet::Main);
        assert_eq!(k.address(0, 0).unwrap().to_string(), "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu");
        assert_eq!(k.address(0, 1).unwrap().to_string(), "bc1qnjg0jd8228aq7egyzacy8cys3knf9xvrerkf9g");
        assert_eq!(k.address(1, 0).unwrap().to_string(), "bc1q8c6fshw2dlwun7ekn9qwf37cu2rn755upcp6el");
        let t = keys(BtcNet::Signet);
        assert!(t.address(0, 0).unwrap().to_string().starts_with("tb1q"));
        assert_eq!(keys(BtcNet::Signet).address(0, 0).unwrap().to_string(), "tb1q6rz28mcfaxtmd6v789l9rrlrusdprr9pqcpvkl");
    }

    #[test]
    fn wallet_btc_testnet_requires_developer_flag() {
        assert_eq!(parse_net(None, false).unwrap(), BtcNet::Main);
        assert!(parse_net(Some("signet"), false).is_err());
        assert_eq!(parse_net(Some("signet"), true).unwrap(), BtcNet::Signet);
        assert!(parse_net(Some("regtest"), true).is_err());
    }

    fn utxo(n: u8, value: u64, confirmed: bool) -> Utxo {
        Utxo { txid: format!("{n:02x}").repeat(32), vout: 0, value, confirmed, chain: 0, index: 0 }
    }
    fn pay(value: u64) -> Vec<(ScriptBuf, u64)> { vec![(keys(BtcNet::Main).script(0, 5).unwrap(), value)] }

    #[test]
    fn wallet_btc_selection_uses_confirmed_only_and_skips_small() {
        let pool = [utxo(1, 330, true), utxo(2, 546, true), utxo(3, 60_000, false), utxo(4, 50_000, true)];
        let p = plan(&[], &pool, &pay(30_000), 2.0, None).unwrap();
        assert_eq!(p.inputs.len(), 1);
        assert_eq!(p.inputs[0].value, 50_000);
        // 手数料 = 2 sat/vB × (11 + 68 + 31 + 31)
        assert_eq!(p.fee, 2 * (11 + 68 + 31 + 31));
        assert_eq!(p.change, Some(50_000 - 30_000 - p.fee));
        // 330 と 546 だけでは、合計が足りても送れない（使える分が足りない）。
        let only_reserved = [utxo(1, 330, true), utxo(2, 546, true), utxo(5, 330, true)];
        assert_eq!(plan(&[], &only_reserved, &pay(546), 1.0, None).unwrap_err(), "wallet_btc_insufficient_spendable");
        // 未確認だけでも送れない。
        assert_eq!(plan(&[], &[utxo(3, 90_000, false)], &pay(10_000), 1.0, None).unwrap_err(), "wallet_btc_insufficient_funds");
    }

    #[test]
    fn wallet_btc_dust_change_goes_to_fee() {
        // おつりが 546 sat 未満になるときは、おつりを作らず手数料に入れる。
        let pool = [utxo(1, 10_300, true)];
        let p = plan(&[], &pool, &pay(10_000), 1.0, None).unwrap();
        assert_eq!(p.change, None);
        assert_eq!(p.fee, 300);
        assert_eq!(p.inputs.len(), 1);
        // おつりが 546 以上なら作る。
        let p = plan(&[], &[utxo(1, 11_000, true)], &pay(10_000), 1.0, None).unwrap();
        assert!(p.change.unwrap() >= DUST_CHANGE);
        assert_eq!(p.fee + p.change.unwrap() + 10_000, 11_000);
    }

    #[test]
    fn wallet_btc_rejects_bad_rates_and_tiny_payments() {
        let pool = [utxo(1, 100_000, true)];
        assert!(plan(&[], &pool, &pay(10_000), 0.5, None).is_err());
        assert!(plan(&[], &pool, &pay(10_000), 5000.0, None).is_err());
        assert!(plan(&[], &pool, &pay(10_000), f64::NAN, None).is_err());
        assert_eq!(plan(&[], &pool, &pay(545), 1.0, None).unwrap_err(), "wallet_btc_amount_too_small");
    }

    #[test]
    fn wallet_btc_small_utxo_boundary_is_ten_thousand_exclusive() {
        assert_eq!(SMALL_UTXO_MAX, 10_000);
        // ちょうど 10,000 sat は使わない。使える分が無いので「使える分が足りない」。
        assert_eq!(plan(&[], &[utxo(1, 10_000, true)], &pay(546), 1.0, None).unwrap_err(), "wallet_btc_insufficient_spendable");
        // 10,001 sat は使う。
        let p = plan(&[], &[utxo(1, 10_001, true)], &pay(546), 1.0, None).unwrap();
        assert_eq!(p.inputs.len(), 1);
        assert_eq!(p.inputs[0].value, 10_001);
        // 大きい出力が足りるなら、小さい出力は入力に入らない（足りないときも小さいほうへ落ちない）。
        let pool = [utxo(1, 10_000, true), utxo(2, 330, true), utxo(3, 600, true), utxo(4, 546, true), utxo(5, 50_000, true)];
        let p = plan(&[], &pool, &pay(30_000), 1.0, None).unwrap();
        assert_eq!(p.inputs.iter().map(|u| u.value).collect::<Vec<_>>(), vec![50_000]);
        assert_eq!(plan(&[], &pool, &pay(60_000), 1.0, None).unwrap_err(), "wallet_btc_insufficient_spendable");
        // 小さい出力を足しても足りないなら、ふつうの残高不足。
        assert_eq!(plan(&[], &pool, &pay(500_000), 1.0, None).unwrap_err(), "wallet_btc_insufficient_funds");
    }

    #[test]
    fn wallet_btc_all_small_wallet_cannot_send_and_asks_nothing() {
        let (net, store, k) = setup(10_000, true);
        let dest = k.address(0, 7).unwrap().to_string();
        let yes = Answer::yes();
        assert_eq!(block_on(send(&net, &yes, &store, BtcNet::Main, &dest, 546, 1.0)).unwrap_err(), "wallet_btc_insufficient_spendable");
        assert_eq!(yes.asked(), 0);
        assert!(!net.log.lock().unwrap().iter().any(|key| key.ends_with("/tx")));
    }

    #[test]
    fn wallet_btc_send_all_uses_only_spendable_utxos() {
        // 全額（手数料を引いた最大）。おつり無しの手数料は 11 + 68 + 31 = 110 vB。小さい出力は数に入れない。
        let pool = [utxo(1, 100_000, true), utxo(2, 10_000, true), utxo(3, 5_000, true), utxo(4, 330, true)];
        let max = 100_000 - 110;
        let p = plan(&[], &pool, &pay(max), 1.0, None).unwrap();
        assert_eq!(p.inputs.len(), 1);
        assert_eq!(p.inputs[0].value, 100_000);
        assert_eq!(p.change, None);
        assert_eq!(p.fee, 110);
        // 1 sat 多いと、小さい出力の合計なら足りても送れない。
        assert_eq!(plan(&[], &pool, &pay(max + 1), 1.0, None).unwrap_err(), "wallet_btc_insufficient_spendable");
    }

    #[test]
    fn wallet_btc_change_still_respects_dust_rule_with_spendable_inputs() {
        // おつり 546 以上なら作る。545 以下は手数料へ。
        let p = plan(&[], &[utxo(1, 10_001, true)], &pay(9_314), 1.0, None).unwrap();
        assert_eq!(p.change, Some(10_001 - 9_314 - 141));
        assert!(p.change.unwrap() >= DUST_CHANGE);
        let p = plan(&[], &[utxo(1, 10_001, true)], &pay(9_315), 1.0, None).unwrap();
        assert_eq!(p.change, None);
        assert_eq!(p.fee, 10_001 - 9_315);
    }

    #[test]
    fn wallet_btc_uses_no_ordinals_indexer() {
        let (net, store, k) = setup(120_000, true);
        let dest = k.address(0, 7).unwrap().to_string();
        let answer = Answer::no();
        assert_eq!(block_on(send(&net, &answer, &store, BtcNet::Main, &dest, 10_000, 2.0)).unwrap_err(), "wallet_declined");
        assert_eq!(answer.asked(), 1);
        assert!(net.log.lock().unwrap().iter().all(|key| key.starts_with(MP) || key.starts_with(BS)));
    }
    #[test]
    fn wallet_btc_amounts_above_max_money_are_refused() {
        let dest = keys(BtcNet::Main).script(0, 5).unwrap();
        let pool = [utxo(1, 50_000, true)];
        assert_eq!(plan(&[], &pool, &[(dest.clone(), MAX_MONEY + 1)], 1.0, None).unwrap_err(), "wallet_btc_amount_too_large");
        assert_eq!(plan(&[], &pool, &[(dest.clone(), u64::MAX)], 1.0, None).unwrap_err(), "wallet_btc_amount_too_large");
        // 合計が桁あふれする組み合わせ。
        assert!(plan(&[], &pool, &[(dest.clone(), MAX_MONEY), (dest.clone(), MAX_MONEY)], 1.0, None).is_err());
        // 手数料の下限が極端でも桁あふれしない。
        assert!(plan(&[utxo(1, 50_000, true)], &[], &[(dest, 10_000)], 1.0, Some(u64::MAX)).is_err());
        // 供給量を超える UTXO の値は、提供元の不正な応答として扱う。
        assert!(parse_utxos(&json!([{"txid": "ab".repeat(32), "vout": 0, "value": MAX_MONEY + 1, "status": {"confirmed": true}}]), 0, 0).is_err());
    }

    #[test]
    fn wallet_btc_bump_floor_adds_incremental_relay_fee() {
        let fixed = [utxo(1, 50_000, true)];
        let p = plan(&fixed, &[], &pay(30_000), 1.0, Some(500)).unwrap();
        assert!(p.fee >= 500 + p.vsize);
    }

    // --------------------------------------------- 提供元の応答（実通信なし）

    const MP: &str = "https://mempool.space/api";
    const BS: &str = "https://blockstream.info/api";

    fn stats(n: u64) -> Value { json!({"chain_stats": {"tx_count": n}, "mempool_stats": {"tx_count": 0}}) }

    fn setup(utxo_value: u64, confirmed: bool) -> (Fake, MemStore, Keys) {
        let k = keys(BtcNet::Main);
        let net = Fake::new();
        for base in [MP, BS] {
            for chain in [0u32, 1] {
                for i in 0..(GAP + 2) {
                    let used = chain == 0 && i == 0;
                    net.on(&format!("{base}/address/{}", k.address(chain, i).unwrap()), Ok(stats(used as u64)));
                }
            }
            net.on(&format!("{base}/address/{}/utxo", k.address(0, 0).unwrap()), Ok(json!([
                {"txid": "ab".repeat(32), "vout": 1, "value": utxo_value, "status": {"confirmed": confirmed}}
            ])));
        }
        (net, MemStore::with(TEST_WORDS_12), k)
    }

    #[test]
    fn wallet_btc_account_and_balance_from_two_providers() {
        let (net, store, k) = setup(120_000, true);
        let account = block_on(account(&net, &store, BtcNet::Main)).unwrap();
        assert_eq!(account["receive"], k.address(0, 1).unwrap().to_string());
        assert_eq!(account["next"], k.address(0, 2).unwrap().to_string());
        assert_eq!(block_on(balance(&net, &store, BtcNet::Main)).unwrap(), json!({"confirmed": 120_000, "pending": 0}));
    }

    #[test]
    fn wallet_btc_provider_disagreement_refuses_send() {
        let (net, store, k) = setup(120_000, true);
        // blockstream が別の UTXO を返す。
        net.routes.lock().unwrap().retain(|(key, _)| key != &format!("{BS}/address/{}/utxo", k.address(0, 0).unwrap()));
        net.on(&format!("{BS}/address/{}/utxo", k.address(0, 0).unwrap()), Ok(json!([
            {"txid": "ab".repeat(32), "vout": 1, "value": 119_999, "status": {"confirmed": true}}
        ])));
        let answer = Answer::yes();
        let dest = keys(BtcNet::Main).address(0, 7).unwrap().to_string();
        let err = block_on(send(&net, &answer, &store, BtcNet::Main, &dest, 10_000, 2.0)).unwrap_err();
        assert_eq!(err, "wallet_providers_disagree");
        assert_eq!(answer.asked(), 0, "割れたときは確認も出さない");
        assert!(!net.log.lock().unwrap().iter().any(|k| k.ends_with("/tx")), "送っていない");
    }

    #[test]
    fn wallet_btc_used_flag_disagreement_stops_scan() {
        let (net, store, k) = setup(1, true);
        net.routes.lock().unwrap().retain(|(key, _)| key != &format!("{BS}/address/{}", k.address(0, 0).unwrap()));
        net.on(&format!("{BS}/address/{}", k.address(0, 0).unwrap()), Ok(stats(0)));
        assert_eq!(block_on(account(&net, &store, BtcNet::Main)).unwrap_err(), "wallet_providers_disagree");
    }

    #[test]
    fn wallet_btc_send_requires_confirmation_then_broadcasts() {
        let (net, store, k) = setup(120_000, true);
        let dest = k.address(0, 7).unwrap().to_string();
        // 拒否: 何も送らない。
        let no = Answer::no();
        assert_eq!(block_on(send(&net, &no, &store, BtcNet::Main, &dest, 10_000, 2.0)).unwrap_err(), "wallet_declined");
        assert_eq!(no.asked(), 1);
        assert!(!net.log.lock().unwrap().iter().any(|key| key.ends_with("/tx")));
        // 承認: 署名して両方へ送る。txid は自前で計算した値と一致する。
        let yes = Answer::yes();
        let probe = {
            // 署名後の txid を事前に知る: 同じ計画で組み立てて比べる。
            let scan = block_on(scan(&net, BtcNet::Main, &k)).unwrap();
            let pool = block_on(utxos(&net, BtcNet::Main, &k, &scan)).unwrap();
            let p = plan(&[], &pool, &[(parse_destination(&dest, BtcNet::Main).unwrap(), 10_000)], 2.0, None).unwrap();
            let tx = assemble(&k, &p, &k.script(1, scan.next_int).unwrap()).unwrap();
            assert!(tx.input.iter().all(|i| i.sequence == Sequence::ENABLE_RBF_NO_LOCKTIME), "RBF が有効");
            assert_eq!(tx.input[0].witness.len(), 2);
            tx.compute_txid().to_string()
        };
        for base in [MP, BS] { net.on(&format!("{base}/tx"), Ok(json!(probe.clone()))); }
        let out = block_on(send(&net, &yes, &store, BtcNet::Main, &dest, 10_000, 2.0)).unwrap();
        assert_eq!(out["txid"], probe);
        let asked = yes.1.lock().unwrap();
        let (_, detail) = &asked[0];
        let lines: Vec<&str> = detail.lines().collect();
        assert!(lines[0].starts_with("ネットワーク:") && lines[1].starts_with("宛先:") && lines[2].starts_with("金額:") && lines[3].starts_with("手数料:"));
        assert_eq!(lines[4], "本物のお金が動きます");
    }

    #[test]
    fn wallet_btc_unconfirmed_only_balance_cannot_send() {
        let (net, store, k) = setup(120_000, false);
        let dest = k.address(0, 7).unwrap().to_string();
        let yes = Answer::yes();
        assert_eq!(block_on(send(&net, &yes, &store, BtcNet::Main, &dest, 10_000, 2.0)).unwrap_err(), "wallet_btc_insufficient_funds");
        assert_eq!(yes.asked(), 0);
    }

    #[test]
    fn wallet_btc_wrong_network_address_is_refused() {
        let (net, store, _) = setup(120_000, true);
        let testnet_addr = keys(BtcNet::Signet).address(0, 0).unwrap().to_string();
        let yes = Answer::yes();
        assert!(block_on(send(&net, &yes, &store, BtcNet::Main, &testnet_addr, 10_000, 2.0)).is_err());
        assert_eq!(yes.asked(), 0);
    }

    #[test]
    fn wallet_btc_fee_tiers_take_the_higher_provider() {
        let net = Fake::new();
        net.on(&format!("{MP}/fee-estimates"), Ok(json!({"2": 20.0, "6": 10.2, "144": 2.0})));
        net.on(&format!("{BS}/fee-estimates"), Ok(json!({"2": 18.0, "6": 12.0, "144": 1.0})));
        assert_eq!(block_on(fees(&net, BtcNet::Main)).unwrap(), json!({"slow": 2.0, "normal": 12.0, "fast": 20.0}));
        net.routes.lock().unwrap().retain(|(k, _)| k != &format!("{BS}/fee-estimates"));
        assert!(block_on(fees(&net, BtcNet::Main)).is_err(), "片方が答えないときは止める");
    }

    #[test]
    fn wallet_btc_bump_rebuilds_with_higher_fee() {
        let (net, store, k) = setup(120_000, true);
        let own_in = hex(k.script(0, 0).unwrap().as_bytes());
        let change = hex(k.script(1, 0).unwrap().as_bytes());
        let dest = hex(k.script(0, 9).unwrap().as_bytes()); // 支払い先（試験では自分の別アドレスでも外部扱いにならないよう、外部チェーン0の未使用側）
        let old = json!({
            "txid": "cd".repeat(32), "fee": 300, "status": {"confirmed": false},
            "vin": [{"txid": "ab".repeat(32), "vout": 1, "sequence": 4294967293u64, "prevout": {"value": 120_000, "scriptpubkey": own_in}}],
            "vout": [{"scriptpubkey": dest, "value": 50_000}, {"scriptpubkey": change, "value": 69_700}],
        });
        let txid = "cd".repeat(32);
        for base in [MP, BS] { net.on(&format!("{base}/tx/{txid}"), Ok(old.clone())); }
        let yes = Answer::yes();
        // 試験では送信先の応答を、組み立てた txid に合わせられないので、両方の拒否を確かめる。
        let err = block_on(bump(&net, &yes, &store, BtcNet::Main, &txid, 5.0)).unwrap_err();
        assert!(err.starts_with("fake_no_route") || err == "rpc_bad_response" || err == "rpc_unreachable", "{err}");
        let asked = yes.1.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].1.contains("300 sat →"));
        assert!(asked[0].1.contains("本物のお金が動きます"));
    }

    #[test]
    fn wallet_btc_bump_refuses_confirmed_and_foreign_inputs() {
        let (net, store, _) = setup(120_000, true);
        let txid = "ef".repeat(32);
        let confirmed = json!({"fee": 1, "status": {"confirmed": true}, "vin": [], "vout": []});
        for base in [MP, BS] { net.on(&format!("{base}/tx/{txid}"), Ok(confirmed.clone())); }
        let yes = Answer::yes();
        assert_eq!(block_on(bump(&net, &yes, &store, BtcNet::Main, &txid, 5.0)).unwrap_err(), "wallet_btc_already_confirmed");
        let foreign = json!({"fee": 1, "status": {"confirmed": false},
            "vin": [{"txid": "ab".repeat(32), "vout": 0, "sequence": 4294967293u64, "prevout": {"value": 5, "scriptpubkey": "0014aa"}}],
            "vout": [{"scriptpubkey": "0014bb", "value": 4}]});
        net.routes.lock().unwrap().retain(|(k, _)| !k.contains("/tx/"));
        for base in [MP, BS] { net.on(&format!("{base}/tx/{txid}"), Ok(foreign.clone())); }
        assert_eq!(block_on(bump(&net, &yes, &store, BtcNet::Main, &txid, 5.0)).unwrap_err(), "wallet_btc_not_replaceable");
        assert_eq!(yes.asked(), 0);
    }

    #[test]
    fn wallet_btc_history_merges_and_cross_checks() {
        let (net, store, k) = setup(120_000, true);
        let own = hex(k.script(0, 0).unwrap().as_bytes());
        let list = json!([{"txid": "11".repeat(32), "status": {"confirmed": true, "block_time": 1700000000u64},
            "vin": [{"prevout": {"value": 999, "scriptpubkey": "0014ff"}}], "vout": [{"scriptpubkey": own, "value": 120_000}]}]);
        for base in [MP, BS] { net.on(&format!("{base}/address/{}/txs", k.address(0, 0).unwrap()), Ok(list.clone())); }
        let h = block_on(history(&net, &store, BtcNet::Main)).unwrap();
        assert_eq!(h[0]["netSat"], 120_000);
        assert_eq!(h[0]["confirmed"], true);
    }
}
