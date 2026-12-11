//! 端末ウォレットのドージコイン・ライトコイン・ビットコインキャッシュ（docs/hub-desktop-wallet/MAJOR_CHAINS.md 段1）。
//! 鍵は wallet_seed の24語から端末の中で導く。読み取りと送信は公開の窓口を2か所照合し、割れたら送らない。
//! UTXO の選び方は wallet_btc の `plan_with` をそのまま使う。送金は必ずネイティブの確認ダイアログを通り、
//! 自動承認の予算にもエージェント購入にも届かない（wallet_confirm.rs の試験が固定）。
//! 本物のネットワークだけ。試験網は持たない。Ordinals 相当の索引照合はビットコインだけの決まりなので、ここでは行わない。
//!
//! - DOGE: m/44'/3'/0'、P2PKH（D…）、旧形式の署名。
//! - LTC:  m/84'/2'/0'、P2WPKH（ltc1…）、BIP-143 の署名。
//! - BCH:  m/44'/145'/0'、P2PKH（CashAddr）、SIGHASH_FORKID（0x41）の署名。

use std::str::FromStr;

use bitcoin::bech32;
use bitcoin::bip32::{ChildNumber, Xpriv};
use bitcoin::consensus::encode::serialize;
use bitcoin::hashes::{hash160, sha256d, Hash};
use bitcoin::script::PushBytesBuf;
use bitcoin::secp256k1::{All, Message, Secp256k1, SecretKey};
use bitcoin::sighash::{EcdsaSighashType, SighashCache};
use bitcoin::{absolute::LockTime, transaction::Version, Amount, CompressedPublicKey, Network, OutPoint, PubkeyHash, ScriptBuf, ScriptHash, Sequence, Transaction, TxIn, TxOut, Txid, WPubkeyHash, WScriptHash, Witness};
use serde_json::{json, Value};

use crate::wallet_btc::{self, plan_with, Plan, Shape, Utxo};
use crate::wallet_confirm::{dialog_text, Confirm};
use crate::wallet_net::{agree, format_units, parse_u64, Net};
use crate::wallet_seed::{seed_bytes, SeedStore};

const GAP: u32 = 10;
const DECIMALS: u32 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Coin { Doge, Ltc, Bch }

pub fn parse_coin(name: &str) -> Result<Coin, String> {
    match name {
        "doge" => Ok(Coin::Doge),
        "ltc" => Ok(Coin::Ltc),
        "bch" => Ok(Coin::Bch),
        _ => Err("wallet_network_unsupported".into()),
    }
}

/// 通信の窓口の種類。形が違っても、答えは同じ形（RawUtxo など）にそろえて照合する。
#[derive(Clone, Copy, Debug)]
enum Provider { Esplora(&'static str), Blockbook(&'static str), BlockCypher(&'static str), Dogechain(&'static str) }

type RawUtxo = (String, u32, u64, bool);

const DOGE_SHAPE: Shape = Shape {
    input_vb: 148, overhead_vb: 10, change_vb: 34, dust_change: 1_000_000, min_payment: 1_000_000,
    min_rate: 100.0, max_rate: 20_000.0, max_fee_sat: 1_000_000_000, max_money: 100_000_000_000_000_000, small_max: 0,
};
const LTC_SHAPE: Shape = Shape {
    input_vb: 68, overhead_vb: 11, change_vb: 31, dust_change: 2_940, min_payment: 5_460,
    min_rate: 1.0, max_rate: 1000.0, max_fee_sat: 10_000_000, max_money: 8_400_000_000_000_000, small_max: 0,
};
const BCH_SHAPE: Shape = Shape {
    input_vb: 148, overhead_vb: 10, change_vb: 34, dust_change: 546, min_payment: 546,
    min_rate: 1.0, max_rate: 100.0, max_fee_sat: 1_000_000, max_money: 2_100_000_000_000_000, small_max: 0,
};

impl Coin {
    pub fn symbol(self) -> &'static str { match self { Coin::Doge => "DOGE", Coin::Ltc => "LTC", Coin::Bch => "BCH" } }
    pub fn label(self) -> &'static str { match self { Coin::Doge => "Dogecoin", Coin::Ltc => "Litecoin", Coin::Bch => "Bitcoin Cash" } }
    fn purpose(self) -> u32 { match self { Coin::Ltc => 84, _ => 44 } }
    fn coin_type(self) -> u32 { match self { Coin::Doge => 3, Coin::Ltc => 2, Coin::Bch => 145 } }
    fn shape(self) -> &'static Shape { match self { Coin::Doge => &DOGE_SHAPE, Coin::Ltc => &LTC_SHAPE, Coin::Bch => &BCH_SHAPE } }
    fn providers(self) -> [Provider; 2] {
        match self {
            Coin::Doge => [Provider::Blockbook("https://blockbook.doge.zelcore.io"), Provider::Dogechain("https://dogechain.com/api/v1")],
            Coin::Ltc => [Provider::Esplora("https://litecoinspace.org/api"), Provider::Blockbook("https://blockbook.ltc.zelcore.io")],
            Coin::Bch => [Provider::Blockbook("https://blockbook.bch.zelcore.io"), Provider::Blockbook("https://bchblockexplorer.com")],
        }
    }
    /// 手数料の見積もりと送信に使う窓口。ドージは Dogechain に手数料・送信の口が無いので、BlockCypher を使う（1回ずつだけ）。
    fn writers(self) -> [Provider; 2] {
        match self {
            Coin::Doge => [Provider::Blockbook("https://blockbook.doge.zelcore.io"), Provider::BlockCypher("https://api.blockcypher.com/v1/doge/main")],
            other => other.providers(),
        }
    }
    fn fee_unit(self) -> &'static str { if self == Coin::Doge { "sat/B" } else { "sat/vB" } }
    fn version(self) -> Version { if self == Coin::Ltc { Version::TWO } else { Version::ONE } }
    fn sequence(self) -> Sequence { if self == Coin::Ltc { Sequence::ENABLE_RBF_NO_LOCKTIME } else { Sequence::ENABLE_LOCKTIME_NO_RBF } }
}

// ------------------------------------------------------------------ アドレスの書式

const CASH_PREFIX: &str = "bitcoincash";
const CASH_CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

fn cash_polymod(values: &[u8]) -> u64 {
    let mut c: u64 = 1;
    for d in values {
        let top = (c >> 35) as u8;
        c = ((c & 0x07_ffff_ffff) << 5) ^ u64::from(*d);
        for (bit, generator) in [(0x01u8, 0x98_f2bc_8e61u64), (0x02, 0x79_b76d_99e2), (0x04, 0xf3_3e5f_b3c4), (0x08, 0xae_2eab_e2a8), (0x10, 0x1e_4f43_e470)] {
            if top & bit != 0 { c ^= generator; }
        }
    }
    c ^ 1
}

fn convert_bits(data: &[u8], from: u32, to: u32, pad: bool) -> Option<Vec<u8>> {
    let (mut acc, mut bits, mut out) = (0u32, 0u32, Vec::new());
    let max = (1u32 << to) - 1;
    for value in data {
        if u32::from(*value) >> from != 0 { return None; }
        acc = (acc << from) | u32::from(*value);
        bits += from;
        while bits >= to { bits -= to; out.push(((acc >> bits) & max) as u8); }
    }
    if pad {
        if bits > 0 { out.push(((acc << (to - bits)) & max) as u8); }
    } else if bits >= from || ((acc << (to - bits)) & max) != 0 {
        return None;
    }
    Some(out)
}

