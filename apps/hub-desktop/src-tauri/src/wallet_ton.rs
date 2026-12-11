//! 端末ウォレットの TON（TON と USDT（Jetton）の送受信）。
//! 仕様: docs/hub-desktop-wallet/MAJOR_CHAINS.md 段2。ウォレットは W5（wallet v5 r1）。契約は初回の送金で同時に作る。
//! 鍵は BIP-39 の種から SLIP-0010（ed25519）で m/44'/607'/0'。公開された BIP-39 用の試験値は見つからなかったので、導出は別の経路と突き合わせる。
//! セル・BoC・メッセージは自前で組み、W5 の署名と外部メッセージの形は、メインネットの実物の取引と突き合わせる。
//! 読み取りは公開の 2 系統（toncenter・tonapi）で照合する。DEX・NFT・拡張・ステーキングは扱わない。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL};
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::wallet_confirm::{dialog_text, Confirm};
use crate::wallet_net::{agree, format_units, Net};
use crate::wallet_seed::{seed_bytes, slip10_ed25519, SeedStore};

const TONCENTER: &str = "https://toncenter.com";
const TONAPI: &str = "https://tonapi.io";
const DECIMALS: u32 = 9;
const USDT_DECIMALS: u32 = 6;
/// USDT（Tether）の Jetton マスター。EQCxE6mUtQJKFnGfaROTKOt1lZbDiiX1kCixRv7Nw2Id_sDs の中身。
/// 2 つの公開 API が、同じ住所・小数 6 桁・tonapi の認証済み（whitelist）と答えたときだけ使う。
const USDT_MASTER: [u8; 32] = [
    0xb1, 0x13, 0xa9, 0x94, 0xb5, 0x02, 0x4a, 0x16, 0x71, 0x9f, 0x69, 0x13, 0x93, 0x28, 0xeb, 0x75,
    0x95, 0x96, 0xc3, 0x8a, 0x25, 0xf5, 0x90, 0x28, 0xb1, 0x46, 0xfe, 0xcd, 0xc3, 0x62, 0x1d, 0xfe,
];
/// -239 はメインネットの全体 ID（wallet_id に混ぜる）。
const NETWORK_GLOBAL_ID: i32 = -239;
/// 外部署名の送信は、W5 の契約が「エラーを無視」の印（2）を要求する。1 は手数料を別払い。
const SEND_MODE: u8 = 3;
/// TON の送金の手数料の上限の目安（初回は契約の作成を含む）。ふつうは 0.01 TON 未満。
const NATIVE_FEE_MAX: u64 = 20_000_000;
/// Jetton の送金に添える TON。余りは送り主へ戻る。
const JETTON_ATTACH: u64 = 50_000_000;
const MAX_COMMENT_BYTES: usize = 120;
const VALID_SECS: u64 = 180;
const W5R1_CODE_HEX: &str = "b5ee9c7241021401000281000114ff00f4a413f4bcf2c80b01020120020d020148030402dcd020d749c120915b8f6320d70b1f2082106578746ebd21821073696e74bdb0925f03e082106578746eba8eb48020d72101d074d721fa4030fa44f828fa443058bd915be0ed44d0810141d721f4058307f40e6fa1319130e18040d721707fdb3ce03120d749810280b99130e070e2100f020120050c020120060902016e07080019adce76a2684020eb90eb85ffc00019af1df6a2684010eb90eb858fc00201480a0b0017b325fb51341c75c875c2c7e00011b262fb513435c280200019be5f0f6a2684080a0eb90fa02c0102f20e011e20d70b1f82107369676ebaf2e08a7f0f01e68ef0eda2edfb218308d722028308d723208020d721d31fd31fd31fed44d0d200d31f20d31fd3ffd70a000af90140ccf9109a28945f0adb31e1f2c087df02b35007b0f2d0845125baf2e0855036baf2e086f823bbf2d0882292f800de01a47fc8ca00cb1f01cf16c9ed542092f80fde70db3cd81003f6eda2edfb02f404216e926c218e4c0221d73930709421c700b38e2d01d72820761e436c20d749c008f2e09320d74ac002f2e09320d71d06c712c2005230b0f2d089d74cd7393001a4e86c128407bbf2e093d74ac000f2e093ed55e2d20001c000915be0ebd72c08142091709601d72c081c12e25210b1e30f20d74a111213009601fa4001fa44f828fa443058baf2e091ed44d0810141d718f405049d7fc8ca0040048307f453f2e08b8e14038307f45bf2e08c22d70a00216e01b3b0f2d090e2c85003cf1612f400c9ed54007230d72c08248e2d21f2e092d200ed44d0d2005113baf2d08f54503091319c01810140d721d70a00f2e08ee2c8ca0058cf16c9ed5493f2c08de20010935bdb31e1d74cd0b4d6c35e";

// ------------------------------------------------------------------ セルと BoC

#[derive(Debug)]
struct Cell {
    data: Vec<u8>,
    bits: usize,
    refs: Vec<Arc<Cell>>,
    hash: [u8; 32],
    depth: u16,
}

impl Cell {
    /// `data` は先頭から `bits` ビットだけ意味があり、残りは 0。
    fn new(data: Vec<u8>, bits: usize, refs: Vec<Arc<Cell>>) -> Result<Arc<Cell>, String> {
        if bits > 1023 || refs.len() > 4 || data.len() != bits.div_ceil(8) { return Err("wallet_ton_cell_invalid".into()); }
        let mut repr = vec![refs.len() as u8, (bits / 8 + bits.div_ceil(8)) as u8];
        let mut padded = data.clone();
        if bits % 8 != 0 {
            let last = padded.len() - 1;
            padded[last] |= 1 << (7 - bits % 8);
        }
        repr.extend(&padded);
        let depth = refs.iter().map(|r| r.depth).max().map_or(0, |d| d + 1);
        for r in &refs { repr.extend(r.depth.to_be_bytes()); }
        for r in &refs { repr.extend(r.hash); }
        let hash: [u8; 32] = Sha256::digest(&repr).into();
        Ok(Arc::new(Cell { data, bits, refs, hash, depth }))
    }
}

#[derive(Clone, Default)]
struct Builder { data: Vec<u8>, bits: usize, refs: Vec<Arc<Cell>> }

impl Builder {
    fn new() -> Self { Self::default() }
    fn bit(&mut self, value: bool) -> &mut Self {
        if self.bits % 8 == 0 { self.data.push(0); }
        if value {
            let last = self.data.len() - 1;
            self.data[last] |= 1 << (7 - self.bits % 8);
        }
        self.bits += 1;
        self
    }
    fn uint(&mut self, value: u128, bits: usize) -> &mut Self {
        for i in (0..bits).rev() { self.bit((value >> i) & 1 == 1); }
        self
    }
    fn bytes(&mut self, bytes: &[u8]) -> &mut Self {
        for b in bytes { self.uint(u128::from(*b), 8); }
        self
    }
    /// VarUInteger 16（Grams）。
    fn coins(&mut self, value: u128) -> &mut Self {
        let len = (128 - value.leading_zeros() as usize).div_ceil(8);
        self.uint(len as u128, 4);
        self.uint(value, len * 8)
    }
    /// addr_std（anycast なし、ワークチェーン 0）。
    fn address(&mut self, hash: &[u8; 32]) -> &mut Self {
        self.uint(0b10, 2).bit(false).uint(0, 8).bytes(hash)
    }
    fn reference(&mut self, cell: &Arc<Cell>) -> &mut Self { self.refs.push(cell.clone()); self }
    /// 別のセルの中身（ビットと参照）をそのまま続ける。
    fn append(&mut self, cell: &Cell) -> &mut Self {
        for i in 0..cell.bits { self.bit((cell.data[i / 8] >> (7 - i % 8)) & 1 == 1); }
        for r in &cell.refs { self.refs.push(r.clone()); }
        self
    }
    fn end(&self) -> Result<Arc<Cell>, String> { Cell::new(self.data.clone(), self.bits, self.refs.clone()) }
}

