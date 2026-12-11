//! デジタル商品の購入（Desktop の中）と、購入の証の自動の提示。docs/hub-market/SBT_COMMITMENT_GATE.md 2節・3節。
//! Avalanche C-Chain（43114、`p2p_market_pins::MAINNET_MARKET` が埋まったときだけ）と Fuji（43113）。鍵・秘密・24語は purchase_sbt.rs の中だけで扱い、ここへは出ない。
//! 端末の記録（暗号化）は 添字・商品鍵・商品名・注文ID・状態だけ。秘密も鍵も使い捨てアドレスも書かない。
//! 支払いは既存の確認つきのウォレット送信を通る（窓がネットワーク・宛先・金額・手数料の確認を受ける）。予算による自動の署名の道には届かない。
//! 注文の calldata は、署名の前にここで1つずつ照らす（支払い先・額・買い手・商品の約束・使い捨てアドレス）。照らせなければ何も渡さない。

use std::collections::HashSet;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::purchase_sbt::{self, OriginStore, RevealRequest};
use crate::wallet_confirm::Confirm;
use crate::wallet_net::Net;
use crate::wallet_seed::SeedStore;

pub const FUJI_CHAIN_ID: u64 = 43113;
pub const MAINNET_CHAIN_ID: u64 = 43114;

/// 支払いの契約（HubMarketplacePaymentV4）と、それが作った購入の証（HubPurchaseCommitmentSBT）。
/// 注文や Commerce の返事からは取らない。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Market {
    pub chain_id: u64,
    pub payment: &'static str,
    pub sbt: &'static str,
}

/// Fuji（deployments/avalanche-fuji の HubMarketplacePaymentV4.json、2026-12-09）。
pub const FUJI_MARKET: Market = Market {
    chain_id: FUJI_CHAIN_ID,
    payment: "0x6b8c6c4b56771de72a43d6cdfa9e49971c4b46a8",
    sbt: "0x6ef1c3212d95003b437054cfcc0e7608dcc15a41",
};

/// Fuji の旧い V3 の契約。2026-12-08 までの注文の返金（売り手が V3 の契約へ送る）だけに使い、新しい購入には使わない。
const FUJI_LEGACY_PAYMENT_V3: &str = "0xcda8c98c757b28da8f41e5ea8d4060ead0eaa59c";

fn pin_filled(address: &str) -> bool {
    is_hex(address, 20) && address.bytes().skip(2).any(|b| b != b'0') && address == address.to_ascii_lowercase()
}

/// 使える行。本番網は生成表（`scripts/fill-market-pins.mjs`）が埋まっているときだけ。空や壊れた行は閉じる。
pub fn market_in(mainnet: Option<(&'static str, &'static str)>, chain_id: u64) -> Result<Market, String> {
    match chain_id {
        FUJI_CHAIN_ID => Ok(FUJI_MARKET),
        MAINNET_CHAIN_ID => match mainnet {
            Some((payment, sbt)) if pin_filled(payment) && pin_filled(sbt) && payment != sbt => Ok(Market { chain_id, payment, sbt }),
            _ => Err("purchase_chain_unsupported".to_owned()),
        },
        _ => Err("purchase_chain_unsupported".to_owned()),
    }
}

pub fn market(chain_id: u64) -> Result<Market, String> {
    market_in(crate::p2p_market_pins::MAINNET_MARKET, chain_id)
}

/// 売り手の返金を受け付ける契約。V4（購入の証つきの現行）と、Fuji だけ旧い V3。
fn refund_payments(market: &Market) -> Vec<&'static str> {
    let mut out = vec![market.payment];
    if market.chain_id == FUJI_CHAIN_ID { out.push(FUJI_LEGACY_PAYMENT_V3); }
    out
}

const MAX_RECORDS: usize = 2000;
const LEDGER_MAX_BYTES: usize = 1024 * 1024;
const APPROVE_SELECTOR: &str = "095ea7b3";

// ------------------------------------------------------------------ 小さな部品

