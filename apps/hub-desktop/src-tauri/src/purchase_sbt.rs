//! 購入の証（SBT）の端末側。docs/hub-market/SBT_COMMITMENT_GATE.md の C レーン。
//! 使い捨て鍵（m/44'/60'/7713'/0'/i'）と秘密（m/44'/60'/7713'/1'/i' から HKDF）を、端末の24語から導く。
//! 鍵・秘密・24語はログにも Debug にも出さず、端末の外へ出すのは明かす値（商品鍵・秘密・署名）だけ。
//! 明かす先のハブの origin は、初回に必ずネイティブ確認を通す。決めは origin ごとに保存する。
//! 自動承認の予算と AI エージェントの購入の道は、ここに届かない（wallet_confirm.rs の試験が固定）。
//! チェーンの読み取りは2つの提供元を照合し、割れたら閉じる。

use std::path::PathBuf;

use bitcoin::bip32::{ChildNumber, Xpriv};
use bitcoin::secp256k1::Secp256k1;
use bitcoin::Network;
use hkdf::Hkdf;
use k256::ecdsa::SigningKey;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use sha3::{Digest, Keccak256};
use zeroize::{Zeroize, Zeroizing};

use crate::wallet_confirm::{is_format_char, Confirm};
use crate::wallet_net::{agree, json_rpc, Net};
use crate::wallet_seed::{seed_bytes, SeedStore};

/// 取り戻しの間隔（BIP-44 と同じ）。
pub const GAP: u32 = 20;
/// チャレンジの期限の上限（秒）。ハブは60秒で出す。時計のずれの余裕を見て緩める。
pub const MAX_CHALLENGE_TTL_SECS: u64 = 300;

const PURPOSE: u32 = 44;
const COIN_EVM: u32 = 60;
const ACCOUNT: u32 = 7713;
const BRANCH_SIGNING: u32 = 0;
const BRANCH_SECRET: u32 = 1;
const SECRET_INFO: &[u8] = b"jkamma-sbt-secret-v1";
const INNER_TAG: &str = "jkamma-sbt-inner-v1";
const COMMITMENT_TAG: &str = "jkamma-sbt-v1";
const DOMAIN_NAME: &str = "Hub Purchase Gate";
const DOMAIN_VERSION: &str = "1";
const REVEAL_TYPE: &str = "PurchaseGateReveal(string hubOrigin,string gateId,uint256 gateVersion,bytes32 nonce,uint256 expiresAt,bytes32 commitment)";
const DOMAIN_TYPE: &str = "EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)";

// ------------------------------------------------------------------ 小さな部品

fn keccak(data: &[u8]) -> [u8; 32] {
    let mut hasher = Keccak256::new();
    hasher.update(data);
    hasher.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str("0x");
    for b in bytes { out.push_str(&format!("{b:02x}")); }
    out
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let body = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"))?;
    if body.len() != N * 2 || !body.is_ascii() { return None; }
    let mut out = [0u8; N];
    for (i, slot) in out.iter_mut().enumerate() { *slot = u8::from_str_radix(&body[i * 2..i * 2 + 2], 16).ok()?; }
    Some(out)
}

fn word_u64(value: u64) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[24..].copy_from_slice(&value.to_be_bytes());
    out
}

fn word_address(address: &[u8; 20]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[12..].copy_from_slice(address);
    out
}

enum Tok<'a> { Str(&'a str), Word([u8; 32]) }

/// Solidity の abi.encode（頭と尾）。文字列は頭に位置、尾に長さと0埋めの本体。
fn abi_encode(items: &[Tok]) -> Vec<u8> {
    let head_len = items.len() * 32;
    let mut head = Vec::with_capacity(head_len);
    let mut tail: Vec<u8> = Vec::new();
    for item in items {
        match item {
            Tok::Word(word) => head.extend_from_slice(word),
            Tok::Str(text) => {
                head.extend_from_slice(&word_u64((head_len + tail.len()) as u64));
                tail.extend_from_slice(&word_u64(text.len() as u64));
                tail.extend_from_slice(text.as_bytes());
                tail.resize(tail.len() + (32 - text.len() % 32) % 32, 0);
            }
        }
    }
    head.extend_from_slice(&tail);
    head
}