fn from_boc(data: &[u8]) -> Result<Arc<Cell>, String> {
    let bad = || "wallet_ton_boc_invalid".to_owned();
    if data.len() < 6 || data[..4] != [0xb5, 0xee, 0x9c, 0x72] { return Err(bad()); }
    let flags = data[4];
    let (has_idx, size, off) = (flags & 0x80 != 0, (flags & 7) as usize, data[5] as usize);
    if size == 0 || size > 4 || off == 0 || off > 8 { return Err(bad()); }
    let mut pos = 6usize;
    let mut read = |n: usize| -> Result<usize, String> {
        let slice = data.get(pos..pos + n).ok_or_else(bad)?;
        pos += n;
        Ok(slice.iter().fold(0usize, |acc, b| (acc << 8) | usize::from(*b)))
    };
    let (cells, roots, absent, total) = (read(size)?, read(size)?, read(size)?, read(off)?);
    let root_index = read(size)?;
    if roots != 1 || absent != 0 || cells == 0 || root_index >= cells { return Err(bad()); }
    if has_idx { read(cells.checked_mul(off).ok_or_else(bad)?)?; }
    let region = data.get(pos..pos.checked_add(total).ok_or_else(bad)?).ok_or_else(bad)?;
    let mut raw: Vec<(Vec<u8>, usize, Vec<usize>)> = Vec::with_capacity(cells);
    let mut at = 0usize;
    for _ in 0..cells {
        let (d1, d2) = (*region.get(at).ok_or_else(bad)?, *region.get(at + 1).ok_or_else(bad)?);
        at += 2;
        if d1 & 0x08 != 0 || d1 >> 5 != 0 { return Err(bad()); }
        let (ref_count, len) = ((d1 & 7) as usize, usize::from(d2).div_ceil(2));
        if ref_count > 4 { return Err(bad()); }
        let mut body = region.get(at..at + len).ok_or_else(bad)?.to_vec();
        at += len;
        let bits = if d2 & 1 == 1 {
            let last = *body.last().ok_or_else(bad)?;
            if last == 0 { return Err(bad()); }
            let tail = last.trailing_zeros() as usize;
            let n = body.len() * 8 - tail - 1;
            let end = body.len() - 1;
            body[end] &= !(1u8 << tail);
            n
        } else { len * 8 };
        let mut refs = Vec::new();
        for _ in 0..ref_count {
            let mut index = 0usize;
            for b in region.get(at..at + size).ok_or_else(bad)? { index = (index << 8) | usize::from(*b); }
            at += size;
            refs.push(index);
        }
        raw.push((body, bits, refs));
    }
    let mut built: Vec<Option<Arc<Cell>>> = vec![None; cells];
    for i in (0..cells).rev() {
        let (body, bits, refs) = &raw[i];
        let mut children = Vec::new();
        for r in refs {
            if *r <= i || *r >= cells { return Err(bad()); }
            children.push(built[*r].clone().ok_or_else(bad)?);
        }
        built[i] = Some(Cell::new(body.clone(), *bits, children)?);
    }
    built[root_index].clone().ok_or_else(bad)
}

fn to_boc(root: &Arc<Cell>) -> Vec<u8> {
    fn visit(cell: &Arc<Cell>, seen: &mut HashSet<[u8; 32]>, post: &mut Vec<Arc<Cell>>) {
        if !seen.insert(cell.hash) { return; }
        for r in &cell.refs { visit(r, seen, post); }
        post.push(cell.clone());
    }
    let mut post = Vec::new();
    visit(root, &mut HashSet::new(), &mut post);
    post.reverse();
    let index: HashMap<[u8; 32], usize> = post.iter().enumerate().map(|(i, c)| (c.hash, i)).collect();
    let size = if post.len() < 256 { 1usize } else { 2 };
    let mut body = Vec::new();
    for cell in &post {
        body.push(cell.refs.len() as u8);
        body.push((cell.bits / 8 + cell.bits.div_ceil(8)) as u8);
        let mut data = cell.data.clone();
        if cell.bits % 8 != 0 {
            let last = data.len() - 1;
            data[last] |= 1 << (7 - cell.bits % 8);
        }
        body.extend(data);
        for r in &cell.refs { body.extend(&index[&r.hash].to_be_bytes()[8 - size..]); }
    }
    let off = if body.len() < 256 { 1usize } else if body.len() < 65_536 { 2 } else { 3 };
    let mut out = vec![0xb5, 0xee, 0x9c, 0x72, size as u8, off as u8];
    out.extend(&post.len().to_be_bytes()[8 - size..]);
    out.extend(&1usize.to_be_bytes()[8 - size..]);
    out.extend(&0usize.to_be_bytes()[8 - size..]);
    out.extend(&body.len().to_be_bytes()[8 - off..]);
    out.extend(&0usize.to_be_bytes()[8 - size..]);
    out.extend(body);
    out
}

// ------------------------------------------------------------------ 鍵・住所・W5

fn derive(seed: &[u8]) -> Result<SigningKey, String> {
    let secret = slip10_ed25519(seed, &[44, 607, 0])?;
    let bytes: [u8; 32] = secret.0.as_slice().try_into().map_err(|_| "wallet_derive_failed".to_owned())?;
    Ok(SigningKey::from_bytes(&bytes))
}

fn with_key<T>(store: &dyn SeedStore, f: impl FnOnce(&SigningKey) -> Result<T, String>) -> Result<T, String> {
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    f(&key)
}

fn crc16_xmodem(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for byte in data {
        crc ^= u16::from(*byte) << 8;
        for _ in 0..8 { crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 }; }
    }
    crc
}

/// 利用者向けの住所（48 文字）。`bounceable` は EQ…（戻る）、そうでなければ UQ…。
fn encode_address(hash: &[u8; 32], bounceable: bool) -> String {
    let mut raw = vec![if bounceable { 0x11 } else { 0x51 }, 0x00];
    raw.extend(hash);
    raw.extend(crc16_xmodem(&raw).to_be_bytes());
    B64URL.encode(raw)
}

/// 利用者向けの住所だけを受ける（ワークチェーン 0、本番用の印、チェックサム）。生の `0:…` 形・マスターチェーン・テストネット用は断る。
fn parse_address(text: &str) -> Result<([u8; 32], bool), String> {
    let bad = || "wallet_address_invalid".to_owned();
    if text.len() != 48 || !text.is_ascii() { return Err(bad()); }
    let normalized: String = text.chars().map(|c| match c { '+' => '-', '/' => '_', c => c }).collect();
    let raw = B64URL.decode(normalized).map_err(|_| bad())?;
    if raw.len() != 36 || raw[1] != 0x00 { return Err(bad()); }
    let bounceable = match raw[0] { 0x11 => true, 0x51 => false, _ => return Err(bad()) };
    if crc16_xmodem(&raw[..34]).to_be_bytes() != raw[34..36] { return Err(bad()); }
    Ok((raw[2..34].try_into().map_err(|_| bad())?, bounceable))
}