/// CashAddr（種別 0 = P2PKH、1 = P2SH、20バイトのハッシュ）。接頭辞つきで返す。
fn cashaddr_encode(kind: u8, hash: &[u8; 20]) -> String {
    let mut payload = vec![kind << 3];
    payload.extend_from_slice(hash);
    let data = convert_bits(&payload, 8, 5, true).unwrap_or_default();
    let mut values: Vec<u8> = CASH_PREFIX.bytes().map(|b| b & 0x1f).collect();
    values.push(0);
    values.extend_from_slice(&data);
    values.extend_from_slice(&[0u8; 8]);
    let checksum = cash_polymod(&values);
    let mut text = format!("{CASH_PREFIX}:");
    for d in &data { text.push(CASH_CHARSET[*d as usize] as char); }
    for i in 0..8 { text.push(CASH_CHARSET[((checksum >> (5 * (7 - i))) & 0x1f) as usize] as char); }
    text
}

fn cashaddr_decode(text: &str) -> Result<(u8, [u8; 20]), String> {
    let bad = || "wallet_params_invalid".to_owned();
    if text.chars().any(|c| c.is_ascii_uppercase()) && text.chars().any(|c| c.is_ascii_lowercase()) { return Err(bad()); }
    let lower = text.to_ascii_lowercase();
    let body = match lower.split_once(':') {
        Some((prefix, rest)) if prefix == CASH_PREFIX => rest,
        Some(_) => return Err(bad()),
        None => lower.as_str(),
    };
    if body.len() < 9 { return Err(bad()); }
    let mut data = Vec::new();
    for c in body.bytes() { data.push(CASH_CHARSET.iter().position(|x| *x == c).ok_or_else(bad)? as u8); }
    let mut values: Vec<u8> = CASH_PREFIX.bytes().map(|b| b & 0x1f).collect();
    values.push(0);
    values.extend_from_slice(&data);
    if cash_polymod(&values) != 0 { return Err(bad()); }
    let payload = convert_bits(&data[..data.len() - 8], 5, 8, false).ok_or_else(bad)?;
    if payload.len() != 21 { return Err(bad()); }
    let version = payload[0];
    // 上位1ビットは0、大きさの符号は 0（160ビット）、種別は 0 か 1 だけ。
    if version & 0x80 != 0 || version & 0x07 != 0 || (version >> 3) > 1 { return Err(bad()); }
    let hash: [u8; 20] = payload[1..].try_into().map_err(|_| bad())?;
    Ok((version >> 3, hash))
}

fn base58_payload(text: &str) -> Result<(u8, [u8; 20]), String> {
    let bytes = bitcoin::base58::decode_check(text).map_err(|_| "wallet_params_invalid".to_owned())?;
    if bytes.len() != 21 { return Err("wallet_params_invalid".into()); }
    Ok((bytes[0], bytes[1..].try_into().map_err(|_| "wallet_params_invalid".to_owned())?))
}

fn p2pkh(hash: [u8; 20]) -> ScriptBuf { ScriptBuf::new_p2pkh(&PubkeyHash::from_byte_array(hash)) }
fn p2sh(hash: [u8; 20]) -> ScriptBuf { ScriptBuf::new_p2sh(&ScriptHash::from_byte_array(hash)) }

/// 宛先の文字列を出力のスクリプトにする。そのコインのアドレスだけを受ける。
fn parse_destination(coin: Coin, to: &str) -> Result<ScriptBuf, String> {
    let to = to.trim();
    let bad = || "wallet_params_invalid".to_owned();
    match coin {
        Coin::Doge => match base58_payload(to)? {
            (0x1e, hash) => Ok(p2pkh(hash)),
            (0x16, hash) => Ok(p2sh(hash)),
            _ => Err(bad()),
        },
        Coin::Ltc => {
            if to.to_ascii_lowercase().starts_with("ltc1") {
                let (hrp, version, program) = bech32::segwit::decode(to).map_err(|_| bad())?;
                if !hrp.as_str().eq_ignore_ascii_case("ltc") || version.to_u8() != 0 { return Err(bad()); }
                return match program.len() {
                    20 => Ok(ScriptBuf::new_p2wpkh(&WPubkeyHash::from_byte_array(program.try_into().map_err(|_| bad())?))),
                    32 => Ok(ScriptBuf::new_p2wsh(&WScriptHash::from_byte_array(program.try_into().map_err(|_| bad())?))),
                    _ => Err(bad()),
                };
            }
            match base58_payload(to)? {
                (0x30, hash) => Ok(p2pkh(hash)),
                (0x32, hash) => Ok(p2sh(hash)),
                _ => Err(bad()),
            }
        }
        Coin::Bch => {
            // 旧形式（1・3 で始まる base58）はビットコインのアドレスと同じ形なので受けない。CashAddr だけ。
            match cashaddr_decode(to)? {
                (0, hash) => Ok(p2pkh(hash)),
                (_, hash) => Ok(p2sh(hash)),
            }
        }
    }
}

// ------------------------------------------------------------------ 鍵

struct CoinKeys { account: Xpriv, secp: Secp256k1<All>, coin: Coin }

impl CoinKeys {
    fn new(seed: &[u8], coin: Coin) -> Result<CoinKeys, String> {
        let secp = Secp256k1::new();
        let mut master = Xpriv::new_master(Network::Bitcoin, seed).map_err(|_| "wallet_derive_failed".to_owned())?;
        let path = [coin.purpose(), coin.coin_type(), 0].map(ChildNumber::from_hardened_idx);
        let path = path.into_iter().collect::<Result<Vec<_>, _>>().map_err(|_| "wallet_derive_failed".to_owned())?;
        let account = master.derive_priv(&secp, &path).map_err(|_| "wallet_derive_failed".to_owned());
        master.private_key.non_secure_erase();
        Ok(CoinKeys { account: account?, secp, coin })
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

    fn hash(&self, chain: u32, index: u32) -> Result<[u8; 20], String> {
        Ok(hash160::Hash::hash(&self.public(chain, index)?.to_bytes()).to_byte_array())
    }

    fn script(&self, chain: u32, index: u32) -> Result<ScriptBuf, String> {
        let hash = self.hash(chain, index)?;
        Ok(if self.coin == Coin::Ltc { ScriptBuf::new_p2wpkh(&WPubkeyHash::from_byte_array(hash)) } else { p2pkh(hash) })
    }

    fn address(&self, chain: u32, index: u32) -> Result<String, String> {
        let hash = self.hash(chain, index)?;
        match self.coin {
            Coin::Doge => { let mut payload = vec![0x1e]; payload.extend_from_slice(&hash); Ok(bitcoin::base58::encode_check(&payload)) }
            Coin::Ltc => {
                let hrp = bech32::Hrp::parse("ltc").map_err(|_| "wallet_derive_failed".to_owned())?;
                bech32::segwit::encode_v0(hrp, &hash).map_err(|_| "wallet_derive_failed".to_owned())
            }
            Coin::Bch => Ok(cashaddr_encode(0, &hash)),
        }
    }
}

impl Drop for CoinKeys {
    fn drop(&mut self) { self.account.private_key.non_secure_erase(); }
}

fn keys_from(store: &dyn SeedStore, coin: Coin) -> Result<CoinKeys, String> {
    let seed = seed_bytes(store)?;
    CoinKeys::new(&seed.0, coin)
}

// ------------------------------------------------------------------ 窓口

impl Provider {
    async fn used<N: Net>(self, net: &N, address: &str) -> Result<bool, String> {
        let bad = || "rpc_bad_response".to_owned();
        match self {
            Provider::Esplora(base) => wallet_btc::address_used(&net.get_json(&format!("{base}/address/{address}")).await?),
            Provider::Blockbook(base) => {
                let value = net.get_json(&format!("{base}/api/v2/address/{address}?details=basic")).await?;
                let count = |key: &str| value.get(key).and_then(Value::as_u64).ok_or_else(bad);
                Ok(count("txs")? + count("unconfirmedTxs")? > 0)
            }
            Provider::BlockCypher(base) => {
                let value = net.get_json(&format!("{base}/addrs/{address}/balance")).await?;
                let count = |key: &str| value.get(key).and_then(Value::as_u64).ok_or_else(bad);
                Ok(count("n_tx")? + count("unconfirmed_n_tx")? > 0)
            }
            Provider::Dogechain(base) => {
                let value = net.get_json(&format!("{base}/address/transactions/{address}/1")).await?;
                if value.get("success").and_then(Value::as_u64) != Some(1) { return Err(bad()); }
                if !value.get("transactions").and_then(Value::as_array).ok_or_else(bad)?.is_empty() { return Ok(true); }
                // 承認待ちだけの入金は履歴に出ない。残高の「未確認」を見る。
                let value = net.get_json(&format!("{base}/address/balance/{address}")).await?;
                if value.get("success").and_then(Value::as_u64) != Some(1) { return Err(bad()); }
                let pending = value.get("unconfirmed").and_then(Value::as_str).and_then(|t| t.parse::<f64>().ok()).ok_or_else(bad)?;
                Ok(pending != 0.0)
            }
        }
    }