fn address_of(key: &SigningKey) -> [u8; 20] {
    let public = key.verifying_key().to_encoded_point(false);
    let digest = keccak(&public.as_bytes()[1..]);
    let mut out = [0u8; 20];
    out.copy_from_slice(&digest[12..]);
    out
}

// ------------------------------------------------------------------ 鍵の導出

/// 24語のシードから作った親鍵。Debug は伏せ、捨てるとき消す。
struct Keys {
    master: Xpriv,
    secp: Secp256k1<bitcoin::secp256k1::All>,
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Keys(..)") }
}

impl Drop for Keys {
    fn drop(&mut self) { self.master.private_key.non_secure_erase(); }
}

impl Keys {
    fn load(seeds: &dyn SeedStore) -> Result<Keys, String> {
        let seed = seed_bytes(seeds)?;
        let master = Xpriv::new_master(Network::Bitcoin, &seed.0).map_err(|_| "purchase_sbt_derive_failed".to_owned())?;
        Ok(Keys { master, secp: Secp256k1::new() })
    }

    /// m/44'/60'/7713'/<branch>'/<index>'。どれも硬化。添字は 2^31 未満。
    fn derive(&self, branch: u32, index: u32) -> Result<Zeroizing<[u8; 32]>, String> {
        let path: Result<Vec<ChildNumber>, _> = [PURPOSE, COIN_EVM, ACCOUNT, branch, index].into_iter().map(ChildNumber::from_hardened_idx).collect();
        let path = path.map_err(|_| "purchase_sbt_index_invalid".to_owned())?;
        let mut child = self.master.derive_priv(&self.secp, &path).map_err(|_| "purchase_sbt_derive_failed".to_owned())?;
        let bytes = Zeroizing::new(child.private_key.secret_bytes());
        child.private_key.non_secure_erase();
        Ok(bytes)
    }

    fn signing_key(&self, index: u32) -> Result<SigningKey, String> {
        let bytes = self.derive(BRANCH_SIGNING, index)?;
        SigningKey::from_bytes(&(*bytes).into()).map_err(|_| "purchase_sbt_derive_failed".to_owned())
    }

    fn holder(&self, index: u32) -> Result<[u8; 20], String> { Ok(address_of(&self.signing_key(index)?)) }

    /// HKDF-SHA256（salt は空 = 32バイトの0、info は固定）。
    fn secret(&self, index: u32) -> Result<Zeroizing<[u8; 32]>, String> {
        let ikm = self.derive(BRANCH_SECRET, index)?;
        let hkdf = Hkdf::<Sha256>::new(None, &*ikm);
        let mut out = Zeroizing::new([0u8; 32]);
        hkdf.expand(SECRET_INFO, &mut *out).map_err(|_| "purchase_sbt_derive_failed".to_owned())?;
        Ok(out)
    }
}

pub fn inner_of(secret: &[u8; 32], holder: &[u8; 20]) -> [u8; 32] {
    let mut encoded = abi_encode(&[Tok::Str(INNER_TAG), Tok::Word(*secret), Tok::Word(word_address(holder))]);
    let out = keccak(&encoded);
    encoded.zeroize();
    out
}

pub fn commitment_of(chain_id: u64, sbt: &[u8; 20], product_key: &[u8; 32], inner: &[u8; 32]) -> [u8; 32] {
    keccak(&abi_encode(&[Tok::Str(COMMITMENT_TAG), Tok::Word(word_u64(chain_id)), Tok::Word(word_address(sbt)), Tok::Word(*product_key), Tok::Word(*inner)]))
}

pub fn product_key_of(commerce_origin: &str, product_uuid: &str) -> [u8; 32] {
    keccak(&abi_encode(&[Tok::Str("jkamma-sbt-product-v1"), Tok::Str(commerce_origin), Tok::Str(product_uuid)]))
}

// ------------------------------------------------------------------ 配備と読み取り

