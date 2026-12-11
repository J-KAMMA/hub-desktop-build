//! P2P マーケット（docs/hub-p2p-market/DESIGN.md、AGENTS.md「P2P market」、2026-12-08 所有者決定）。
//!
//! 出品は、売り手の根鍵（did:key, P-256）で署名した世界網の物 `hub.market.listing.p2p`（v1）。投稿（hub.post.signed）と同じ入れ物
//! （`object_post::Store`）に載り、同じ署名の検査・ブロックリスト・フォロー・配布・取り消しの決まりで端末どうしを渡る。
//! 買い手の端末は、署名・期限・固定されたエスクローとトークン・ブロック・取り消しを自分で確かめてから、`HubGoodsEscrowV1.fundDirect`
//! （手数料0のP2Pの道）へ直接払う。Hub のサーバーも Commerce も、お金を預からず、支払いを組まず、中継せず、手数料も取らない。
//!
//! この物で決まること（純粋な部分。試験する）:
//!   - 出品の形（閉じた項目の集合、長さ、価格の上限、期限は発行から30日以内）と署名。
//!   - エスクローとトークンは**このアプリが固定した値**（`PINS`）と一致する物だけ。出品・窓・Hub の値は使わない。今は Fuji（43113）だけ。
//!     本番網の追加は、監査と所有者の「出す」の後に、この表へ1行足すこと（それまでは出品が通らない）。
//!   - 買う道の calldata（approve は今回の価格ちょうど、fundDirect の宛先は検査済みの出品の `payTo`）と、注文後の操作の calldata。
//!   - 注文の ID の作り方。注文ごとに新しい乱数を入れるので、同じ出品を何度買っても重ならない。
//!
//! チェーンの読み書き（2本の公開RPC、ウォレットの確認）と窓への命令は `p2p_market_cmd.rs`。

use std::collections::BTreeSet;

use chrono::DateTime;
use serde_json::{json, Value};
use sha3::{Digest, Keccak256};

use crate::object_post::{author_ok, cid_of, Absorbed, Store};
use crate::portable_identity::{jcs, verify_document};

type Check<T> = Result<T, &'static str>;

pub const LISTING_TYPE: &str = "hub.market.listing.p2p";
pub const TOMBSTONE_TYPE: &str = "hub.market.listing.p2p.tombstone";
pub const MAX_LISTING_BYTES: usize = 16 * 1024;
pub const MAX_TOMBSTONE_BYTES: usize = 16 * 1024;
pub const MAX_TITLE_CHARS: usize = 120;
pub const MAX_BODY_CHARS: usize = 2000;
pub const MAX_LIFETIME_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const CLOCK_SKEW_MS: i64 = 10 * 60 * 1000;
const MAX_LISTINGS: usize = 500;
const MAX_PER_AUTHOR: usize = 50;
const MAX_TOMBSTONES: usize = 2000;
const ORDER_DOMAIN: &[u8] = b"hub-p2p-order-v1";
const TERMS_DOMAIN: &[u8] = b"hub-p2p-terms-v2";
/// 紹介率の算術上の上限（上限は決めない：所有者決定 2026-12-08。契約の `BPS`）。
pub const MAX_BPS: u16 = 10_000;
/// `HubGoodsEscrowV2` の EIP-712 ドメイン（契約のコンストラクタと同じ）。
pub const ESCROW_V2_NAME: &str = "JKAMMA Goods Escrow";
pub const ESCROW_V2_VERSION: &str = "2";

const LISTING_KEYS: [&str; 17] = ["v", "type", "author", "actor", "listingId", "title", "body", "kind", "chainId", "escrow", "token", "price", "payTo", "issuedAt", "expiresAt", "revision", "proof"];
const TOMBSTONE_KEYS: [&str; 7] = ["v", "type", "author", "listingId", "revision", "issuedAt", "proof"];

// ---------------------------------------------------------------------------
// 固定した値（出品からも窓からも取らない）
// ---------------------------------------------------------------------------

/// 1つのチェーンで使うエスクローとトークン。このビルドの定数であり、出品・窓・Hub の値では上書きされない。
#[derive(Debug, Clone, Copy)]
pub struct Pin {
    pub chain_id: u64,
    pub name: &'static str,
    /// `HubGoodsEscrowV1` の配備先（apps/smart-wallet-contracts/deployments/<chain>/HubGoodsEscrowV1.json の address）。小文字。
    pub escrow: &'static str,
    /// `HubGoodsEscrowV2`（紹介報酬つき）の配備先。配備されるまで `None`（その間、買いは V1 のまま・紹介の画面は出さない）。小文字。
    pub escrow_v2: Option<&'static str>,
    /// そのエスクローの単一のトークン（同じ配備記録の token）。小文字。
    pub token: &'static str,
    pub symbol: &'static str,
    pub decimals: u8,
    /// 1件の価格の上限（原子単位）。
    pub hard_cap: u128,
    /// 状態を読む公開RPC（2本が一致したときだけ使う）。
    pub hosts: [&'static str; 2],
    pub mainnet: bool,
}

/// Fuji（43113）だけ。本番網は、エスクローの監査と所有者の「出す」の後に1行ずつ足す。
pub const PINS: &[Pin] = &[Pin {
    chain_id: 43113,
    name: "Avalanche Fuji",
    escrow: "0xece63670d8900356fc8f26b98dcf56b2f50fb948",
    // Fuji only (deployments/avalanche-fuji/HubGoodsEscrowV2.json, 2026-12-08). A mainnet row stays None until the audit and the owner's release.
    escrow_v2: Some("0x72d85f3e22d4882bc654fd1d9c72eef7c5fc23eb"),
    token: "0xd0a8511c75715e633f5f2cebf2556bd305322bd4",
    symbol: "JPYC",
    decimals: 18,
    hard_cap: 100_000_000_000_000_000_000_000,
    hosts: ["https://api.avax-test.network/ext/bc/C/rpc", "https://avalanche-fuji-c-chain-rpc.publicnode.com"],
    mainnet: false,
}];

impl Pin {
    /// 値が全部入っている行だけが使える。空の行・形の悪い行は無いものとして扱う（閉じる）。
    pub fn is_filled(&self) -> bool {
        let address = |a: &str| a.len() == 42 && a.starts_with("0x") && a[2..].bytes().all(|b| b.is_ascii_hexdigit()) && a[2..].bytes().any(|b| b != b'0');
        self.chain_id != 0
            && address(self.escrow)
            && address(self.token)
            && self.escrow_v2.is_none_or(address)
            && self.hard_cap > 0
            && self.hosts.iter().all(|h| h.starts_with("https://"))
            && self.hosts[0] != self.hosts[1]
    }
}

/// 使える全部の行：Fuji（`PINS`）と、`scripts/fill-market-pins.mjs` が埋めた本番網の行（`p2p_market_pins::MAINNET_PINS`）。
/// 本番網の表は、配備記録から埋まるまで空で、空のあいだは本番網の出品も購入も通らない。
pub fn all_pins() -> &'static [Pin] {
    static ALL: std::sync::OnceLock<Vec<Pin>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| PINS.iter().chain(crate::p2p_market_pins::MAINNET_PINS.iter()).filter(|pin| pin.is_filled()).copied().collect())
}