    /// Dogechain の未使用出力（1ページ10件）。100件を超えるときは言い切れないので止める。
    async fn dogechain_pages<N: Net>(net: &N, base: &str, address: &str) -> Result<Vec<Value>, String> {
        let bad = || "rpc_bad_response".to_owned();
        let mut all = Vec::new();
        for page in 1..=10u32 {
            let value = net.get_json(&format!("{base}/address/unspent/{address}/{page}")).await?;
            if value.get("success").and_then(Value::as_u64) != Some(1) { return Err(bad()); }
            let list = value.get("unspent_outputs").and_then(Value::as_array).ok_or_else(bad)?;
            all.extend(list.iter().cloned());
            if list.len() < 10 { return Ok(all); }
        }
        Err(bad())
    }

    /// 使う出力の元の取引（16進）。署名が金額を含まないコイン（ドージ）で、窓口の言う金額を取引そのものと突き合わせる。
    async fn prev_hex<N: Net>(self, net: &N, address: &str, txid: &str) -> Result<String, String> {
        let bad = || "rpc_bad_response".to_owned();
        match self {
            Provider::Blockbook(base) => {
                let value = net.get_json(&format!("{base}/api/v2/tx/{txid}")).await?;
                Ok(value.get("hex").and_then(Value::as_str).ok_or_else(bad)?.to_owned())
            }
            Provider::Dogechain(base) => {
                let list = Provider::dogechain_pages(net, base, address).await?;
                let item = list.iter().find(|item| item.get("tx_hash").and_then(Value::as_str) == Some(txid)).ok_or_else(bad)?;
                Ok(item.get("tx_hex").and_then(Value::as_str).ok_or_else(bad)?.to_owned())
            }
            Provider::BlockCypher(base) => {
                let value = net.get_json(&format!("{base}/txs/{txid}?includeHex=true")).await?;
                Ok(value.get("hex").and_then(Value::as_str).ok_or_else(bad)?.to_owned())
            }
            Provider::Esplora(_) => Err("wallet_network_unsupported".into()),
        }
    }

    async fn utxos<N: Net>(self, net: &N, address: &str, max_money: u64) -> Result<Vec<RawUtxo>, String> {
        let bad = || "rpc_bad_response".to_owned();
        let mut out: Vec<RawUtxo> = Vec::new();
        match self {
            Provider::Esplora(base) => {
                let value = net.get_json(&format!("{base}/address/{address}/utxo")).await?;
                for u in wallet_btc::parse_utxos(&value, 0, 0)? { out.push((u.txid, u.vout, u.value, u.confirmed)); }
            }
            Provider::Blockbook(base) => {
                let value = net.get_json(&format!("{base}/api/v2/utxo/{address}")).await?;
                for item in value.as_array().ok_or_else(bad)? {
                    let txid = item.get("txid").and_then(Value::as_str).ok_or_else(bad)?;
                    Txid::from_str(txid).map_err(|_| bad())?;
                    out.push((
                        txid.to_owned(),
                        item.get("vout").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or_else(bad)?,
                        parse_u64(item.get("value").and_then(Value::as_str).ok_or_else(bad)?)?,
                        item.get("confirmations").and_then(Value::as_u64).unwrap_or(0) >= 1,
                    ));
                }
            }
            Provider::Dogechain(base) => {
                for item in Provider::dogechain_pages(net, base, address).await? {
                    let txid = item.get("tx_hash").and_then(Value::as_str).ok_or_else(bad)?;
                    Txid::from_str(txid).map_err(|_| bad())?;
                    out.push((
                        txid.to_owned(),
                        item.get("tx_output_n").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or_else(bad)?,
                        item.get("value").and_then(Value::as_u64).ok_or_else(bad)?,
                        item.get("confirmations").and_then(Value::as_u64).unwrap_or(0) >= 1,
                    ));
                }
            }
            Provider::BlockCypher(base) => {
                let value = net.get_json(&format!("{base}/addrs/{address}?unspentOnly=true&limit=500")).await?;
                // 一部しか返っていないときは、残高を言い切れない。
                if value.get("hasMore").and_then(Value::as_bool).unwrap_or(false) { return Err(bad()); }
                for (key, default_confirmed) in [("txrefs", true), ("unconfirmed_txrefs", false)] {
                    let Some(list) = value.get(key) else { continue };
                    for item in list.as_array().ok_or_else(bad)? {
                        let txid = item.get("tx_hash").and_then(Value::as_str).ok_or_else(bad)?;
                        Txid::from_str(txid).map_err(|_| bad())?;
                        let confirmations = item.get("confirmations").and_then(Value::as_u64).unwrap_or(0);
                        out.push((
                            txid.to_owned(),
                            item.get("tx_output_n").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or_else(bad)?,
                            item.get("value").and_then(Value::as_u64).ok_or_else(bad)?,
                            default_confirmed && confirmations >= 1,
                        ));
                    }
                }
            }
        }
        if out.iter().any(|u| u.2 > max_money) { return Err(bad()); }
        out.sort();
        Ok(out)
    }

    /// 手数料（sat/vB）。
    async fn fee_rate<N: Net>(self, net: &N) -> Result<f64, String> {
        let bad = || "rpc_bad_response".to_owned();
        let rate = match self {
            Provider::Esplora(base) => net.get_json(&format!("{base}/v1/fees/recommended")).await?.get("halfHourFee").and_then(Value::as_f64).ok_or_else(bad)?,
            Provider::Blockbook(base) => {
                let value = net.get_json(&format!("{base}/api/v2/estimatefee/6")).await?;
                // コイン/kB の文字列。sat/vB へ（×1e8 ÷ 1000）。
                value.get("result").and_then(Value::as_str).and_then(|t| t.parse::<f64>().ok()).ok_or_else(bad)? * 1e5
            }
            Provider::BlockCypher(base) => net.get_json(base).await?.get("medium_fee_per_kb").and_then(Value::as_f64).ok_or_else(bad)? / 1000.0,
            Provider::Dogechain(_) => return Err("wallet_network_unsupported".into()),
        };
        if rate.is_finite() && rate > 0.0 { Ok(rate) } else { Err(bad()) }
    }