/// 読む先の SBT。チェーンは許可リストのものだけ：Fuji（43113）と、生成表が埋まっているときの Avalanche C-Chain（43114）。
/// 本番網は、固定した SBT（`p2p_market_pins::MAINNET_MARKET`）と一致するときだけ通す（表が空なら閉じる）。Fuji は従来どおり固定しない。
#[derive(Debug, Clone)]
pub struct Deployment {
    pub chain_id: u64,
    pub sbt: [u8; 20],
    pub rpcs: [&'static str; 2],
}

pub fn deployment(chain_id: u64, sbt: &str) -> Result<Deployment, String> {
    deployment_in(crate::p2p_market_pins::MAINNET_MARKET, chain_id, sbt)
}

pub fn deployment_in(mainnet: Option<(&'static str, &'static str)>, chain_id: u64, sbt: &str) -> Result<Deployment, String> {
    let rpcs = match chain_id {
        43113 => ["https://api.avax-test.network/ext/bc/C/rpc", "https://avalanche-fuji-c-chain-rpc.publicnode.com"],
        43114 => {
            let pinned = mainnet.map(|(_, pinned)| pinned).filter(|pinned| unhex::<20>(pinned).is_some_and(|a| a.iter().any(|b| *b != 0)));
            if pinned.is_none_or(|pinned| !pinned.eq_ignore_ascii_case(sbt)) { return Err("purchase_sbt_chain_unsupported".into()); }
            ["https://api.avax.network/ext/bc/C/rpc", "https://avalanche-c-chain-rpc.publicnode.com"]
        }
        _ => return Err("purchase_sbt_chain_unsupported".into()),
    };
    let sbt = unhex::<20>(sbt).ok_or_else(|| "purchase_sbt_params_invalid".to_owned())?;
    Ok(Deployment { chain_id, sbt, rpcs })
}

fn selector(signature: &str) -> [u8; 4] {
    let digest = keccak(signature.as_bytes());
    [digest[0], digest[1], digest[2], digest[3]]
}

async fn rpc_word<N: Net>(net: &N, rpc: &str, to: &[u8; 20], data: &[u8]) -> Result<[u8; 32], String> {
    let value = json_rpc(net, rpc, "eth_call", json!([{ "to": hex(to), "data": hex(data) }, "latest"])).await?;
    value.as_str().and_then(unhex::<32>).ok_or_else(|| "rpc_bad_response".to_owned())
}

/// 2つの提供元に同じ読み取りをして、揃ったときだけ値を返す。
async fn read_agreed<N: Net>(net: &N, dep: &Deployment, data: &[u8]) -> Result<[u8; 32], String> {
    let (first, second) = tokio::join!(rpc_word(net, dep.rpcs[0], &dep.sbt, data), rpc_word(net, dep.rpcs[1], &dep.sbt, data));
    agree(first, second)
}

async fn chain_id_of<N: Net>(net: &N, rpc: &str) -> Result<u64, String> {
    let value = json_rpc(net, rpc, "eth_chainId", json!([])).await?;
    let text = value.as_str().and_then(|t| t.strip_prefix("0x")).ok_or_else(|| "rpc_bad_response".to_owned())?;
    u64::from_str_radix(text, 16).map_err(|_| "rpc_bad_response".to_owned())
}

/// 2つの提供元が、許可リストのチェーンIDを名乗っていること。
async fn check_chain<N: Net>(net: &N, dep: &Deployment) -> Result<(), String> {
    let (first, second) = tokio::join!(chain_id_of(net, dep.rpcs[0]), chain_id_of(net, dep.rpcs[1]));
    if agree(first, second)? == dep.chain_id { Ok(()) } else { Err("purchase_sbt_chain_mismatch".into()) }
}

async fn holder_of<N: Net>(net: &N, dep: &Deployment, commitment: &[u8; 32]) -> Result<[u8; 32], String> {
    let mut data = selector("holderOf(bytes32)").to_vec();
    data.extend_from_slice(commitment);
    read_agreed(net, dep, &data).await
}

async fn commitment_at<N: Net>(net: &N, dep: &Deployment, holder: &[u8; 20]) -> Result<[u8; 32], String> {
    let mut data = selector("commitmentOf(address)").to_vec();
    data.extend_from_slice(&word_address(holder));
    read_agreed(net, dep, &data).await
}

// ------------------------------------------------------------------ 購入前（Commerce へ渡す inner）

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Prepared {
    pub index: u32,
    pub holder: String,
    pub inner: String,
}

/// 購入のとき Commerce に直接渡す値。秘密そのものは出さない。
pub fn prepare(seeds: &dyn SeedStore, index: u32) -> Result<Prepared, String> {
    let keys = Keys::load(seeds)?;
    let holder = keys.holder(index)?;
    let secret = keys.secret(index)?;
    Ok(Prepared { index, holder: hex(&holder), inner: hex(&inner_of(&secret, &holder)) })
}

// ------------------------------------------------------------------ 取り戻し

#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub index: u32,
    pub holder: String,
    pub commitment: String,
    /// 候補の商品鍵のうち、コミットメントが合ったもの。無ければ「中身の分からない購入」。
    pub product_key: Option<String>,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Recovered {
    pub found: Vec<Found>,
    /// 見つかった最後の次。端末の控えの数と大きい方を取ること（失敗した支払いの添字は戻さない）。
    pub next_index: u32,
}

/// 添字0から順に commitmentOf を読み、0が GAP 個続いたら止める。
pub async fn recover<N: Net>(net: &N, seeds: &dyn SeedStore, dep: &Deployment, candidates: &[String]) -> Result<Recovered, String> {
    let candidates: Vec<[u8; 32]> = candidates.iter().map(|c| unhex::<32>(c).ok_or_else(|| "purchase_sbt_params_invalid".to_owned())).collect::<Result<_, _>>()?;
    check_chain(net, dep).await?;
    let keys = Keys::load(seeds)?;
    let mut found = Vec::new();
    let mut empty = 0u32;
    let mut index = 0u32;
    while empty < GAP {
        let holder = keys.holder(index)?;
        let on_chain = commitment_at(net, dep, &holder).await?;
        if on_chain == [0u8; 32] {
            empty += 1;
        } else {
            empty = 0;
            let secret = keys.secret(index)?;
            let inner = inner_of(&secret, &holder);
            let product_key = candidates.iter().find(|key| commitment_of(dep.chain_id, &dep.sbt, key, &inner) == on_chain).map(|key| hex(key));
            found.push(Found { index, holder: hex(&holder), commitment: hex(&on_chain), product_key });
        }
        index = index.checked_add(1).ok_or_else(|| "purchase_sbt_index_invalid".to_owned())?;
    }
    let next_index = found.last().map_or(0, |f| f.index + 1);
    Ok(Recovered { found, next_index })
}

// ------------------------------------------------------------------ 明かす

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevealRequest {
    pub index: u32,
    pub chain_id: u64,
    pub sbt: String,
    pub product_key: String,
    pub hub_origin: String,
    pub gate_id: String,
    pub gate_version: u64,
    pub nonce: String,
    pub expires_at: u64,
}

impl std::fmt::Debug for RevealRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("RevealRequest(..)") }
}