/// 公開 API の答えの住所（`0:…` の 16 進）。
fn parse_raw(text: &str) -> Result<[u8; 32], String> {
    let rest = text.strip_prefix("0:").ok_or("rpc_bad_response")?;
    if rest.len() != 64 { return Err("rpc_bad_response".into()); }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(rest.get(i * 2..i * 2 + 2).ok_or("rpc_bad_response")?, 16).map_err(|_| "rpc_bad_response".to_owned())?;
    }
    Ok(out)
}

fn raw_text(hash: &[u8; 32]) -> String { format!("0:{}", hash.iter().map(|b| format!("{b:02x}")).collect::<String>()) }

fn wallet_id() -> u32 {
    // 文脈（クライアント、ワークチェーン 0、版 0、サブウォレット 0）に、全体 ID を混ぜる。既定の W5 は 2147483409。
    let context: u32 = 1 << 31;
    ((context as i32) ^ NETWORK_GLOBAL_ID) as u32
}

fn wallet_code() -> Result<Arc<Cell>, String> {
    let bytes: Vec<u8> = (0..W5R1_CODE_HEX.len() / 2)
        .map(|i| u8::from_str_radix(&W5R1_CODE_HEX[i * 2..i * 2 + 2], 16).map_err(|_| "wallet_ton_boc_invalid".to_owned()))
        .collect::<Result<_, _>>()?;
    from_boc(&bytes)
}

/// 初期状態（コードとデータ）と、その住所（= 初期状態のハッシュ）。
fn state_init(public: &[u8; 32]) -> Result<(Arc<Cell>, [u8; 32]), String> {
    let data = Builder::new().bit(true).uint(0, 32).uint(u128::from(wallet_id()), 32).bytes(public).bit(false).end()?;
    let init = Builder::new().bit(false).bit(false).bit(true).bit(true).bit(false).reference(&wallet_code()?).reference(&data).end()?;
    let hash = init.hash;
    Ok((init, hash))
}

fn comment_cell(text: &str) -> Result<Arc<Cell>, String> {
    Builder::new().uint(0, 32).bytes(text.as_bytes()).end()
}

fn parse_comment(text: Option<&str>) -> Result<Option<String>, String> {
    match text.map(str::trim) {
        None | Some("") => Ok(None),
        Some(t) if t.len() <= MAX_COMMENT_BYTES && !t.chars().any(|c| c.is_control() || crate::wallet_confirm::is_format_char(c)) => Ok(Some(t.to_owned())),
        _ => Err("wallet_params_invalid".into()),
    }
}

/// 内部メッセージ。本文は、収まれば同じセルの中に、収まらなければ参照に置く。
fn internal_message(dest: &[u8; 32], bounce: bool, value: u64, body: Option<&Arc<Cell>>) -> Result<Arc<Cell>, String> {
    let mut b = Builder::new();
    b.bit(false).bit(true).bit(bounce).bit(false).uint(0, 2).address(dest).coins(u128::from(value));
    b.bit(false).coins(0).coins(0).uint(0, 64).uint(0, 32).bit(false);
    match body {
        None => { b.bit(false); }
        Some(body) if b.bits + 1 + body.bits <= 1023 && b.refs.len() + body.refs.len() <= 4 => { b.bit(false).append(body); }
        Some(body) => { b.bit(true).reference(body); }
    }
    b.end()
}

/// Jetton の transfer（TEP-74）。コメントがあれば、転送ペイロードの参照に置く。
fn jetton_transfer_body(query_id: u64, amount: u128, to: &[u8; 32], response: &[u8; 32], forward_ton: u64, comment: Option<&Arc<Cell>>) -> Result<Arc<Cell>, String> {
    let mut b = Builder::new();
    b.uint(0x0f8a_7ea5, 32).uint(u128::from(query_id), 64).coins(amount).address(to).address(response).bit(false).coins(u128::from(forward_ton));
    match comment {
        None => { b.bit(false); }
        Some(c) => { b.bit(true).reference(c); }
    }
    b.end()
}

/// 署名する中身（署名の前）。署名は、このセルのハッシュに付ける。
fn unsigned_body(valid_until: u32, seqno: u32, message: &Arc<Cell>) -> Result<Builder, String> {
    let empty = Builder::new().end()?;
    let action = Builder::new().uint(0x0ec3_c86d, 32).uint(u128::from(SEND_MODE), 8).reference(&empty).reference(message).end()?;
    let mut b = Builder::new();
    b.uint(0x7369_676e, 32).uint(u128::from(wallet_id()), 32).uint(u128::from(valid_until), 32).uint(u128::from(seqno), 32).bit(true).bit(false).reference(&action);
    Ok(b)
}

fn sign_body(key: &SigningKey, valid_until: u32, seqno: u32, message: &Arc<Cell>) -> Result<Arc<Cell>, String> {
    let unsigned = unsigned_body(valid_until, seqno, message)?;
    let signature = key.sign(&unsigned.end()?.hash);
    let mut signed = unsigned;
    signed.bytes(&signature.to_bytes());
    signed.end()
}

/// 外部メッセージ。未作成のウォレットには初期状態を付ける。
fn external_message(dest: &[u8; 32], init: Option<&Arc<Cell>>, body: &Arc<Cell>) -> Result<Arc<Cell>, String> {
    let mut b = Builder::new();
    b.uint(0b10, 2).uint(0, 2).address(dest).coins(0);
    match init {
        None => { b.bit(false); }
        Some(init) => { b.bit(true).bit(true).reference(init); }
    }
    b.bit(true).reference(body);
    b.end()
}

// ------------------------------------------------------------------ 通信（2 系統。無料枠は毎秒 1 回なので間を空ける）

async fn pause(_ms: u64) {
    #[cfg(not(test))]
    tokio::time::sleep(std::time::Duration::from_millis(_ms)).await;
}

async fn get<N: Net>(net: &N, url: &str) -> Result<Value, String> {
    let mut result = net.get_json(url).await;
    for _ in 0..2 {
        if matches!(&result, Err(e) if e == "rpc_rate_limited") {
            pause(2_500).await;
            result = net.get_json(url).await;
        }
    }
    pause(700).await;
    result
}

#[derive(Debug, PartialEq, Clone)]
struct WalletState { balance: u64, active: bool, seqno: u32 }

fn as_u64(value: &Value) -> Option<u64> {
    match value { Value::String(s) => s.parse().ok(), v => v.as_u64() }
}

async fn state_toncenter<N: Net>(net: &N, raw: &str) -> Result<WalletState, String> {
    let reply = get(net, &format!("{TONCENTER}/api/v2/getWalletInformation?address={raw}")).await?;
    if reply["ok"] != json!(true) { return Err("rpc_bad_response".into()); }
    let r = &reply["result"];
    let balance = as_u64(&r["balance"]).ok_or("rpc_bad_response")?;
    match r["account_state"].as_str() {
        Some("uninitialized") => Ok(WalletState { balance, active: false, seqno: 0 }),
        Some("active") => {
            if r["wallet"] != json!(true) || r["wallet_type"].as_str().is_some_and(|t| t != "wallet v5 r1") { return Err("wallet_ton_not_a_wallet".into()); }
            let seqno = r["seqno"].as_u64().and_then(|s| u32::try_from(s).ok()).ok_or("rpc_bad_response")?;
            Ok(WalletState { balance, active: true, seqno })
        }
        _ => Err("wallet_ton_account_unusable".into()),
    }
}