    async fn broadcast<N: Net>(self, net: &N, raw_hex: &str) -> Result<String, String> {
        let bad = || "rpc_bad_response".to_owned();
        match self {
            Provider::Esplora(base) => Ok(net.post_text(&format!("{base}/tx"), raw_hex).await?.trim().to_owned()),
            Provider::Blockbook(base) => {
                let text = net.post_text(&format!("{base}/api/v2/sendtx/"), raw_hex).await?;
                let value: Value = serde_json::from_str(&text).map_err(|_| bad())?;
                Ok(value.get("result").and_then(Value::as_str).ok_or_else(bad)?.to_owned())
            }
            Provider::BlockCypher(base) => {
                let value = net.post_json(&format!("{base}/txs/push"), &json!({"tx": raw_hex})).await?;
                Ok(value.get("tx").and_then(|t| t.get("hash")).and_then(Value::as_str).ok_or_else(bad)?.to_owned())
            }
            Provider::Dogechain(_) => Err("wallet_network_unsupported".into()),
        }
    }
}

// ------------------------------------------------------------------ 読み取り

async fn scan_chain<N: Net>(net: &N, keys: &CoinKeys, chain: u32) -> Result<(Vec<u32>, u32), String> {
    let [first, second] = keys.coin.providers();
    let (mut used, mut gap, mut index) = (Vec::new(), 0u32, 0u32);
    while gap < GAP {
        let address = keys.address(chain, index)?;
        let (a, b) = (first.used(net, &address).await, second.used(net, &address).await);
        if agree(a, b)? { used.push(index); gap = 0; } else { gap += 1; }
        index += 1;
    }
    let next = used.last().map_or(0, |last| last + 1);
    Ok((used, next))
}

struct Scan { ext_used: Vec<u32>, next_ext: u32, int_used: Vec<u32>, next_int: u32 }

async fn scan<N: Net>(net: &N, keys: &CoinKeys) -> Result<Scan, String> {
    let (ext_used, next_ext) = scan_chain(net, keys, 0).await?;
    let (int_used, next_int) = scan_chain(net, keys, 1).await?;
    Ok(Scan { ext_used, next_ext, int_used, next_int })
}

async fn utxos<N: Net>(net: &N, keys: &CoinKeys, scan: &Scan) -> Result<Vec<Utxo>, String> {
    let [first, second] = keys.coin.providers();
    let max_money = keys.coin.shape().max_money;
    let mut all = Vec::new();
    for (chain, used) in [(0u32, &scan.ext_used), (1u32, &scan.int_used)] {
        for index in used {
            let address = keys.address(chain, *index)?;
            let (a, b) = (first.utxos(net, &address, max_money).await?, second.utxos(net, &address, max_money).await?);
            for (txid, vout, value, confirmed) in merge_utxos(a, b)? { all.push(Utxo { txid, vout, value, confirmed, chain, index: *index }); }
        }
    }
    Ok(all)
}

/// 2つの窓口の出力を突き合わせる。両方が挙げた出力だけ使う。片方にしか無い出力は、承認待ちで使われ済みかもしれないので
/// 外す（使わないだけで、全体は止めない）。同じ出力で金額が違うときは信用できないので止める。確認済みは両方が言うときだけ。
fn merge_utxos(a: Vec<RawUtxo>, b: Vec<RawUtxo>) -> Result<Vec<RawUtxo>, String> {
    let mut out = Vec::new();
    for (txid, vout, value, confirmed) in a {
        if let Some(other) = b.iter().find(|u| u.0 == txid && u.1 == vout) {
            if other.2 != value { return Err("wallet_providers_disagree".into()); }
            out.push((txid, vout, value, confirmed && other.3));
        }
    }
    out.sort();
    Ok(out)
}

pub async fn account<N: Net>(net: &N, store: &dyn SeedStore, coin: Coin) -> Result<Value, String> {
    let keys = keys_from(store, coin)?;
    let scan = scan(net, &keys).await?;
    Ok(json!({ "receive": keys.address(0, scan.next_ext)?, "next": keys.address(0, scan.next_ext + 1)? }))
}

pub async fn balance<N: Net>(net: &N, store: &dyn SeedStore, coin: Coin) -> Result<Value, String> {
    let keys = keys_from(store, coin)?;
    let scan = scan(net, &keys).await?;
    let all = utxos(net, &keys, &scan).await?;
    let sum = |confirmed: bool| all.iter().filter(|u| u.confirmed == confirmed).map(|u| u.value).sum::<u64>();
    Ok(json!({ "confirmed": sum(true), "pending": sum(false) }))
}

/// 手数料の見積もり（sat/vB）。窓口どうしは揺れるので高いほうを取り、そのコインの下限・上限に収める。
/// 遅い・速いは、普通の半分と2倍（窓口が段階を返さないため）。どちらかが答えないときは止める。
pub async fn fees<N: Net>(net: &N, coin: Coin) -> Result<Value, String> {
    let [first, second] = coin.writers();
    let (a, b) = (first.fee_rate(net).await?, second.fee_rate(net).await?);
    let shape = coin.shape();
    let normal = a.max(b).ceil().clamp(shape.min_rate, shape.max_rate);
    let slow = (normal * 0.5).ceil().clamp(shape.min_rate, shape.max_rate);
    let fast = (normal * 2.0).ceil().clamp(shape.min_rate, shape.max_rate);
    Ok(json!({ "slow": slow, "normal": normal, "fast": fast }))
}

// ------------------------------------------------------------------ 組み立てと署名

/// SIGHASH_FORKID（0x41）の署名ハッシュ。BIP-143 と同じ並びで、種別の4バイトが 0x41。
fn bch_sighash(tx: &Transaction, index: usize, script_code: &ScriptBuf, value: u64) -> [u8; 32] {
    let (mut prevouts, mut sequences, mut outputs) = (Vec::new(), Vec::new(), Vec::new());
    for input in &tx.input {
        prevouts.extend(serialize(&input.previous_output));
        sequences.extend(input.sequence.0.to_le_bytes());
    }
    for output in &tx.output { outputs.extend(serialize(output)); }
    let mut preimage = Vec::new();
    preimage.extend(tx.version.0.to_le_bytes());
    preimage.extend(sha256d::Hash::hash(&prevouts).to_byte_array());
    preimage.extend(sha256d::Hash::hash(&sequences).to_byte_array());
    preimage.extend(serialize(&tx.input[index].previous_output));
    preimage.extend(serialize(script_code));
    preimage.extend(value.to_le_bytes());
    preimage.extend(tx.input[index].sequence.0.to_le_bytes());
    preimage.extend(sha256d::Hash::hash(&outputs).to_byte_array());
    preimage.extend(tx.lock_time.to_consensus_u32().to_le_bytes());
    preimage.extend(0x41u32.to_le_bytes());
    sha256d::Hash::hash(&preimage).to_byte_array()
}

fn p2pkh_script_sig(signature: Vec<u8>, public: &CompressedPublicKey) -> Result<ScriptBuf, String> {
    let sig = PushBytesBuf::try_from(signature).map_err(|_| "wallet_sign_failed".to_owned())?;
    let key = PushBytesBuf::try_from(public.to_bytes().to_vec()).map_err(|_| "wallet_sign_failed".to_owned())?;
    Ok(bitcoin::script::Builder::new().push_slice(sig).push_slice(key).into_script())
}

fn assemble(keys: &CoinKeys, plan: &Plan, change_script: &ScriptBuf) -> Result<Transaction, String> {
    let coin = keys.coin;
    let mut tx = Transaction {
        version: coin.version(),
        lock_time: LockTime::ZERO,
        input: plan.inputs.iter().map(|u| Ok(TxIn {
            previous_output: OutPoint { txid: Txid::from_str(&u.txid).map_err(|_| "wallet_params_invalid".to_owned())?, vout: u.vout },
            script_sig: ScriptBuf::new(),
            sequence: coin.sequence(),
            witness: Witness::new(),
        })).collect::<Result<Vec<_>, String>>()?,
        output: plan.payments.iter().map(|(script, value)| TxOut { value: Amount::from_sat(*value), script_pubkey: script.clone() }).collect(),
    };
    if let Some(change) = plan.change {
        tx.output.push(TxOut { value: Amount::from_sat(change), script_pubkey: change_script.clone() });
    }
    // 署名はすべて、まだ何も署名していない取引に対して作る（署名は互いの入力に含まれない）。
    let mut scripts_sig: Vec<Option<ScriptBuf>> = Vec::new();
    let mut witnesses: Vec<Option<Witness>> = Vec::new();
    {
        let mut cache = SighashCache::new(&tx);
        for (i, input) in plan.inputs.iter().enumerate() {
            let mut secret = keys.secret(input.chain, input.index)?;
            let public = keys.public(input.chain, input.index)?;
            let script = keys.script(input.chain, input.index)?;
            let all = EcdsaSighashType::All;
            match coin {
                Coin::Ltc => {
                    let digest = cache.p2wpkh_signature_hash(i, &script, Amount::from_sat(input.value), all).map_err(|_| "wallet_sign_failed".to_owned())?;
                    let signature = bitcoin::ecdsa::Signature { signature: keys.secp.sign_ecdsa(&Message::from_digest(digest.to_byte_array()), &secret), sighash_type: all };
                    witnesses.push(Some(Witness::p2wpkh(&signature, &public.0)));
                    scripts_sig.push(None);
                }
                Coin::Doge => {
                    let digest = cache.legacy_signature_hash(i, &script, all.to_u32()).map_err(|_| "wallet_sign_failed".to_owned())?;
                    let signature = bitcoin::ecdsa::Signature { signature: keys.secp.sign_ecdsa(&Message::from_digest(digest.to_byte_array()), &secret), sighash_type: all };
                    scripts_sig.push(Some(p2pkh_script_sig(signature.serialize().to_vec(), &public)?));
                    witnesses.push(None);
                }
                Coin::Bch => {
                    let digest = bch_sighash(&tx, i, &script, input.value);
                    let mut bytes = keys.secp.sign_ecdsa(&Message::from_digest(digest), &secret).serialize_der().to_vec();
                    bytes.push(0x41);
                    scripts_sig.push(Some(p2pkh_script_sig(bytes, &public)?));
                    witnesses.push(None);
                }
            }
            secret.non_secure_erase();
        }
    }
    for (i, input) in tx.input.iter_mut().enumerate() {
        if let Some(script_sig) = scripts_sig[i].take() { input.script_sig = script_sig; }
        if let Some(witness) = witnesses[i].take() { input.witness = witness; }
    }
    Ok(tx)
}

async fn broadcast<N: Net>(net: &N, coin: Coin, tx: &Transaction) -> Result<String, String> {
    let expected = tx.compute_txid().to_string();
    let raw = bitcoin::consensus::encode::serialize_hex(tx);
    let mut last = "rpc_unreachable".to_owned();
    let mut accepted = false;
    for provider in coin.writers() {
        match provider.broadcast(net, &raw).await {
            Ok(text) if text.eq_ignore_ascii_case(&expected) => accepted = true,
            Ok(_) => last = "rpc_bad_response".to_owned(),
            Err(error) => last = error,
        }
    }
    if accepted { Ok(expected) } else { Err(last) }
}

/// ドージの署名は入力の金額を含まない。窓口が金額を偽ると、画面より多い手数料を払わされる。
/// 使う各入力の元の取引を2つの窓口から取り、取引ID・金額・送り先が合うことを確かめる。
async fn verify_prevouts<N: Net>(net: &N, keys: &CoinKeys, plan: &Plan) -> Result<(), String> {
    if keys.coin != Coin::Doge { return Ok(()); }
    let mismatch = || "wallet_prevout_mismatch".to_owned();
    let [first, second] = keys.coin.providers();
    for input in &plan.inputs {
        let address = keys.address(input.chain, input.index)?;
        let script = keys.script(input.chain, input.index)?;
        let (a, b) = (first.prev_hex(net, &address, &input.txid).await?, second.prev_hex(net, &address, &input.txid).await?);
        for raw in [a, b] {
            let tx: Transaction = bitcoin::consensus::encode::deserialize_hex(&raw).map_err(|_| mismatch())?;
            if tx.compute_txid().to_string() != input.txid { return Err(mismatch()); }
            let out = tx.output.get(input.vout as usize).ok_or_else(mismatch)?;
            if out.value.to_sat() != input.value || out.script_pubkey != script { return Err(mismatch()); }
        }
    }
    Ok(())
}

fn rate_text(rate: f64) -> String { if rate.fract() == 0.0 { format!("{rate:.0}") } else { format!("{rate:.1}") } }

/// 送金。計画を立て、ネイティブの確認ダイアログで承認されたときだけ署名して送る。
pub async fn send<N: Net, C: Confirm>(net: &N, confirm: &C, store: &dyn SeedStore, coin: Coin, to: &str, amount_sat: u64, fee_rate: f64) -> Result<Value, String> {
    let shape = coin.shape();
    if amount_sat > shape.max_money { return Err("wallet_btc_amount_too_large".into()); }
    let keys = keys_from(store, coin)?;
    let destination = parse_destination(coin, to)?;
    let scan = scan(net, &keys).await?;
    let pool = utxos(net, &keys, &scan).await?;
    let plan = plan_with(shape, &[], &pool, &[(destination, amount_sat)], fee_rate, None)?;
    let change_script = keys.script(1, scan.next_int)?;
    verify_prevouts(net, &keys, &plan).await?;
    let mut extra = vec![format!("入力 {} 件", plan.inputs.len())];
    if plan.change.is_none() { extra.push("少額のおつりは手数料に入ります".to_owned()); }
    let (summary, detail) = dialog_text(
        &format!("{}を送ります", coin.label()), coin.label(), true, to.trim(),
        &format!("{} {}", format_units(amount_sat as u128, DECIMALS), coin.symbol()),
        &format!("{} {}（{} {}）", format_units(plan.fee as u128, DECIMALS), coin.symbol(), rate_text(fee_rate), coin.fee_unit()), &extra,
    );
    if !confirm.confirm(&summary, &detail).await? { return Err("wallet_declined".into()); }
    let tx = assemble(&keys, &plan, &change_script)?;
    let txid = broadcast(net, coin, &tx).await?;
    Ok(json!({ "txid": txid }))
}

#[cfg(test)]
mod wallet_coin_tests {
    use super::*;
    use crate::wallet_confirm::Answer;
    use crate::wallet_net::fake::Fake;
    use crate::wallet_seed::{MemStore, TEST_WORDS_12};

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    fn keys(coin: Coin) -> CoinKeys {
        let mnemonic = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, TEST_WORDS_12).unwrap();
        CoinKeys::new(&mnemonic.to_seed(""), coin).unwrap()
    }

    fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }
    fn unhex(text: &str) -> Vec<u8> { (0..text.len() / 2).map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap()).collect() }

    #[test]
    fn wallet_coin_cashaddr_spec_vectors() {
        // CashAddr 仕様の例（旧形式 1BpEi6… と同じ鍵のハッシュ）。
        let (kind, hash) = base58_payload("1BpEi6DfDAUFd7GtittLSdBeYJvcoaVggu").unwrap();
        assert_eq!((kind, hex(&hash)), (0, "76a04053bda0a88bda5177b86a15c3b29f559873".to_owned()));
        assert_eq!(cashaddr_encode(0, &hash), "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a");
        assert_eq!(cashaddr_encode(1, &hash), "bitcoincash:ppm2qsznhks23z7629mms6s4cwef74vcwvn0h829pq");
        assert_eq!(cashaddr_decode("bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a").unwrap(), (0, hash));
        assert_eq!(cashaddr_decode("qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a").unwrap(), (0, hash));
        assert_eq!(cashaddr_decode("BITCOINCASH:QPM2QSZNHKS23Z7629MMS6S4CWEF74VCWVY22GDX6A").unwrap(), (0, hash));
        // 1文字違い・大文字小文字の混在・別の接頭辞は断る。
        assert!(cashaddr_decode("bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6b").is_err());
        assert!(cashaddr_decode("bitcoincash:Qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a").is_err());
        assert!(cashaddr_decode("bchtest:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a").is_err());
    }

    #[test]
    fn wallet_coin_derivation_and_address_shapes() {
        // BIP-44 の各コイン番号。標準の試験語の最初のアドレス。
        let doge = keys(Coin::Doge).address(0, 0).unwrap();
        assert!(doge.starts_with('D') && doge.len() == 34, "{doge}");
        let ltc = keys(Coin::Ltc).address(0, 0).unwrap();
        assert!(ltc.starts_with("ltc1q"), "{ltc}");
        let bch = keys(Coin::Bch).address(0, 0).unwrap();
        assert!(bch.starts_with("bitcoincash:q"), "{bch}");
        // 自分のアドレスは自分の宛先の解析を通り、スクリプトが一致する。
        for coin in [Coin::Doge, Coin::Ltc, Coin::Bch] {
            let k = keys(coin);
            assert_eq!(parse_destination(coin, &k.address(0, 3).unwrap()).unwrap(), k.script(0, 3).unwrap(), "{coin:?}");
        }
        // ほかのコインのアドレスは受けない。
        assert!(parse_destination(Coin::Doge, &ltc).is_err());
        assert!(parse_destination(Coin::Ltc, &doge).is_err());
        assert!(parse_destination(Coin::Bch, &doge).is_err());
        assert!(parse_destination(Coin::Ltc, "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu").is_err());
        assert!(parse_destination(Coin::Doge, "1BpEi6DfDAUFd7GtittLSdBeYJvcoaVggu").is_err());
    }

    /// BIP-143 と同じ並びの SIGHASH_FORKID の署名ハッシュを、別実装（Python の hashlib）で作った値と突き合わせる。
    #[test]
    fn wallet_coin_bch_forkid_digest_matches_independent_computation() {
        let script = p2pkh(unhex("76a04053bda0a88bda5177b86a15c3b29f559873").try_into().unwrap());
        let tx = Transaction {
            version: Version::ONE,
            lock_time: LockTime::ZERO,
            input: vec![
                TxIn { previous_output: OutPoint { txid: Txid::from_str(&"11".repeat(32)).unwrap(), vout: 1 }, script_sig: ScriptBuf::new(), sequence: Sequence::ENABLE_LOCKTIME_NO_RBF, witness: Witness::new() },
                TxIn { previous_output: OutPoint { txid: Txid::from_str(&"22".repeat(32)).unwrap(), vout: 0 }, script_sig: ScriptBuf::new(), sequence: Sequence::ENABLE_LOCKTIME_NO_RBF, witness: Witness::new() },
            ],
            output: vec![TxOut { value: Amount::from_sat(50_000), script_pubkey: script.clone() }, TxOut { value: Amount::from_sat(1_234), script_pubkey: script.clone() }],
        };
        assert_eq!(hex(&bch_sighash(&tx, 0, &script, 100_000)), BCH_DIGEST_INPUT0);
        assert_eq!(hex(&bch_sighash(&tx, 1, &script, 7_777)), BCH_DIGEST_INPUT1);
    }
    // 別実装（Python、BIP-143 の並びに種別 0x41）で計算した値。
    const BCH_DIGEST_INPUT0: &str = "e31b6fbe47615120c52232c08f019202e34f52f77779010a2db4f37fb50599b2";
    const BCH_DIGEST_INPUT1: &str = "0de1fefa155cad7a2fb4c23bd4beac1a00d4de964227893281238eadae72fb4e";

    // --------------------------------------------- 窓口の応答（実通信なし）

    const ZB: &str = "https://blockbook.bch.zelcore.io";
    const BE: &str = "https://bchblockexplorer.com";

    fn blockbook_used(n: u64) -> Value { json!({"txs": n, "unconfirmedTxs": 0}) }

    /// BCH の世界: 受け取り口座0番に確認済みの1件（120,000 sat）。2つの Blockbook が同じ答えを返す。
    fn bch_world(value: u64) -> (Fake, MemStore, CoinKeys) {
        let k = keys(Coin::Bch);
        let net = Fake::new();
        for base in [ZB, BE] {
            for chain in [0u32, 1] {
                for i in 0..(GAP + 2) {
                    net.on(&format!("{base}/api/v2/address/{}?details=basic", k.address(chain, i).unwrap()), Ok(blockbook_used((chain == 0 && i == 0) as u64)));
                }
            }
            net.on(&format!("{base}/api/v2/utxo/{}", k.address(0, 0).unwrap()), Ok(json!([
                {"txid": "ab".repeat(32), "vout": 1, "value": value.to_string(), "height": 100, "confirmations": 5}
            ])));
            net.on(&format!("{base}/api/v2/utxo/{}", k.address(1, 0).unwrap()), Ok(json!([])));
        }
        (net, MemStore::with(TEST_WORDS_12), k)
    }

    #[test]
    fn wallet_coin_account_balance_and_fees_from_two_providers() {
        let (net, store, k) = bch_world(120_000);
        let account = block_on(account(&net, &store, Coin::Bch)).unwrap();
        assert_eq!(account["receive"], k.address(0, 1).unwrap());
        assert_eq!(block_on(balance(&net, &store, Coin::Bch)).unwrap(), json!({"confirmed": 120_000, "pending": 0}));
        net.on(&format!("{ZB}/api/v2/estimatefee/6"), Ok(json!({"result": "0.00001"})));
        net.on(&format!("{BE}/api/v2/estimatefee/6"), Ok(json!({"result": "0.00002"})));
        assert_eq!(block_on(fees(&net, Coin::Bch)).unwrap(), json!({"slow": 1.0, "normal": 2.0, "fast": 4.0}));
        net.routes.lock().unwrap().retain(|(key, _)| key != &format!("{BE}/api/v2/estimatefee/6"));
        assert!(block_on(fees(&net, Coin::Bch)).is_err(), "片方が答えないときは止める");
    }

    #[test]
    fn wallet_coin_provider_disagreement_refuses_send_before_the_dialog() {
        let (net, store, k) = bch_world(120_000);
        net.routes.lock().unwrap().retain(|(key, _)| key != &format!("{BE}/api/v2/utxo/{}", k.address(0, 0).unwrap()));
        net.on(&format!("{BE}/api/v2/utxo/{}", k.address(0, 0).unwrap()), Ok(json!([
            {"txid": "ab".repeat(32), "vout": 1, "value": "119999", "height": 100, "confirmations": 5}
        ])));
        let yes = Answer::yes();
        let to = k.address(0, 7).unwrap();
        assert_eq!(block_on(send(&net, &yes, &store, Coin::Bch, &to, 10_000, 2.0)).unwrap_err(), "wallet_providers_disagree");
        assert_eq!(yes.asked(), 0);
    }

    #[test]
    fn wallet_coin_declined_never_broadcasts_and_the_dialog_names_the_coin() {
        let (net, store, k) = bch_world(120_000);
        let no = Answer::no();
        let to = k.address(0, 7).unwrap();
        assert_eq!(block_on(send(&net, &no, &store, Coin::Bch, &to, 10_000, 2.0)).unwrap_err(), "wallet_declined");
        assert!(!net.log.lock().unwrap().iter().any(|key| key.contains("sendtx")));
        let asked = no.1.lock().unwrap();
        let lines: Vec<&str> = asked[0].1.lines().collect();
        assert_eq!(lines[0], "ネットワーク: Bitcoin Cash");
        assert_eq!(lines[1], format!("宛先: {to}"));
        assert_eq!(lines[2], "金額: 0.0001 BCH");
        assert!(lines[3].starts_with("手数料: ") && lines[3].contains("BCH（2 sat/vB）"));
        assert_eq!(lines[4], "本物のお金が動きます");
        // 手数料の率が範囲外・数量が供給量を超える、は確認の前に断る。
        let again = Answer::yes();
        assert!(block_on(send(&net, &again, &store, Coin::Bch, &to, 10_000, 500.0)).is_err());
        assert!(block_on(send(&net, &again, &store, Coin::Bch, &to, u64::MAX, 2.0)).is_err());
        assert_eq!(again.asked(), 0);
    }

    /// 署名が入力の鍵で検証でき、取引が2つの窓口へ同じ形で送られる。
    #[test]
    fn wallet_coin_signs_each_coin_and_broadcasts_to_both_providers() {
        use std::sync::Mutex;
        struct Capture { inner: Fake, posted: Mutex<Vec<(String, String)>> }
        impl Net for Capture {
            async fn get_json(&self, url: &str) -> Result<Value, String> { self.inner.get_json(url).await }
            async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
                self.posted.lock().unwrap().push((url.to_owned(), body["tx"].as_str().unwrap_or_default().to_owned()));
                let tx: Transaction = bitcoin::consensus::encode::deserialize_hex(body["tx"].as_str().unwrap()).map_err(|_| "bad_hex".to_owned())?;
                Ok(json!({"tx": {"hash": tx.compute_txid().to_string()}}))
            }
            async fn post_text(&self, url: &str, body: &str) -> Result<String, String> {
                self.posted.lock().unwrap().push((url.to_owned(), body.to_owned()));
                let tx: Transaction = bitcoin::consensus::encode::deserialize_hex(body).map_err(|_| "bad_hex".to_owned())?;
                let txid = tx.compute_txid().to_string();
                Ok(if url.contains("/api/v2/sendtx") { json!({"result": txid}).to_string() } else { txid })
            }
        }
        for coin in [Coin::Doge, Coin::Ltc, Coin::Bch] {
            let k = keys(coin);
            let fake = Fake::new();
            let value = 500_000_000u64;
            // 元の取引（出力 1 が自分の0番アドレス）。ドージは窓口の言う金額をこの取引と突き合わせる。
            let prev = Transaction {
                version: Version::ONE, lock_time: LockTime::ZERO,
                input: vec![TxIn { previous_output: OutPoint { txid: Txid::from_str(&"cd".repeat(32)).unwrap(), vout: 0 }, script_sig: ScriptBuf::new(), sequence: Sequence::MAX, witness: Witness::new() }],
                output: vec![TxOut { value: Amount::from_sat(1_000), script_pubkey: p2pkh([9; 20]) }, TxOut { value: Amount::from_sat(value), script_pubkey: k.script(0, 0).unwrap() }],
            };
            let prev_id = prev.compute_txid().to_string();
            let prev_hex = bitcoin::consensus::encode::serialize_hex(&prev);
            for provider in first_and_second(coin) {
                for chain in [0u32, 1] {
                    for i in 0..(GAP + 2) {
                        let used = (chain == 0 && i == 0) as u64;
                        let address = k.address(chain, i).unwrap();
                        match provider {
                            Provider::Esplora(b) => fake.on(&format!("{b}/address/{address}"), Ok(json!({"chain_stats": {"tx_count": used}, "mempool_stats": {"tx_count": 0}}))),
                            Provider::Blockbook(b) => fake.on(&format!("{b}/api/v2/address/{address}?details=basic"), Ok(blockbook_used(used))),
                            Provider::BlockCypher(b) => fake.on(&format!("{b}/addrs/{address}/balance"), Ok(json!({"n_tx": used, "unconfirmed_n_tx": 0}))),
                            Provider::Dogechain(b) => {
                                fake.on(&format!("{b}/address/transactions/{address}/1"), Ok(json!({"success": 1, "transactions": if used == 1 { vec![json!({"hash": "x"})] } else { vec![] }})));
                                fake.on(&format!("{b}/address/balance/{address}"), Ok(json!({"success": 1, "unconfirmed": "0.00000000"})));
                            }
                        }
                    }
                }
                let first_address = k.address(0, 0).unwrap();
                let internal = k.address(1, 0).unwrap();
                match provider {
                    Provider::Esplora(b) => {
                        fake.on(&format!("{b}/address/{first_address}/utxo"), Ok(json!([{"txid": prev_id, "vout": 1, "value": value, "status": {"confirmed": true}}])));
                        fake.on(&format!("{b}/address/{internal}/utxo"), Ok(json!([])));
                    }
                    Provider::Blockbook(b) => {
                        fake.on(&format!("{b}/api/v2/utxo/{first_address}"), Ok(json!([{"txid": prev_id, "vout": 1, "value": value.to_string(), "height": 1, "confirmations": 3}])));
                        fake.on(&format!("{b}/api/v2/utxo/{internal}"), Ok(json!([])));
                        fake.on(&format!("{b}/api/v2/tx/{prev_id}"), Ok(json!({"hex": prev_hex})));
                    }
                    Provider::BlockCypher(b) => {
                        fake.on(&format!("{b}/addrs/{first_address}?unspentOnly=true&limit=500"), Ok(json!({"txrefs": [{"tx_hash": prev_id, "tx_output_n": 1, "value": value, "confirmations": 3}]})));
                        fake.on(&format!("{b}/addrs/{internal}?unspentOnly=true&limit=500"), Ok(json!({})));
                    }
                    Provider::Dogechain(b) => {
                        fake.on(&format!("{b}/address/unspent/{first_address}/1"), Ok(json!({"success": 1, "unspent_outputs": [{"tx_hash": prev_id, "tx_output_n": 1, "value": value, "confirmations": 3, "tx_hex": prev_hex}]})));
                        fake.on(&format!("{b}/address/unspent/{internal}/1"), Ok(json!({"success": 1, "unspent_outputs": []})));
                    }
                }
            }
            let net = Capture { inner: fake, posted: Mutex::new(Vec::new()) };
            let store = MemStore::with(TEST_WORDS_12);
            let yes = Answer::yes();
            let to = k.address(0, 9).unwrap();
            let rate = coin.shape().min_rate.max(2.0);
            let amount = coin.shape().min_payment.max(10_000) * 3;
            let out = block_on(send(&net, &yes, &store, coin, &to, amount, rate)).unwrap();
            let posted = net.posted.lock().unwrap();
            assert_eq!(posted.len(), 2, "{coin:?}: 両方の窓口へ送る");
            assert_eq!(posted[0].1, posted[1].1, "{coin:?}: 同じ取引");
            let tx: Transaction = bitcoin::consensus::encode::deserialize_hex(&posted[0].1).unwrap();
            assert_eq!(out["txid"], tx.compute_txid().to_string());
            assert_eq!(tx.output[0].script_pubkey, parse_destination(coin, &to).unwrap());
            assert_eq!(tx.output[0].value.to_sat(), amount);
            assert_eq!(tx.output[1].script_pubkey, k.script(1, 0).unwrap(), "おつりは使っていない内部アドレスへ");
            let fee = value - tx.output.iter().map(|o| o.value.to_sat()).sum::<u64>();
            assert!(yes.1.lock().unwrap()[0].1.contains(&format!("手数料: {}", format_units(fee as u128, 8))), "{coin:?}: 画面の手数料と署名した手数料が同じ");
            // 署名が入力 0 の鍵で検証できる。
            let public = k.public(0, 0).unwrap();
            let secp = Secp256k1::verification_only();
            match coin {
                Coin::Ltc => {
                    let sig = bitcoin::ecdsa::Signature::from_slice(&tx.input[0].witness.nth(0).unwrap()).unwrap();
                    let digest = SighashCache::new(&tx).p2wpkh_signature_hash(0, &k.script(0, 0).unwrap(), Amount::from_sat(value), EcdsaSighashType::All).unwrap();
                    secp.verify_ecdsa(&Message::from_digest(digest.to_byte_array()), &sig.signature, &public.0).unwrap();
                    assert!(tx.input[0].script_sig.is_empty());
                }
                Coin::Doge | Coin::Bch => {
                    let pushes: Vec<Vec<u8>> = tx.input[0].script_sig.instructions().filter_map(|i| match i.unwrap() { bitcoin::script::Instruction::PushBytes(b) => Some(b.as_bytes().to_vec()), _ => None }).collect();
                    assert_eq!(pushes.len(), 2);
                    assert_eq!(pushes[1], public.to_bytes());
                    let (flag, der) = (*pushes[0].last().unwrap(), &pushes[0][..pushes[0].len() - 1]);
                    let signature = bitcoin::secp256k1::ecdsa::Signature::from_der(der).unwrap();
                    let digest = if coin == Coin::Bch {
                        assert_eq!(flag, 0x41);
                        bch_sighash(&tx, 0, &k.script(0, 0).unwrap(), value)
                    } else {
                        assert_eq!(flag, 0x01);
                        SighashCache::new(&tx).legacy_signature_hash(0, &k.script(0, 0).unwrap(), 1).unwrap().to_byte_array()
                    };
                    secp.verify_ecdsa(&Message::from_digest(digest), &signature, &public.0).unwrap();
                    assert!(tx.input[0].witness.is_empty());
                }
            }
        }
    }

    /// 読み取りと書き込みの窓口をまとめて（試験の下ごしらえ用）。
    fn first_and_second(coin: Coin) -> Vec<Provider> {
        let mut all: Vec<Provider> = coin.providers().to_vec();
        for provider in coin.writers() { if !all.iter().any(|p| format!("{p:?}") == format!("{provider:?}")) { all.push(provider); } }
        all
    }

    #[test]
    fn wallet_coin_blockcypher_with_more_results_is_not_trusted() {
        let net = Fake::new();
        net.on("https://api.blockcypher.com/v1/doge/main/addrs/DX?unspentOnly=true&limit=500", Ok(json!({"hasMore": true, "txrefs": []})));
        let err = block_on(Provider::BlockCypher("https://api.blockcypher.com/v1/doge/main").utxos(&net, "DX", u64::MAX)).unwrap_err();
        assert_eq!(err, "rpc_bad_response");
    }

    #[test]
    fn wallet_coin_utxo_merge_skips_one_sided_outputs_and_refuses_value_conflicts() {
        let u = |t: &str, v: u64, c: bool| (t.repeat(32), 0u32, v, c);
        // 片方にしか無い出力（承認待ちで使われ済みかもしれない）は外し、全体は止めない。
        let merged = merge_utxos(vec![u("aa", 10, true), u("bb", 20, true)], vec![u("aa", 10, true)]).unwrap();
        assert_eq!(merged, vec![u("aa", 10, true)]);
        // 確認済みは両方が言うときだけ。
        assert_eq!(merge_utxos(vec![u("aa", 10, true)], vec![u("aa", 10, false)]).unwrap(), vec![u("aa", 10, false)]);
        // 同じ出力で金額が違うときは信用しない。
        assert_eq!(merge_utxos(vec![u("aa", 10, true)], vec![u("aa", 11, true)]).unwrap_err(), "wallet_providers_disagree");
    }

    /// ドージ：窓口が出力の金額を偽ると、確認の窓の前に止まる。
    #[test]
    fn wallet_coin_doge_refuses_a_prevout_whose_value_does_not_match() {
        let k = keys(Coin::Doge);
        let value = 500_000_000u64;
        let build = |output_value: u64| Transaction {
            version: Version::ONE, lock_time: LockTime::ZERO,
            input: vec![TxIn { previous_output: OutPoint { txid: Txid::from_str(&"cd".repeat(32)).unwrap(), vout: 0 }, script_sig: ScriptBuf::new(), sequence: Sequence::MAX, witness: Witness::new() }],
            output: vec![TxOut { value: Amount::from_sat(1_000), script_pubkey: p2pkh([9; 20]) }, TxOut { value: Amount::from_sat(output_value), script_pubkey: k.script(0, 0).unwrap() }],
        };
        let real = build(value);
        let fake_tx = build(value - 100_000_000);
        let id = real.compute_txid().to_string();
        let plan = Plan { inputs: vec![Utxo { txid: id.clone(), vout: 1, value, confirmed: true, chain: 0, index: 0 }], payments: vec![], change: None, fee: 0, vsize: 0 };
        let address = k.address(0, 0).unwrap();
        let [Provider::Blockbook(bb), Provider::Dogechain(dg)] = Coin::Doge.providers() else { panic!() };
        let route = |net: &Fake, bb_hex: &Transaction, dg_hex: &Transaction| {
            net.on(&format!("{bb}/api/v2/tx/{id}"), Ok(json!({"hex": bitcoin::consensus::encode::serialize_hex(bb_hex)})));
            net.on(&format!("{dg}/address/unspent/{address}/1"), Ok(json!({"success": 1, "unspent_outputs": [{"tx_hash": id, "tx_output_n": 1, "value": value, "confirmations": 3, "tx_hex": bitcoin::consensus::encode::serialize_hex(dg_hex)}]})));
        };
        let ok = Fake::new();
        route(&ok, &real, &real);
        assert!(block_on(verify_prevouts(&ok, &k, &plan)).is_ok());
        // 片方が別の取引（金額が違うので取引IDも合わない）を返す。
        for (a, b) in [(&real, &fake_tx), (&fake_tx, &real)] {
            let net = Fake::new();
            route(&net, a, b);
            assert_eq!(block_on(verify_prevouts(&net, &k, &plan)).unwrap_err(), "wallet_prevout_mismatch");
        }
        // 取引は本物でも、使う出力の金額が窓口の言うものと違う。
        let lying = Plan { inputs: vec![Utxo { value: value + 1, ..plan.inputs[0].clone() }], payments: vec![], change: None, fee: 0, vsize: 0 };
        assert_eq!(block_on(verify_prevouts(&ok, &k, &lying)).unwrap_err(), "wallet_prevout_mismatch");
    }

    #[test]
    fn wallet_coin_names_and_limits() {
        assert_eq!(parse_coin("doge").unwrap(), Coin::Doge);
        assert!(parse_coin("btc").is_err() && parse_coin("").is_err());
        // ドージコインは、1 DOGE あたりの手数料の下限（約 0.001 DOGE/kB）より低い率を受けない。
        assert!(plan_with(&DOGE_SHAPE, &[], &[Utxo { txid: "ab".repeat(32), vout: 0, value: 900_000_000, confirmed: true, chain: 0, index: 0 }], &[(p2pkh([1; 20]), 100_000_000)], 50.0, None).is_err());
        assert!(plan_with(&DOGE_SHAPE, &[], &[Utxo { txid: "ab".repeat(32), vout: 0, value: 900_000_000, confirmed: true, chain: 0, index: 0 }], &[(p2pkh([1; 20]), 100_000_000)], 1000.0, None).is_ok());
    }
}

#[cfg(test)]
#[path = "wallet_coin_review_tests.rs"]
mod wallet_coin_review_tests;