/// ハブへ送る値。秘密は窓を通ってそのハブへだけ行く。Debug には出さない。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reveal {
    pub product_key: String,
    #[serde(serialize_with = "serialize_zeroizing")]
    pub secret: Zeroizing<String>,
    pub commitment: String,
    pub signature: String,
}

fn serialize_zeroizing<S: serde::Serializer>(value: &Zeroizing<String>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(value.as_str())
}

impl std::fmt::Debug for Reveal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Reveal(..)") }
}

/// 明かす先の許可。origin ごとに保存する。
pub trait OriginStore: Sync {
    fn approved(&self, origin: &str) -> Result<bool, String>;
    fn approve(&self, origin: &str) -> Result<(), String>;
}

#[derive(Serialize, Deserialize, Default)]
struct OriginFile { origins: Vec<String> }

pub struct FileOrigins(pub Option<PathBuf>);

impl FileOrigins {
    fn path(&self) -> Result<&PathBuf, String> { self.0.as_ref().ok_or_else(|| "purchase_sbt_store_unavailable".to_owned()) }
    fn load(&self) -> Result<OriginFile, String> {
        match std::fs::read_to_string(self.path()?) {
            Ok(text) => serde_json::from_str(&text).map_err(|_| "purchase_sbt_store_unavailable".to_owned()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(OriginFile::default()),
            Err(_) => Err("purchase_sbt_store_unavailable".into()),
        }
    }
}

impl OriginStore for FileOrigins {
    fn approved(&self, origin: &str) -> Result<bool, String> { Ok(self.load()?.origins.iter().any(|o| o == origin)) }
    fn approve(&self, origin: &str) -> Result<(), String> {
        let mut file = self.load()?;
        if file.origins.iter().any(|o| o == origin) { return Ok(()); }
        file.origins.push(origin.to_owned());
        let path = self.path()?;
        if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).map_err(|_| "purchase_sbt_store_unavailable".to_owned())?; }
        let text = serde_json::to_string(&file).map_err(|_| "purchase_sbt_store_unavailable".to_owned())?;
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, text).and_then(|_| std::fs::rename(&temp, path)).map_err(|_| "purchase_sbt_store_unavailable".to_owned())
    }
}