pub fn pin_for(chain_id: u64) -> Option<&'static Pin> {
    pin_in(all_pins(), chain_id)
}

pub fn pin_in(pins: &'static [Pin], chain_id: u64) -> Option<&'static Pin> {
    pins.iter().find(|pin| pin.chain_id == chain_id && pin.is_filled())
}

/// 新しい出品が使うチェーン。本番網の行が埋まっていればそれ、なければ Fuji。
pub fn listing_pin() -> &'static Pin {
    all_pins().iter().rev().find(|pin| pin.mainnet).unwrap_or(&PINS[0])
}

/// 紹介の画面と V2 の出品を出してよいか（V2 が固定されているときだけ）。
pub fn referral_enabled() -> bool {
    default_pin().escrow_v2.is_some()
}

/// 出品を受け付けるチェーン（いまは 43113 だけ）。
pub fn default_pin() -> &'static Pin {
    &PINS[0]
}

// ---------------------------------------------------------------------------
// 小さな道具
// ---------------------------------------------------------------------------

pub fn keccak(data: &[u8]) -> [u8; 32] {
    Keccak256::digest(data).into()
}

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str("0x");
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let body = text.strip_prefix("0x").unwrap_or(text);
    if body.len() % 2 != 0 || !body.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..body.len() / 2).map(|i| u8::from_str_radix(&body[2 * i..2 * i + 2], 16).ok()).collect()
}

pub fn address_bytes(value: &str) -> Option<[u8; 20]> {
    if value.len() != 42 || !value.starts_with("0x") {
        return None;
    }
    unhex(value)?.try_into().ok()
}

pub fn is_zero_address(value: &str) -> bool {
    address_bytes(value).is_some_and(|a| a.iter().all(|b| *b == 0))
}

pub fn hex32(value: &str) -> Option<[u8; 32]> {
    if value.len() != 66 || !value.starts_with("0x") {
        return None;
    }
    unhex(value)?.try_into().ok()
}

fn address_word(address: &[u8; 20]) -> [u8; 32] {
    let mut word = [0u8; 32];
    word[12..].copy_from_slice(address);
    word
}

fn amount_word(amount: u128) -> [u8; 32] {
    let mut word = [0u8; 32];
    word[16..].copy_from_slice(&amount.to_be_bytes());
    word
}

fn selector(signature: &str) -> [u8; 4] {
    let hash = keccak(signature.as_bytes());
    [hash[0], hash[1], hash[2], hash[3]]
}

fn call(signature: &str, words: &[[u8; 32]]) -> String {
    let mut bytes = selector(signature).to_vec();
    for word in words {
        bytes.extend_from_slice(word);
    }
    hex(&bytes)
}

/// 価格（原子単位）の十進の文字列。先頭に 0 を付けず、0 でなく、uint128 に収まる。
pub fn parse_price(text: &str) -> Option<u128> {
    if text.is_empty() || text.len() > 39 || !text.bytes().all(|b| b.is_ascii_digit()) || text.starts_with('0') {
        return None;
    }
    text.parse::<u128>().ok().filter(|n| *n > 0)
}

/// 利用者が打つ「12.5」のような金額を原子単位へ。小数の桁はトークンの桁数まで。0 以下・桁あふれは None。
pub fn parse_human_price(text: &str, decimals: u8) -> Option<u128> {
    let text = text.trim();
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (text, ""),
    };
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) || !fraction.bytes().all(|b| b.is_ascii_digit()) || fraction.len() > usize::from(decimals) || whole.len() > 30 {
        return None;
    }
    let scale = 10u128.checked_pow(u32::from(decimals))?;
    let whole: u128 = whole.parse().ok()?;
    let mut fraction_digits = fraction.to_owned();
    while fraction_digits.len() < usize::from(decimals) {
        fraction_digits.push('0');
    }
    let fraction: u128 = if fraction_digits.is_empty() { 0 } else { fraction_digits.parse().ok()? };
    whole.checked_mul(scale)?.checked_add(fraction).filter(|n| *n > 0)
}

/// 原子単位を「12.5」の形へ（末尾の 0 は落とす）。
pub fn format_amount(amount: u128, decimals: u8) -> String {
    let scale = 10u128.pow(u32::from(decimals));
    let (whole, fraction) = (amount / scale, amount % scale);
    if fraction == 0 {
        return whole.to_string();
    }
    let fraction = format!("{fraction:0>width$}", width = usize::from(decimals));
    format!("{whole}.{}", fraction.trim_end_matches('0'))
}

fn plain_text(text: &str, max_chars: usize, newlines: bool) -> bool {
    text.chars().count() <= max_chars && !text.chars().any(|c| c.is_control() && !(newlines && (c == '\n' || c == '\t')))
}

fn parse_ms(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text).ok().map(|d| d.timestamp_millis())
}

fn actor_ok(actor: &str) -> bool {
    if actor.len() > 300 {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(actor) else { return false };
    url.scheme() == "https" && url.host_str().is_some() && url.username().is_empty() && url.password().is_none() && url.query().is_none() && url.fragment().is_none()
}

pub fn listing_id_ok(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// ---------------------------------------------------------------------------
// 出品の形と署名
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub cid: String,
    pub author: String,
    pub actor: String,
    pub listing_id: String,
    pub title: String,
    pub body: String,
    pub kind: String,
    pub chain_id: u64,
    /// 1: V1 エスクロー・紹介なし。2: V2 エスクロー・紹介率つき。
    pub version: u8,
    pub referral_bps: u16,
    /// 売り手の `terms` 署名（`referral_bps > 0` のときだけ。0x + 130 hex）。
    pub terms: String,
    pub escrow: String,
    pub token: String,
    pub price: u128,
    pub pay_to: String,
    pub issued_at: String,
    pub expires_at: String,
    pub expires_ms: i64,
    pub revision: u64,
    pub doc: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingTombstone {
    pub cid: String,
    pub author: String,
    pub listing_id: String,
    pub revision: u64,
    pub doc: Value,
}

fn closed<'a>(doc: &'a Value, keys: &[&str], expected_type: &str) -> Check<&'a serde_json::Map<String, Value>> {
    let object = doc.as_object().ok_or("listing_malformed")?;
    if object.keys().any(|key| !keys.contains(&key.as_str())) || object.get("v").and_then(Value::as_u64) != Some(1) || object.get("type").and_then(Value::as_str) != Some(expected_type) {
        return Err("listing_malformed");
    }
    Ok(object)
}

