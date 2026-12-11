//! 端末ウォレットの Stellar（XLM と Circle の USDC の送受信、USDC のトラストライン追加）。
//! 仕様: docs/hub-desktop-wallet/MAJOR_CHAINS.md 段2。鍵は SEP-0005（m/44'/148'/0'、SLIP-0010 ed25519）。
//! 取引（XDR）は自前で組む。読み取りは公開の Horizon 2つ（SDF・Lobstr）で照合する。
//! path payment・オファー・DEX は扱わない。トラストラインの追加は、送金とは別の、明示した操作。

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::wallet_confirm::{dialog_text, Confirm};
use crate::wallet_net::{agree, format_units, Net};
use crate::wallet_seed::{seed_bytes, slip10_ed25519, SeedStore};

const BASES: [&str; 2] = ["https://horizon.stellar.org", "https://horizon.stellar.lobstr.co"];
const DECIMALS: u32 = 7;
const NETWORK_PASSPHRASE: &str = "Public Global Stellar Network ; September 2015";
/// Circle の USDC（circle.com の stellar.toml に載っている発行者）。
pub const USDC_ISSUER: &str = "GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN";
const MAX_STROOPS: i64 = i64::MAX;
const MAX_FEE: u64 = 1_000_000;
const TIME_WINDOW_SECS: u64 = 300;
const MAX_MEMO_TEXT: usize = 28;

// ------------------------------------------------------------------ 鍵とアドレス（strkey）

fn derive(seed: &[u8]) -> Result<SigningKey, String> {
    let secret = slip10_ed25519(seed, &[44, 148, 0])?;
    let bytes: [u8; 32] = secret.0.as_slice().try_into().map_err(|_| "wallet_derive_failed".to_owned())?;
    Ok(SigningKey::from_bytes(&bytes))
}

fn crc16_xmodem(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for byte in data {
        crc ^= u16::from(*byte) << 8;
        for _ in 0..8 { crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 }; }
    }
    crc
}

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

fn base32_encode(data: &[u8]) -> String {
    let (mut out, mut acc, mut bits) = (String::new(), 0u32, 0u32);
    for byte in data {
        acc = (acc << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 { bits -= 5; out.push(B32[((acc >> bits) & 31) as usize] as char); }
    }
    if bits > 0 { out.push(B32[((acc << (5 - bits)) & 31) as usize] as char); }
    out
}

fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0u32);
    for c in text.bytes() {
        let value = B32.iter().position(|x| *x == c)? as u32;
        acc = (acc << 5) | value;
        bits += 5;
        if bits >= 8 { bits -= 8; out.push(((acc >> bits) & 0xff) as u8); }
    }
    // 余りのビットは0であること（正規の符号化）。
    if acc & ((1 << bits) - 1) != 0 { return None; }
    Some(out)
}

/// 公開鍵の G… アドレス（バージョン 6 << 3）。
fn encode_address(public: &[u8; 32]) -> String {
    let mut payload = vec![6 << 3];
    payload.extend_from_slice(public);
    let crc = crc16_xmodem(&payload);
    payload.extend(crc.to_le_bytes());
    base32_encode(&payload)
}

/// G… の普通のアドレスだけを受ける。M…（多重化）・S…（秘密鍵）・ほかのチェーンのアドレスは断る。
fn parse_address(text: &str) -> Result<[u8; 32], String> {
    let bad = || "wallet_params_invalid".to_owned();
    let text = text.trim();
    if text.len() != 56 || !text.starts_with('G') { return Err(bad()); }
    let bytes = base32_decode(text).ok_or_else(bad)?;
    if bytes.len() != 35 || bytes[0] != 6 << 3 { return Err(bad()); }
    if crc16_xmodem(&bytes[..33]).to_le_bytes() != [bytes[33], bytes[34]] { return Err(bad()); }
    bytes[1..33].try_into().map_err(|_| bad())
}

fn with_key<T>(store: &dyn SeedStore, f: impl FnOnce(&SigningKey) -> Result<T, String>) -> Result<T, String> {
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    f(&key)
}

// ------------------------------------------------------------------ XDR

fn u32_be(value: u32, out: &mut Vec<u8>) { out.extend(value.to_be_bytes()); }
fn i64_be(value: i64, out: &mut Vec<u8>) { out.extend(value.to_be_bytes()); }
fn u64_be(value: u64, out: &mut Vec<u8>) { out.extend(value.to_be_bytes()); }

/// 長さつきの可変長（4バイトに揃える）。
fn xdr_opaque(bytes: &[u8], out: &mut Vec<u8>) {
    u32_be(bytes.len() as u32, out);
    out.extend_from_slice(bytes);
    out.extend(vec![0u8; (4 - bytes.len() % 4) % 4]);
}

fn account_id(key: &[u8; 32], out: &mut Vec<u8>) { u32_be(0, out); out.extend_from_slice(key); }
fn muxed(key: &[u8; 32], out: &mut Vec<u8>) { u32_be(0, out); out.extend_from_slice(key); }