/// `https://host[:port]`（小文字、パス無し）。開発用に http の localhost と 127.0.0.1 も許す。
fn valid_origin(origin: &str) -> bool {
    let (secure, rest) = match (origin.strip_prefix("https://"), origin.strip_prefix("http://")) {
        (Some(rest), _) => (true, rest),
        (None, Some(rest)) => (false, rest),
        _ => return false,
    };
    let (host, port) = match rest.split_once(':') { Some((h, p)) => (h, Some(p)), None => (rest, None) };
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') || host.starts_with('-') { return false; }
    if !host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.') { return false; }
    if let Some(port) = port {
        if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u32>().map_or(true, |p| p == 0 || p > 65535) { return false; }
    }
    secure || host == "localhost" || host == "127.0.0.1"
}

fn valid_gate_id(gate_id: &str) -> bool {
    !gate_id.is_empty() && gate_id.len() <= 128 && gate_id.bytes().all(|b| (0x21..=0x7e).contains(&b)) && !gate_id.chars().any(is_format_char)
}

/// EIP-712 の署名の元（ダイジェスト）。ドメインは SBT のチェーンとアドレスに縛る。
pub fn reveal_digest(chain_id: u64, sbt: &[u8; 20], hub_origin: &str, gate_id: &str, gate_version: u64, nonce: &[u8; 32], expires_at: u64, commitment: &[u8; 32]) -> [u8; 32] {
    let domain_separator = keccak(&[
        keccak(DOMAIN_TYPE.as_bytes()).as_slice(),
        keccak(DOMAIN_NAME.as_bytes()).as_slice(),
        keccak(DOMAIN_VERSION.as_bytes()).as_slice(),
        word_u64(chain_id).as_slice(),
        word_address(sbt).as_slice(),
    ].concat());
    let struct_hash = keccak(&[
        keccak(REVEAL_TYPE.as_bytes()).as_slice(),
        keccak(hub_origin.as_bytes()).as_slice(),
        keccak(gate_id.as_bytes()).as_slice(),
        word_u64(gate_version).as_slice(),
        nonce.as_slice(),
        word_u64(expires_at).as_slice(),
        commitment.as_slice(),
    ].concat());
    keccak(&[&[0x19u8, 0x01][..], &domain_separator, &struct_hash].concat())
}

fn sign_digest(key: &SigningKey, digest: &[u8; 32]) -> Result<String, String> {
    let (signature, recovery) = key.sign_prehash_recoverable(digest).map_err(|_| "purchase_sbt_sign_failed".to_owned())?;
    let mut out = signature.to_bytes().to_vec();
    out.push(27 + recovery.to_byte());
    Ok(hex(&out))
}

fn check_not_expired(expires_at: u64, now: u64) -> Result<(), String> {
    if expires_at <= now { return Err("purchase_sbt_challenge_expired".into()); }
    if expires_at - now > MAX_CHALLENGE_TTL_SECS { return Err("purchase_sbt_challenge_invalid".into()); }
    Ok(())
}