fn is_hex(text: &str, bytes: usize) -> bool {
    text.len() == bytes * 2 + 2 && text.starts_with("0x") && text[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn canonical_uuid(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok_and(|id| id.to_string() == value)
}

fn lower(text: &str) -> String {
    text.to_ascii_lowercase()
}

fn word_hex(address: &str) -> String {
    format!("{:0>64}", address.trim_start_matches("0x"))
}

fn hex_bytes<const N: usize>(text: &str) -> Option<[u8; N]> {
    if !is_hex(text, N) { return None; }
    let body = &text[2..];
    let mut out = [0u8; N];
    for (i, slot) in out.iter_mut().enumerate() { *slot = u8::from_str_radix(&body[i * 2..i * 2 + 2], 16).ok()?; }
    Some(out)
}

fn keccak_selector(signature: &str) -> String {
    use sha3::{Digest, Keccak256};
    let digest = Keccak256::digest(signature.as_bytes());
    digest[..4].iter().map(|b| format!("{b:02x}")).collect()
}

fn valid_title(title: &str) -> bool {
    let trimmed = title.trim();
    !trimmed.is_empty() && trimmed.chars().count() <= 200 && !trimmed.chars().any(char::is_control)
}

/// `https://host[:port]`（または開発のループバック http）の origin だけ。
fn origin_of(base: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(base).map_err(|_| "purchase_origin_invalid".to_owned())?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1"));
    if !(url.scheme() == "https" || (url.scheme() == "http" && local)) || !url.username().is_empty() || url.password().is_some() { return Err("purchase_origin_invalid".into()); }
    Ok(url.origin().ascii_serialization())
}

// ------------------------------------------------------------------ 端末の記録

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum State { Pending, Paid }

/// 買ったものの控え。秘密・鍵・使い捨てアドレスは持たない（24語と添字から、いつでも作り直せる）。
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Record {
    pub index: u32,
    pub product_key: String,
    pub product_id: String,
    pub title: String,
    pub commerce_origin: String,
    pub chain_id: u64,
    pub sbt: String,
    pub operation_id: String,
    pub order_id: Option<String>,
    pub state: State,
    pub created_ms: i64,
}

#[derive(Clone, Serialize, Deserialize, Default, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Data {
    #[serde(default)]
    pub version: u8,
    pub next_index: u32,
    pub records: Vec<Record>,
}

pub trait Ledger: Sync {
    fn load(&self) -> Result<Data, String>;
    fn save(&self, data: &Data) -> Result<(), String>;
}

/// 読んで書き換えて保存する間は、この錠を持つ（アプリは1つだけ動く）。
static LEDGER_LOCK: Mutex<()> = Mutex::new(());

pub struct FileLedger;

const LEDGER_FOLDER: &str = "purchase-ledger";
const LEDGER_ID: &str = "ledger";

impl FileLedger {
    fn store() -> Result<crate::checkpoint::CheckpointStore, String> {
        crate::checkpoint::CheckpointStore::with_key(LEDGER_FOLDER, "purchase-ledger-key-v1").map_err(|_| "purchase_ledger_unavailable".to_owned())
    }
}

impl Ledger for FileLedger {
    fn load(&self) -> Result<Data, String> {
        let data: Option<Data> = Self::store()?.load_optional_bounded(LEDGER_ID, LEDGER_MAX_BYTES).map_err(|_| "purchase_ledger_invalid".to_owned())?;
        let data = data.unwrap_or_default();
        if data.records.len() > MAX_RECORDS { return Err("purchase_ledger_invalid".into()); }
        Ok(data)
    }
    fn save(&self, data: &Data) -> Result<(), String> {
        Self::store()?.save(LEDGER_ID, data).map_err(|_| "purchase_ledger_unavailable".to_owned())
    }
}

// ------------------------------------------------------------------ 購入の準備

pub struct Begun {
    pub index: u32,
    pub operation_id: String,
    pub holder: String,
    pub inner: String,
    pub product_key: String,
}

/// 添字を1つ確保して控えに残す。同じ商品で注文がまだ無い控えがあれば、それを使い直す（添字を無駄にしない）。
/// `at_least` は、すでに使われていた添字（復元した24語など）を飛ばすための下限。
#[allow(clippy::too_many_arguments)]
pub fn begin(ledger: &dyn Ledger, seeds: &dyn SeedStore, market: &Market, product_id: &str, title: &str, commerce_origin: &str, at_least: u32, now_ms: i64) -> Result<Begun, String> {
    if !canonical_uuid(product_id) || !valid_title(title) { return Err("purchase_params_invalid".into()); }
    let origin = origin_of(commerce_origin)?;
    let key = purchase_sbt::product_key_of(&origin, product_id);
    let product_key = format!("0x{}", key.iter().map(|b| format!("{b:02x}")).collect::<String>());
    let _guard = LEDGER_LOCK.lock().map_err(|_| "purchase_ledger_unavailable".to_owned())?;
    let mut data = ledger.load()?;
    let reusable = data.records.iter().position(|r| r.product_id == product_id && r.state == State::Pending && r.order_id.is_none() && r.chain_id == market.chain_id && lower(&r.sbt) == market.sbt && r.index >= at_least);
    let (index, operation_id) = if let Some(position) = reusable {
        (data.records[position].index, data.records[position].operation_id.clone())
    } else {
        data.records.retain(|r| !(r.product_id == product_id && r.state == State::Pending && r.order_id.is_none()));
        let floor = data.records.iter().map(|r| r.index + 1).max().unwrap_or(0);
        let index = data.next_index.max(floor).max(at_least);
        if index >= (1 << 31) - 1 || data.records.len() >= MAX_RECORDS { return Err("purchase_ledger_full".into()); }
        let operation_id = uuid::Uuid::new_v4().to_string();
        data.records.push(Record {
            index, product_key: product_key.clone(), product_id: product_id.to_owned(), title: title.trim().to_owned(), commerce_origin: origin,
            chain_id: market.chain_id, sbt: market.sbt.to_owned(), operation_id: operation_id.clone(), order_id: None, state: State::Pending, created_ms: now_ms,
        });
        data.next_index = index + 1;
        data.version = 1;
        ledger.save(&data)?;
        (index, operation_id)
    };
    drop(_guard);
    let prepared = purchase_sbt::prepare(seeds, index)?;
    Ok(Begun { index, operation_id, holder: lower(&prepared.holder), inner: lower(&prepared.inner), product_key })
}

pub fn attach_order(ledger: &dyn Ledger, index: u32, order_id: &str) -> Result<(), String> {
    if !canonical_uuid(order_id) { return Err("purchase_params_invalid".into()); }
    let _guard = LEDGER_LOCK.lock().map_err(|_| "purchase_ledger_unavailable".to_owned())?;
    let mut data = ledger.load()?;
    let record = data.records.iter_mut().find(|r| r.index == index).ok_or_else(|| "purchase_record_unknown".to_owned())?;
    if record.order_id.as_deref().is_some_and(|known| known != order_id) { return Err("purchase_record_conflict".into()); }
    record.order_id = Some(order_id.to_owned());
    ledger.save(&data)
}

/// `begin` on the device ledger with the device seed (the entry point for `remote_hub_checkout`, which never touches the seed).
pub fn begin_device(market: &Market, product_id: &str, title: &str, commerce_origin: &str, at_least: u32) -> Result<Begun, String> {
    begin(&FileLedger, &crate::wallet_seed::KeyringStore, market, product_id, title, commerce_origin, at_least, chrono::Utc::now().timestamp_millis())
}

/// The purchase commitment for a product of `origin` under `market`'s SBT (another Hub's verified one, or ours).
pub fn commitment_at(origin: &str, product_id: &str, market: &Market, inner: &str) -> Result<String, String> {
    let inner = hex_bytes::<32>(&lower(inner)).ok_or_else(|| "remote_purchase_params_invalid".to_owned())?;
    let sbt = hex_bytes::<20>(&lower(market.sbt)).ok_or_else(|| "remote_purchase_params_invalid".to_owned())?;
    let key = purchase_sbt::product_key_of(origin, product_id);
    let commitment = purchase_sbt::commitment_of(market.chain_id, &sbt, &key, &inner);
    Ok(format!("0x{}", commitment.iter().map(|b| format!("{b:02x}")).collect::<String>()))
}

/// Another Hub's purchase (`remote_hub_checkout`): the record was begun before that Hub's contract was known (SBT = zero).
/// Once the contract is verified, its SBT is written into the record and the order attached. A record already bound to
/// another SBT or order is a conflict.
pub fn bind_remote_order(ledger: &dyn Ledger, index: u32, sbt: &str, order_id: &str) -> Result<(), String> {
    const UNBOUND: &str = "0x0000000000000000000000000000000000000000";
    if !canonical_uuid(order_id) || !is_hex(sbt, 20) || sbt == UNBOUND { return Err("purchase_params_invalid".into()); }
    let _guard = LEDGER_LOCK.lock().map_err(|_| "purchase_ledger_unavailable".to_owned())?;
    let mut data = ledger.load()?;
    let record = data.records.iter_mut().find(|r| r.index == index).ok_or_else(|| "purchase_record_unknown".to_owned())?;
    if (record.sbt != UNBOUND && lower(&record.sbt) != lower(sbt)) || record.order_id.as_deref().is_some_and(|known| known != order_id) { return Err("purchase_record_conflict".into()); }
    record.sbt = lower(sbt);
    record.order_id = Some(order_id.to_owned());
    ledger.save(&data)
}

pub fn mark_paid(ledger: &dyn Ledger, index: u32, order_id: &str) -> Result<(), String> {
    let _guard = LEDGER_LOCK.lock().map_err(|_| "purchase_ledger_unavailable".to_owned())?;
    let mut data = ledger.load()?;
    let record = data.records.iter_mut().find(|r| r.index == index).ok_or_else(|| "purchase_record_unknown".to_owned())?;
    if record.order_id.as_deref() != Some(order_id) { return Err("purchase_record_conflict".into()); }
    record.state = State::Paid;
    ledger.save(&data)
}

// ------------------------------------------------------------------ 注文の検査

pub struct Expect<'a> {
    pub market: Market,
    pub product_id: &'a str,
    pub token: &'a str,
    pub wallet: &'a str,
    pub holder: &'a str,
    pub commitment: &'a str,
    pub price: u128,
}