fn text<'a>(object: &'a serde_json::Map<String, Value>, key: &str) -> Check<&'a str> {
    object.get(key).and_then(Value::as_str).ok_or("listing_malformed")
}

fn revision_of(object: &serde_json::Map<String, Value>) -> Check<u64> {
    object.get("revision").and_then(Value::as_u64).filter(|r| (1..=2_147_483_647).contains(r)).ok_or("listing_malformed")
}

/// 形・固定値との一致・価格の上限・期限・署名を全部確かめる。どれか1つでも外れたら Err（その出品は捨てる）。
pub fn verify_listing(doc: &Value, now_ms: i64) -> Check<Listing> {
    verify_listing_in(all_pins(), doc, now_ms)
}

/// 版 2（紹介率つき）の出品だけが持つ項目。
const LISTING_KEYS_V2: [&str; 2] = ["referralBps", "terms"];

/// `verify_listing` の、固定表を渡せる形（試験は偽の V2 アドレスの表を渡す）。版 1 は V1 エスクロー・紹介なし。
/// 版 2 は V2 エスクロー（表に V2 があるときだけ）・`referralBps`（0..=10000）・`referralBps > 0` のときだけ売り手の `terms` 署名。
pub fn verify_listing_in(pins: &'static [Pin], doc: &Value, now_ms: i64) -> Check<Listing> {
    if jcs(doc).len() > MAX_LISTING_BYTES {
        return Err("listing_too_large");
    }
    let version = match doc.get("v").and_then(Value::as_u64) {
        Some(1) => 1u8,
        Some(2) => 2u8,
        _ => return Err("listing_malformed"),
    };
    let object = doc.as_object().ok_or("listing_malformed")?;
    let allowed = |key: &str| LISTING_KEYS.contains(&key) || (version == 2 && LISTING_KEYS_V2.contains(&key));
    if object.keys().any(|key| !allowed(key)) || object.get("type").and_then(Value::as_str) != Some(LISTING_TYPE) {
        return Err("listing_malformed");
    }
    let (referral_bps, terms) = if version == 2 {
        let bps = object.get("referralBps").and_then(Value::as_u64).filter(|b| *b <= u64::from(MAX_BPS)).ok_or("listing_malformed")? as u16;
        let terms = match object.get("terms") {
            None => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(_) => return Err("listing_malformed"),
        };
        if (bps > 0) != !terms.is_empty() {
            return Err("listing_terms_invalid");
        }
        (bps, terms)
    } else {
        (0, String::new())
    };
    let author = text(object, "author")?;
    let actor = text(object, "actor")?;
    let listing_id = text(object, "listingId")?;
    let title = text(object, "title")?;
    let body = text(object, "body")?;
    let kind = text(object, "kind")?;
    let escrow = text(object, "escrow")?;
    let token = text(object, "token")?;
    let pay_to = text(object, "payTo")?;
    let issued_at = text(object, "issuedAt")?;
    let expires_at = text(object, "expiresAt")?;
    let revision = revision_of(object)?;
    if !author_ok(author) || !actor_ok(actor) || !listing_id_ok(listing_id) {
        return Err("listing_malformed");
    }
    if title.trim().is_empty() || !plain_text(title, MAX_TITLE_CHARS, false) || !plain_text(body, MAX_BODY_CHARS, true) || !matches!(kind, "physical" | "digital") {
        return Err("listing_malformed");
    }
    // チェーン・エスクロー・トークンは、このアプリが固定した値と一致する物だけ。
    let chain_id = object.get("chainId").and_then(Value::as_u64).ok_or("listing_malformed")?;
    let pin = pin_in(pins, chain_id).ok_or("listing_chain")?;
    let pinned_escrow = if version == 2 { pin.escrow_v2.ok_or("listing_escrow_unpinned")? } else { pin.escrow };
    if !escrow.eq_ignore_ascii_case(pinned_escrow) {
        return Err("listing_escrow_unpinned");
    }
    if !token.eq_ignore_ascii_case(pin.token) {
        return Err("listing_token_unpinned");
    }
    let price = parse_price(text(object, "price")?).filter(|p| *p <= pin.hard_cap).ok_or("listing_price")?;
    if address_bytes(pay_to).is_none() || is_zero_address(pay_to) {
        return Err("listing_malformed");
    }
    let (issued_ms, expires_ms) = (parse_ms(issued_at).ok_or("listing_malformed")?, parse_ms(expires_at).ok_or("listing_malformed")?);
    if expires_ms <= issued_ms || expires_ms - issued_ms > MAX_LIFETIME_MS || issued_ms > now_ms + CLOCK_SKEW_MS {
        return Err("listing_malformed");
    }
    if expires_ms <= now_ms {
        return Err("listing_expired");
    }
    if !verify_document(doc, Some(author)) {
        return Err("listing_bad_signature");
    }
    if referral_bps > 0 {
        // 率は、支払先の財布の署名が価格・率・期限に結びついているときだけ効く（契約が同じ署名を検べる）。
        let deadline = terms_deadline(expires_ms);
        let digest = terms_digest(chain_id, pinned_escrow, &terms_contract_id(listing_id, revision).ok_or("listing_malformed")?, pin.token, price, referral_bps, deadline).ok_or("listing_malformed")?;
        let signer = recover_digest(&digest, &terms).ok_or("listing_terms_invalid")?;
        if !signer.eq_ignore_ascii_case(pay_to) {
            return Err("listing_terms_invalid");
        }
    }
    Ok(Listing {
        cid: cid_of(doc),
        author: author.to_owned(),
        actor: actor.to_owned(),
        listing_id: listing_id.to_owned(),
        title: title.to_owned(),
        body: body.to_owned(),
        kind: kind.to_owned(),
        chain_id,
        version,
        referral_bps,
        terms,
        escrow: pinned_escrow.to_owned(),
        token: pin.token.to_owned(),
        price,
        pay_to: pay_to.to_ascii_lowercase(),
        issued_at: issued_at.to_owned(),
        expires_at: expires_at.to_owned(),
        expires_ms,
        revision,
        doc: doc.clone(),
    })
}