async fn state_tonapi<N: Net>(net: &N, raw: &str) -> Result<WalletState, String> {
    let account = get(net, &format!("{TONAPI}/v2/accounts/{raw}")).await?;
    let balance = as_u64(&account["balance"]).ok_or("rpc_bad_response")?;
    match account["status"].as_str() {
        Some("uninit") | Some("nonexist") => Ok(WalletState { balance, active: false, seqno: 0 }),
        Some("active") => {
            if !account["interfaces"].as_array().is_some_and(|a| a.iter().any(|i| i == "wallet_v5r1")) { return Err("wallet_ton_not_a_wallet".into()); }
            let reply = get(net, &format!("{TONAPI}/v2/wallet/{raw}/seqno")).await?;
            let seqno = reply["seqno"].as_u64().and_then(|s| u32::try_from(s).ok()).ok_or("rpc_bad_response")?;
            Ok(WalletState { balance, active: true, seqno })
        }
        _ => Err("wallet_ton_account_unusable".into()),
    }
}

async fn read_state<N: Net>(net: &N, raw: &str) -> Result<WalletState, String> {
    let first = state_toncenter(net, raw).await;
    let second = state_tonapi(net, raw).await;
    agree(first, second)
}

#[derive(Debug, PartialEq, Clone)]
struct JettonWallet { address: [u8; 32], balance: u128 }

async fn jetton_toncenter<N: Net>(net: &N, raw: &str) -> Result<Option<JettonWallet>, String> {
    let url = format!("{TONCENTER}/api/v3/jetton/wallets?owner_address={raw}&jetton_address={}&limit=1", raw_text(&USDT_MASTER));
    let reply = get(net, &url).await?;
    let list = reply["jetton_wallets"].as_array().ok_or("rpc_bad_response")?;
    let Some(first) = list.first() else { return Ok(None) };
    if parse_raw(&first["jetton"].as_str().unwrap_or_default().to_lowercase())? != USDT_MASTER { return Err("rpc_bad_response".into()); }
    let address = parse_raw(&first["address"].as_str().unwrap_or_default().to_lowercase())?;
    let balance = first["balance"].as_str().and_then(|b| b.parse::<u128>().ok()).ok_or("rpc_bad_response")?;
    Ok(Some(JettonWallet { address, balance }))
}

async fn jetton_tonapi<N: Net>(net: &N, raw: &str) -> Result<Option<JettonWallet>, String> {
    match get(net, &format!("{TONAPI}/v2/accounts/{raw}/jettons/{}", raw_text(&USDT_MASTER))).await {
        Err(e) if e.starts_with("rpc_status_404") => Ok(None),
        Err(e) => Err(e),
        Ok(reply) => {
            if parse_raw(&reply["jetton"]["address"].as_str().unwrap_or_default().to_lowercase())? != USDT_MASTER { return Err("rpc_bad_response".into()); }
            let address = parse_raw(&reply["wallet_address"]["address"].as_str().unwrap_or_default().to_lowercase())?;
            let balance = reply["balance"].as_str().and_then(|b| b.parse::<u128>().ok()).ok_or("rpc_bad_response")?;
            Ok(Some(JettonWallet { address, balance }))
        }
    }
}

async fn read_jetton<N: Net>(net: &N, raw: &str) -> Result<Option<JettonWallet>, String> {
    let first = jetton_toncenter(net, raw).await;
    let second = jetton_tonapi(net, raw).await;
    agree(first, second)
}

/// USDT のマスターが、2 つの公開 API で同じ住所・小数 6 桁・認証済みと答えること。
async fn verify_master<N: Net>(net: &N) -> Result<(), String> {
    let raw = raw_text(&USDT_MASTER);
    let center = get(net, &format!("{TONCENTER}/api/v3/jetton/masters?address={raw}")).await?;
    let first = center["jetton_masters"].as_array().and_then(|a| a.first()).ok_or("wallet_ton_token_unverified")?;
    let center_ok = parse_raw(&first["address"].as_str().unwrap_or_default().to_lowercase()).is_ok_and(|a| a == USDT_MASTER)
        && as_u64(&first["jetton_content"]["decimals"]) == Some(u64::from(USDT_DECIMALS));
    let api = get(net, &format!("{TONAPI}/v2/jettons/{raw}")).await?;
    let meta = &api["metadata"];
    let api_ok = parse_raw(&meta["address"].as_str().unwrap_or_default().to_lowercase()).is_ok_and(|a| a == USDT_MASTER)
        && as_u64(&meta["decimals"]) == Some(u64::from(USDT_DECIMALS))
        && api["verification"] == json!("whitelist");
    if center_ok && api_ok { Ok(()) } else { Err("wallet_ton_token_unverified".into()) }
}

/// 267 ビットのセル（addr_std、ワークチェーン 0）から 32 バイトのハッシュを取り出す。
fn address_from_cell(data_b64: &str, bits: u64) -> Result<[u8; 32], String> {
    let bad = || "rpc_bad_response".to_owned();
    let bytes = B64.decode(data_b64).map_err(|_| bad())?;
    if bits != 267 || bytes.len() < 34 { return Err(bad()); }
    let bit = |i: usize| (bytes[i / 8] >> (7 - i % 8)) & 1;
    // 10（addr_std）、anycast なし（0）、ワークチェーン 8 ビット（0）。
    if bit(0) != 1 || bit(1) != 0 || bit(2) != 0 || (3..11).any(|i| bit(i) != 0) { return Err(bad()); }
    let mut out = [0u8; 32];
    for (index, byte) in out.iter_mut().enumerate() { *byte = (0..8).fold(0u8, |acc, k| (acc << 1) | bit(11 + index * 8 + k)); }
    Ok(out)
}

/// Jetton ウォレットの get_wallet_data（残高・持ち主・マスター）を、2 つの公開 API に別々に問い合わせて、
/// どちらも「持ち主＝自分、マスター＝USDT」と答えたときだけ通す。一覧の答えだけでは、別の契約を USDT ウォレットと取り違えうる。
async fn verify_jetton_wallet<N: Net>(net: &N, jetton_wallet: &[u8; 32], owner: &[u8; 32]) -> Result<(), String> {
    let raw = raw_text(jetton_wallet);
    let center = net.post_json(&format!("{TONCENTER}/api/v2/runGetMethod"), &json!({"address": raw, "method": "get_wallet_data", "stack": []})).await?;
    pause(700).await;
    let center_pair = (|| -> Result<([u8; 32], [u8; 32]), String> {
        if center["ok"] != json!(true) || center["result"]["exit_code"] != json!(0) { return Err("wallet_ton_token_unverified".into()); }
        let stack = center["result"]["stack"].as_array().ok_or("wallet_ton_token_unverified")?;
        let cell = |i: usize| -> Result<[u8; 32], String> {
            let item = stack.get(i).ok_or("wallet_ton_token_unverified")?;
            if item[0] != json!("cell") { return Err("wallet_ton_token_unverified".into()); }
            let data = &item[1]["object"]["data"];
            address_from_cell(data["b64"].as_str().unwrap_or_default(), data["len"].as_u64().unwrap_or(0)).map_err(|_| "wallet_ton_token_unverified".to_owned())
        };
        Ok((cell(1)?, cell(2)?))
    })()?;
    let api = get(net, &format!("{TONAPI}/v2/blockchain/accounts/{raw}/methods/get_wallet_data")).await?;
    if api["success"] != json!(true) || api["exit_code"] != json!(0) { return Err("wallet_ton_token_unverified".into()); }
    let api_pair = (parse_raw(&api["decoded"]["owner"].as_str().unwrap_or_default().to_lowercase()), parse_raw(&api["decoded"]["jetton"].as_str().unwrap_or_default().to_lowercase()));
    let (Ok(api_owner), Ok(api_master)) = api_pair else { return Err("wallet_ton_token_unverified".into()) };
    if center_pair == (*owner, USDT_MASTER) && (api_owner, api_master) == (*owner, USDT_MASTER) { Ok(()) } else { Err("wallet_ton_token_unverified".into()) }
}