#[derive(Clone, Debug, PartialEq)]
enum Memo { None, Text(String), Id(u64) }

#[derive(Clone, Debug, PartialEq)]
enum Asset { Native, Usdc }

fn asset_xdr(asset: &Asset, issuer: &[u8; 32], out: &mut Vec<u8>) {
    match asset {
        Asset::Native => u32_be(0, out),
        Asset::Usdc => { u32_be(1, out); out.extend_from_slice(b"USDC"); account_id(issuer, out); }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Operation {
    CreateAccount { destination: [u8; 32], starting_balance: i64 },
    Payment { destination: [u8; 32], asset: Asset, amount: i64 },
    ChangeTrust { asset: Asset, limit: i64 },
}

struct Transaction { source: [u8; 32], fee: u32, sequence: i64, max_time: u64, memo: Memo, operation: Operation }

fn usdc_issuer() -> [u8; 32] { parse_address(USDC_ISSUER).unwrap_or([0; 32]) }

impl Transaction {
    fn xdr(&self) -> Vec<u8> {
        let mut out = Vec::new();
        muxed(&self.source, &mut out);
        u32_be(self.fee, &mut out);
        i64_be(self.sequence, &mut out);
        // 条件: 時間の範囲（最小 0、最大は指定）。
        u32_be(1, &mut out);
        u64_be(0, &mut out);
        u64_be(self.max_time, &mut out);
        match &self.memo {
            Memo::None => u32_be(0, &mut out),
            Memo::Text(text) => { u32_be(1, &mut out); xdr_opaque(text.as_bytes(), &mut out); }
            Memo::Id(id) => { u32_be(2, &mut out); u64_be(*id, &mut out); }
        }
        u32_be(1, &mut out); // 操作は1つだけ
        u32_be(0, &mut out); // 操作の source なし
        match &self.operation {
            Operation::CreateAccount { destination, starting_balance } => { u32_be(0, &mut out); account_id(destination, &mut out); i64_be(*starting_balance, &mut out); }
            Operation::Payment { destination, asset, amount } => { u32_be(1, &mut out); muxed(destination, &mut out); asset_xdr(asset, &usdc_issuer(), &mut out); i64_be(*amount, &mut out); }
            Operation::ChangeTrust { asset, limit } => { u32_be(6, &mut out); asset_xdr(asset, &usdc_issuer(), &mut out); i64_be(*limit, &mut out); }
        }
        u32_be(0, &mut out); // ext
        out
    }

    fn hash(&self) -> [u8; 32] {
        let mut payload: Vec<u8> = Sha256::digest(NETWORK_PASSPHRASE.as_bytes()).to_vec();
        u32_be(2, &mut payload); // ENVELOPE_TYPE_TX
        payload.extend(self.xdr());
        Sha256::digest(&payload).into()
    }

    fn envelope(&self, key: &SigningKey) -> (String, String) {
        let hash = self.hash();
        let signature = key.sign(&hash).to_bytes();
        let mut out = Vec::new();
        u32_be(2, &mut out);
        out.extend(self.xdr());
        u32_be(1, &mut out);
        out.extend_from_slice(&key.verifying_key().to_bytes()[28..]);
        xdr_opaque(&signature, &mut out);
        (hex(&hash), B64.encode(out))
    }
}

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

// ------------------------------------------------------------------ 読み取り

#[derive(Debug, PartialEq, Clone)]
struct Account {
    sequence: i64,
    native: i64,
    selling_native: i64,
    subentries: i64,
    sponsoring: i64,
    sponsored: i64,
    /// USDC のトラストラインがあるとき、(残高, 上限)。
    usdc: Option<(i64, i64)>,
    memo_required: bool,
}

fn stroops(text: &str) -> Result<i64, String> {
    let bad = || "rpc_bad_response".to_owned();
    let (whole, frac) = text.split_once('.').ok_or_else(bad)?;
    if frac.len() != 7 || !frac.bytes().all(|b| b.is_ascii_digit()) || whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) { return Err(bad()); }
    whole.parse::<i64>().ok().and_then(|w| w.checked_mul(10_000_000)).and_then(|w| w.checked_add(frac.parse::<i64>().ok()?)).ok_or_else(bad)
}

async fn account_state<N: Net>(net: &N, base: &str, address: &str) -> Result<Option<Account>, String> {
    let bad = || "rpc_bad_response".to_owned();
    let value = match net.get_json(&format!("{base}/accounts/{address}")).await {
        Ok(value) => value,
        Err(error) if error.starts_with("rpc_status_404") => return Ok(None),
        Err(error) => return Err(error),
    };
    if value.get("account_id").and_then(Value::as_str) != Some(address) { return Err(bad()); }
    let int = |key: &str| value.get(key).and_then(Value::as_i64).ok_or_else(bad);
    let (mut native, mut selling, mut usdc) = (None, 0i64, None);
    for balance in value.get("balances").and_then(Value::as_array).ok_or_else(bad)? {
        let kind = balance.get("asset_type").and_then(Value::as_str).ok_or_else(bad)?;
        let amount = stroops(balance.get("balance").and_then(Value::as_str).ok_or_else(bad)?)?;
        if kind == "native" {
            native = Some(amount);
            selling = stroops(balance.get("selling_liabilities").and_then(Value::as_str).ok_or_else(bad)?)?;
        } else if balance.get("asset_code").and_then(Value::as_str) == Some("USDC") && balance.get("asset_issuer").and_then(Value::as_str) == Some(USDC_ISSUER) {
            usdc = Some((amount, stroops(balance.get("limit").and_then(Value::as_str).ok_or_else(bad)?)?));
        }
    }
    // SEP-0029: 口座のデータ config.memo_required が "1" のときはメモが必要。
    let memo_required = value.get("data").and_then(|d| d.get("config.memo_required")).and_then(Value::as_str) == Some("MQ==");
    Ok(Some(Account {
        sequence: value.get("sequence").and_then(Value::as_str).and_then(|s| s.parse::<i64>().ok()).ok_or_else(bad)?,
        native: native.ok_or_else(bad)?, selling_native: selling,
        subentries: int("subentry_count")?, sponsoring: int("num_sponsoring")?, sponsored: int("num_sponsored")?,
        usdc, memo_required,
    }))
}

/// 基本の予約額（stroops）と、いまの手数料の目安（stroops）。
async fn network_state<N: Net>(net: &N, base: &str) -> Result<(i64, u64), String> {
    let bad = || "rpc_bad_response".to_owned();
    let ledgers = net.get_json(&format!("{base}/ledgers?order=desc&limit=1")).await?;
    let reserve = ledgers.get("_embedded").and_then(|e| e.get("records")).and_then(Value::as_array).and_then(|r| r.first())
        .and_then(|l| l.get("base_reserve_in_stroops")).and_then(Value::as_i64).ok_or_else(bad)?;
    let stats = net.get_json(&format!("{base}/fee_stats")).await?;
    let text = |path: &[&str]| -> Result<u64, String> {
        let mut v = &stats;
        for key in path { v = v.get(*key).ok_or_else(bad)?; }
        v.as_str().and_then(|s| s.parse::<u64>().ok()).ok_or_else(bad)
    };
    let fee = text(&["last_ledger_base_fee"])?.max(text(&["fee_charged", "p50"])?);
    Ok((reserve, fee))
}

/// 使えない額（stroops）: (2 + 持ち物 + 後援した分 − 後援された分) × 基本予約額 + 売り注文の拘束分。
fn reserve_of(account: &Account, base: i64) -> Result<i64, String> {
    let count = 2i64.checked_add(account.subentries).and_then(|v| v.checked_add(account.sponsoring)).and_then(|v| v.checked_sub(account.sponsored)).ok_or("wallet_params_invalid")?;
    count.max(0).checked_mul(base).and_then(|v| v.checked_add(account.selling_native)).ok_or_else(|| "wallet_params_invalid".to_owned())
}

pub async fn account<N: Net>(_net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    with_key(store, |key| Ok(json!({ "address": encode_address(&key.verifying_key().to_bytes()) })))
}

pub async fn balance<N: Net>(net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    let address = with_key(store, |key| Ok(encode_address(&key.verifying_key().to_bytes())))?;
    let [first, second] = BASES;
    let state = agree(account_state(net, first, &address).await, account_state(net, second, &address).await)?;
    let (base_a, _) = network_state(net, first).await?;
    let (base_b, _) = network_state(net, second).await?;
    if base_a != base_b { return Err("wallet_providers_disagree".into()); }
    Ok(match state {
        None => json!({ "xlm": "0", "reserve": "0", "usdc": null, "exists": false }),
        Some(account) => json!({
            "xlm": account.native.to_string(), "reserve": reserve_of(&account, base_a)?.to_string(), "exists": true,
            "usdc": account.usdc.map(|(amount, _)| amount.to_string()),
        }),
    })
}

fn parse_memo(text: Option<&str>) -> Result<Memo, String> {
    match text.map(str::trim) {
        None | Some("") => Ok(Memo::None),
        Some(t) if t.bytes().all(|b| b.is_ascii_digit()) && t.len() <= 20 && !t.starts_with('0') || t == "0" => t.parse::<u64>().map(Memo::Id).map_err(|_| "wallet_params_invalid".to_owned()),
        Some(t) if t.len() <= MAX_MEMO_TEXT && !t.chars().any(|c| c.is_control() || crate::wallet_confirm::is_format_char(c)) => Ok(Memo::Text(t.to_owned())),
        _ => Err("wallet_params_invalid".into()),
    }
}

fn memo_line(memo: &Memo) -> Option<String> {
    match memo { Memo::None => None, Memo::Text(t) => Some(format!("メモ（文字）: {t}")), Memo::Id(id) => Some(format!("メモ（番号）: {id}")) }
}

async fn submit<N: Net>(net: &N, envelope: &str, expected: &str) -> Result<(), String> {
    let body = format!("tx={}", envelope.replace('+', "%2B").replace('/', "%2F").replace('=', "%3D"));
    let mut last = "rpc_unreachable".to_owned();
    let mut accepted = false;
    for base in BASES {
        match net.post_text(&format!("{base}/transactions"), &body).await {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(v) if v.get("hash").and_then(Value::as_str) == Some(expected) && v.get("successful").and_then(Value::as_bool) != Some(false) => accepted = true,
                _ => last = "rpc_bad_response".to_owned(),
            },
            Err(error) => last = error,
        }
    }
    if accepted { Ok(()) } else { Err(last) }
}