/// 作者の取り消し：その出品の `revision` 以下の全版を取り下げる。
pub fn verify_listing_tombstone(doc: &Value) -> Check<ListingTombstone> {
    if jcs(doc).len() > MAX_TOMBSTONE_BYTES {
        return Err("listing_too_large");
    }
    let object = closed(doc, &TOMBSTONE_KEYS, TOMBSTONE_TYPE)?;
    let author = text(object, "author")?;
    let listing_id = text(object, "listingId")?;
    let revision = revision_of(object)?;
    if !author_ok(author) || !listing_id_ok(listing_id) || parse_ms(text(object, "issuedAt")?).is_none() {
        return Err("listing_malformed");
    }
    if !verify_document(doc, Some(author)) {
        return Err("listing_bad_signature");
    }
    Ok(ListingTombstone { cid: cid_of(doc), author: author.to_owned(), listing_id: listing_id.to_owned(), revision, doc: doc.clone() })
}

pub fn is_listing_doc(doc: &Value) -> bool {
    doc.get("type").and_then(Value::as_str) == Some(LISTING_TYPE)
}

pub fn is_tombstone_doc(doc: &Value) -> bool {
    doc.get("type").and_then(Value::as_str) == Some(TOMBSTONE_TYPE)
}

// ---------------------------------------------------------------------------
// 署名する前の文（売り手の端末が作る）
// ---------------------------------------------------------------------------

pub struct NewListing<'a> {
    pub author: &'a str,
    pub actor: &'a str,
    pub listing_id: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub kind: &'a str,
    pub price: u128,
    pub pay_to: &'a str,
    pub revision: u64,
}

/// 署名前の出品の文。エスクローとトークンは固定表から入れる（呼び出し側は渡せない）。
pub fn listing_statement(input: &NewListing<'_>, pin: &Pin, issued_at: &str, expires_at: &str) -> Value {
    json!({
        "v": 1, "type": LISTING_TYPE, "author": input.author, "actor": input.actor, "listingId": input.listing_id,
        "title": input.title, "body": input.body, "kind": input.kind, "chainId": pin.chain_id,
        "escrow": pin.escrow, "token": pin.token, "price": input.price.to_string(), "payTo": input.pay_to,
        "issuedAt": issued_at, "expiresAt": expires_at, "revision": input.revision,
    })
}

pub fn tombstone_statement(author: &str, listing_id: &str, revision: u64, issued_at: &str) -> Value {
    json!({ "v": 1, "type": TOMBSTONE_TYPE, "author": author, "listingId": listing_id, "revision": revision, "issuedAt": issued_at })
}

// ---------------------------------------------------------------------------
// 保管（object_post::Store の中。投稿と同じ許可の決まり）
// ---------------------------------------------------------------------------

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn covered(store: &Store, listing: &Listing) -> bool {
    store.listing_tombstones.iter().filter_map(|t| verify_listing_tombstone(t).ok()).any(|t| t.author == listing.author && t.listing_id == listing.listing_id && t.revision >= listing.revision)
}

/// 保管・配布・表示してよいか。理由は固定の語。購読中のブロックリストは作者の鍵と CID を見る（出品に Hub の origin は無い）。
pub fn permit(store: &Store, listing: &Listing, allowed: &BTreeSet<String>) -> Check<()> {
    if !allowed.contains(&listing.author) {
        return Err("not_followed");
    }
    if store.blocklist.authors.contains(&listing.author) || store.blocklist.cids.contains(&listing.cid) {
        return Err("blocked");
    }
    if covered(store, listing) {
        return Err("tombstoned");
    }
    Ok(())
}

pub fn absorb_listing(store: &mut Store, doc: &Value, allowed: &BTreeSet<String>, only_author: Option<&str>, out: &mut Absorbed) {
    let now = now_ms();
    let listing = match verify_listing(doc, now) {
        Ok(listing) => listing,
        Err(why) => {
            out.refuse(match why {
                "listing_bad_signature" => "bad_signature",
                "listing_expired" => "expired",
                _ => "invalid",
            });
            return;
        }
    };
    if only_author.is_some_and(|a| a != listing.author) {
        out.refuse("not_followed");
        return;
    }
    if let Err(why) = permit(store, &listing, allowed) {
        out.refuse(why);
        return;
    }
    if store.listings.iter().any(|d| cid_of(d) == listing.cid) {
        out.refuse("duplicate");
        return;
    }
    let held: Vec<Listing> = store.listings.iter().filter_map(|d| verify_listing(d, now).ok()).collect();
    if held.iter().any(|o| o.author == listing.author && o.listing_id == listing.listing_id && o.revision >= listing.revision) {
        out.refuse("superseded");
        return;
    }
    let replaces = held.iter().filter(|o| o.author == listing.author && o.listing_id == listing.listing_id).count();
    let by_author = held.iter().filter(|o| o.author == listing.author).count() - replaces;
    if store.listings.len() - replaces >= MAX_LISTINGS || by_author >= MAX_PER_AUTHOR {
        out.refuse("full");
        return;
    }
    // 同じ出品の古い版は、新しい版が入った時点で置き換える。
    let keep: Vec<Value> = store.listings.iter().filter(|d| verify_listing(d, now).ok().is_none_or(|o| !(o.author == listing.author && o.listing_id == listing.listing_id))).cloned().collect();
    store.listings = keep;
    store.listings.push(listing.doc);
    out.posts += 1;
}

pub fn absorb_tombstone(store: &mut Store, doc: &Value, allowed: &BTreeSet<String>, only_author: Option<&str>, out: &mut Absorbed) {
    let Ok(stone) = verify_listing_tombstone(doc) else {
        out.refuse("invalid");
        return;
    };
    if !allowed.contains(&stone.author) || only_author.is_some_and(|a| a != stone.author) {
        out.refuse("not_followed");
        return;
    }
    if store.listing_tombstones.iter().any(|t| cid_of(t) == stone.cid) {
        out.refuse("duplicate");
        return;
    }
    if store.listing_tombstones.len() >= MAX_TOMBSTONES {
        out.refuse("full");
        return;
    }
    store.listing_tombstones.push(stone.doc);
    out.tombstones += 1;
    prune(store, allowed);
}