async fn broadcast<N: Net>(net: &N, boc: &[u8]) -> Result<(), String> {
    let encoded = B64.encode(boc);
    let mut accepted = false;
    let mut last = "rpc_unreachable".to_owned();
    match net.post_json(&format!("{TONCENTER}/api/v2/sendBoc"), &json!({ "boc": encoded })).await {
        Ok(v) if v["ok"] == json!(true) => accepted = true,
        Ok(_) => last = "rpc_bad_response".to_owned(),
        Err(e) => last = e,
    }
    pause(700).await;
    match net.post_text(&format!("{TONAPI}/v2/blockchain/message"), &json!({ "boc": encoded }).to_string()).await {
        Ok(text) if text.trim().is_empty() || serde_json::from_str::<Value>(&text).is_ok_and(|v| v.get("error").is_none()) => accepted = true,
        Ok(_) => last = "rpc_bad_response".to_owned(),
        Err(e) => last = e,
    }
    if accepted { Ok(()) } else { Err(last) }
}

// ------------------------------------------------------------------ 公開の入口

fn own_address(key: &SigningKey) -> Result<[u8; 32], String> {
    Ok(state_init(&key.verifying_key().to_bytes())?.1)
}

pub async fn account<N: Net>(_net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    // 受け取り用は戻らない形（UQ…）。まだ契約が無い口座に送られても、戻って迷子にならない。
    with_key(store, |key| Ok(json!({ "address": encode_address(&own_address(key)?, false) })))
}

pub async fn balance<N: Net>(net: &N, store: &dyn SeedStore) -> Result<Value, String> {
    let mine = with_key(store, own_address)?;
    let raw = raw_text(&mine);
    let state = read_state(net, &raw).await?;
    let usdt = read_jetton(net, &raw).await?;
    Ok(json!({ "ton": state.balance.to_string(), "usdt": usdt.map(|j| j.balance.to_string()), "deployed": state.active }))
}

fn parse_amount(text: &str) -> Result<u64, String> {
    text.parse::<u64>().ok().filter(|v| *v > 0 && v.to_string() == text).ok_or_else(|| "wallet_params_invalid".to_owned())
}

/// 送金。`token` は `None`（TON）か `Some("USDT")`。`amount` は最小単位（TON は 1e-9、USDT は 1e-6）の整数。
pub async fn send<N: Net, C: Confirm>(net: &N, confirm: &C, store: &dyn SeedStore, to: &str, token: Option<&str>, amount: &str, comment: Option<&str>, now_secs: u64) -> Result<Value, String> {
    let (destination, bounce) = parse_address(to)?;
    let amount = parse_amount(amount)?;
    let comment = parse_comment(comment)?;
    let usdt = match token { None => false, Some("USDT") => true, _ => return Err("wallet_ton_token_unknown".into()) };
    let seed = seed_bytes(store)?;
    let key = derive(&seed.0)?;
    let public = key.verifying_key().to_bytes();
    let (init, mine) = state_init(&public)?;
    let started = std::time::Instant::now();
    if mine == destination { return Err("wallet_params_invalid".into()); }
    let raw = raw_text(&mine);
    let state = read_state(net, &raw).await?;
    let mut extra = Vec::new();

    let (symbol, shown, fee_line, jetton_wallet) = if usdt {
        verify_master(net).await?;
        let jetton = read_jetton(net, &raw).await?.ok_or("wallet_ton_insufficient_funds")?;
        verify_jetton_wallet(net, &jetton.address, &mine).await?;
        if u128::from(amount) > jetton.balance { return Err("wallet_ton_insufficient_funds".into()); }
        if state.balance < JETTON_ATTACH + NATIVE_FEE_MAX { return Err("wallet_ton_insufficient_gas".into()); }
        extra.push(format!("添える TON: {} TON（USDT の送金の費用。余りは戻ります）", format_units(u128::from(JETTON_ATTACH), DECIMALS)));
        ("USDT", format_units(u128::from(amount), USDT_DECIMALS), format!("最大 {} TON（ふつうは 0.01 TON 未満）", format_units(u128::from(JETTON_ATTACH + NATIVE_FEE_MAX), DECIMALS)), Some(jetton.address))
    } else {
        if state.balance < amount.saturating_add(NATIVE_FEE_MAX) { return Err("wallet_ton_insufficient_funds".into()); }
        ("TON", format_units(u128::from(amount), DECIMALS), format!("最大 {} TON（ふつうは 0.01 TON 未満）", format_units(u128::from(NATIVE_FEE_MAX), DECIMALS)), None)
    };
    if !state.active { extra.push("このウォレットは、初回の送金で同時に作られます".to_owned()); }
    if let Some(text) = &comment { extra.push(format!("コメント: {text}（公開されます）")); }
    let (summary, detail) = dialog_text(&format!("{symbol}を送ります"), "TON", true, &encode_address(&destination, bounce), &format!("{shown} {symbol}"), &fee_line, &extra);
    if !confirm.confirm(&summary, &detail).await? { return Err("wallet_declined".into()); }

    let again = read_state(net, &raw).await?;
    // 窓を開いていた間に Jetton ウォレットの住所が変わっていないこと（窓に出した送り先・金額・コメントは、同じ変数から組む）。
    if let Some(shown) = jetton_wallet {
        let now_wallet = read_jetton(net, &raw).await?.ok_or("wallet_ton_changed_after_approval")?;
        if now_wallet.address != shown || u128::from(amount) > now_wallet.balance { return Err("wallet_ton_changed_after_approval".into()); }
    }
    let now_secs = now_secs.saturating_add(started.elapsed().as_secs());
    let comment_body = comment.as_deref().map(comment_cell).transpose()?;
    let message = match jetton_wallet {
        None => internal_message(&destination, bounce, amount, comment_body.as_ref())?,
        Some(jetton_address) => {
            // 転送の通知（コメントを運ぶ）は、1 ナノ TON を添えると届く。
            let body = jetton_transfer_body(now_secs, u128::from(amount), &destination, &mine, 1, comment_body.as_ref())?;
            internal_message(&jetton_address, true, JETTON_ATTACH, Some(&body))?
        }
    };
    let valid_until = u32::try_from(now_secs + VALID_SECS).map_err(|_| "wallet_clock_invalid".to_owned())?;
    let body = sign_body(&key, valid_until, again.seqno, &message)?;
    let external = external_message(&mine, if again.active { None } else { Some(&init) }, &body)?;
    broadcast(net, &to_boc(&external)).await?;
    // 探すときに使う値は、初期状態を除いた形（正規化）のメッセージのハッシュ。
    let normalized = external_message(&mine, None, &body)?;
    Ok(json!({ "txid": normalized.hash.iter().map(|b| format!("{b:02x}")).collect::<String>() }))
}

#[cfg(test)]
mod wallet_ton_tests {
    use super::*;
    use crate::wallet_confirm::Answer;
    use crate::wallet_seed::{MemStore, TEST_WORDS_12};
    use ed25519_dalek::VerifyingKey;
    use std::sync::Mutex;