async fn read_both<N: Net>(net: &N, address: &str) -> Result<Option<Account>, String> {
    let [first, second] = BASES;
    agree(account_state(net, first, address).await, account_state(net, second, address).await)
}

async fn shared_network<N: Net>(net: &N) -> Result<(i64, u64), String> {
    let [first, second] = BASES;
    let (a, b) = (network_state(net, first).await?, network_state(net, second).await?);
    if a.0 != b.0 { return Err("wallet_providers_disagree".into()); }
    let fee = a.1.max(b.1);
    if fee == 0 || fee > MAX_FEE { return Err("wallet_xlm_fee_too_high".into()); }
    Ok((a.0, fee))
}

/// 送金。`asset` は `None`（XLM）か `Some("USDC")`。`amount` は 1e-7 単位の10進文字列。`memo` は文字（28バイトまで）か数字。
pub async fn send<N: Net, C: Confirm>(net: &N, confirm: &C, store: &dyn SeedStore, to: &str, asset: Option<&str>, amount: &str, memo: Option<&str>, now_secs: u64) -> Result<Value, String> {
    let destination = parse_address(to)?;
    let amount = amount.parse::<i64>().ok().filter(|v| *v > 0 && v.to_string() == amount && *v <= MAX_STROOPS).ok_or("wallet_params_invalid")?;
    let memo = parse_memo(memo)?;
    let usdc = match asset { None => false, Some("USDC") => true, _ => return Err("wallet_xlm_asset_unknown".into()) };
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    let source = key.verifying_key().to_bytes();
    if source == destination { return Err("wallet_params_invalid".into()); }
    let (from_text, to_text) = (encode_address(&source), encode_address(&destination));
    let mine = read_both(net, &from_text).await?.ok_or("wallet_xlm_insufficient_funds")?;
    let (base, fee) = shared_network(net).await?;
    let dest = read_both(net, &to_text).await?;
    let reserve = reserve_of(&mine, base)?;
    let spendable = mine.native.saturating_sub(reserve);
    let fee_i = i64::try_from(fee).map_err(|_| "wallet_params_invalid".to_owned())?;
    let mut extra = vec![format!("予約額: {} XLM（この分は使えません）", format_units(reserve as u128, DECIMALS))];

    let operation = if usdc {
        let (have, _) = mine.usdc.ok_or("wallet_xlm_no_trustline")?;
        if amount > have { return Err("wallet_xlm_insufficient_funds".into()); }
        let Some(d) = &dest else { return Err("wallet_xlm_destination_unfunded".into()) };
        let Some((dest_have, dest_limit)) = d.usdc else { return Err("wallet_xlm_destination_no_trustline".into()) };
        // 宛先のトラストラインの残り枠（上限 − 残高）が送る額に足りないと、取引は失敗する。
        if dest_limit.saturating_sub(dest_have) < amount { return Err("wallet_xlm_destination_limit_exceeded".into()); }
        if spendable < fee_i { return Err("wallet_xlm_insufficient_funds".into()); }
        Operation::Payment { destination, asset: Asset::Usdc, amount }
    } else {
        if spendable < amount.saturating_add(fee_i) { return Err("wallet_xlm_insufficient_funds".into()); }
        match &dest {
            None => {
                // まだ無い口座には CreateAccount で作る。開始残高が最低の予約額（基本×2）に満たないと失敗する。
                if amount < base.saturating_mul(2) { return Err("wallet_xlm_amount_below_reserve".into()); }
                extra.push(format!("宛先は未使用の口座です。この送金で作られます（最低 {} XLM）", format_units(base.saturating_mul(2) as u128, DECIMALS)));
                Operation::CreateAccount { destination, starting_balance: amount }
            }
            Some(_) => Operation::Payment { destination, asset: Asset::Native, amount },
        }
    };
    if let Some(d) = &dest {
        if d.memo_required && memo == Memo::None { return Err("wallet_xlm_memo_required".into()); }
    }
    if let Some(line) = memo_line(&memo) { extra.push(line); }
    let symbol = if usdc { "USDC" } else { "XLM" };
    let started = std::time::Instant::now();
    let (summary, detail) = dialog_text(
        &format!("{symbol}を送ります"), "Stellar", true, &to_text,
        &format!("{} {symbol}", format_units(amount as u128, DECIMALS)),
        &format!("{} XLM", format_units(u128::from(fee), DECIMALS)), &extra,
    );
    if !confirm.confirm(&summary, &detail).await? { return Err("wallet_declined".into()); }

    let again = read_both(net, &from_text).await?.ok_or("wallet_xlm_insufficient_funds")?;
    // 窓を開いていた間に、宛先が変わっていないこと（作られた・トラストラインや枠が変わった）。窓に出した値は同じ変数から組む。
    let dest_now = read_both(net, &to_text).await?;
    let unchanged = match (&dest, &dest_now) {
        (None, None) => true,
        (Some(before), Some(after)) => before.memo_required == after.memo_required && (!usdc || after.usdc.is_some_and(|(have, limit)| limit.saturating_sub(have) >= amount)),
        _ => false,
    };
    if !unchanged { return Err("wallet_xlm_changed_after_approval".into()); }
    let now_secs = now_secs.saturating_add(started.elapsed().as_secs());
    let tx = Transaction { source, fee: u32::try_from(fee).map_err(|_| "wallet_params_invalid".to_owned())?, sequence: again.sequence.checked_add(1).ok_or("wallet_params_invalid")?, max_time: now_secs + TIME_WINDOW_SECS, memo, operation };
    let (hash, envelope) = tx.envelope(&key);
    submit(net, &envelope, &hash).await?;
    Ok(json!({ "txid": hash }))
}