/// 取り消し・ブロック・フォロー解除・期限切れで通らなくなった出品を消す。消した数を返す。
pub fn prune(store: &mut Store, allowed: &BTreeSet<String>) -> usize {
    let now = now_ms();
    let before = store.listings.len();
    let keep: Vec<Value> = store.listings.iter().filter(|d| verify_listing(d, now).ok().is_some_and(|l| permit(store, &l, allowed).is_ok())).cloned().collect();
    store.listings = keep;
    store.listing_tombstones.retain(|t| verify_listing_tombstone(t).ok().is_some_and(|s| allowed.contains(&s.author)));
    before - store.listings.len()
}

/// 表示・買える出品（毎回、署名・固定値・期限・許可を確かめ直す）。同じ出品は最新の版だけ。新しい順。
pub fn live(store: &Store, allowed: &BTreeSet<String>) -> Vec<Listing> {
    let now = now_ms();
    let mut all: Vec<Listing> = store.listings.iter().filter_map(|d| verify_listing(d, now).ok()).filter(|l| permit(store, l, allowed).is_ok()).collect();
    all.sort_by(|a, b| b.revision.cmp(&a.revision));
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    all.retain(|l| seen.insert((l.author.clone(), l.listing_id.clone())));
    all.sort_by(|a, b| b.issued_at.cmp(&a.issued_at).then(b.revision.cmp(&a.revision)));
    all
}

/// 買う前の取り出し：出品の ID と版が、いま表示してよい物のときだけ返す（窓の渡した本文は使わない）。
pub fn find_live(store: &Store, allowed: &BTreeSet<String>, listing_id: &str, revision: u64) -> Option<Listing> {
    live(store, allowed).into_iter().find(|l| l.listing_id == listing_id && l.revision == revision)
}

/// この作者の群れで配る出品と取り消し。作者が対象外・ブロック中なら空。
pub fn bundle(store: &Store, author: &str, allowed: &BTreeSet<String>) -> (Vec<Value>, Vec<Value>) {
    if !allowed.contains(author) || store.blocklist.authors.contains(author) {
        return (Vec::new(), Vec::new());
    }
    let listings = live(store, allowed).into_iter().filter(|l| l.author == author).map(|l| l.doc).collect();
    let stones = store.listing_tombstones.iter().filter(|t| verify_listing_tombstone(t).ok().is_some_and(|s| s.author == author)).cloned().collect();
    (listings, stones)
}

// ---------------------------------------------------------------------------
// 紹介（HubGoodsEscrowV2、docs/hub-referrals/DESIGN.md）
// ---------------------------------------------------------------------------

/// 契約の `termsDeadline`（uint48、秒）。出品の期限と同じ。
pub fn terms_deadline(expires_ms: i64) -> u64 {
    u64::try_from(expires_ms / 1000).unwrap_or(0)
}

/// 紹介率つき出品の `contractId`。売り手は買い手を知らずに署名するので、出品と版だけから決まる。
/// `keccak256("hub-p2p-terms-v2" || listingId(16 byte) || revision(u64 BE))`。この出品を買う注文は、この ID で `fundDirect` を呼ぶ
/// （エスクローの ID は買い手ごとに分かれるので重ならない。同じ買い手は同じ版を2回は買えない）。
pub fn terms_contract_id(listing_id: &str, revision: u64) -> Option<[u8; 32]> {
    if !listing_id_ok(listing_id) {
        return None;
    }
    let mut data = TERMS_DOMAIN.to_vec();
    data.extend_from_slice(&unhex(listing_id)?);
    data.extend_from_slice(&revision.to_be_bytes());
    Some(keccak(&data))
}

fn u64_word(value: u64) -> [u8; 32] {
    amount_word(u128::from(value))
}

/// EIP-712 ダイジェスト `ReferralTerms(bytes32 contractId,address token,uint128 price,uint16 referralBps,uint48 deadline)`、
/// ドメインは `EIP712("JKAMMA Goods Escrow", "2")` に chainId と V2 エスクロー。契約の `termsDigest` と同じ。
pub fn terms_digest(chain_id: u64, escrow_v2: &str, contract_id: &[u8; 32], token: &str, price: u128, referral_bps: u16, deadline: u64) -> Option<[u8; 32]> {
    let domain_type = keccak(b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)");
    let mut domain = domain_type.to_vec();
    domain.extend_from_slice(&keccak(ESCROW_V2_NAME.as_bytes()));
    domain.extend_from_slice(&keccak(ESCROW_V2_VERSION.as_bytes()));
    domain.extend_from_slice(&u64_word(chain_id));
    domain.extend_from_slice(&address_word(&address_bytes(escrow_v2)?));
    let mut body = keccak(b"ReferralTerms(bytes32 contractId,address token,uint128 price,uint16 referralBps,uint48 deadline)").to_vec();
    body.extend_from_slice(contract_id);
    body.extend_from_slice(&address_word(&address_bytes(token)?));
    body.extend_from_slice(&amount_word(price));
    body.extend_from_slice(&u64_word(u64::from(referral_bps)));
    body.extend_from_slice(&u64_word(deadline));
    let mut data = vec![0x19, 0x01];
    data.extend_from_slice(&keccak(&domain));
    data.extend_from_slice(&keccak(&body));
    Some(keccak(&data))
}

/// 売り手の財布に署名させる型付きデータ（`terms_digest` と同じ中身）。
pub fn terms_typed_data(chain_id: u64, escrow_v2: &str, contract_id: &[u8; 32], token: &str, price: u128, referral_bps: u16, deadline: u64) -> Value {
    json!({
        "types": {
            "EIP712Domain": [{ "name": "name", "type": "string" }, { "name": "version", "type": "string" }, { "name": "chainId", "type": "uint256" }, { "name": "verifyingContract", "type": "address" }],
            "ReferralTerms": [{ "name": "contractId", "type": "bytes32" }, { "name": "token", "type": "address" }, { "name": "price", "type": "uint128" }, { "name": "referralBps", "type": "uint16" }, { "name": "deadline", "type": "uint48" }],
        },
        "primaryType": "ReferralTerms",
        "domain": { "name": ESCROW_V2_NAME, "version": ESCROW_V2_VERSION, "chainId": chain_id, "verifyingContract": escrow_v2.to_ascii_lowercase() },
        "message": { "contractId": hex(contract_id), "token": token.to_ascii_lowercase(), "price": price.to_string(), "referralBps": referral_bps, "deadline": deadline },
    })
}