    fn unhex(s: &str) -> Vec<u8> { (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()).collect() }
    fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }
    fn block_on<F: std::future::Future>(f: F) -> F::Output { tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f) }
    fn h32(s: &str) -> [u8; 32] { unhex(s).try_into().unwrap() }

    /// メインネットの W5R1 ウォレット（0:23d6f011…）が 2026-12-07 に出した外部メッセージ 2 通（tonapi の raw_body）。
    /// 1通目は本文なしの TON 送金、2通目は USDT（Jetton）の transfer。
    const REAL_TON_TRANSFER: &str = "b5ee9c720101040100950001a17369676e7fffff116b160e74000000a4877f5f0ebd7e48899b24f039ecf1b6af645b06680aed030e60d145f0863055d9228170661f7100c84710492939ffedc8f77c86a2e909d7940ddf32a1cfde08c1a001020a0ec3c86d0302030000006842003e09ca95bc76f746af0056afa011b7920d0e73a9f7a2627871cfd3686d7fa692202faf080000000000000000000000000000";
    const REAL_JETTON_TRANSFER: &str = "b5ee9c720101050100ee0001a17369676e7fffff116b00e514000000a3b825f2ee413ad834b081d6b031aca79965c74bdef92d7c58b71e2b0ad03b0a26670e67f15f9ce2f33fbf0fecc34307622737d59046587db71f272e4dd3b3fb806001020a0ec3c86d03020300000168620011b7a587ed046b6bee9215a3b0365673f895a955627c87fefad36369e741b59c2019720700000000000000000000000000010400ac0f8a7ea5efe46d54a433c7ce5174876e8008000d7f0cc664a652894e4b350b93deb514122ce38d52399c081949ea2f46729c0f0008f5bc0462368d30cfb6abcba0837d8ccdf08f559c61b2fb102864c7d9c0a1ff0202";
    const REAL_JETTON_BODY: &str = "b5ee9c720101010100580000ac0f8a7ea5efe46d54a433c7ce5174876e8008000d7f0cc664a652894e4b350b93deb514122ce38d52399c081949ea2f46729c0f0008f5bc0462368d30cfb6abcba0837d8ccdf08f559c61b2fb102864c7d9c0a1ff0202";
    const REAL_WALLET_PUBLIC: &str = "84385fd85ce511ac5a1301d70ef5e17a22e4e1f5e81f6b1732d82fc3ac3c0c26";
    const REAL_WALLET_HASH: &str = "23d6f01188da34c33edaaf2e820df63337c23d567186cbec40a1931f670287fc";

    #[test]
    fn wallet_ton_w5_code_hash_and_boc_round_trip() {
        // 公式の wallet-contract-v5 の build/wallet_v5.compiled.json の hash と同じ。
        let code = wallet_code().unwrap();
        assert_eq!(hex(&code.hash), "20834b7b72b112147e1b2fb457b84e74d1a30f04f737d4f62a668e9552d2b72f");
        let again = from_boc(&to_boc(&code)).unwrap();
        assert_eq!(again.hash, code.hash);
        assert_eq!(wallet_id(), 2_147_483_409);
        assert!(from_boc(&[1, 2, 3]).is_err());
    }

    #[test]
    fn wallet_ton_address_matches_a_real_w5_wallet() {
        let public = h32(REAL_WALLET_PUBLIC);
        assert_eq!(hex(&state_init(&public).unwrap().1), REAL_WALLET_HASH);
        // もう一つの実物（0:f0274541…）。
        let public = h32("1072a799822767bc868bbf4d7b06aed5991aa9b571f71a7c4daa275220aae8af");
        assert_eq!(hex(&state_init(&public).unwrap().1), "f027454199ad9e289cec8dce51c944bdd7f33ee16b701e74c19f04372b5fe243");
    }

    /// 実物の外部メッセージを読み、署名を検証し、同じ欄から組み直した署名前のセルのハッシュが一致することを確かめる。
    fn check_real(boc_hex: &str, valid_until: u32, seqno: u32, message: &Arc<Cell>) {
        let root = from_boc(&unhex(boc_hex)).unwrap();
        assert_eq!(root.bits, 4 * 32 + 2 + 512);
        // 署名は最後の 512 ビット。前に 2 ビットの印があるので、バイトの境目からは外れている。
        let bit = |i: usize| (root.data[i / 8] >> (7 - i % 8)) & 1;
        let mut signature = [0u8; 64];
        for i in 0..512 { signature[i / 8] |= bit(root.bits - 512 + i) << (7 - i % 8); }
        // 署名を除いたセル。
        let mut unsigned = Builder::new();
        for i in 0..(root.bits - 512) { unsigned.bit((root.data[i / 8] >> (7 - i % 8)) & 1 == 1); }
        unsigned.refs = root.refs.clone();
        let signed_hash = unsigned.end().unwrap().hash;
        let public = VerifyingKey::from_bytes(&h32(REAL_WALLET_PUBLIC)).unwrap();
        public.verify_strict(&signed_hash, &ed25519_dalek::Signature::from_bytes(&signature)).unwrap();
        // 同じ欄から自前で組んだものが一致する。
        assert_eq!(unsigned_body(valid_until, seqno, message).unwrap().end().unwrap().hash, signed_hash);
    }

    #[test]
    fn wallet_ton_signed_body_matches_a_real_ton_transfer() {
        let dest = h32("7c13952b78edee8d5e00ad5f40236f241a1ce753ef44c4f0e39fa6d0daff4d24");
        let message = internal_message(&dest, false, 100_000_000, None).unwrap();
        check_real(REAL_TON_TRANSFER, 0x6b16_0e74, 164, &message);
    }

    #[test]
    fn wallet_ton_signed_body_matches_a_real_usdt_transfer() {
        let jetton_wallet = h32("236f4b0fda08d6d7dd242b47606cace7f12b52aac4f90ffdf5a6c6d3ce836b38");
        let to = h32("06bf866332532944a7259a85c9ef5a8a091671c6a91cce040ca4f517a3394e07");
        let mine = h32(REAL_WALLET_HASH);
        let body = jetton_transfer_body(17_286_061_480_054_343_630, 100_000_000_000, &to, &mine, 1, None).unwrap();
        assert_eq!(body.hash, from_boc(&unhex(REAL_JETTON_BODY)).unwrap().hash);
        let message = internal_message(&jetton_wallet, true, 53_362_912, Some(&body)).unwrap();
        check_real(REAL_JETTON_TRANSFER, 0x6b00_e514, 163, &message);
    }

    #[test]
    fn wallet_ton_address_formats_checksums_and_refusals() {
        // toncenter が返した実物の組（0:… と利用者向け）。
        let (hash, bounceable) = parse_address("EQCxE6mUtQJKFnGfaROTKOt1lZbDiiX1kCixRv7Nw2Id_sDs").unwrap();
        assert!(bounceable);
        assert_eq!(hash, USDT_MASTER);
        assert_eq!(encode_address(&hash, true), "EQCxE6mUtQJKFnGfaROTKOt1lZbDiiX1kCixRv7Nw2Id_sDs");
        assert_eq!(parse_raw("0:2374492ce2de67fa4bca1fcaabcc9aa46d673328c38e40fffe7634a0274d1f64").map(|h| encode_address(&h, true)).unwrap(), "EQAjdEks4t5n-kvKH8qrzJqkbWczKMOOQP_-djSgJ00fZEyI");
        let uq = encode_address(&hash, false);
        assert!(uq.starts_with("UQ") && parse_address(&uq).unwrap() == (hash, false));
        // 標準の base64 の文字（+ /）でも読める。
        assert_eq!(parse_address(&"EQCxE6mUtQJKFnGfaROTKOt1lZbDiiX1kCixRv7Nw2Id_sDs".replace('_', "/")).unwrap().0, hash);
        let mut wrong_crc = "EQCxE6mUtQJKFnGfaROTKOt1lZbDiiX1kCixRv7Nw2Id_sDs".to_owned();
        wrong_crc.replace_range(47..48, "t");
        for other in [
            "TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC", "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh",
            "GDRXE2BQUC3AZNPVFSCEZ76NJ3WWL25FYFK6RGZGIEKWE4SOOHSUJUJ7", "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045",
            "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk", "1BvBMSEYstWetqTFn5Au4m4GFg7xJaNVN2", "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq",
            "0:b113a994b5024a16719f69139328eb759596c38a25f59028b146fecdc3621dfe", "", "EQ", &wrong_crc,
        ] { assert!(parse_address(other).is_err(), "{other}"); }
        // マスターチェーン（ワークチェーン -1）とテストネット用の印は、チェックサムが正しくても断る。
        for (tag, workchain) in [(0x11u8, 0xffu8), (0x91, 0x00), (0xd1, 0x00), (0x12, 0x00)] {
            let mut raw = vec![tag, workchain];
            raw.extend(USDT_MASTER);
            raw.extend(crc16_xmodem(&raw).to_be_bytes());
            assert!(parse_address(&B64URL.encode(raw)).is_err(), "{tag:x} {workchain:x}");
        }
    }

    #[test]
    fn wallet_ton_derivation_matches_the_slip10_path() {
        // m/44'/607'/0'。BIP-39 の「abandon…about」に対する公開された TON の値は見つからなかったので、導出の部品（SLIP-0010）と突き合わせる。
        let store = MemStore::with(TEST_WORDS_12);
        let seed = seed_bytes(&store).unwrap();
        let key = derive(&seed.0).unwrap();
        assert_eq!(key.to_bytes().as_slice(), slip10_ed25519(&seed.0, &[44, 607, 0]).unwrap().0.as_slice());
        assert_ne!(key.to_bytes().as_slice(), slip10_ed25519(&seed.0, &[44, 607, 1]).unwrap().0.as_slice());
    }

    // --------------------------------------------- 窓口の台本

    struct Script {
        me: String,
        active: bool,
        seqno_center: u32,
        seqno_api: u32,
        balance: u64,
        usdt: Option<(String, u128)>,
        master_ok: bool,
        wallet_owner: Option<[u8; 32]>,
        sent: Mutex<Vec<String>>,
        asked: Mutex<Vec<String>>,
    }
    impl Script {
        fn new(me: &[u8; 32]) -> Self {
            Script { me: raw_text(me), active: true, seqno_center: 7, seqno_api: 7, balance: 5_000_000_000, usdt: None, master_ok: true, wallet_owner: None, sent: Mutex::new(Vec::new()), asked: Mutex::new(Vec::new()) }
        }
    }
    impl Net for Script {
        async fn get_json(&self, url: &str) -> Result<Value, String> {
            self.asked.lock().unwrap().push(url.to_owned());
            let master = raw_text(&USDT_MASTER);
            if url.contains("/api/v2/getWalletInformation") {
                assert!(url.ends_with(&self.me), "{url}");
                return Ok(if self.active {
                    json!({"ok": true, "result": {"wallet": true, "balance": self.balance.to_string(), "account_state": "active", "wallet_type": "wallet v5 r1", "seqno": self.seqno_center}})
                } else {
                    json!({"ok": true, "result": {"wallet": false, "balance": self.balance.to_string(), "account_state": "uninitialized"}})
                });
            }
            if url.contains("/v2/blockchain/accounts/") && url.ends_with("/methods/get_wallet_data") {
                let owner = self.wallet_owner.unwrap_or_else(|| parse_raw(&self.me).unwrap());
                return Ok(json!({"success": true, "exit_code": 0, "decoded": {"owner": raw_text(&owner), "jetton": master}}));
            }
            if url.contains("/v2/wallet/") && url.ends_with("/seqno") { return Ok(json!({"seqno": self.seqno_api})); }
            if url.contains("/v2/accounts/") && url.contains("/jettons/") {
                return match &self.usdt {
                    None => Err("rpc_status_404:{\"error\":\"no jetton wallet\"}".into()),
                    Some((address, balance)) => Ok(json!({"balance": balance.to_string(), "wallet_address": {"address": address}, "jetton": {"address": master}})),
                };
            }
            if url.contains("/v2/accounts/") {
                return Ok(json!({"balance": self.balance, "status": if self.active { "active" } else { "uninit" }, "interfaces": if self.active { json!(["wallet_v5r1"]) } else { json!([]) }}));
            }
            if url.contains("/api/v3/jetton/wallets") {
                return Ok(match &self.usdt {
                    None => json!({"jetton_wallets": []}),
                    Some((address, balance)) => json!({"jetton_wallets": [{"address": address.to_uppercase().replace("0:", "0:"), "balance": balance.to_string(), "jetton": master.to_uppercase()}]}),
                });
            }
            if url.contains("/api/v3/jetton/masters") {
                return Ok(json!({"jetton_masters": [{"address": master.to_uppercase(), "jetton_content": {"decimals": "6"}}]}));
            }
            if url.contains("/v2/jettons/") {
                let address = if self.master_ok { master.clone() } else { raw_text(&[9u8; 32]) };
                return Ok(json!({"metadata": {"address": address, "decimals": "6"}, "verification": "whitelist"}));
            }
            Err(format!("script_no_route:{url}"))
        }
        async fn post_json(&self, url: &str, body: &Value) -> Result<Value, String> {
            if url.ends_with("/api/v2/runGetMethod") {
                assert_eq!(body["method"], "get_wallet_data");
                let owner = self.wallet_owner.unwrap_or_else(|| parse_raw(&self.me).unwrap());
                let cell = |hash: &[u8; 32]| {
                    let mut bits = vec![1u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                    for byte in hash { for k in (0..8).rev() { bits.push((byte >> k) & 1); } }
                    bits.push(1);
                    while bits.len() % 8 != 0 { bits.push(0); }
                    let bytes: Vec<u8> = bits.chunks(8).map(|c| c.iter().fold(0u8, |a, b| (a << 1) | b)).collect();
                    json!(["cell", {"object": {"data": {"b64": B64.encode(bytes), "len": 267}}}])
                };
                return Ok(json!({"ok": true, "result": {"exit_code": 0, "stack": [["num", "0x1"], cell(&owner), cell(&USDT_MASTER)]}}));
            }
            assert!(url.ends_with("/api/v2/sendBoc"));
            self.sent.lock().unwrap().push(body["boc"].as_str().unwrap().to_owned());
            Ok(json!({"ok": true, "result": {}}))
        }
        async fn post_text(&self, url: &str, body: &str) -> Result<String, String> {
            assert!(url.ends_with("/v2/blockchain/message"));
            self.sent.lock().unwrap().push(serde_json::from_str::<Value>(body).unwrap()["boc"].as_str().unwrap().to_owned());
            Ok(String::new())
        }
    }

    fn me() -> [u8; 32] {
        let store = MemStore::with(TEST_WORDS_12);
        own_address(&derive(&seed_bytes(&store).unwrap().0).unwrap()).unwrap()
    }

    fn dest_text() -> String { encode_address(&USDT_MASTER, false) }

    #[test]
    fn wallet_ton_first_send_deploys_the_wallet_and_posts_the_same_message_to_both() {
        let mut net = Script::new(&me());
        net.active = false;
        net.seqno_center = 0;
        net.seqno_api = 0;
        let yes = Answer::yes();
        let store = MemStore::with(TEST_WORDS_12);
        let out = block_on(send(&net, &yes, &store, &dest_text(), None, "1500000000", Some("ありがとう"), 1_796_600_000)).unwrap();
        let sent = net.sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], sent[1]);
        let message = from_boc(&B64.decode(&sent[0]).unwrap()).unwrap();
        // 外部メッセージの初期状態（契約の作成）と本文（署名つき）が参照に入っている。
        assert_eq!(message.refs.len(), 2);
        assert_eq!(message.refs[0].hash, state_init(&derive(&seed_bytes(&store).unwrap().0).unwrap().verifying_key().to_bytes()).unwrap().0.hash);
        let body = &message.refs[1];
        assert_eq!(body.bits, 4 * 32 + 2 + 512);
        let normalized = external_message(&me(), None, body).unwrap();
        assert_eq!(out["txid"], hex(&normalized.hash));
        let detail = &yes.1.lock().unwrap()[0].1;
        assert!(detail.contains("ネットワーク: TON") && detail.contains("金額: 1.5 TON") && detail.contains("初回の送金で同時に作られます") && detail.contains("コメント: ありがとう（公開されます）") && detail.contains("本物のお金が動きます"), "{detail}");
        // 署名する中身の seqno は 0、期限は now + 180 秒。
        assert_eq!(u32::from_be_bytes(body.data[8..12].try_into().unwrap()), 1_796_600_180);
        assert_eq!(u32::from_be_bytes(body.data[12..16].try_into().unwrap()), 0);
    }

    #[test]
    fn wallet_ton_send_to_a_deployed_wallet_has_no_state_init_and_declining_sends_nothing() {
        let net = Script::new(&me());
        let store = MemStore::with(TEST_WORDS_12);
        let no = Answer::no();
        assert_eq!(block_on(send(&net, &no, &store, &dest_text(), None, "1000000", None, 1_796_600_000)).unwrap_err(), "wallet_declined");
        assert!(net.sent.lock().unwrap().is_empty());
        let yes = Answer::yes();
        block_on(send(&net, &yes, &store, &dest_text(), None, "1000000", None, 1_796_600_000)).unwrap();
        let message = from_boc(&B64.decode(&net.sent.lock().unwrap()[0]).unwrap()).unwrap();
        assert_eq!(message.refs.len(), 1);
        assert!(!yes.1.lock().unwrap()[0].1.contains("初回"));
    }

    #[test]
    fn wallet_ton_refuses_bad_inputs_before_any_signature() {
        let net = Script::new(&me());
        let store = MemStore::with(TEST_WORDS_12);
        let yes = Answer::yes();
        let run = |to: &str, token: Option<&str>, amount: &str, comment: Option<&str>| block_on(send(&net, &yes, &store, to, token, amount, comment, 1_796_600_000)).unwrap_err();
        assert_eq!(run("TMVQGm1qAQYVdetCeGRRkTWYYrLXuHK2HC", None, "1", None), "wallet_address_invalid");
        assert_eq!(run(&dest_text(), None, "0", None), "wallet_params_invalid");
        assert_eq!(run(&dest_text(), None, "1.5", None), "wallet_params_invalid");
        assert_eq!(run(&dest_text(), None, "01", None), "wallet_params_invalid");
        assert_eq!(run(&dest_text(), Some("USDC"), "1", None), "wallet_ton_token_unknown");
        assert_eq!(run(&dest_text(), None, "1", Some(&"あ".repeat(41))), "wallet_params_invalid");
        assert_eq!(run(&dest_text(), None, "1", Some("a\nb")), "wallet_params_invalid");
        // 残高が金額と手数料の上限に足りない。
        assert_eq!(run(&dest_text(), None, "4990000001", None), "wallet_ton_insufficient_funds");
        // 自分宛て。
        assert_eq!(run(&encode_address(&me(), false), None, "1", None), "wallet_params_invalid");
        assert_eq!(yes.asked(), 0);
        assert!(net.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn wallet_ton_providers_that_disagree_stop_the_send() {
        let mut net = Script::new(&me());
        net.seqno_api = 8;
        let yes = Answer::yes();
        let store = MemStore::with(TEST_WORDS_12);
        assert_eq!(block_on(send(&net, &yes, &store, &dest_text(), None, "1000000", None, 1_796_600_000)).unwrap_err(), "wallet_providers_disagree");
        assert_eq!(yes.asked(), 0);
        assert!(net.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn wallet_ton_usdt_refuses_a_jetton_wallet_owned_by_someone_else() {
        let store = MemStore::with(TEST_WORDS_12);
        let mut net = Script::new(&me());
        net.usdt = Some((raw_text(&[5u8; 32]), 9_000_000));
        net.wallet_owner = Some([6u8; 32]);
        let yes = Answer::yes();
        let to = encode_address(&[3u8; 32], true);
        assert_eq!(block_on(send(&net, &yes, &store, &to, Some("USDT"), "1000000", None, 1_796_600_000)).unwrap_err(), "wallet_ton_token_unverified");
        assert_eq!(yes.asked(), 0);
        assert!(net.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn wallet_ton_usdt_transfer_goes_through_the_jetton_wallet_with_the_attached_ton() {
        let jetton_wallet = raw_text(&h32("236f4b0fda08d6d7dd242b47606cace7f12b52aac4f90ffdf5a6c6d3ce836b38"));
        let mut net = Script::new(&me());
        net.usdt = Some((jetton_wallet, 25_000_000));
        let yes = Answer::yes();
        let store = MemStore::with(TEST_WORDS_12);
        block_on(send(&net, &yes, &store, &dest_text(), Some("USDT"), "12500000", None, 1_796_600_000)).unwrap();
        let message = from_boc(&B64.decode(&net.sent.lock().unwrap()[0]).unwrap()).unwrap();
        let body = &message.refs[0];
        // 署名つき本文 → 行動の一覧 → 行動 → 内部メッセージ。
        let internal = &body.refs[0].refs[1];
        let header_bits = |c: &Cell, i: usize| (c.data[i / 8] >> (7 - i % 8)) & 1;
        assert_eq!(header_bits(internal, 2), 1, "ジェットン財布へは戻る形");
        let transfer = &internal.refs[0];
        assert_eq!(hex(&transfer.data[..4]), "0f8a7ea5");
        let detail = &yes.1.lock().unwrap()[0].1;
        assert!(detail.contains("金額: 12.5 USDT") && detail.contains("添える TON: 0.05 TON"), "{detail}");
        // USDT が足りない・財布が無い・マスターが違う。
        let run = |net: &Script, amount: &str| block_on(send(net, &Answer::yes(), &store, &dest_text(), Some("USDT"), amount, None, 1_796_600_000)).unwrap_err();
        assert_eq!(run(&net, "25000001"), "wallet_ton_insufficient_funds");
        let none = Script::new(&me());
        assert_eq!(run(&none, "1"), "wallet_ton_insufficient_funds");
        let mut wrong = Script::new(&me());
        wrong.master_ok = false;
        assert_eq!(run(&wrong, "1"), "wallet_ton_token_unverified");
        // 添える TON が足りない。
        let mut poor = Script::new(&me());
        poor.usdt = net.usdt.clone();
        poor.balance = 60_000_000;
        assert_eq!(run(&poor, "1"), "wallet_ton_insufficient_gas");
    }

    #[test]
    fn wallet_ton_balance_and_account_report_the_non_bounceable_address() {
        let mut net = Script::new(&me());
        net.usdt = Some((raw_text(&[3u8; 32]), 42));
        let store = MemStore::with(TEST_WORDS_12);
        let account = block_on(account(&net, &store)).unwrap();
        let address = account["address"].as_str().unwrap();
        assert!(address.starts_with("UQ") && parse_address(address).unwrap() == (me(), false));
        let balance = block_on(balance(&net, &store)).unwrap();
        assert_eq!(balance, json!({"ton": "5000000000", "usdt": "42", "deployed": true}));
    }
}