/// USDC のトラストラインを足す。送金とは別の、明示した操作（口座の予約額が 0.5 XLM 増える）。
pub async fn add_usdc_trustline<N: Net, C: Confirm>(net: &N, confirm: &C, store: &dyn SeedStore, now_secs: u64) -> Result<Value, String> {
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    let source = key.verifying_key().to_bytes();
    let from_text = encode_address(&source);
    let mine = read_both(net, &from_text).await?.ok_or("wallet_xlm_insufficient_funds")?;
    if mine.usdc.is_some() { return Err("wallet_xlm_trustline_exists".into()); }
    let (base, fee) = shared_network(net).await?;
    let fee_i = i64::try_from(fee).map_err(|_| "wallet_params_invalid".to_owned())?;
    // 新しい持ち物が1つ増えるので、予約額が基本の1つ分増える。
    let after = reserve_of(&Account { subentries: mine.subentries + 1, ..mine.clone() }, base)?;
    if mine.native < after.saturating_add(fee_i) { return Err("wallet_xlm_insufficient_funds".into()); }
    let extra = vec![
        format!("Circle の USDC（発行者 {USDC_ISSUER}）を受け取れるようにします"),
        format!("予約額が {} XLM 増えます（合計 {} XLM）", format_units(base as u128, DECIMALS), format_units(after as u128, DECIMALS)),
    ];
    let (summary, detail) = dialog_text("USDC のトラストラインを足します", "Stellar", true, &from_text, "0", &format!("{} XLM", format_units(u128::from(fee), DECIMALS)), &extra);
    if !confirm.confirm(&summary, &detail).await? { return Err("wallet_declined".into()); }
    let again = read_both(net, &from_text).await?.ok_or("wallet_xlm_insufficient_funds")?;
    let tx = Transaction { source, fee: u32::try_from(fee).map_err(|_| "wallet_params_invalid".to_owned())?, sequence: again.sequence.checked_add(1).ok_or("wallet_params_invalid")?, max_time: now_secs + TIME_WINDOW_SECS, memo: Memo::None, operation: Operation::ChangeTrust { asset: Asset::Usdc, limit: MAX_STROOPS } };
    let (hash, envelope) = tx.envelope(&key);
    submit(net, &envelope, &hash).await?;
    Ok(json!({ "txid": hash }))
}