/// 65 バイトの署名（0x…130 hex）から、ダイジェストに署名したアドレス（小文字）。
pub fn recover_digest(digest: &[u8; 32], signature_hex: &str) -> Option<String> {
    use k256::ecdsa::{RecoveryId, Signature, VerifyingKey};
    let bytes = unhex(signature_hex).filter(|b| b.len() == 65)?;
    let signature = Signature::from_slice(&bytes[..64]).ok()?;
    let v = if bytes[64] >= 27 { bytes[64] - 27 } else { bytes[64] };
    let key = VerifyingKey::recover_from_prehash(digest, &signature, RecoveryId::from_byte(v)?).ok()?;
    let point = key.to_encoded_point(false);
    Some(hex(&keccak(&point.as_bytes()[1..])[12..]))
}

/// 紹介者として使える形か：アドレスの形・ゼロでない・買い手でも売り手でもない。手数料の受取先は契約が拒む（端末は知らない）ので、
/// 契約の `feeRecipient` を渡せるときは渡す。外れた値は、静かに捨てて紹介者なしで進める（呼び出し側）。
pub fn referrer_ok(referrer: &str, buyer: &str, seller: &str, fee_recipient: Option<&str>) -> bool {
    let r = referrer.to_ascii_lowercase();
    address_bytes(&r).is_some()
        && !is_zero_address(&r)
        && r != buyer.to_ascii_lowercase()
        && r != seller.to_ascii_lowercase()
        && fee_recipient.is_none_or(|f| r != f.to_ascii_lowercase())
}

/// 紹介リンク：`<hub>/p2p/listing/<id>?rev=<版>#ref=<アドレス>`。アドレスは URL の断片だけに入れ、サーバーへ出ない。
pub fn referral_link(hub_base: &str, listing_id: &str, revision: u64, referrer: &str) -> Option<String> {
    let r = referrer.to_ascii_lowercase();
    if !listing_id_ok(listing_id) || address_bytes(&r).is_none() || is_zero_address(&r) || revision == 0 {
        return None;
    }
    Some(format!("{}/p2p/listing/{listing_id}?rev={revision}#ref={r}", hub_base.trim_end_matches('/')))
}

/// 紹介リンクの読み取り：(出品 ID, 版, 紹介者)。形が外れたら None。
pub fn parse_referral_link(link: &str) -> Option<(String, u64, String)> {
    let url = reqwest::Url::parse(link.trim()).ok()?;
    if !matches!(url.scheme(), "https" | "http") {
        return None;
    }
    let mut parts = url.path_segments()?.filter(|p| !p.is_empty());
    if (parts.next()?, parts.next()?) != ("p2p", "listing") {
        return None;
    }
    let listing_id = parts.next()?.to_owned();
    if parts.next().is_some() || !listing_id_ok(&listing_id) {
        return None;
    }
    let revision = url.query_pairs().find(|(k, _)| k == "rev").and_then(|(_, v)| v.parse::<u64>().ok()).unwrap_or(1);
    let referrer = url.fragment()?.strip_prefix("ref=")?.to_ascii_lowercase();
    if revision == 0 || address_bytes(&referrer).is_none() || is_zero_address(&referrer) {
        return None;
    }
    Some((listing_id, revision, referrer))
}

/// 入金のあとの読み戻しが、組んだ買いと一致するか：入金済み・買い手・売り手・額、紹介者を使ったなら紹介者と紹介額まで。
/// 紹介者を使わなかったなら、契約に紹介者が記録されていてはならない。
pub fn funded_matches(state: &EscrowState, buyer: &str, listing: &Listing, purchase: &Purchase) -> bool {
    state.state == 1
        && state.buyer.eq_ignore_ascii_case(buyer)
        && state.seller.eq_ignore_ascii_case(&listing.pay_to)
        && state.amount == listing.price
        && match &purchase.referrer {
            Some(who) => state.referrer.as_deref().is_some_and(|r| r.eq_ignore_ascii_case(who)) && state.referral_amount == purchase.referral_amount,
            None => state.referrer.is_none() && state.referral_amount == 0,
        }
}

/// `referralBps` と価格から紹介額（契約と同じ：切り捨て）。
pub fn referral_amount(price: u128, referral_bps: u16) -> u128 {
    price.saturating_mul(u128::from(referral_bps)) / u128::from(MAX_BPS)
}

// ---------------------------------------------------------------------------
// 注文の ID と calldata
// ---------------------------------------------------------------------------

/// `keccak256("hub-p2p-order-v1" || listingId(16 byte) || revision(u64 BE) || 買い手のアドレス(20 byte) || 乱数(16 byte))`。注文ごとに新しい乱数。
pub fn contract_id(listing_id: &str, revision: u64, buyer: &str, nonce: &[u8; 16]) -> Option<[u8; 32]> {
    if !listing_id_ok(listing_id) {
        return None;
    }
    let mut data = ORDER_DOMAIN.to_vec();
    data.extend_from_slice(&unhex(listing_id)?);
    data.extend_from_slice(&revision.to_be_bytes());
    data.extend_from_slice(&address_bytes(buyer)?);
    data.extend_from_slice(nonce);
    Some(keccak(&data))
}

/// `p2pEscrowIdFor(buyer, contractId)` = keccak256(abi.encode(keccak256("p2p"), buyer, contractId))。以降の操作の ID。
pub fn escrow_id_for(buyer: &str, contract_id: &[u8; 32]) -> Option<[u8; 32]> {
    let mut data = Vec::with_capacity(96);
    data.extend_from_slice(&keccak(b"p2p"));
    data.extend_from_slice(&address_word(&address_bytes(buyer)?));
    data.extend_from_slice(contract_id);
    Some(keccak(&data))
}

/// `approve(escrow, amount)`：今回の価格ちょうど。無制限の承認は作らない。
pub fn approve_calldata(spender: &str, amount: u128) -> Option<String> {
    Some(call("approve(address,uint256)", &[address_word(&address_bytes(spender)?), amount_word(amount)]))
}

/// `fundDirect(contractId, seller, token, amount)`：手数料0のP2Pの道。
pub fn fund_direct_calldata(contract_id: &[u8; 32], seller: &str, token: &str, amount: u128) -> Option<String> {
    Some(call("fundDirect(bytes32,address,address,uint128)", &[*contract_id, address_word(&address_bytes(seller)?), address_word(&address_bytes(token)?), amount_word(amount)]))
}

/// V2 の `fundDirect(contractId, seller, token, amount, referrer, referralBps, termsDeadline, termsSig)`。
pub const FUND_DIRECT_V2_SIGNATURE: &str = "fundDirect(bytes32,address,address,uint128,address,uint16,uint48,bytes)";