pub struct Vetted {
    pub order_id: String,
    pub access_token: String,
    pub amount_atomic: String,
    pub expires_at: String,
    pub approval_data: String,
    pub pay_data: String,
}

/// V4 の payErc20 の組。orderId, payer, seller, asset, grossAmount, feeBaseAmount, commitment, holder, referrer, referralBps, nonce, deadline。
const PAY_SIGNATURE: &str = "payErc20((bytes32,address,address,address,uint256,uint256,bytes32,address,address,uint16,uint256,uint48),bytes)";
const PAY_TUPLE_WORDS: usize = 12;

/// payErc20 の calldata（12語の組 + 署名）を1語ずつ見る。署名の本体は見ない（運営の許可署名で、端末では検証できない）。
pub(crate) fn pay_words(data: &str) -> Option<Vec<String>> {
    let selector = keccak_selector(PAY_SIGNATURE);
    let body = data.strip_prefix("0x")?;
    // 4 + 12語 + 署名の位置1語 + 署名の長さ1語 + 署名96バイト（65を32の倍数へ）
    if body.len() != (4 + 32 * (PAY_TUPLE_WORDS + 1) + 32 + 96) * 2 || !body.bytes().all(|b| b.is_ascii_hexdigit()) || !body.starts_with(&selector) { return None; }
    let words: Vec<String> = (0..=PAY_TUPLE_WORDS).map(|i| body[8 + i * 64..8 + (i + 1) * 64].to_owned()).collect();
    // 署名は 13語目の位置（0x1a0）にあり、長さは65。
    if words[PAY_TUPLE_WORDS] != format!("{:064x}", 32 * (PAY_TUPLE_WORDS + 1)) { return None; }
    if body[8 + (PAY_TUPLE_WORDS + 1) * 64..8 + (PAY_TUPLE_WORDS + 2) * 64] != format!("{:064x}", 65) { return None; }
    Some(words)
}

pub(crate) fn word_address(word: &str) -> Option<String> {
    if word.len() != 64 || !word[..24].bytes().all(|b| b == b'0') { return None; }
    Some(format!("0x{}", &word[24..]))
}

pub(crate) fn word_u128(word: &str) -> Option<u128> {
    if word.len() != 64 || !word[..32].bytes().all(|b| b == b'0') { return None; }
    u128::from_str_radix(&word[32..], 16).ok()
}