#[cfg(test)]
mod wallet_xlm_tests {
    use super::*;
    use crate::wallet_confirm::Answer;
    use crate::wallet_seed::{MemStore, TEST_WORDS_12};
    use std::sync::Mutex;

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    /// SEP-0005 の公開された試験データ（最初の例、口座 0）。
    #[test]
    fn wallet_xlm_sep0005_vector_and_address_checks() {
        let mnemonic = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, "illness spike retreat truth genius clock brain pass fit cave bargain toe").unwrap();
        let key = derive(&mnemonic.to_seed("")).unwrap();
        assert_eq!(encode_address(&key.verifying_key().to_bytes()), "GDRXE2BQUC3AZNPVFSCEZ76NJ3WWL25FYFK6RGZGIEKWE4SOOHSUJUJ6");
        assert_eq!(parse_address("GDRXE2BQUC3AZNPVFSCEZ76NJ3WWL25FYFK6RGZGIEKWE4SOOHSUJUJ6").unwrap(), key.verifying_key().to_bytes());
        assert!(parse_address(USDC_ISSUER).is_ok());
        for other in [
            "1BpEi6DfDAUFd7GtittLSdBeYJvcoaVggu", "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu", "0x7E5F4552091A69125d5DfCb7b8C2659029395Bdf",
            "DH5yaieqoZN36fDVciNyRueRGvGLR3mr7L", "ltc1qg82u8my8emsxe0mpg0ez0ljv4zkdrwepcvuh2z", "bitcoincash:qpm2qsznhks23z7629mms6s4cwef74vcwvy22gdx6a",
            "TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC", "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh", "EQDtFpEwcFAEcRe5mLVh2N6C0x-_hJEM7W61_JLnSF74p4q2",
            "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk", "", "G",
            // 1文字違い（チェックサム）、M（多重化）、S（秘密鍵）の形。
            "GDRXE2BQUC3AZNPVFSCEZ76NJ3WWL25FYFK6RGZGIEKWE4SOOHSUJUJ7",
            "MA7QYNF7SOWQ3GLR2BGMZEHXAVIRZA4KVWLTJJFC7MGXUA74P7UJVAAAAAAAAAAAAAJLK",
            "SBGWSG6BTNCKCOB3DIFBGCVMUPQFYPA2G4O34RMTB343OYPXU5DJDVMN",
        ] { assert!(parse_address(other).is_err(), "{other}"); }
    }

    #[test]
    fn wallet_xlm_derivation_matches_sep0005_path() {
        // m/44'/148'/0'（SLIP-0010）。SEP-0005 の別の例（24語）も使えるが、ここでは上の公開例で口座 0 を確かめた。
        let store = MemStore::with(TEST_WORDS_12);
        let seed = seed_bytes(&store).unwrap();
        let a = derive(&seed.0).unwrap();
        let b = slip10_ed25519(&seed.0, &[44, 148, 0]).unwrap();
        assert_eq!(a.to_bytes().as_slice(), b.0.as_slice());
    }

    /// メインネットの実際の取引（Horizon、2026-12-07）の封筒 XDR から送り元・宛先を取り出し、同じ欄から組み直す。
    /// 封筒の前半・取引ハッシュ（Horizon の hash）・台帳の署名がすべて一致する。
    #[test]
    fn wallet_xlm_envelope_matches_a_real_mainnet_transaction() {
        let xdr = "AAAAAgAAAACnQ5wdQs9UxsWG/5PkasjCW1iAs+AO6klsOfvpM4IRPwAAAGQD7QBIAAAAAQAAAAEAAAAAAAAAAAAAAABrFgf4AAAAAQAAAAdaQVJWRVRIAAAAAAEAAAAAAAAAAQAAAACB9K3+1N2oYXRIcD6kXmEpCbaTY+vFk7qOlWeCmfOvCgAAAAAAAAAAAAAnEAAAAAAAAAABM4IRPwAAAED8W+jNg3oaoeb9bnDEJxNiqLeKQaEtsNxODuYFIOc7rooyy2zTYKl1+I6HYUsp5KtvOLgvkY4NHtv+5YclLRUK";
        let raw = B64.decode(xdr).unwrap();
        // 並び: 封筒の型(4) 送り元(4+32) 手数料(4) 番号(8) 条件(4+8+8) メモ(4+4+4) 操作数(4) 操作の送り元(4) 操作の型(4) 宛先(4+32) 資産(4) 額(8) ext(4)
        let source: [u8; 32] = raw[8..40].try_into().unwrap();
        let dest_at = 4 + 36 + 4 + 8 + 20 + 16 + 4 + 4 + 4 + 4;
        let dest: [u8; 32] = raw[dest_at..dest_at + 32].try_into().unwrap();
        assert_eq!(encode_address(&source), "GCTUHHA5ILHVJRWFQ37ZHZDKZDBFWWEAWPQA52SJNQ47X2JTQIIT7ZA6");
        assert_eq!(encode_address(&dest), "GCA7JLP62TO2QYLUJBYD5JC6MEUQTNUTMPV4LE52R2KWPAUZ6OXQUBTD");
        let tx = Transaction { source, fee: 100, sequence: 282_882_660_831_854_593, max_time: 0x6b16_07f8, memo: Memo::Text("ZARVETH".into()), operation: Operation::Payment { destination: dest, asset: Asset::Native, amount: 10_000 } };
        assert_eq!(hex(&tx.hash()), "9ae4277031b5a8cf32850ffbc7aea9c981cc7cb415ed0e10a86d47432ac23a8d");
        let mut mine = Vec::new();
        u32_be(2, &mut mine);
        mine.extend(tx.xdr());
        assert_eq!(&raw[..mine.len()], mine.as_slice());
        let sig: [u8; 64] = raw[raw.len() - 64..].try_into().unwrap();
        let verifying = ed25519_dalek::VerifyingKey::from_bytes(&source).unwrap();
        verifying.verify_strict(&tx.hash(), &ed25519_dalek::Signature::from_bytes(&sig)).unwrap();
    }

    // --------------------------------------------- 窓口の台本

    struct Script { me: String, dest_exists: bool, dest_usdc: bool, memo_required: bool, dest_limit: &'static str, native: &'static str, usdc: Option<&'static str>, skew: bool, posts: Mutex<Vec<String>>, calls: Mutex<usize> }
    impl Script {
        fn new() -> Self { Script { me: me(), dest_exists: true, dest_usdc: true, memo_required: false, dest_limit: "922337203685.4775807", native: "100.0000000", usdc: Some("25.0000000"), skew: false, posts: Mutex::new(Vec::new()), calls: Mutex::new(0) } }
    }
    fn me() -> String {
        let seed = seed_bytes(&MemStore::with(TEST_WORDS_12)).unwrap();
        encode_address(&derive(&seed.0).unwrap().verifying_key().to_bytes())
    }
    const DEST: &str = "GDRXE2BQUC3AZNPVFSCEZ76NJ3WWL25FYFK6RGZGIEKWE4SOOHSUJUJ6";
    impl Net for Script {
        async fn get_json(&self, url: &str) -> Result<Value, String> {
            *self.calls.lock().unwrap() += 1;
            if url.contains("/ledgers?") { return Ok(json!({"_embedded": {"records": [{"base_reserve_in_stroops": 5_000_000}]}})); }
            if url.ends_with("/fee_stats") { return Ok(json!({"last_ledger_base_fee": "100", "fee_charged": {"p50": "100"}})); }
            let account = url.rsplit('/').next().unwrap();
            let is_me = account == self.me;
            if !is_me && !self.dest_exists { return Err("rpc_status_404:{}".into()); }
            let mut balances = vec![json!({"asset_type": "native", "balance": if is_me && self.skew && url.contains("lobstr") { "100.0000001" } else if is_me { self.native } else { "10.0000000" }, "selling_liabilities": "0.0000000"})];
            if (is_me && self.usdc.is_some()) || (!is_me && self.dest_usdc) {
                balances.push(json!({"asset_type": "credit_alphanum4", "asset_code": "USDC", "asset_issuer": USDC_ISSUER, "balance": if is_me { self.usdc.unwrap() } else { "1.0000000" }, "limit": if is_me { "922337203685.4775807" } else { self.dest_limit }}));
            }
            Ok(json!({"account_id": account, "sequence": "1000", "subentry_count": 2, "num_sponsoring": 0, "num_sponsored": 0, "balances": balances,
                "data": if !is_me && self.memo_required { json!({"config.memo_required": "MQ=="}) } else { json!({}) }}))
        }
        async fn post_json(&self, _url: &str, _body: &Value) -> Result<Value, String> { unreachable!() }
        async fn post_text(&self, _url: &str, body: &str) -> Result<String, String> {
            assert!(body.starts_with("tx="));
            self.posts.lock().unwrap().push(body.to_owned());
            let envelope = B64.decode(body[3..].replace("%2B", "+").replace("%2F", "/").replace("%3D", "=")).unwrap();
            // 封筒の署名の前まで（型 + 取引）のハッシュではなく、取引の本体から作る。
            let tx_len = envelope.len() - (4 + 4 + 4 + 64);
            let mut payload: Vec<u8> = Sha256::digest(NETWORK_PASSPHRASE.as_bytes()).to_vec();
            payload.extend(&envelope[..tx_len]);
            Ok(json!({"hash": hex(&Sha256::digest(&payload)), "successful": true}).to_string())
        }
    }

    #[test]
    fn wallet_xlm_usdc_checks_the_destination_trustline_room_before_the_dialog() {
        let store = MemStore::with(TEST_WORDS_12);
        let mut net = Script::new();
        net.dest_limit = "11.0000000"; // 残り枠 10 USDC
        let yes = Answer::yes();
        assert_eq!(block_on(send(&net, &yes, &store, DEST, Some("USDC"), "100000001", None, 1_800_000_000)).unwrap_err(), "wallet_xlm_destination_limit_exceeded");
        assert_eq!(yes.asked(), 0);
        block_on(send(&net, &yes, &store, DEST, Some("USDC"), "100000000", None, 1_800_000_000)).unwrap();
        assert_eq!(yes.asked(), 1);
    }

    #[test]
    fn wallet_xlm_send_shows_reserve_and_memo_and_posts_a_form_to_both() {
        let net = Script::new();
        let yes = Answer::yes();
        let out = block_on(send(&net, &yes, &MemStore::with(TEST_WORDS_12), DEST, None, "50000000", Some("ZARVETH"), 1_800_000_000)).unwrap();
        let posts = net.posts.lock().unwrap();
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0], posts[1]);
        assert_eq!(out["txid"].as_str().unwrap().len(), 64);
        let detail = &yes.1.lock().unwrap()[0].1;
        assert!(detail.contains("ネットワーク: Stellar") && detail.contains("金額: 5 XLM") && detail.contains("手数料: 0.00001 XLM") && detail.contains("本物のお金が動きます"), "{detail}");
        assert!(detail.contains("予約額: 2 XLM") && detail.contains("メモ（文字）: ZARVETH"), "{detail}");
    }

    #[test]
    fn wallet_xlm_unfunded_destination_memo_required_and_trustline_rules() {
        let store = MemStore::with(TEST_WORDS_12);
        let mut net = Script::new();
        net.dest_exists = false;
        assert_eq!(block_on(send(&net, &Answer::yes(), &store, DEST, None, "9999999", None, 1)).unwrap_err(), "wallet_xlm_amount_below_reserve");
        let yes = Answer::yes();
        block_on(send(&net, &yes, &store, DEST, None, "10000000", None, 1)).unwrap();
        assert!(yes.1.lock().unwrap()[0].1.contains("宛先は未使用の口座です"));
        assert_eq!(block_on(send(&net, &Answer::yes(), &store, DEST, Some("USDC"), "1", None, 1)).unwrap_err(), "wallet_xlm_destination_unfunded");
        let mut net = Script::new();
        net.memo_required = true;
        let no = Answer::yes();
        assert_eq!(block_on(send(&net, &no, &store, DEST, None, "10000000", None, 1)).unwrap_err(), "wallet_xlm_memo_required");
        assert_eq!(no.asked(), 0);
        assert!(block_on(send(&net, &Answer::yes(), &store, DEST, None, "10000000", Some("42"), 1)).is_ok());
        let mut net = Script::new();
        net.dest_usdc = false;
        assert_eq!(block_on(send(&net, &Answer::yes(), &store, DEST, Some("USDC"), "10000000", None, 1)).unwrap_err(), "wallet_xlm_destination_no_trustline");
        let net = Script::new();
        assert_eq!(block_on(send(&net, &Answer::yes(), &store, DEST, Some("USDC"), "250000001", None, 1)).unwrap_err(), "wallet_xlm_insufficient_funds");
        assert_eq!(block_on(send(&net, &Answer::yes(), &store, DEST, Some("EURC"), "1", None, 1)).unwrap_err(), "wallet_xlm_asset_unknown");
        block_on(send(&net, &Answer::yes(), &store, DEST, Some("USDC"), "250000000", None, 1)).unwrap();
    }

    #[test]
    fn wallet_xlm_trustline_is_its_own_explicit_action() {
        let store = MemStore::with(TEST_WORDS_12);
        let mut net = Script::new();
        net.usdc = None;
        let yes = Answer::yes();
        block_on(add_usdc_trustline(&net, &yes, &store, 1_800_000_000)).unwrap();
        let detail = &yes.1.lock().unwrap()[0].1;
        assert!(detail.contains("予約額が 0.5 XLM 増えます") && detail.contains(USDC_ISSUER), "{detail}");
        // すでにあるときは何もしない。送金は、トラストラインが無ければ勝手に足さずに止まる。
        let net2 = Script::new();
        assert_eq!(block_on(add_usdc_trustline(&net2, &Answer::yes(), &store, 1)).unwrap_err(), "wallet_xlm_trustline_exists");
        assert_eq!(block_on(send(&net, &Answer::yes(), &store, DEST, Some("USDC"), "1", None, 1)).unwrap_err(), "wallet_xlm_no_trustline");
        assert!(net.posts.lock().unwrap().len() == 2, "トラストラインの1回だけ（両窓口）");
    }

    #[test]
    fn wallet_xlm_decline_disagreement_and_bad_input_send_nothing() {
        let store = MemStore::with(TEST_WORDS_12);
        let net = Script::new();
        assert_eq!(block_on(send(&net, &Answer::no(), &store, DEST, None, "10000000", None, 1)).unwrap_err(), "wallet_declined");
        assert!(net.posts.lock().unwrap().is_empty());
        let mut skewed = Script::new();
        skewed.skew = true;
        assert_eq!(block_on(send(&skewed, &Answer::yes(), &store, DEST, None, "10000000", None, 1)).unwrap_err(), "wallet_providers_disagree");
        // 予約額（2 XLM）と手数料を残す。100 XLM のうち使えるのは 98 XLM から手数料まで。
        assert_eq!(block_on(send(&net, &Answer::yes(), &store, DEST, None, "980000000", None, 1)).unwrap_err(), "wallet_xlm_insufficient_funds");
        for (to, amount, memo) in [(me(), "1", None), (DEST.to_owned(), "0", None), (DEST.to_owned(), "01", None), (DEST.to_owned(), "1", Some("x".repeat(29))), ("rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh".to_owned(), "1", None)] {
            let fresh = Script::new();
            assert!(block_on(send(&fresh, &Answer::yes(), &store, &to, None, amount, memo.as_deref(), 1)).is_err());
            assert_eq!(*fresh.calls.lock().unwrap(), 0, "通信の前に断る");
        }
    }
}