pub fn fund_direct_v2_calldata(contract_id: &[u8; 32], seller: &str, token: &str, amount: u128, referrer: &str, referral_bps: u16, deadline: u64, terms_sig: &[u8]) -> Option<String> {
    let mut bytes = selector(FUND_DIRECT_V2_SIGNATURE).to_vec();
    for word in [*contract_id, address_word(&address_bytes(seller)?), address_word(&address_bytes(token)?), amount_word(amount), address_word(&address_bytes(referrer)?), u64_word(u64::from(referral_bps)), u64_word(deadline), u64_word(8 * 32)] {
        bytes.extend_from_slice(&word);
    }
    bytes.extend_from_slice(&u64_word(terms_sig.len() as u64));
    bytes.extend_from_slice(terms_sig);
    bytes.resize(bytes.len() + (32 - terms_sig.len() % 32) % 32, 0);
    Some(hex(&bytes))
}

/// 署名前の、版 2（紹介率つき）出品の文。V2 エスクローは固定表から。`terms` は `referral_bps > 0` のときだけ。
pub fn listing_statement_v2(input: &NewListing<'_>, pin: &Pin, issued_at: &str, expires_at: &str, referral_bps: u16, terms: Option<&str>) -> Option<Value> {
    let mut doc = listing_statement(input, pin, issued_at, expires_at);
    let object = doc.as_object_mut()?;
    object.insert("v".into(), json!(2));
    object.insert("escrow".into(), json!(pin.escrow_v2?));
    object.insert("referralBps".into(), json!(referral_bps));
    if let Some(terms) = terms.filter(|_| referral_bps > 0) {
        object.insert("terms".into(), json!(terms));
    }
    Some(doc)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Purchase {
    pub chain_id: u64,
    pub contract_id: String,
    pub escrow_id: String,
    /// (宛先, calldata)：approve（トークン）→ fundDirect（エスクロー）。どちらも固定表の宛先。
    pub calls: Vec<(String, String)>,
    pub summary: String,
    /// 実際に使う紹介者（外れた値は捨てて None）と、そのときの率・額。
    pub referrer: Option<String>,
    pub referral_bps: u16,
    pub referral_amount: u128,
    /// 入金を載せるエスクロー（版 1 は V1、版 2 は V2）。
    pub escrow: String,
}

/// 検査済みの出品から、買う道（承認＋入金）を組む。宛先はすべて固定表から、金額と受取人は検査済みの出品から。
pub fn build_purchase(listing: &Listing, buyer: &str, nonce: &[u8; 16]) -> Check<Purchase> {
    build_purchase_in(all_pins(), listing, buyer, nonce, None, None)
}

/// 紹介者つきの買い方。`referrer` が買い手・売り手・手数料の受取先・ゼロ・形の悪い値なら、捨てて紹介者なしで組む。
/// 紹介者を使うときだけ、`contractId` は出品と版から決まる（売り手の `terms` 署名がこの ID に結びついている）。
pub fn build_purchase_in(pins: &'static [Pin], listing: &Listing, buyer: &str, nonce: &[u8; 16], referrer: Option<&str>, fee_recipient: Option<&str>) -> Check<Purchase> {
    let pin = pin_in(pins, listing.chain_id).ok_or("listing_chain")?;
    let pinned_escrow = if listing.version == 2 { pin.escrow_v2.ok_or("listing_escrow_unpinned")? } else { pin.escrow };
    if !listing.escrow.eq_ignore_ascii_case(pinned_escrow) || !listing.token.eq_ignore_ascii_case(pin.token) {
        return Err("listing_escrow_unpinned");
    }
    if listing.price == 0 || listing.price > pin.hard_cap {
        return Err("listing_price");
    }
    let buyer = buyer.to_ascii_lowercase();
    if address_bytes(&buyer).is_none() || buyer == listing.pay_to {
        return Err("p2p_own_listing");
    }
    let used_referrer = referrer.filter(|r| listing.version == 2 && listing.referral_bps > 0 && referrer_ok(r, &buyer, &listing.pay_to, fee_recipient)).map(str::to_ascii_lowercase);
    let contract = if used_referrer.is_some() { terms_contract_id(&listing.listing_id, listing.revision).ok_or("listing_malformed")? } else { contract_id(&listing.listing_id, listing.revision, &buyer, nonce).ok_or("listing_malformed")? };
    let escrow_id = escrow_id_for(&buyer, &contract).ok_or("listing_malformed")?;
    let approve = approve_calldata(pinned_escrow, listing.price).ok_or("listing_malformed")?;
    let (fund, bps, amount) = if listing.version == 2 {
        let (who, bps, deadline, sig) = match &used_referrer {
            Some(who) => (who.as_str(), listing.referral_bps, terms_deadline(listing.expires_ms), unhex(&listing.terms).ok_or("listing_terms_invalid")?),
            None => ("0x0000000000000000000000000000000000000000", 0, 0, Vec::new()),
        };
        (fund_direct_v2_calldata(&contract, &listing.pay_to, pin.token, listing.price, who, bps, deadline, &sig).ok_or("listing_malformed")?, bps, referral_amount(listing.price, bps))
    } else {
        (fund_direct_calldata(&contract, &listing.pay_to, pin.token, listing.price).ok_or("listing_malformed")?, 0, 0)
    };
    let title: String = listing.title.chars().take(40).collect();
    let mut summary = format!(
        "P2P購入（手数料0）\n出品 {title}\nネットワーク {} ({})\n支払先 {}\n金額 {} {}（承認も同じ金額だけ）",
        pin.name,
        pin.chain_id,
        listing.pay_to,
        format_amount(listing.price, pin.decimals),
        pin.symbol,
    );
    if let Some(who) = &used_referrer {
        summary.push_str(&format!("\n紹介者 {who}\n紹介額 {} {}（売り手の取り分から。支払いは同じ）", format_amount(amount, pin.decimals), pin.symbol));
    }
    Ok(Purchase {
        chain_id: pin.chain_id,
        contract_id: hex(&contract),
        escrow_id: hex(&escrow_id),
        calls: vec![(pin.token.to_owned(), approve), (pinned_escrow.to_owned(), fund)],
        summary,
        referrer: used_referrer,
        referral_bps: bps,
        referral_amount: amount,
        escrow: pinned_escrow.to_owned(),
    })
}

// ---------------------------------------------------------------------------
// 注文後の操作
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    MarkShipped,
    Confirm,
    Release,
    Reclaim,
    RefundBySeller,
    Withdraw,
}