pub fn approve_data(spender: &str, amount: u128) -> String {
    format!("0x{APPROVE_SELECTOR}{}{:064x}", word_hex(spender), amount)
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// Commerce が返した注文が、端末の約束どおりかを確かめる。1つでも外れたら `purchase_order_mismatch`。
pub fn vet_order(order: &Value, expect: &Expect) -> Result<Vetted, String> {
    let bad = || "purchase_order_mismatch".to_owned();
    let order_id = str_field(order, "id").filter(|id| canonical_uuid(id)).ok_or_else(bad)?;
    let access_token = str_field(order, "accessToken").filter(|t| !t.is_empty() && t.len() <= 512).ok_or_else(bad)?;
    let amount_text = str_field(order, "amountAtomic").ok_or_else(bad)?;
    if str_field(order, "status") != Some("awaiting_payment")
        || str_field(order, "productId") != Some(expect.product_id)
        || order.get("quantity").and_then(Value::as_u64) != Some(1)
        || order.get("chainId").and_then(Value::as_u64) != Some(expect.market.chain_id)
        || str_field(order, "assetKind") != Some("erc20")
        || str_field(order, "tokenContract").map(lower).as_deref() != Some(expect.token)
        || str_field(order, "valueAtomic") != Some("0")
        || str_field(order, "gasPayer") == Some("merchant")
        || str_field(order, "buyerWallet").map(lower).as_deref() != Some(expect.wallet)
        || amount_text != expect.price.to_string()
    { return Err(bad()); }
    let payment = order.get("marketplacePayment").ok_or_else(bad)?;
    let pay_to = expect.market.payment;
    if str_field(payment, "contractAddress").map(lower).as_deref() != Some(pay_to) { return Err(bad()); }
    let approval = payment.get("approval").ok_or_else(bad)?;
    let approval_data = str_field(approval, "data").map(lower).ok_or_else(bad)?;
    if str_field(approval, "tokenContract").map(lower).as_deref() != Some(expect.token) || approval_data != approve_data(pay_to, expect.price) { return Err(bad()); }
    let pay_data = str_field(order, "transferData").map(lower).ok_or_else(bad)?;
    let words = pay_words(&pay_data).ok_or_else(bad)?;
    // orderId, payer, seller, asset, grossAmount, feeBaseAmount, commitment, holder, referrer, referralBps, nonce, deadline
    let payer = word_address(&words[1]).ok_or_else(bad)?;
    let seller = word_address(&words[2]).ok_or_else(bad)?;
    let asset = word_address(&words[3]).ok_or_else(bad)?;
    let gross = word_u128(&words[4]).ok_or_else(bad)?;
    let fee_base = word_u128(&words[5]).ok_or_else(bad)?;
    let holder = word_address(&words[7]).ok_or_else(bad)?;
    let referrer = word_address(&words[8]).ok_or_else(bad)?;
    let referral_bps = word_u128(&words[9]).ok_or_else(bad)?;
    // 紹介料は売り手の取り分から出る（買い手の額は変わらない）。契約と同じ約束を署名の前に確かめる：
    // 紹介者が無いなら 0、いるなら買い手・売り手以外で、運営手数料（1%）と合わせて基準額を超えない。
    let zero = "0x0000000000000000000000000000000000000000";
    let referral_ok = if referrer == zero { referral_bps == 0 } else { referrer != payer && referrer != seller && referral_bps <= 9_900 };
    if !referral_ok || seller == zero || fee_base == 0 { return Err(bad()); }
    if payer != expect.wallet || asset != expect.token || gross != expect.price || fee_base > gross
        || format!("0x{}", words[6]) != expect.commitment || holder != expect.holder
        || str_field(order, "payoutWallet").is_some_and(|payee| lower(payee) != seller)
    { return Err(bad()); }
    Ok(Vetted {
        order_id: order_id.to_owned(), access_token: access_token.to_owned(), amount_atomic: amount_text.to_owned(),
        expires_at: str_field(order, "expiresAt").unwrap_or_default().to_owned(), approval_data, pay_data,
    })
}

/// 商品の `tokenPrices` から、この鎖・このトークンの売り手の値。無ければ買えない。
pub fn price_in(product: &Value, chain_id: u64, token: &str) -> Option<u128> {
    if str_field(product, "fulfillmentType") != Some("digital") { return None; }
    product.get("tokenPrices")?.as_array()?.iter().find_map(|entry| {
        if entry.get("chainId").and_then(Value::as_u64) != Some(chain_id) || str_field(entry, "tokenAddress").map(lower).as_deref() != Some(token) { return None; }
        str_field(entry, "amountAtomic")?.parse::<u128>().ok().filter(|a| *a > 0)
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub index: u32,
    pub order_id: String,
    pub access_token: String,
    pub chain_id: u64,
    pub token_contract: String,
    pub amount_atomic: String,
    pub expires_at: String,
    pub approval: Call,
    pub payment: Call,
}

#[derive(Serialize)]
pub struct Call { pub to: String, pub data: String }

impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Plan(..)") }
}

fn commitment_for(begun: &Begun, market: &Market) -> Result<String, String> {
    let inner = hex_bytes::<32>(&begun.inner).ok_or_else(|| "purchase_params_invalid".to_owned())?;
    let product_key = hex_bytes::<32>(&begun.product_key).ok_or_else(|| "purchase_params_invalid".to_owned())?;
    let sbt = hex_bytes::<20>(market.sbt).ok_or_else(|| "purchase_params_invalid".to_owned())?;
    let commitment = purchase_sbt::commitment_of(market.chain_id, &sbt, &product_key, &inner);
    Ok(format!("0x{}", commitment.iter().map(|b| format!("{b:02x}")).collect::<String>()))
}

/// どの鎖で買うか。窓が鎖を名指ししたらそれ（行が空なら閉じる）。名指しが無ければ、売り手がこのトークンに値を付けた
/// 使える鎖がちょうど1つのときだけ。0 は `purchase_no_price`、2つ以上は曖昧なので止める。
pub fn pick_market(mainnet: Option<(&'static str, &'static str)>, product: &Value, token: &str, requested: Option<u64>) -> Result<(Market, u128), String> {
    if let Some(chain_id) = requested {
        let market = market_in(mainnet, chain_id)?;
        let price = price_in(product, chain_id, token).ok_or_else(|| "purchase_no_price".to_owned())?;
        return Ok((market, price));
    }
    let mut found = [MAINNET_CHAIN_ID, FUJI_CHAIN_ID].into_iter().filter_map(|chain_id| Some((market_in(mainnet, chain_id).ok()?, price_in(product, chain_id, token)?)));
    let first = found.next().ok_or_else(|| "purchase_no_price".to_owned())?;
    if found.next().is_some() { return Err("purchase_params_invalid".into()); }
    Ok(first)
}

#[tauri::command]
pub async fn purchase_order(window: tauri::Webview, product_id: String, title: String, token: String, billing_country: String, chain_id: Option<u64>) -> Result<Value, String> {
    crate::wallet_native_only(&window)?;
    let token = lower(&token);
    if !is_hex(&token, 20) || billing_country.len() != 2 || !billing_country.bytes().all(|b| b.is_ascii_uppercase()) { return Err("purchase_params_invalid".into()); }
    let product = crate::commerce::public_product(&product_id).await?;
    let (market, price) = pick_market(crate::p2p_market_pins::MAINNET_MARKET, &product["product"], &token, chain_id)?;
    let wallet = lower(&crate::desktop_wallet::wallet_address()?);
    let placed = place_digital_order(&market, &product_id, &title, &token, &billing_country).await?;
    let (order, begun_index) = (placed.order, placed.index);
    let vetted = vet_order(&order, &Expect { market, product_id: &product_id, token: &token, wallet: &wallet, holder: &placed.holder, commitment: &placed.commitment, price })?;
    attach_order(&FileLedger, begun_index, &vetted.order_id)?;
    serde_json::to_value(Plan {
        index: begun_index, order_id: vetted.order_id, access_token: vetted.access_token, chain_id: market.chain_id, token_contract: token,
        amount_atomic: vetted.amount_atomic, expires_at: vetted.expires_at,
        approval: Call { to: lower(&token_of(&order)), data: vetted.approval_data }, payment: Call { to: market.payment.to_owned(), data: vetted.pay_data },
    }).map_err(|_| "purchase_order_mismatch".to_owned())
}

/// Commerce の注文と、それを作るのに使った端末側の約束（添字・使い捨てアドレス・コミットメント）。
pub struct Placed {
    pub order: Value,
    pub index: u32,
    pub holder: String,
    pub commitment: String,
}

/// 端末が決めた使い捨てアドレスとコミットメントで、デジタル商品の注文を Commerce に出す（人の購入と AI の購入の共通の入口）。
/// 注文はまだ検査していない。呼び手が `vet_order` を通してから `record_order` で控えに結ぶ。
pub async fn place_digital_order(market: &Market, product_id: &str, title: &str, token: &str, billing_country: &str) -> Result<Placed, String> {
    let origin = origin_of(&crate::commerce::commerce_base()?)?;
    let seeds = crate::wallet_seed::KeyringStore;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let mut at_least = 0u32;
    for _ in 0..5 {
        let begun = begin(&FileLedger, &seeds, market, product_id, title, &origin, at_least, now_ms)?;
        let commitment = commitment_for(&begun, market)?;
        match crate::commerce::digital_order_create(product_id, market.chain_id, token, billing_country, &begun.operation_id, &begun.holder, &begun.inner).await {
            Ok(order) => return Ok(Placed { order, index: begun.index, holder: begun.holder, commitment }),
            // 復元した24語などで、この添字はすでに使われていた。次の添字で作り直す。
            Err(error) if error == "purchase_holder_reused" => { at_least = begun.index + 1; }
            Err(error) => return Err(error),
        }
    }
    Err("purchase_holder_reused".into())
}

/// 検査を通った注文を控えに結ぶ（`paid` なら支払い済みにする）。
pub fn record_order(index: u32, order_id: &str, paid: bool) -> Result<(), String> {
    attach_order(&FileLedger, index, order_id)?;
    if paid { mark_paid(&FileLedger, index, order_id) } else { Ok(()) }
}

fn token_of(order: &Value) -> String {
    str_field(order, "tokenContract").unwrap_or_default().to_owned()
}

#[tauri::command]
pub fn purchase_finish(window: tauri::Webview, index: u32, order_id: String) -> Result<(), String> {
    crate::wallet_native_only(&window)?;
    mark_paid(&FileLedger, index, &order_id)
}

// ------------------------------------------------------------------ 自動の提示

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Unlock { Opened, None, Denied, Unavailable }

impl Unlock {
    pub fn as_str(self) -> &'static str {
        match self { Unlock::Opened => "opened", Unlock::None => "none", Unlock::Denied => "denied", Unlock::Unavailable => "unavailable" }
    }
}

#[allow(async_fn_in_trait)]
pub trait HubApi: Sync {
    /// 本文つきの POST。返すのは HTTP の状態と JSON。
    async fn post(&self, path: &str, body: &Value) -> Result<(u16, Value), String>;
}

pub struct LiveHub(pub String);

impl HubApi for LiveHub {
    async fn post(&self, path: &str, body: &Value) -> Result<(u16, Value), String> {
        let url = reqwest::Url::parse(&format!("{}{}", self.0.trim_end_matches('/'), path)).map_err(|_| "hub_response_unavailable".to_owned())?;
        let assertion = crate::desktop_account::assertion_if_registered(&self.0).await?.ok_or_else(|| "desktop_not_connected".to_owned())?;
        let client = crate::anon_http::shared_client(crate::tor_net::Dest::Hub, std::time::Duration::from_secs(12), true).map_err(|_| "hub_response_unavailable".to_owned())?;
        let response = client.post(url).bearer_auth(assertion).json(body).send().await.map_err(|_| "hub_response_unavailable".to_owned())?;
        let status = response.status().as_u16();
        if status == 401 { return Err("desktop_not_connected".into()); }
        let bytes = response.bytes().await.map_err(|_| "hub_response_unavailable".to_owned())?;
        if bytes.len() > 64 * 1024 { return Err("hub_response_unavailable".into()); }
        Ok((status, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
    }
}

/// 同時に何枚も開いても、確認は1つずつ。2つ目は1つ目の答えを見る。
static UNLOCK_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// 断った origin はこの起動の間は聞き直さない。
static DECLINED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn declined(origin: &str) -> bool {
    DECLINED.lock().map(|set| set.as_ref().is_some_and(|s| s.contains(origin))).unwrap_or(false)
}

fn remember_decline(origin: &str) {
    if let Ok(mut set) = DECLINED.lock() { set.get_or_insert_with(HashSet::new).insert(origin.to_owned()); }
}

/// 開発の `localhost` と `127.0.0.1` は同じハブ。
fn same_origin(a: &str, b: &str) -> bool {
    let fold = |origin: &str| origin.replace("//localhost", "//127.0.0.1");
    fold(a) == fold(b)
}

fn valid_gate_id(gate_id: &str) -> bool {
    !gate_id.is_empty() && gate_id.len() <= 80 && gate_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// 端末の購入の中から、この門が受け付ける商品に合うものを探し、あれば明かして署名し、ハブの確かめに渡す。
/// 合うものが無いとき、ハブへは何も明かさず、聞きもしない。
#[allow(clippy::too_many_arguments)]
pub async fn unlock<N: Net, C: Confirm, H: HubApi>(
    net: &N, confirm: &C, seeds: &dyn SeedStore, origins: &dyn OriginStore, ledger: &dyn Ledger, hub: &H, hub_origin: &str, gate_id: &str, clock: &(dyn Fn() -> u64 + Sync),
) -> Result<Unlock, String> {
    if !valid_gate_id(gate_id) { return Err("purchase_params_invalid".into()); }
    let _once = UNLOCK_LOCK.lock().await;
    let records = { let _guard = LEDGER_LOCK.lock().map_err(|_| "purchase_ledger_unavailable".to_owned())?; ledger.load()?.records };
    if records.is_empty() { return Ok(Unlock::None); }
    if declined(hub_origin) && !origins.approved(hub_origin)? { return Ok(Unlock::None); }

    let (status, body) = hub.post(&format!("/api/client/access-gates/{gate_id}/purchase-challenge"), &json!({})).await?;
    match status {
        200..=299 => {}
        404 => return Ok(Unlock::None),
        429 => return Ok(Unlock::Unavailable),
        _ => return Ok(Unlock::Unavailable),
    }
    let challenge = body.get("challenge").ok_or_else(|| "purchase_challenge_invalid".to_owned())?;
    let invalid = || "purchase_challenge_invalid".to_owned();
    let text = |key: &str| str_field(challenge, key).map(str::to_owned).ok_or_else(invalid);
    let (chain_id, version, expires_at) = (
        challenge.get("chainId").and_then(Value::as_u64).ok_or_else(invalid)?,
        challenge.get("gateVersion").and_then(Value::as_u64).ok_or_else(invalid)?,
        challenge.get("expiresAt").and_then(Value::as_u64).ok_or_else(invalid)?,
    );
    let (challenge_gate, challenge_origin, nonce, sbt) = (text("gateId")?, text("hubOrigin")?, text("nonce")?, lower(&text("sbt")?));
    if challenge_gate != gate_id || !same_origin(&challenge_origin, hub_origin) { return Err("purchase_challenge_invalid".into()); }
    let keys: Vec<String> = challenge.get("productKeys").and_then(Value::as_array).ok_or_else(invalid)?.iter().filter_map(|k| k.as_str().map(lower)).collect();

    let mut matching: Vec<&Record> = records.iter().filter(|r| r.chain_id == chain_id && lower(&r.sbt) == sbt && keys.contains(&lower(&r.product_key))).collect();
    matching.sort_by(|a, b| b.created_ms.cmp(&a.created_ms));
    for record in matching {
        let request = RevealRequest {
            index: record.index, chain_id, sbt: sbt.clone(), product_key: record.product_key.clone(), hub_origin: challenge_origin.clone(),
            gate_id: gate_id.to_owned(), gate_version: version, nonce: nonce.clone(), expires_at,
        };
        let revealed = match purchase_sbt::reveal(net, confirm, seeds, origins, &request, clock).await {
            Ok(value) => value,
            Err(error) if error == "purchase_sbt_not_held" => continue,
            Err(error) if error == "wallet_user_rejected" => { remember_decline(hub_origin); return Ok(Unlock::None); }
            Err(error) => return Err(error),
        };
        let reveal_body = json!({ "nonce": nonce, "productKey": revealed.product_key, "secret": revealed.secret.as_str(), "commitment": revealed.commitment, "signature": revealed.signature });
        let (status, reply) = hub.post(&format!("/api/client/access-gates/{gate_id}/purchase-reveal"), &reveal_body).await?;
        return Ok(match (status, reply.get("outcome").and_then(Value::as_str)) {
            (200..=299, Some("allowed")) => Unlock::Opened,
            (200..=299, Some("denied")) => Unlock::Denied,
            _ => Unlock::Unavailable,
        });
    }
    Ok(Unlock::None)
}

#[tauri::command]
pub async fn purchase_unlock(window: tauri::Webview, app: tauri::AppHandle, gate_id: String) -> Result<String, String> {
    crate::wallet_native_only(&window)?;
    let base = crate::hub_window::hub_url(std::env::var("HUB_APP_URL").ok().as_deref());
    let origin = origin_of(&base)?;
    let origins = purchase_sbt::FileOrigins(purchase_sbt::origins_path());
    let outcome = unlock(
        &crate::wallet_net::Live, &crate::wallet_confirm::NativeDialog(&app), &crate::wallet_seed::KeyringStore, &origins, &FileLedger, &LiveHub(base), &origin, &gate_id,
        &purchase_sbt::now_secs,
    ).await?;
    Ok(outcome.as_str().to_owned())
}

// ------------------------------------------------------------------ 売り手の返金（V4 の refundErc20。V3 と同じ ABI）

/// 全額返金で売り手の財布が送る2つの呼び出しを、署名の前に照らす（ウェブの v3RefundCallsAreSafe と同じ約束に、
/// 呼び先・送り主・額・返金する人を足したもの）。外れたら何も渡さない。呼び先は、その鎖の行の V4（Fuji は旧 V3 も）だけ。
pub fn vet_refund(mainnet: Option<(&'static str, &'static str)>, refund: &Value, order_id: &str, chain_id: u64, wallet: &str) -> Result<Value, String> {
    let bad = || "purchase_refund_mismatch".to_owned();
    let market = market_in(mainnet, chain_id).map_err(|_| bad())?;
    if str_field(refund, "orderId") != Some(order_id) { return Err(bad()); }
    let contract = str_field(refund, "contractAddress").map(lower).ok_or_else(bad)?;
    if !refund_payments(&market).contains(&contract.as_str()) || str_field(refund, "sender").map(lower).as_deref() != Some(wallet) { return Err(bad()); }
    let amount_text = str_field(refund, "amountAtomic").ok_or_else(bad)?;
    if amount_text.len() > 38 || !amount_text.bytes().all(|b| b.is_ascii_digit()) || amount_text.starts_with('0') { return Err(bad()); }
    let amount: u128 = amount_text.parse().map_err(|_| bad())?;
    let approval = refund.get("approval").ok_or_else(bad)?;
    let token = str_field(approval, "tokenContract").map(lower).filter(|t| is_hex(t, 20)).ok_or_else(bad)?;
    let approval_data = str_field(approval, "data").map(lower).ok_or_else(bad)?;
    if approval_data != approve_data(&contract, amount) { return Err(bad()); }
    // refundErc20((payer,seller,asset,gross,commitment),(orderId,refundId,refunder,amount,deadline),bytes)
    let data = str_field(refund, "data").map(lower).ok_or_else(bad)?;
    let selector = keccak_selector("refundErc20((address,address,address,uint256,bytes32),(bytes32,bytes32,address,uint256,uint48),bytes)");
    let body = data.strip_prefix("0x").ok_or_else(bad)?;
    if body.len() != (4 + 32 * 10 + 32 + 32 + 96) * 2 || !body.bytes().all(|b| b.is_ascii_hexdigit()) || !body.starts_with(&selector) { return Err(bad()); }
    let word = |i: usize| body[8 + i * 64..8 + (i + 1) * 64].to_owned();
    if word(10) != format!("{:064x}", 0x160) || word(11) != format!("{:064x}", 65) { return Err(bad()); }
    if word_address(&word(1)).as_deref() != Some(wallet) || word_address(&word(2)).as_deref() != Some(token.as_str())
        || word_u128(&word(3)) != Some(amount) || word_address(&word(7)).as_deref() != Some(wallet) || word_u128(&word(8)) != Some(amount) { return Err(bad()); }
    Ok(json!({
        "orderId": order_id, "chainId": chain_id, "contract": contract, "amountAtomic": amount_text,
        "expiresAt": str_field(refund, "expiresAt").unwrap_or_default(),
        "approval": { "to": token, "data": approval_data }, "refund": { "to": contract, "data": data },
    }))
}

#[tauri::command]
pub async fn purchase_v3_refund_prepare(window: tauri::Webview, order_id: String) -> Result<Value, String> {
    crate::wallet_native_only(&window)?;
    if !canonical_uuid(&order_id) { return Err("purchase_params_invalid".into()); }
    let wallet = lower(&crate::desktop_wallet::wallet_address()?);
    let detail = crate::commerce::seller_order_detail(&order_id).await?;
    let order = detail.get("order").ok_or_else(|| "purchase_refund_mismatch".to_owned())?;
    if str_field(order, "id") != Some(order_id.as_str()) || str_field(order, "status") != Some("paid") { return Err("purchase_refund_mismatch".into()); }
    let chain_id = order.get("chainId").and_then(Value::as_u64).ok_or_else(|| "purchase_refund_mismatch".to_owned())?;
    let refund = crate::commerce::seller_v3_refund_request(&order_id).await?;
    vet_refund(crate::p2p_market_pins::MAINNET_MARKET, &refund, &order_id, chain_id, &wallet)
}

// ------------------------------------------------------------------ seller refund through HubAuthorizedRefundV1 (partial or full)

/// HubAuthorizedRefundV1 on Fuji (deployments/avalanche-fuji). Mainnet comes from `p2p_market_pins::MAINNET_AUTHORIZED_REFUND`.
const FUJI_AUTHORIZED_REFUND: &str = "0x5f102fce4a7d80f3bc3252e6276087f44f8af1bb";

fn authorized_refund_in(mainnet: Option<&'static str>, chain_id: u64) -> Result<&'static str, String> {
    match chain_id {
        FUJI_CHAIN_ID => Ok(FUJI_AUTHORIZED_REFUND),
        MAINNET_CHAIN_ID => match mainnet {
            Some(address) if pin_filled(address) => Ok(address),
            _ => Err("purchase_chain_unsupported".to_owned()),
        },
        _ => Err("purchase_chain_unsupported".to_owned()),
    }
}

/// Commerce's `authorizedRefund` (approve + `refundErc20` on the pinned refund contract + the `revokeIfFullyRefunded` call that
/// follows a completing refund) checked before the seller wallet signs anything. Every call goes to a pinned contract
/// (refund contract, token, V4 payment); the seller is the payer of the amount and the refunder; the refund calldata
/// carries the V4 settlement contract, the paid total and the cumulative total, so the revoke is only allowed when
/// the cumulative total equals the paid total, and its words must repeat the same payer, seller, asset, gross and order key.
/// `buyer` is the order's buyer wallet when the order detail has one. Anything off: `purchase_refund_mismatch`, nothing handed over.
#[allow(clippy::too_many_arguments)]
pub fn vet_authorized_refund(
    mainnet: Option<(&'static str, &'static str)>, mainnet_refund: Option<&'static str>, refund: &Value, order_id: &str, chain_id: u64, wallet: &str, buyer: Option<&str>,
) -> Result<Value, String> {
    let bad = || "purchase_refund_mismatch".to_owned();
    let market = market_in(mainnet, chain_id).map_err(|_| bad())?;
    let pinned = authorized_refund_in(mainnet_refund, chain_id).map_err(|_| bad())?;
    if str_field(refund, "orderId") != Some(order_id) { return Err(bad()); }
    let contract = str_field(refund, "contractAddress").map(lower).ok_or_else(bad)?;
    if contract != pinned || str_field(refund, "sender").map(lower).as_deref() != Some(wallet) { return Err(bad()); }
    let digits = |text: &str| !text.is_empty() && text.len() <= 38 && text.bytes().all(|b| b.is_ascii_digit()) && !text.starts_with('0');
    let amount_text = str_field(refund, "amountAtomic").filter(|t| digits(t)).ok_or_else(bad)?;
    let amount: u128 = amount_text.parse().map_err(|_| bad())?;
    let cumulative_text = str_field(refund, "cumulativeRefundedAfterAtomic").filter(|t| digits(t)).ok_or_else(bad)?;
    let cumulative: u128 = cumulative_text.parse().map_err(|_| bad())?;
    let approval = refund.get("approval").ok_or_else(bad)?;
    let token = str_field(approval, "tokenContract").map(lower).filter(|t| is_hex(t, 20)).ok_or_else(bad)?;
    let approval_data = str_field(approval, "data").map(lower).ok_or_else(bad)?;
    if approval_data != approve_data(&contract, amount) { return Err(bad()); }
    // refundErc20((orderId,refundId,payer,refunder,asset,amount,settlementContract,originalPaidAmount,cumulativeRefundedAfter,deadline),bytes)
    let data = str_field(refund, "data").map(lower).ok_or_else(bad)?;
    let selector = keccak_selector("refundErc20((bytes32,bytes32,address,address,address,uint256,address,uint256,uint256,uint48),bytes)");
    let body = data.strip_prefix("0x").ok_or_else(bad)?;
    if body.len() != (4 + 32 * 10 + 32 + 32 + 96) * 2 || !body.bytes().all(|b| b.is_ascii_hexdigit()) || !body.starts_with(&selector) { return Err(bad()); }
    let word = |i: usize| body[8 + i * 64..8 + (i + 1) * 64].to_owned();
    if word(10) != format!("{:064x}", 0x160) || word(11) != format!("{:064x}", 65) { return Err(bad()); }
    let payer = word_address(&word(2)).ok_or_else(bad)?;
    let gross = word_u128(&word(7)).ok_or_else(bad)?;
    if word_address(&word(3)).as_deref() != Some(wallet) || word_address(&word(4)).as_deref() != Some(token.as_str())
        || word_u128(&word(5)) != Some(amount) || word_address(&word(6)).as_deref() != Some(market.payment)
        || word_u128(&word(8)) != Some(cumulative) || payer == wallet || payer == contract || payer == market.payment || payer == token
        || amount == 0 || amount > cumulative || cumulative > gross { return Err(bad()); }
    if let Some(buyer) = buyer { if lower(buyer) != payer { return Err(bad()); } }
    let expires = str_field(refund, "expiresAt").and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok()).ok_or_else(bad)?;
    if word_u128(&word(9)) != u128::try_from(expires.timestamp()).ok() { return Err(bad()); }
    let order_key = format!("0x{}", word(0));
    let revoke = match (cumulative == gross, refund.get("revokeAfter").filter(|v| !v.is_null())) {
        (false, None) => Value::Null,
        (true, Some(call)) => {
            let to = str_field(call, "to").map(lower).ok_or_else(bad)?;
            let call_data = str_field(call, "data").map(lower).ok_or_else(bad)?;
            // The commitment word is the order's own binding (the contract checks it); every other word is held to the refund above.
            if to != market.payment || call_data.len() != 2 + (4 + 32 * 6) * 2 || !call_data.is_char_boundary(2 + 8 + 4 * 64 + 64) { return Err(bad()); }
            let commitment = format!("0x{}", &call_data[2 + 8 + 4 * 64..2 + 8 + 5 * 64]);
            let checked = vet_revoke(&market, &call_data, &payer, wallet, &token, gross, &commitment, &order_key).map_err(|_| bad())?;
            json!({ "to": checked.to, "data": checked.data })
        }
        _ => return Err(bad()),
    };
    Ok(json!({
        "orderId": order_id, "chainId": chain_id, "contract": contract, "amountAtomic": amount_text,
        "expiresAt": str_field(refund, "expiresAt").unwrap_or_default(),
        "approval": { "to": token, "data": approval_data }, "refund": { "to": contract, "data": data }, "revoke": revoke,
    }))
}

/// Partial or full refund of a V4 order. `amount_atomic` None refunds the remainder. Returns the vetted plan; the window sends
/// approve, refund and (when the refund completes the order) revoke through `wallet_send_contract`, one confirmation each.
#[tauri::command]
pub async fn purchase_v4_refund_prepare(window: tauri::Webview, order_id: String, amount_atomic: Option<String>) -> Result<Value, String> {
    crate::wallet_native_only(&window)?;
    if !canonical_uuid(&order_id) { return Err("purchase_params_invalid".into()); }
    if let Some(amount) = &amount_atomic {
        if amount.is_empty() || amount.len() > 38 || !amount.bytes().all(|b| b.is_ascii_digit()) || amount.starts_with('0') { return Err("purchase_params_invalid".into()); }
    }
    let wallet = lower(&crate::desktop_wallet::wallet_address()?);
    let detail = crate::commerce::seller_order_detail(&order_id).await?;
    let order = detail.get("order").ok_or_else(|| "purchase_refund_mismatch".to_owned())?;
    if str_field(order, "id") != Some(order_id.as_str()) || !matches!(str_field(order, "status"), Some("paid" | "partially_refunded")) { return Err("purchase_refund_mismatch".into()); }
    let chain_id = order.get("chainId").and_then(Value::as_u64).ok_or_else(|| "purchase_refund_mismatch".to_owned())?;
    let refund = crate::commerce::seller_v4_refund_request(&order_id, amount_atomic.as_deref()).await?;
    if let Some(wanted) = &amount_atomic { if str_field(&refund, "amountAtomic") != Some(wanted.as_str()) { return Err("purchase_refund_mismatch".into()); } }
    vet_authorized_refund(
        crate::p2p_market_pins::MAINNET_MARKET, crate::p2p_market_pins::MAINNET_AUTHORIZED_REFUND, &refund, &order_id, chain_id, &wallet,
        str_field(order, "buyerWallet"),
    )
}
/// V4 の `revokeIfFullyRefunded((payer,seller,asset,gross,commitment), bytes32 orderId)`（誰でも呼べる。返金が済んだ注文の
/// 購入の証を取り消す）の calldata を、送る前に1語ずつ照らす。組は注文そのもの（買い手・売り手・通貨・額・商品の約束）、
/// 末尾の語は契約が持つ注文ID。呼び先は `market.payment` だけ。外れたら `purchase_revoke_mismatch`。
#[allow(clippy::too_many_arguments)]
pub fn vet_revoke(market: &Market, data: &str, payer: &str, seller: &str, asset: &str, gross: u128, commitment: &str, order_key: &str) -> Result<Call, String> {
    let bad = || "purchase_revoke_mismatch".to_owned();
    let selector = keccak_selector("revokeIfFullyRefunded((address,address,address,uint256,bytes32),bytes32)");
    let data = lower(data);
    let body = data.strip_prefix("0x").ok_or_else(bad)?;
    if body.len() != (4 + 32 * 6) * 2 || !body.bytes().all(|b| b.is_ascii_hexdigit()) || !body.starts_with(&selector) { return Err(bad()); }
    let word = |i: usize| &body[8 + i * 64..8 + (i + 1) * 64];
    if word_address(word(0)).as_deref() != Some(payer) || word_address(word(1)).as_deref() != Some(seller) || word_address(word(2)).as_deref() != Some(asset)
        || word_u128(word(3)) != Some(gross) || format!("0x{}", word(4)) != lower(commitment) || format!("0x{}", word(5)) != lower(order_key)
    { return Err(bad()); }
    Ok(Call { to: market.payment.to_owned(), data })
}

#[cfg(test)]
#[path = "purchase_checkout_tests.rs"]
mod purchase_checkout_tests;