fn confirmation_text(origin: &str) -> (String, String) {
    (
        "購入の証を示します".to_owned(),
        format!("ハブ: {origin}\nこのハブは、支払ったウォレットをチェーンから調べられます。"),
    )
}

/// 明かす。順序: 入力の検査と期限 → チェーンの所有 → 初回の確認 → 期限の再確認 → 署名。
/// 期限切れ・不正な入力・所有なし・確認の拒否では、署名しない。
pub async fn reveal<N: Net, C: Confirm>(net: &N, confirm: &C, seeds: &dyn SeedStore, origins: &dyn OriginStore, request: &RevealRequest, clock: &(dyn Fn() -> u64 + Sync)) -> Result<Reveal, String> {
    if !valid_origin(&request.hub_origin) || !valid_gate_id(&request.gate_id) { return Err("purchase_sbt_params_invalid".into()); }
    let nonce = unhex::<32>(&request.nonce).ok_or_else(|| "purchase_sbt_params_invalid".to_owned())?;
    let product_key = unhex::<32>(&request.product_key).ok_or_else(|| "purchase_sbt_params_invalid".to_owned())?;
    let dep = deployment(request.chain_id, &request.sbt)?;
    check_not_expired(request.expires_at, clock())?;

    let keys = Keys::load(seeds)?;
    let signing = keys.signing_key(request.index)?;
    let holder = address_of(&signing);
    let secret = keys.secret(request.index)?;
    let inner = inner_of(&secret, &holder);
    let commitment = commitment_of(dep.chain_id, &dep.sbt, &product_key, &inner);

    check_chain(net, &dep).await?;
    let owner = holder_of(net, &dep, &commitment).await?;
    if owner != word_address(&holder) { return Err("purchase_sbt_not_held".into()); }

    if !origins.approved(&request.hub_origin)? {
        let (summary, detail) = confirmation_text(&request.hub_origin);
        if !confirm.confirm(&summary, &detail).await? { return Err("wallet_user_rejected".into()); }
        origins.approve(&request.hub_origin)?;
    }
    check_not_expired(request.expires_at, clock())?;

    let digest = reveal_digest(dep.chain_id, &dep.sbt, &request.hub_origin, &request.gate_id, request.gate_version, &nonce, request.expires_at, &commitment);
    let signature = sign_digest(&signing, &digest)?;
    Ok(Reveal { product_key: hex(&product_key), secret: Zeroizing::new(hex(&*secret)), commitment: hex(&commitment), signature })
}

// ------------------------------------------------------------------ 命令（同梱の窓だけ）

/// 試験は実機の保存先に触れない。
pub(crate) fn origins_path() -> Option<PathBuf> {
    if cfg!(test) { return None; }
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(base).join("jkamma-hub").join("purchase-sbt-origins.json"))
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[tauri::command]
pub fn purchase_sbt_prepare(window: tauri::Webview, index: u32) -> Result<Prepared, String> {
    crate::wallet_native_only(&window)?;
    prepare(&crate::wallet_seed::KeyringStore, index)
}

#[tauri::command]
pub async fn purchase_sbt_recover(window: tauri::Webview, chain_id: u64, sbt: String, candidates: Vec<String>) -> Result<Recovered, String> {
    crate::wallet_native_only(&window)?;
    if candidates.len() > 100_000 { return Err("purchase_sbt_params_invalid".into()); }
    let dep = deployment(chain_id, &sbt)?;
    recover(&crate::wallet_net::Live, &crate::wallet_seed::KeyringStore, &dep, &candidates).await
}

#[tauri::command]
pub async fn purchase_sbt_reveal(window: tauri::Webview, app: tauri::AppHandle, request: RevealRequest) -> Result<Reveal, String> {
    crate::wallet_native_only(&window)?;
    reveal(&crate::wallet_net::Live, &crate::wallet_confirm::NativeDialog(&app), &crate::wallet_seed::KeyringStore, &FileOrigins(origins_path()), &request, &now_secs).await
}

#[cfg(test)]
#[path = "purchase_sbt_tests.rs"]
mod purchase_sbt_tests;