impl Action {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "markShipped" => Self::MarkShipped,
            "confirm" => Self::Confirm,
            "release" => Self::Release,
            "reclaim" => Self::Reclaim,
            "refundBySeller" => Self::RefundBySeller,
            "withdraw" => Self::Withdraw,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::MarkShipped => "markShipped",
            Self::Confirm => "confirm",
            Self::Release => "release",
            Self::Reclaim => "reclaim",
            Self::RefundBySeller => "refundBySeller",
            Self::Withdraw => "withdraw",
        }
    }

    fn signature(self) -> &'static str {
        match self {
            Self::MarkShipped => "markShipped(bytes32)",
            Self::Confirm => "confirm(bytes32)",
            Self::Release => "release(bytes32)",
            Self::Reclaim => "reclaim(bytes32)",
            Self::RefundBySeller => "refundBySeller(bytes32)",
            Self::Withdraw => "withdraw()",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::MarkShipped => "出荷済みにする",
            Self::Confirm => "受け取った",
            Self::Release => "売り手へ支払う（自動期限）",
            Self::Reclaim => "返金を請求する",
            Self::RefundBySeller => "買い手へ返金する",
            Self::Withdraw => "引き出す",
        }
    }
}

pub fn action_calldata(action: Action, escrow_id: &[u8; 32]) -> String {
    if action == Action::Withdraw {
        call(action.signature(), &[])
    } else {
        call(action.signature(), &[*escrow_id])
    }
}

/// `escrows(id)` の答え。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscrowState {
    pub buyer: String,
    pub seller: String,
    pub amount: u128,
    pub fee_base: u128,
    /// V2 だけ：入金時に固定された紹介額と紹介者（V1 は 0 / None）。
    pub referral_amount: u128,
    pub referrer: Option<String>,
    pub ship_by: u64,
    pub release_at: u64,
    /// 0 無し・1 入金済み・2 出荷済み・3 支払い済み・4 返金済み
    pub state: u8,
}

fn word_u128(word: &[u8]) -> Option<u128> {
    (word.len() == 32 && word[..16].iter().all(|b| *b == 0)).then(|| u128::from_be_bytes(word[16..].try_into().expect("16 bytes")))
}

fn word_address(word: &[u8]) -> Option<String> {
    (word.len() == 32 && word[..12].iter().all(|b| *b == 0)).then(|| hex(&word[12..]))
}

pub fn parse_escrow(result: &str) -> Check<EscrowState> {
    // V1：7語。V2：9語（紹介額と紹介者が feeBaseAmount の次に入る）。
    let bytes = unhex(result).filter(|b| b.len() == 7 * 32 || b.len() == 9 * 32).ok_or("p2p_chain_bad_answer")?;
    let v2 = bytes.len() == 9 * 32;
    let word = |i: usize| &bytes[i * 32..(i + 1) * 32];
    let small = |i: usize, max: u128| word_u128(word(i)).filter(|n| *n <= max).ok_or("p2p_chain_bad_answer");
    let skip = if v2 { 2 } else { 0 };
    let (referral_amount, referrer) = if v2 {
        let who = word_address(word(5)).ok_or("p2p_chain_bad_answer")?;
        (word_u128(word(4)).ok_or("p2p_chain_bad_answer")?, (!is_zero_address(&who)).then_some(who))
    } else {
        (0, None)
    };
    Ok(EscrowState {
        buyer: word_address(word(0)).ok_or("p2p_chain_bad_answer")?,
        seller: word_address(word(1)).ok_or("p2p_chain_bad_answer")?,
        amount: word_u128(word(2)).ok_or("p2p_chain_bad_answer")?,
        fee_base: word_u128(word(3)).ok_or("p2p_chain_bad_answer")?,
        referral_amount,
        referrer,
        ship_by: small(4 + skip, u128::from(u64::MAX))? as u64,
        release_at: small(5 + skip, u128::from(u64::MAX))? as u64,
        state: small(6 + skip, 4)? as u8,
    })
}

pub fn escrow_read_data(escrow_id: &[u8; 32]) -> String {
    call("escrows(bytes32)", &[*escrow_id])
}

pub fn claimable_read_data(address: &str) -> Option<String> {
    Some(call("claimable(address)", &[address_word(&address_bytes(address)?)]))
}

pub fn token_read_data() -> String {
    call("token()", &[])
}

/// V2 の `feeRecipient()`：紹介者にできないアドレス（契約も拒む）を、払う前に読む。
pub fn fee_recipient_read_data() -> String {
    call("feeRecipient()", &[])
}

pub fn parse_uint(result: &str) -> Check<u128> {
    unhex(result).and_then(|b| word_u128(&b)).ok_or("p2p_chain_bad_answer")
}

pub fn parse_address(result: &str) -> Check<String> {
    unhex(result).and_then(|b| word_address(&b)).ok_or("p2p_chain_bad_answer")
}

pub fn state_name(state: u8) -> &'static str {
    match state {
        1 => "funded",
        2 => "shipped",
        3 => "released",
        4 => "refunded",
        _ => "none",
    }
}

/// この財布（`me`）が注文でどちら側か。どちらでもなければ None。
pub fn role_of(me: &str, state: &EscrowState) -> Option<&'static str> {
    if state.state == 0 {
        return None;
    }
    if state.buyer.eq_ignore_ascii_case(me) {
        Some("buyer")
    } else if state.seller.eq_ignore_ascii_case(me) {
        Some("seller")
    } else {
        None
    }
}

/// いま押せる操作（契約の条件と同じ。`claimable` はこの財布の引き出せる額、`now` は秒）。
pub fn available_actions(role: &str, state: &EscrowState, claimable: u128, now: u64) -> Vec<Action> {
    let mut out = Vec::new();
    match role {
        "buyer" => {
            if state.state == 2 {
                out.push(Action::Confirm);
            }
            if state.state == 2 && now >= state.release_at {
                out.push(Action::Release);
            }
            if state.state == 1 && now >= state.ship_by {
                out.push(Action::Reclaim);
            }
        }
        "seller" => {
            if state.state == 1 && now < state.ship_by {
                out.push(Action::MarkShipped);
            }
            if state.state == 2 && now >= state.release_at {
                out.push(Action::Release);
            }
            if matches!(state.state, 1 | 2) {
                out.push(Action::RefundBySeller);
            }
        }
        _ => {}
    }
    if claimable > 0 && matches!(role, "buyer" | "seller") {
        out.push(Action::Withdraw);
    }
    out
}

// ---------------------------------------------------------------------------
// 試験
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
