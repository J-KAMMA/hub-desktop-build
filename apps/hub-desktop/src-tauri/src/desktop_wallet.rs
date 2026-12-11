//! Desktop EVM wallet. A secp256k1 key generated on this machine and kept in
//! the OS keyring — Hub never sees the private half, so the wallet stays
//! non-custodial. This is a separate entry from the agent session key: the
//! wallet signs user-approved money movement, the session key signs machine
//! grants, and mixing the two would blur both boundaries.
//!
//! The bundled main window (native wallet / tip / link actions) reaches this
//! core through the wallet_* commands in lib.rs. Web版Hubはアプリ内ブラウザで
//! 開けないので、ページ向けのウォレットブリッジは持たない——署名・送金は
//! すべてネイティブ面からの明示操作だけ。
//!
//! Every operation that signs or sends waits for an explicit approve/deny in
//! the main window.

use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use k256::ecdsa::SigningKey;
use serde_json::{json, Value};
use sha3::{Digest, Keccak256};
use tauri::AppHandle;

const SERVICE: &str = "jkamma-hub";
const KEY_ENTRY: &str = "evm-wallet-key";
const CONFIRM_TTL: Duration = Duration::from_secs(120);
const MAX_CONFIRM_SUMMARY_BYTES: usize = 8192;
const MAX_CONFIRM_DETAIL_BYTES: usize = 131072;
const MAX_CALLDATA_BYTES: usize = 32768;

/// 対応チェーン。Hub側の wallet-balance-verification.ts と同じ表——
/// 公開RPCを既定にして `HUB_WALLET_RPC_<chainId>` で上書きできる。
/// 本番網（mainnet）が既定の選択肢。テスト網は開発者設定がオンのときだけ選べる。
struct ChainInfo {
    id: u64,
    name: &'static str,
    symbol: &'static str,
    mainnet: bool,
    rpc: &'static str,
    /// 予備のRPC。読み取りだけが使い、送金は検証済みの1本に固定する。
    fallback_rpc: Option<&'static str>,
}

const DEFAULT_CHAIN: u64 = 43_114;

const CHAINS: &[ChainInfo] = &[
    ChainInfo { id: 43_114, name: "Avalanche C-Chain", symbol: "AVAX", mainnet: true, rpc: "https://api.avax.network/ext/bc/C/rpc", fallback_rpc: Some("https://avalanche.drpc.org") },
    ChainInfo { id: 137, name: "Polygon", symbol: "POL", mainnet: true, rpc: "https://polygon.drpc.org", fallback_rpc: None },
    ChainInfo { id: 1, name: "Ethereum", symbol: "ETH", mainnet: true, rpc: "https://ethereum.reth.rs/rpc", fallback_rpc: None },
    ChainInfo { id: 8_453, name: "Base", symbol: "ETH", mainnet: true, rpc: "https://mainnet.base.org", fallback_rpc: None },
    ChainInfo { id: 42_161, name: "Arbitrum One", symbol: "ETH", mainnet: true, rpc: "https://arb1.arbitrum.io/rpc", fallback_rpc: None },
    ChainInfo { id: 10, name: "OP Mainnet", symbol: "ETH", mainnet: true, rpc: "https://mainnet.optimism.io", fallback_rpc: None },
    // RealDEXのスワップ実行チェーン（2026-12-03、所有者承認）。RPCは ui/realdex-hosts.json にある2本で、eth_chainId を実測済み。
    ChainInfo { id: 130, name: "Unichain", symbol: "ETH", mainnet: true, rpc: "https://mainnet.unichain.org", fallback_rpc: Some("https://unichain-rpc.publicnode.com") },
    ChainInfo { id: 480, name: "World Chain", symbol: "ETH", mainnet: true, rpc: "https://worldchain-mainnet.g.alchemy.com/public", fallback_rpc: Some("https://480.rpc.thirdweb.com") },
    ChainInfo { id: 42_220, name: "Celo", symbol: "CELO", mainnet: true, rpc: "https://forno.celo.org/", fallback_rpc: Some("https://celo.drpc.org/") },
    ChainInfo { id: 7_777_777, name: "Zora", symbol: "ETH", mainnet: true, rpc: "https://rpc.zora.energy/", fallback_rpc: Some("https://zora.drpc.org/") },
    ChainInfo { id: 143, name: "Monad", symbol: "MON", mainnet: true, rpc: "https://rpc.monad.xyz", fallback_rpc: Some("https://monad-mainnet.drpc.org") },
    ChainInfo { id: 59_144, name: "Linea", symbol: "ETH", mainnet: true, rpc: "https://rpc.linea.build", fallback_rpc: Some("https://linea-rpc.publicnode.com") },
    ChainInfo { id: 57_073, name: "Ink", symbol: "ETH", mainnet: true, rpc: "https://rpc-gel.inkonchain.com", fallback_rpc: Some("https://ink-rpc.publicnode.com") },
    ChainInfo { id: 100, name: "Gnosis", symbol: "xDAI", mainnet: true, rpc: "https://rpc.gnosischain.com/", fallback_rpc: Some("https://gnosis-rpc.publicnode.com/") },
    // HyperEVM（2026-12-07、所有者承認）。公式RPCと drpc の2本で、eth_chainId=0x3e7 と最新ブロックを実測済み（送受信と残高は最新状態で足りる）。
    // RealDEXの見積は過去ブロック指定に答える別の2本（cctp-v2.ts の注記）を使う。
    ChainInfo { id: 999, name: "HyperEVM", symbol: "HYPE", mainnet: true, rpc: "https://rpc.hyperliquid.xyz/evm", fallback_rpc: Some("https://hyperliquid.drpc.org") },
    // 主要EVMの追加（2026-12-07、所有者決定「主要なものならなんでも追加でよくね」）。RPCは eth_chainId を実測済み（2026-12-07）。
    ChainInfo { id: 56, name: "BNB Chain", symbol: "BNB", mainnet: true, rpc: "https://bsc-dataseed.bnbchain.org", fallback_rpc: Some("https://bsc-rpc.publicnode.com") },
    ChainInfo { id: 146, name: "Sonic", symbol: "S", mainnet: true, rpc: "https://rpc.soniclabs.com", fallback_rpc: Some("https://sonic-rpc.publicnode.com") },
    ChainInfo { id: 5_000, name: "Mantle", symbol: "MNT", mainnet: true, rpc: "https://rpc.mantle.xyz", fallback_rpc: Some("https://mantle-rpc.publicnode.com") },
    ChainInfo { id: 534_352, name: "Scroll", symbol: "ETH", mainnet: true, rpc: "https://rpc.scroll.io", fallback_rpc: Some("https://scroll-rpc.publicnode.com") },
    ChainInfo { id: 80_094, name: "Berachain", symbol: "BERA", mainnet: true, rpc: "https://rpc.berachain.com", fallback_rpc: Some("https://berachain-rpc.publicnode.com") },
    ChainInfo { id: 1_329, name: "Sei", symbol: "SEI", mainnet: true, rpc: "https://evm-rpc.sei-apis.com", fallback_rpc: Some("https://sei-evm-rpc.publicnode.com") },
    ChainInfo { id: 43_113, name: "Avalanche Fuji", symbol: "AVAX", mainnet: false, rpc: "https://api.avax-test.network/ext/bc/C/rpc", fallback_rpc: None },
    ChainInfo { id: 1_001, name: "Kaia Kairos", symbol: "KAIA", mainnet: false, rpc: "https://public-en-kairos.node.kaia.io", fallback_rpc: None },
    // rpc-amoy.polygon.technology は廃止されDNSが引けない（2026-10-15確認）。Hubサーバー側の
    // wallet-balance-verification.ts と同じ publicnode を既定にする。
    ChainInfo { id: 80_002, name: "Polygon Amoy", symbol: "POL", mainnet: false, rpc: "https://polygon-amoy-bor-rpc.publicnode.com", fallback_rpc: None },
    ChainInfo { id: 84_532, name: "Base Sepolia", symbol: "ETH", mainnet: false, rpc: "https://sepolia.base.org", fallback_rpc: None },
];

/// 残高を表示する既知トークン。アドレスは本番網でeth_callにより
/// symbol()=JPYC・decimals()=18 を確認したもの（2026-10-15）。
struct KnownToken { chain_id: u64, symbol: &'static str, address: &'static str, decimals: u32 }

const KNOWN_TOKENS: &[KnownToken] = &[
    KnownToken { chain_id: 43_114, symbol: "JPYC", address: "0xE7C3D8C9a439feDe00D2600032D5dB0Be71C3c29", decimals: 18 },
    KnownToken { chain_id: 137, symbol: "JPYC", address: "0xE7C3D8C9a439feDe00D2600032D5dB0Be71C3c29", decimals: 18 },
    KnownToken { chain_id: 1, symbol: "JPYC", address: "0xE7C3D8C9a439feDe00D2600032D5dB0Be71C3c29", decimals: 18 },
];

/// 端末ごとのウォレット設定。選択中のネットワークと、テスト網を出す開発者設定。
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WalletSettings {
    #[serde(rename = "chainId")]
    chain_id: u64,
    developer: bool,
}

impl WalletSettings {
    const DEFAULT: WalletSettings = WalletSettings { chain_id: DEFAULT_CHAIN, developer: false };

    /// 許可リストに無い・開発者設定が無いのにテスト網、は既定へ戻す。
    fn normalized(self) -> WalletSettings {
        match chain_info(self.chain_id) {
            Some(chain) if chain.mainnet || self.developer => self,
            _ => WalletSettings { chain_id: DEFAULT_CHAIN, developer: self.developer },
        }
    }

    fn parse(text: &str) -> WalletSettings {
        serde_json::from_str::<WalletSettings>(text).map(WalletSettings::normalized).unwrap_or(WalletSettings::DEFAULT)
    }

    /// 明示的なネットワーク切り替え。選べないチェーンは拒否する。
    fn select(self, chain_id: u64) -> Result<WalletSettings, String> {
        let chain = chain_info(chain_id).ok_or("wallet_chain_unsupported")?;
        if !chain.mainnet && !self.developer { return Err("wallet_chain_unsupported".into()); }
        Ok(WalletSettings { chain_id, developer: self.developer })
    }

    fn with_developer(self, developer: bool) -> WalletSettings {
        WalletSettings { chain_id: self.chain_id, developer }.normalized()
    }
}

fn chain_info(chain_id: u64) -> Option<&'static ChainInfo> {
    CHAINS.iter().find(|chain| chain.id == chain_id)
}

struct Pending {
    id: String,
    deadline: Instant,
    responder: Option<tokio::sync::oneshot::Sender<Decision>>,
}

#[derive(Debug, PartialEq)]
enum Decision { Approved, Denied, Expired }

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static CONFIRMED_OPERATION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static SETTINGS: Mutex<Option<WalletSettings>> = Mutex::new(None);

fn keyring_entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, KEY_ENTRY)
        .map_err(|_| "credential_store_unavailable".to_owned())
}

fn load_key() -> Result<Option<SigningKey>, String> {
    match keyring_entry()?.get_password() {
        Ok(secret) => SigningKey::from_slice(
            &hex_decode_fixed::<32>(&secret).ok_or("wallet_key_state_invalid")?,
        )
        .map(Some)
        .map_err(|_| "wallet_key_state_invalid".to_owned()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err("credential_store_unavailable".to_owned()),
    }
}

fn require_key() -> Result<SigningKey, String> {
    if let Some(key) = load_key()? {
        return Ok(key);
    }
    let key = SigningKey::random(&mut rand::rngs::OsRng);
    keyring_entry()?
        .set_password(&hex_encode(&key.to_bytes()))
        .map_err(|_| "credential_store_unavailable".to_owned())?;
    Ok(key)
}

/// 鍵を消す。リンクや履歴は残るが、この端末ではもう署名できない。
pub fn destroy_wallet() -> Result<(), String> {
    match keyring_entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err("credential_store_unavailable".to_owned()),
    }
}

// ---- 書き出し・取り込みの口（wallet_transfer.rs だけが使う。docs/hub-desktop-wallet/IMPORT-EXPORT-2026-12-12.md）。
// 鍵の32バイトは Zeroizing で渡し、表示・保存の判断（OS の本人確認を含む）は wallet_transfer.rs が持つ。

const KEY_BACKED_UP_ENTRY: &str = "evm-wallet-key-backed-up";

fn zeroizing_key_bytes(key: &SigningKey) -> zeroize::Zeroizing<[u8; 32]> {
    use zeroize::Zeroize;
    let mut bytes = key.to_bytes();
    let mut out = zeroize::Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&bytes);
    bytes.as_mut_slice().zeroize();
    out
}

/// いまの鍵（作らない）。無ければ None。
pub(crate) fn evm_key_bytes() -> Result<Option<zeroize::Zeroizing<[u8; 32]>>, String> {
    Ok(load_key()?.map(|key| zeroizing_key_bytes(&key)))
}

/// 鍵を置き換える。secp256k1 の鍵として正しくなければ書かない。
pub(crate) fn store_evm_key(bytes: &[u8; 32]) -> Result<(), String> {
    let key = SigningKey::from_slice(bytes).map_err(|_| "wallet_key_invalid".to_owned())?;
    let text = zeroize::Zeroizing::new(hex_encode(zeroizing_key_bytes(&key).as_slice()));
    keyring_entry()?.set_password(&text).map_err(|_| "credential_store_unavailable".to_owned())
}

pub(crate) fn evm_address_of_bytes(bytes: &[u8; 32]) -> Result<String, String> {
    SigningKey::from_slice(bytes).map(|key| address_of(&key)).map_err(|_| "wallet_key_invalid".to_owned())
}

/// 語の EVM アカウント0（`m/44'/60'/0'/0/0`、MetaMask と同じ）の鍵。
pub(crate) fn evm_account_zero(seed: &[u8]) -> Result<zeroize::Zeroizing<[u8; 32]>, String> {
    let account = derive_at(seed, &[(44, true), (60, true), (0, true), (0, false), (0, false)])?;
    Ok(zeroizing_key_bytes(&account.0))
}

pub(crate) fn evm_key_backed_up() -> Result<bool, String> {
    match keyring::Entry::new(SERVICE, KEY_BACKED_UP_ENTRY).map_err(|_| "credential_store_unavailable".to_owned())?.get_password() {
        Ok(value) => Ok(value == "1"),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(_) => Err("credential_store_unavailable".to_owned()),
    }
}

pub(crate) fn set_evm_key_backed_up(value: bool) -> Result<(), String> {
    keyring::Entry::new(SERVICE, KEY_BACKED_UP_ENTRY).map_err(|_| "credential_store_unavailable".to_owned())?
        .set_password(if value { "1" } else { "0" }).map_err(|_| "credential_store_unavailable".to_owned())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2 + 2);
    out.push_str("0x");
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn hex_decode(input: &str) -> Option<Vec<u8>> {
    let body = input.strip_prefix("0x").unwrap_or(input);
    if body.len() % 2 != 0 || !body.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(
        (0..body.len() / 2)
            .map(|i| u8::from_str_radix(&body[i * 2..i * 2 + 2], 16).unwrap())
            .collect(),
    )
}

fn hex_decode_fixed<const N: usize>(input: &str) -> Option<[u8; N]> {
    hex_decode(input)?.try_into().ok()
}

fn keccak256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Keccak256::new();
    hasher.update(data);
    hasher.finalize().into()
}

fn address_of(key: &SigningKey) -> String {
    let public = key.verifying_key().to_encoded_point(false);
    let digest = keccak256(&public.as_bytes()[1..]);
    format!("0x{}", &hex_encode(&digest[12..])[2..])
}

/// この端末のウォレットアドレス。未作成なら鍵を生成する——アドレスを見る
/// だけで鍵ができるのはモバイル版と同じ振る舞い。
pub fn wallet_address() -> Result<String, String> {
    Ok(address_of(&require_key()?))
}

// ----------------------------------------------------- ネットワーク選択

#[cfg(not(test))]
fn settings_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME"))?;
    Some(std::path::PathBuf::from(base).join("jkamma-hub").join("wallet-settings.json"))
}

/// テストは実機の設定ファイルを読み書きしない。
#[cfg(test)]
fn settings_path() -> Option<std::path::PathBuf> { None }

fn load_settings_from(path: &std::path::Path) -> WalletSettings {
    std::fs::read_to_string(path).map(|text| WalletSettings::parse(&text)).unwrap_or(WalletSettings::DEFAULT)
}

fn save_settings_to(path: &std::path::Path, settings: &WalletSettings) -> Result<(), String> {
    let directory = path.parent().ok_or("wallet_settings_unavailable")?;
    std::fs::create_dir_all(directory).map_err(|_| "wallet_settings_unavailable".to_owned())?;
    let temporary = path.with_extension("json.tmp");
    let text = serde_json::to_string(settings).map_err(|_| "wallet_settings_unavailable".to_owned())?;
    std::fs::write(&temporary, text).map_err(|_| "wallet_settings_unavailable".to_owned())?;
    std::fs::rename(&temporary, path).map_err(|_| "wallet_settings_unavailable".to_owned())
}

fn settings() -> WalletSettings {
    let mut slot = SETTINGS.lock().unwrap_or_else(|e| e.into_inner());
    *slot.get_or_insert_with(|| settings_path().map(|path| load_settings_from(&path)).unwrap_or(WalletSettings::DEFAULT))
}

/// 設定を変える。保存に失敗したときはメモリも変えない。
fn update_settings(change: impl FnOnce(WalletSettings) -> Result<WalletSettings, String>) -> Result<WalletSettings, String> {
    let mut slot = SETTINGS.lock().unwrap_or_else(|e| e.into_inner());
    let current = *slot.get_or_insert_with(|| settings_path().map(|path| load_settings_from(&path)).unwrap_or(WalletSettings::DEFAULT));
    let next = change(current)?;
    if next != current {
        if let Some(path) = settings_path() { save_settings_to(&path, &next)?; }
    }
    *slot = Some(next);
    Ok(next)
}

fn current_chain() -> u64 {
    settings().chain_id
}

fn chain_name(chain_id: u64) -> Option<&'static str> {
    chain_info(chain_id).map(|chain| chain.name)
}

/// 呼び出し側が示したチェーンが、選択中のチェーンと同じことを要求する。
/// 違うときは黙って切り替えず、UIが確認を取れるよう要求チェーンを返す。
fn require_chain_selected(selected: u64, requested: u64) -> Result<(), String> {
    chain_info(requested).ok_or("wallet_chain_unsupported")?;
    if selected == requested { Ok(()) } else { Err(format!("wallet_chain_switch_required:{requested}")) }
}

fn ensure_selected(chain_id: u64) -> Result<(), String> {
    require_chain_selected(current_chain(), chain_id)
}

/// 型付きデータの domain.chainId（あれば）。選択中のチェーンと違う署名は作らない。
fn typed_data_chain(typed_data: &Value) -> Result<Option<u64>, String> {
    let Some(raw) = typed_data.get("domain").and_then(|domain| domain.get("chainId")) else { return Ok(None); };
    let word = abi_uint(raw).map_err(|_| "typed_data_invalid".to_owned())?;
    if word[..24].iter().any(|byte| *byte != 0) { return Err("wallet_chain_unsupported".into()); }
    Ok(Some(u64::from_be_bytes(word[24..].try_into().expect("8 bytes"))))
}

fn ensure_typed_data_chain(typed_data: &Value) -> Result<(), String> {
    match typed_data_chain(typed_data)? {
        Some(chain_id) => ensure_selected(chain_id),
        None => Ok(()),
    }
}

/// 接続先の候補。環境変数で上書きしたときはその1本だけを使う。
fn chain_rpcs(chain_id: u64) -> Result<Vec<String>, String> {
    let chain = chain_info(chain_id).ok_or("wallet_chain_unsupported")?;
    if let Ok(value) = std::env::var(format!("HUB_WALLET_RPC_{chain_id}")) {
        if !value.trim().is_empty() {
            return Ok(vec![value.trim().to_owned()]);
        }
    }
    Ok(std::iter::once(chain.rpc).chain(chain.fallback_rpc).chain(extra_rpcs(chain_id).iter().copied()).map(str::to_owned).collect())
}

/// 3本目以降の候補。公開RPCは同じIPから多く叩かれると429や "rate limit" を返すので、
/// Avalanche C-Chain（既定チェーン）だけ鍵なし・https の公開RPCを足す（2026-12-05）。
/// 2本目の avalanche.drpc.org は無料枠が小さく、RealDEX の探索と重なると落ちる。
fn extra_rpcs(chain_id: u64) -> &'static [&'static str] {
    match chain_id {
        // PublicNode（Allnodes運営）と Tenderly Gateway。どちらも eth_chainId=0xa86a と eth_getBalance を実測済み。
        43_114 => &["https://avalanche-c-chain-rpc.publicnode.com", "https://avalanche-mainnet.gateway.tenderly.co"],
        _ => &[],
    }
}

/// 429 または「レート制限」を知らせる答えか。読み取りの接続先選びだけに使う。
fn is_rate_limited(error: &str) -> bool {
    if error == "rpc_rate_limited" { return true; }
    let lower = error.to_ascii_lowercase();
    lower.starts_with("rpc:") && ["rate limit", "rate-limit", "ratelimit", "too many requests", "request limit", "exceeded the", "capacity exceeded", "limit exceeded"].iter().any(|needle| lower.contains(needle))
}

const RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(30);

/// レート制限を返した接続先を短い間だけ後ろへ回す。順序にしか効かず、答えの検証は変えない。
#[derive(Default)]
struct Cooldowns(std::collections::HashMap<String, Instant>);

impl Cooldowns {
    fn mark(&mut self, endpoint: &str, now: Instant) { self.0.insert(endpoint.to_owned(), now + RATE_LIMIT_BACKOFF); }
    /// 休止中でない接続先を元の順で先に、休止中のものを最後に並べる。
    /// 休止中も捨てない（読み取りだけなので、他が全滅なら最後に試す）。
    fn order(&mut self, endpoints: Vec<String>, now: Instant) -> Vec<String> {
        self.0.retain(|_, until| *until > now);
        let (cooled, ready): (Vec<_>, Vec<_>) = endpoints.into_iter().partition(|endpoint| self.0.contains_key(endpoint));
        ready.into_iter().chain(cooled).collect()
    }
}

static COOLDOWNS: std::sync::Mutex<Option<Cooldowns>> = std::sync::Mutex::new(None);

fn ordered_candidates(endpoints: Vec<String>) -> Vec<String> {
    let mut guard = COOLDOWNS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.get_or_insert_with(Cooldowns::default).order(endpoints, Instant::now())
}

fn note_failure(endpoint: &str, error: &str) {
    if is_rate_limited(error) {
        let mut guard = COOLDOWNS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get_or_insert_with(Cooldowns::default).mark(endpoint, Instant::now());
    }
}

fn chain_rpc(chain_id: u64) -> Result<String, String> {
    chain_rpcs(chain_id)?.into_iter().next().ok_or_else(|| "wallet_chain_unsupported".to_owned())
}

/// 候補のうち eth_chainId が一致した最初の1本。どれも一致しなければ失敗する。
async fn verified_endpoint(chain_id: u64) -> Result<String, String> {
    let mut last = "rpc_unreachable".to_owned();
    for endpoint in ordered_candidates(chain_rpcs(chain_id)?) {
        match rpc_call_at(&endpoint, "eth_chainId", json!([])).await {
            Ok(value) if fee_quantity_u64(&value).ok() == Some(chain_id) => return Ok(endpoint),
            Ok(_) => last = "wallet_chain_mismatch".to_owned(),
            Err(error) => { note_failure(&endpoint, &error); last = error; }
        }
    }
    Err(last)
}

// ---------------------------------------------------------------- 署名

fn sign_digest(key: &SigningKey, digest: &[u8; 32]) -> String {
    let (signature, recovery) = key
        .sign_prehash_recoverable(digest)
        .expect("signing a digest cannot fail");
    let mut bytes = signature.to_bytes().to_vec();
    bytes.push(27 + recovery.is_y_odd() as u8);
    hex_encode(&bytes)
}

// ---------------------------------------------------------------- EIP-712

fn abi_word(bytes: &[u8]) -> [u8; 32] {
    let mut word = [0u8; 32];
    word[32 - bytes.len()..].copy_from_slice(bytes);
    word
}

/// 10進文字列を256bit符号なし整数へ。桁ごとの乗算加算で溢れは弾く。
fn dec_to_word(text: &str) -> Option<[u8; 32]> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut word = [0u8; 32];
    for digit in text.bytes() {
        let mut carry = (digit - b'0') as u16;
        for byte in word.iter_mut().rev() {
            let value = (*byte as u16) * 10 + carry;
            *byte = value as u8;
            carry = value >> 8;
        }
        if carry > 0 {
            return None;
        }
    }
    Some(word)
}

fn abi_uint(value: &Value) -> Result<[u8; 32], String> {
    let word = match value {
        Value::String(s) => {
            if let Some(hex) = s.strip_prefix("0x") {
                let raw = hex_decode(hex).ok_or("typed_data_invalid")?;
                if raw.len() > 32 {
                    return Err("typed_data_invalid".to_owned());
                }
                abi_word(&raw)
            } else {
                dec_to_word(s).ok_or("typed_data_invalid")?
            }
        }
        Value::Number(n) => abi_word(
            &n.as_u64()
                .ok_or("typed_data_invalid")?
                .to_be_bytes(),
        ),
        _ => return Err("typed_data_invalid".to_owned()),
    };
    Ok(word)
}

fn encode_atomic(
    type_name: &str,
    value: &Value,
    types: &Value,
    primary: &str,
) -> Result<Vec<u8>, String> {
    if let Some(inner) = type_name.strip_suffix("[]") {
        let items = value
            .as_array()
            .ok_or_else(|| "typed_data_invalid".to_owned())?;
        let mut concat = Vec::new();
        for item in items {
            concat.extend(encode_atomic(inner, item, types, primary)?);
        }
        return Ok(keccak256(&concat).to_vec());
    }
    if let Some(fields) = types.get(type_name) {
        return Ok(hash_struct(type_name, fields, value, types, primary)?.to_vec());
    }
    if type_name == "string" {
        return Ok(keccak256(
            value
                .as_str()
                .ok_or_else(|| "typed_data_invalid".to_owned())?
                .as_bytes(),
        )
        .to_vec());
    }
    if type_name == "bytes" {
        let raw = hex_decode(
            value
                .as_str()
                .ok_or_else(|| "typed_data_invalid".to_owned())?,
        )
        .ok_or_else(|| "typed_data_invalid".to_owned())?;
        return Ok(keccak256(&raw).to_vec());
    }
    if let Some(fixed) = type_name
        .strip_prefix("bytes")
        .filter(|n| !n.is_empty() && !n.starts_with(|c: char| c == 'x'))
    {
        let size: usize = fixed.parse().map_err(|_| "typed_data_invalid")?;
        if size == 0 || size > 32 {
            return Err("typed_data_invalid".to_owned());
        }
        let raw = hex_decode(
            value
                .as_str()
                .ok_or_else(|| "typed_data_invalid".to_owned())?,
        )
        .ok_or_else(|| "typed_data_invalid".to_owned())?;
        if raw.len() != size {
            return Err("typed_data_invalid".to_owned());
        }
        let mut word = [0u8; 32];
        word[..size].copy_from_slice(&raw);
        return Ok(word.to_vec());
    }
    if type_name == "address" {
        let raw = hex_decode_fixed::<20>(
            value
                .as_str()
                .ok_or_else(|| "typed_data_invalid".to_owned())?,
        )
        .ok_or_else(|| "typed_data_invalid".to_owned())?;
        return Ok(abi_word(&raw).to_vec());
    }
    if type_name == "bool" {
        let flag = value
            .as_bool()
            .ok_or_else(|| "typed_data_invalid".to_owned())?;
        return Ok(abi_word(&[flag as u8]).to_vec());
    }
    if type_name
        .strip_prefix("uint")
        .is_some_and(|bits| bits.is_empty() || bits.parse::<u16>().is_ok_and(|b| b >= 8 && b <= 256 && b % 8 == 0))
    {
        return Ok(abi_uint(value)?.to_vec());
    }
    if type_name
        .strip_prefix("int")
        .is_some_and(|bits| bits.is_empty() || bits.parse::<u16>().is_ok_and(|b| b >= 8 && b <= 256 && b % 8 == 0))
    {
        let parsed = match value {
            Value::String(s) => s.parse::<i128>().map_err(|_| "typed_data_invalid")?,
            Value::Number(n) => n.as_i64().map(|v| v as i128).ok_or_else(|| "typed_data_invalid".to_owned())?,
            _ => return Err("typed_data_invalid".to_owned()),
        };
        // 負数は0xffで符号拡張——abi_wordは左を0で埋めるのでそのまま使えない。
        let mut word = if parsed < 0 { [0xffu8; 32] } else { [0u8; 32] };
        word[16..].copy_from_slice(&parsed.to_be_bytes());
        return Ok(word.to_vec());
    }
    Err("typed_data_invalid".to_owned())
}

fn type_head(type_name: &str, types: &Value) -> Result<String, String> {
    let fields = types
        .get(type_name)
        .and_then(|f| f.as_array())
        .ok_or_else(|| "typed_data_invalid".to_owned())?;
    Ok(format!(
        "{}({})",
        type_name,
        fields
            .iter()
            .map(|f| format!("{} {}", f["type"].as_str().unwrap_or(""), f["name"].as_str().unwrap_or("")))
            .collect::<Vec<_>>()
            .join(",")
    ))
}

/// encodeType: "Name(f1 t1,f2 t2)" に依存structの頭部を名前順で足す。
/// seen で自身とprimaryを除き、循環参照（A→B→A）でも止まる。
fn encode_type(type_name: &str, types: &Value, primary: &str) -> Result<String, String> {
    let head = type_head(type_name, types)?;
    let mut seen = std::collections::HashSet::from([
        type_name.to_owned(),
        primary.to_owned(),
    ]);
    let mut names = Vec::new();
    collect_type_refs(type_name, types, &mut seen, &mut names);
    names.sort();
    let deps = names
        .iter()
        .map(|name| type_head(name, types))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(format!("{}{}", head, deps.concat()))
}

fn collect_type_refs(
    type_name: &str,
    types: &Value,
    seen: &mut std::collections::HashSet<String>,
    out: &mut Vec<String>,
) {
    let Some(fields) = types.get(type_name).and_then(|f| f.as_array()) else {
        return;
    };
    for field in fields {
        let Some(t) = field.get("type").and_then(|t| t.as_str()) else {
            continue;
        };
        let base = t.strip_suffix("[]").unwrap_or(t);
        if types.get(base).is_some() && seen.insert(base.to_owned()) {
            out.push(base.to_owned());
            collect_type_refs(base, types, seen, out);
        }
    }
}

fn hash_struct(
    type_name: &str,
    fields: &Value,
    data: &Value,
    types: &Value,
    primary: &str,
) -> Result<[u8; 32], String> {
    let mut encoded = keccak256(encode_type(type_name, types, primary)?.as_bytes()).to_vec();
    for field in fields.as_array().ok_or_else(|| "typed_data_invalid".to_owned())? {
        let name = field
            .get("name")
            .and_then(|n| n.as_str())
            .ok_or_else(|| "typed_data_invalid".to_owned())?;
        let ftype = field
            .get("type")
            .and_then(|t| t.as_str())
            .ok_or_else(|| "typed_data_invalid".to_owned())?;
        let value = data
            .get(name)
            .ok_or_else(|| "typed_data_invalid".to_owned())?;
        encoded.extend(encode_atomic(ftype, value, types, primary)?);
    }
    Ok(keccak256(&encoded))
}

/// EIP-712 ドメイン。存在するキーだけで EIP712Domain の型を組む。
fn domain_separator(typed: &Value) -> Result<[u8; 32], String> {
    let domain = typed
        .get("domain")
        .ok_or_else(|| "typed_data_invalid".to_owned())?;
    let mut fields = Vec::new();
    for (key, tname) in [
        ("name", "string"),
        ("version", "string"),
        ("chainId", "uint256"),
        ("verifyingContract", "address"),
        ("salt", "bytes32"),
    ] {
        if domain.get(key).is_some() {
            fields.push((key, tname));
        }
    }
    let type_decl = format!(
        "EIP712Domain({})",
        fields
            .iter()
            .map(|(k, t)| format!("{t} {k}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let mut encoded = keccak256(type_decl.as_bytes()).to_vec();
    for (key, tname) in &fields {
        let value = domain.get(*key).ok_or_else(|| "typed_data_invalid".to_owned())?;
        let empty = json!({});
        encoded.extend(encode_atomic(tname, value, &empty, "")?);
    }
    Ok(keccak256(&encoded))
}

/// EIP-712 typedData 全体を署名。types は challenge から来た宣言をそのまま
/// 使う——ハブ側が typedData の形を厳密に照合するので、ここで改変されると
/// 検証側が落とす。
pub fn sign_typed_data(typed_data: &Value) -> Result<String, String> {
    reject_permit_typed_data(typed_data)?;
    let digest = typed_data_digest(typed_data)?;
    Ok(sign_digest(&require_key()?, &digest))
}

/// Hub rule: an approval covers this transaction's amount only. No Hub flow signs an allowance off-chain
/// (it signs ProfileWalletLink, Mail, Voucher, TransferWithAuthorization and Proof), so every permit family
/// (EIP-2612 Permit, DAI-style Permit, Permit2 PermitSingle/PermitBatch/PermitTransferFrom/PermitBatchTransferFrom
/// and witness variants) is refused before the confirmation dialog. Matching is case-insensitive over the
/// primaryType, every declared type name (this covers nested Permit2 `details`), the domain name, and any
/// struct that has a `spender` field, so renaming the type does not get around it.
fn reject_permit_typed_data(typed_data: &Value) -> Result<(), String> {
    let lower = |text: &str| text.trim().to_ascii_lowercase();
    let permit_name = |text: &str| { let name = lower(text); name.contains("permit") || name.contains("permission") || name.contains("allowance") };
    let unsupported = || "wallet_permit_unsupported".to_owned();
    if typed_data.get("primaryType").and_then(Value::as_str).is_some_and(permit_name) { return Err(unsupported()); }
    if typed_data.get("domain").and_then(|domain| domain.get("name")).and_then(Value::as_str).is_some_and(permit_name) { return Err(unsupported()); }
    if let Some(types) = typed_data.get("types").and_then(Value::as_object) {
        for (name, fields) in types {
            if permit_name(name) { return Err(unsupported()); }
            let has_spender = fields.as_array().is_some_and(|list| list.iter().any(|field| field.get("name").and_then(Value::as_str).is_some_and(|field| lower(field) == "spender")));
            if has_spender { return Err(unsupported()); }
        }
    }
    Ok(())
}

fn typed_data_digest(typed_data: &Value) -> Result<[u8; 32], String> {
    let primary = typed_data
        .get("primaryType")
        .and_then(|p| p.as_str())
        .ok_or_else(|| "typed_data_invalid".to_owned())?;
    let types = typed_data
        .get("types")
        .ok_or_else(|| "typed_data_invalid".to_owned())?;
    let message = typed_data
        .get("message")
        .ok_or_else(|| "typed_data_invalid".to_owned())?;
    let fields = types
        .get(primary)
        .ok_or_else(|| "typed_data_invalid".to_owned())?;
    let mut digest_input = vec![0x19, 0x01];
    digest_input.extend(domain_separator(typed_data)?);
    digest_input.extend(hash_struct(primary, fields, message, types, primary)?);
    Ok(keccak256(&digest_input))
}

/// EIP-191 personal_sign。販売者登録のウォレット所有確認など、
/// サーバが発行したメッセージをそのまま署名する——ここで内容を
/// 書き換えると検証側が落とすので、文字列は一切触らない。
pub fn sign_message(message: &str) -> Result<String, String> {
    let body = message.as_bytes();
    if body.is_empty() || body.len() > 64 * 1024 {
        return Err("wallet_params_invalid".to_owned());
    }
    let mut digest_input =
        format!("\x19Ethereum Signed Message:\n{}", body.len()).into_bytes();
    digest_input.extend_from_slice(body);
    Ok(sign_digest(&require_key()?, &keccak256(&digest_input)))
}

// ------------------------------------------------------------------- RPC

/// 読み取り専用の呼び出し。候補を順に試し、eth_chainId が一致した接続先の答えだけを
/// 返す。別チェーンの残高を選択中のチェーンのものとして見せないため、どれも一致しない
/// ときは失敗にする（fail closed）。
///
/// 1本がレート制限（HTTP 429、または "rate limit" 系のJSON-RPCエラー）や障害を返しても、
/// 次の候補が chainId 一致で答えれば読み取りは成功する。制限を返した接続先は30秒だけ
/// 後ろへ回す。読み取り専用で、送信はここを通らない。
async fn read_rpc(chain_id: u64, method: &str, params: Value) -> Result<Value, String> {
    let endpoints = ordered_candidates(chain_rpcs(chain_id)?);
    read_rpc_from(chain_id, endpoints, method, params, |endpoint, method, params| async move { rpc_call_at(&endpoint, &method, params).await }, note_failure).await
}

async fn read_rpc_from<C, F, N>(chain_id: u64, endpoints: Vec<String>, method: &str, params: Value, mut call: C, mut on_error: N) -> Result<Value, String>
where C: FnMut(String, String, Value) -> F, F: std::future::Future<Output = Result<Value, String>>, N: FnMut(&str, &str) {
    let mut last = "rpc_unreachable".to_owned();
    for endpoint in endpoints {
        match call(endpoint.clone(), "eth_chainId".to_owned(), json!([])).await {
            Ok(value) if fee_quantity_u64(&value).ok() == Some(chain_id) => {}
            Ok(_) => { last = "wallet_chain_mismatch".to_owned(); continue; }
            Err(error) => { on_error(&endpoint, &error); last = error; continue; }
        }
        match call(endpoint.clone(), method.to_owned(), params.clone()).await {
            Ok(value) => return Ok(value),
            Err(error) => { on_error(&endpoint, &error); last = error; }
        }
    }
    Err(last)
}

pub(crate) async fn rpc_call_at(endpoint: &str, method: &str, params: Value) -> Result<Value, String> {
    let client = crate::anon_http::shared_client(crate::tor_net::Dest::Rpc, std::time::Duration::from_secs(20), false)
        .map_err(|_| "rpc_unavailable".to_owned())?;
    let response = client
        .post(endpoint)
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
        .send()
        .await
        .map_err(|_| "rpc_unreachable".to_owned())?;
    if response.status().as_u16() == 429 { return Err("rpc_rate_limited".to_owned()); }
    let body: Value = response
        .json()
        .await
        .map_err(|_| "rpc_bad_response".to_owned())?;
    if let Some(error) = body.get("error") {
        if matches!(error.get("code").and_then(Value::as_i64), Some(429 | -32005)) { return Err("rpc_rate_limited".to_owned()); }
        let message = error
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("rpc_error");
        return Err(format!("rpc:{message}"));
    }
    body.get("result")
        .cloned()
        .ok_or_else(|| "rpc_bad_response".to_owned())
}

// -------------------------------------------------------------- RLP/tx

fn rlp_item(bytes: &[u8]) -> Vec<u8> {
    if bytes.len() == 1 && bytes[0] < 0x80 {
        return bytes.to_vec();
    }
    if bytes.len() <= 55 {
        let mut out = vec![0x80 + bytes.len() as u8];
        out.extend_from_slice(bytes);
        return out;
    }
    let len = bytes.len().to_be_bytes();
    let len = &len[len.iter().position(|b| *b != 0).unwrap_or(len.len() - 1)..];
    let mut out = vec![0xb7 + len.len() as u8];
    out.extend_from_slice(len);
    out.extend_from_slice(bytes);
    out
}

fn rlp_list(items: &[Vec<u8>]) -> Vec<u8> {
    let payload: Vec<u8> = items.concat();
    if payload.len() <= 55 {
        let mut out = vec![0xc0 + payload.len() as u8];
        out.extend_from_slice(&payload);
        return out;
    }
    let len = payload.len().to_be_bytes();
    let len = &len[len.iter().position(|b| *b != 0).unwrap_or(len.len() - 1)..];
    let mut out = vec![0xf7 + len.len() as u8];
    out.extend_from_slice(len);
    out.extend_from_slice(&payload);
    out
}

fn rlp_uint(value: u128) -> Vec<u8> {
    if value == 0 {
        return rlp_item(&[]);
    }
    let bytes = value.to_be_bytes();
    let start = bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len() - 1);
    rlp_item(&bytes[start..])
}

fn validate_confirmation_text(summary: &str, detail: &str) -> Result<(), String> {
    if summary.len() > MAX_CONFIRM_SUMMARY_BYTES || detail.len() > MAX_CONFIRM_DETAIL_BYTES {
        return Err("wallet_params_invalid".into());
    }
    Ok(())
}

fn validate_transaction(chain_id: u64, to: &str, value_hex: &str, data_hex: &str) -> Result<([u8; 20], u128, Vec<u8>), String> {
    chain_name(chain_id).ok_or("wallet_chain_unsupported")?;
    let to_bytes = to.strip_prefix("0x").filter(|value| value.len() == 40)
        .and_then(hex_decode_fixed::<20>).ok_or("wallet_params_invalid")?;
    let value = value_hex.strip_prefix("0x")
        .filter(|value| !value.is_empty() && value.len() <= 32 && (*value == "0" || !value.starts_with('0')) && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .and_then(|value| u128::from_str_radix(value, 16).ok()).ok_or("wallet_params_invalid")?;
    let data = data_hex.strip_prefix("0x")
        .filter(|data| data.len() <= MAX_CALLDATA_BYTES * 2 && data.len() % 2 == 0 && data.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .and_then(hex_decode).ok_or("wallet_params_invalid")?;
    reject_open_ended_approval(&data)?;
    Ok((to_bytes, value, data))
}

/// Hub rule: an approval covers this transaction's amount only. A webview-supplied call that approves an
/// amount beyond u128 (uint256 max, Permit2's uint160 max), or sets approval-for-all, never reaches the signer.
fn reject_open_ended_approval(data: &[u8]) -> Result<(), String> {
    let word = |index: usize| data.get(4 + index * 32..36 + index * 32);
    // The high 16 bytes of a 32-byte word are bits 128..255: any set bit means the amount is >= 2^128 (2^128 included).
    // A missing word (truncated calldata) cannot be read, so it fails closed instead of passing.
    let at_least_2_128 = |index: usize| word(index).is_none_or(|amount| amount[..16].iter().any(|byte| *byte != 0));
    let open = match data.get(..4) {
        // approve(address,uint256), increaseAllowance(address,uint256)
        Some([0x09, 0x5e, 0xa7, 0xb3]) | Some([0x39, 0x50, 0x93, 0x51]) => at_least_2_128(1),
        // Permit2 approve(address,address,uint160,uint48): the amount is the third word
        Some([0x87, 0x51, 0x7c, 0x45]) => at_least_2_128(2),
        // setApprovalForAll(address,bool)
        Some([0xa2, 0x2c, 0xb4, 0x65]) => word(1).is_none_or(|flag| flag.iter().any(|byte| *byte != 0)),
        _ => false,
    };
    if open { Err("wallet_approval_unlimited".into()) } else { Ok(()) }
}

fn transaction_detail(chain_id: u64, to: &str, value: &str, data: &str, explanation: &str) -> Result<String, String> {
    validate_confirmation_text(explanation, "")?;
    let (_, wei, bytes) = validate_transaction(chain_id, to, value, data)?;
    let chain = chain_info(chain_id).ok_or("wallet_chain_unsupported")?;
    let name = chain.name;
    // 本物のお金かどうかの警告は呼び出し側の文面より前に置く。呼び出し側の説明では押し下げられない。
    let kind = if chain.mainnet {
        "【メインネット】本物のお金が動きます。ネットワーク・宛先・数量を確かめてから承認してください。\n"
    } else {
        "【テストネット】価値のないテスト用トークンのネットワークです。\n"
    };
    let explanation = if explanation.is_empty() { String::new() } else { format!("呼び出し側の説明:\n{explanation}\n\n") };
    let detail = format!("{kind}{explanation}ネットワーク {name} (chain ID {chain_id})\n宛先 {to}\n数量 {wei} wei ({} {})\ncalldata {} bytes:\n{data}", native_amount(wei), chain.symbol, bytes.len());
    validate_confirmation_text("", &detail)?;
    Ok(detail)
}

fn typed_data_detail(summary: &str, detail: &str, typed_data: &Value) -> Result<String, String> {
    reject_permit_typed_data(typed_data)?;
    validate_confirmation_text(summary, detail)?;
    let encoded = serde_json::to_string_pretty(typed_data).map_err(|_| "typed_data_invalid")?;
    let text = format!("呼び出し側の説明:\n{summary}\n{detail}\n\n署名する型付きデータ:\n{encoded}");
    validate_confirmation_text("", &text)?;
    typed_data_digest(typed_data)?;
    Ok(text)
}

fn message_detail(summary: &str, message: &str) -> Result<String, String> {
    validate_confirmation_text(summary, "")?;
    if message.is_empty() || message.len() > 64 * 1024 {
        return Err("wallet_params_invalid".into());
    }
    let detail = format!("呼び出し側の説明:\n{summary}\n\n署名する内容:\n{message}");
    validate_confirmation_text("", &detail)?;
    Ok(detail)
}

// Private snapshot: preview and signing consume these exact immutable fields.
struct PreparedTransaction {
    chain_id: u64,
    endpoint: String,
    from: String,
    nonce: u64,
    to: String,
    to_bytes: [u8; 20],
    value: u128,
    data_hex: String,
    data: Vec<u8>,
    fees: ExecutionFees,
    deadline: Instant,
}

#[derive(Debug, PartialEq)]
struct ExecutionFees {
    gas_limit: u64,
    priority: u128,
    max_fee: u128,
    execution_cap: u128,
    /// L1データ料の見積もり（ガス価格オラクルが返す wei）。オラクルの無いチェーンは 0。
    l1_fee: u128,
    /// Isthmus 以降の OP スタックが、実行ガスに応じて別に取るオペレーター料（オラクルが答えるときだけ）。無ければ 0。
    operator_fee: u128,
    /// 数量＋実行ガス代の上限＋L1データ料。残高の確認もこの値で行う。
    value_and_execution_cap: u128,
}

/// L1データ料を別に取るチェーンのガス価格オラクル（`getL1Fee(bytes)`、署名前の取引の RLP を渡す）。
fn l1_fee_oracle(chain_id: u64) -> Option<&'static str> {
    match chain_id {
        534_352 => Some("0x5300000000000000000000000000000000000002"), // Scroll L1GasPriceOracle
        // OP スタック共通の GasPriceOracle（Ecotone・Fjord の式はオラクル自身が持つ）。Mantle は MNT 建て。
        // Base・OP・Unichain・World Chain・Celo・Zora・Ink・Mantle と Base Sepolia。Arbitrum は L1 の分がガスに含まれるので対象外。
        8_453 | 10 | 130 | 480 | 42_220 | 7_777_777 | 57_073 | 5_000 | 84_532 => Some("0x420000000000000000000000000000000000000f"),
        _ => None,
    }
}

fn l1_fee_call_data(unsigned: &[u8]) -> String {
    let padded = unsigned.len().div_ceil(32) * 32;
    let mut data = vec![0x49, 0x94, 0x8e, 0x0e];
    data.extend([&[0u8; 31][..], &[0x20]].concat());
    data.extend([&[0u8; 24][..], &(unsigned.len() as u64).to_be_bytes()].concat());
    data.extend(unsigned);
    data.extend(vec![0u8; padded - unsigned.len()]);
    hex_encode(&data)
}

/// `getOperatorFee(uint256 gasUsed)`（Isthmus で GasPriceOracle に加わった）。
fn operator_fee_call_data(gas: u64) -> String {
    let mut data = vec![0x27, 0x5a, 0xed, 0xd2];
    data.extend([&[0u8; 24][..], &gas.to_be_bytes()].concat());
    hex_encode(&data)
}

/// OP スタックのオペレーター料の見積もり。この関数を持たない古いオラクルは revert する（そのときだけ 0）。通信の失敗や壊れた答えは止める。
fn operator_fee_answer(answer: Result<Value, String>) -> Result<u128, String> {
    match answer {
        Ok(value) if value.as_str() == Some("0x") => Ok(0),
        Ok(value) => l1_fee_value(&value),
        Err(error) if error.to_lowercase().contains("revert") => Ok(0),
        Err(_) => Err("wallet_fee_unavailable".into()),
    }
}

fn l1_fee_value(value: &Value) -> Result<u128, String> {
    let digits = value.as_str().and_then(|text| text.strip_prefix("0x")).filter(|text| text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let digits = digits.ok_or_else(|| "wallet_fee_unavailable".to_owned())?;
    if digits[..32].bytes().any(|byte| byte != b'0') { return Err("wallet_fee_unavailable".into()); }
    u128::from_str_radix(&digits[32..], 16).map_err(|_| "wallet_fee_unavailable".to_owned())
}

fn fee_quantity(value: &Value) -> Result<u128, String> {
    value.as_str().and_then(|value| value.strip_prefix("0x"))
        .filter(|value| !value.is_empty() && value.len() <= 32 && (*value == "0" || !value.starts_with('0')) && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .and_then(|value| u128::from_str_radix(value, 16).ok()).ok_or_else(|| "wallet_fee_unavailable".into())
}

fn fee_quantity_u64(value: &Value) -> Result<u64, String> {
    u64::try_from(fee_quantity(value)?).map_err(|_| "wallet_fee_unavailable".into())
}

fn execution_fees(estimate: u64, gas_price: u128, priority: u128, value: u128) -> Result<ExecutionFees, String> {
    let unavailable = || "wallet_fee_unavailable".to_owned();
    if estimate == 0 || gas_price == 0 { return Err(unavailable()); }
    // u64 estimate is widened before padding; the final u64 limit is checked.
    let gas_limit = u64::try_from((u128::from(estimate) * 6 + 4) / 5).map_err(|_| unavailable())?;
    let max_fee = gas_price.checked_mul(2).and_then(|fee| fee.checked_add(priority)).ok_or_else(unavailable)?;
    let execution_cap = u128::from(gas_limit).checked_mul(max_fee).ok_or_else(unavailable)?;
    let value_and_execution_cap = value.checked_add(execution_cap).ok_or_else(unavailable)?;
    Ok(ExecutionFees { gas_limit, priority, max_fee, execution_cap, l1_fee: 0, operator_fee: 0, value_and_execution_cap })
}

fn native_amount(wei: u128) -> String {
    format!("{}.{:018}", wei / 1_000_000_000_000_000_000, wei % 1_000_000_000_000_000_000)
}

fn prepared_detail(prepared: &PreparedTransaction, explanation: &str) -> Result<String, String> {
    let detail = transaction_detail(prepared.chain_id, &prepared.to, &format!("0x{:x}", prepared.value), &prepared.data_hex, explanation)?;
    let (header, calldata) = detail.rsplit_once("\ncalldata ").ok_or("wallet_params_invalid")?;
    let fees = &prepared.fees;
    let (l1_line, scope) = if l1_fee_oracle(prepared.chain_id).is_some() {
        (format!("\nL1データ料の見積もり {} wei ({} native){}", fees.l1_fee, native_amount(fees.l1_fee), if fees.operator_fee > 0 { format!("\nオペレーター料の見積もり {} wei ({} native)", fees.operator_fee, native_amount(fees.operator_fee)) } else { String::new() }), "この上限は実行ガス代とL1データ料の見積もりです。L1データ料は送信までに変わる場合があります。運営手数料・その他の追加料金は含まず、支払総額の上限を保証しません。")
    } else {
        (String::new(), "この上限は実行ガス代のみです。実際のガス代は低くなる場合があります。運営手数料・その他の追加料金は含まず、支払総額の上限を保証しません。")
    };
    let detail = format!("{header}\n送信元 {}\nnonce {}\nガス上限 {}\n優先手数料 {} wei/gas\n最大手数料 {} wei/gas\n実行ガス代の上限 {} wei ({} native){l1_line}\n数量と合計上限 {} wei ({} native)\n{scope}\ncalldata {calldata}", prepared.from, prepared.nonce, fees.gas_limit, fees.priority, fees.max_fee, fees.execution_cap, native_amount(fees.execution_cap), fees.value_and_execution_cap, native_amount(fees.value_and_execution_cap));
    validate_confirmation_text("", &detail)?;
    Ok(detail)
}

async fn prepare_transaction_with<R, F, N>(chain_id: u64, to: &str, value_hex: &str, data_hex: &str, endpoint: String, from: String, mut rpc: R, now: N) -> Result<PreparedTransaction, String>
where R: FnMut(&'static str, Value) -> F, F: std::future::Future<Output = Result<Value, String>>, N: FnOnce() -> Instant {
    let (to_bytes, value, data) = validate_transaction(chain_id, to, value_hex, data_hex)?;
    let unavailable = |_| "wallet_fee_unavailable".to_owned();
    let rpc_chain = fee_quantity_u64(&rpc("eth_chainId", json!([])).await.map_err(unavailable)?)?;
    if rpc_chain != chain_id { return Err("wallet_fee_unavailable".into()); }
    let nonce = fee_quantity_u64(&rpc("eth_getTransactionCount", json!([from.as_str(), "pending"])).await.map_err(unavailable)?)?;
    let gas_price = fee_quantity(&rpc("eth_gasPrice", json!([])).await.map_err(unavailable)?)?;
    if gas_price == 0 { return Err("wallet_fee_unavailable".into()); }
    let priority = rpc("eth_maxPriorityFeePerGas", json!([])).await.ok().and_then(|value| fee_quantity(&value).ok()).unwrap_or(gas_price / 5);
    let max_fee = gas_price.checked_mul(2).and_then(|fee| fee.checked_add(priority)).ok_or("wallet_fee_unavailable")?;
    let estimate = json!({ "from": from.as_str(), "to": to, "value": value_hex, "data": data_hex, "nonce": format!("0x{nonce:x}"), "type": "0x2", "maxFeePerGas": format!("0x{max_fee:x}"), "maxPriorityFeePerGas": format!("0x{priority:x}") });
    let gas = fee_quantity_u64(&rpc("eth_estimateGas", json!([estimate])).await.map_err(unavailable)?)?;
    let fees = execution_fees(gas, gas_price, priority, value)?;
    let deadline = now().checked_add(CONFIRM_TTL).ok_or("wallet_fee_unavailable")?;
    let mut prepared = PreparedTransaction { chain_id, endpoint, from, nonce, to: to.to_owned(), to_bytes, value, data_hex: data_hex.to_owned(), data, fees, deadline };
    // Scroll と Mantle は、実行ガス代のほかに L1データ料が引かれる。オラクルが答えないときは止める（含めずに出さない）。
    if let Some(oracle) = l1_fee_oracle(chain_id) {
        let call = json!({ "to": oracle, "data": l1_fee_call_data(&unsigned_prepared(&prepared)) });
        let l1 = l1_fee_value(&rpc("eth_call", json!([call, "latest"])).await.map_err(unavailable)?)?;
        // 空の取引でない限り L1 に載るので、0 はありえない。0 は壊れたオラクルとして止める（含めずに出さない）。
        if l1 == 0 { return Err("wallet_fee_unavailable".into()); }
        let operator = if chain_id == 534_352 { 0 } else {
            let call = json!({ "to": oracle, "data": operator_fee_call_data(prepared.fees.gas_limit) });
            operator_fee_answer(rpc("eth_call", json!([call, "latest"])).await)?
        };
        prepared.fees.l1_fee = l1;
        prepared.fees.operator_fee = operator;
        prepared.fees.value_and_execution_cap = prepared.fees.value_and_execution_cap.checked_add(l1).and_then(|v| v.checked_add(operator)).ok_or("wallet_fee_unavailable")?;
    }
    Ok(prepared)
}

async fn prepare_transaction(chain_id: u64, to: &str, value_hex: &str, data_hex: &str) -> Result<(PreparedTransaction, SigningKey), String> {
    validate_transaction(chain_id, to, value_hex, data_hex)?;
    let key = load_key().map_err(|_| "wallet_fee_unavailable")?.ok_or("wallet_fee_unavailable")?;
    ensure_selected(chain_id)?;
    let endpoint = verified_endpoint(chain_id).await.map_err(|_| "wallet_fee_unavailable")?;
    let rpc_endpoint = endpoint.clone();
    let prepared = prepare_transaction_with(chain_id, to, value_hex, data_hex, endpoint, address_of(&key), |method, params| rpc_call_at(&rpc_endpoint, method, params), Instant::now).await?;
    Ok((prepared, key))
}

fn prepared_fields(prepared: &PreparedTransaction) -> Vec<Vec<u8>> {
    vec![rlp_uint(prepared.chain_id as u128), rlp_uint(prepared.nonce as u128), rlp_uint(prepared.fees.priority), rlp_uint(prepared.fees.max_fee), rlp_uint(prepared.fees.gas_limit as u128), rlp_item(&prepared.to_bytes), rlp_uint(prepared.value), rlp_item(&prepared.data), rlp_list(&[])]
}

fn unsigned_prepared(prepared: &PreparedTransaction) -> Vec<u8> {
    [vec![0x02], rlp_list(&prepared_fields(prepared))].concat()
}

fn rlp_integer_bytes(bytes: &[u8]) -> Vec<u8> {
    rlp_item(&bytes[bytes.iter().position(|byte| *byte != 0).unwrap_or(bytes.len())..])
}

fn signed_prepared_fields(prepared: &PreparedTransaction, r: &[u8], s: &[u8], odd: bool) -> Vec<Vec<u8>> {
    let mut fields = prepared_fields(prepared);
    fields.extend([rlp_uint(odd as u128), rlp_integer_bytes(r), rlp_integer_bytes(s)]);
    fields
}

fn sign_prepared(prepared: &PreparedTransaction, key: &SigningKey) -> Vec<u8> {
    let (signature, recovery) = key.sign_prehash_recoverable(&keccak256(&unsigned_prepared(prepared))).expect("signing cannot fail");
    let bytes = signature.to_bytes();
    let fields = signed_prepared_fields(prepared, &bytes[..32], &bytes[32..], recovery.is_y_odd());
    [vec![0x02], rlp_list(&fields)].concat()
}

async fn execute_prepared<R, RF, S, T, TF, N>(prepared: &PreparedTransaction, read: R, sign: S, submit: T, now: N) -> Result<String, String>
where R: FnOnce() -> RF, RF: std::future::Future<Output = Result<(String, u64), String>>, S: FnOnce(&PreparedTransaction) -> Vec<u8>, T: FnOnce(Vec<u8>) -> TF, TF: std::future::Future<Output = Result<String, String>>, N: Fn() -> Instant {
    if now() >= prepared.deadline { return Err("wallet_fee_expired".into()); }
    let (from, nonce) = read().await.map_err(|_| "wallet_fee_unavailable")?;
    // RPC may consume the remaining window. Recheck immediately before signing.
    if now() >= prepared.deadline { return Err("wallet_fee_expired".into()); }
    if from != prepared.from || nonce != prepared.nonce { return Err("wallet_fee_stale".into()); }
    let raw = sign(prepared);
    submit(raw).await.map_err(|error| if matches!(error.as_str(), "wallet_fee_unavailable" | "wallet_fee_expired" | "wallet_fee_stale") { "rpc_unavailable".into() } else { error })
}

async fn send_prepared(prepared: &PreparedTransaction, key: &SigningKey) -> Result<String, String> {
    execute_prepared(prepared, || async {
        let current_key = load_key()?.ok_or("wallet_fee_unavailable")?;
        let from = address_of(&current_key);
        let nonce = fee_quantity_u64(&rpc_call_at(&prepared.endpoint, "eth_getTransactionCount", json!([from.as_str(), "pending"])).await?)?;
        Ok((from, nonce))
    }, |prepared| sign_prepared(prepared, key), |raw| async move {
        rpc_call_at(&prepared.endpoint, "eth_sendRawTransaction", json!([hex_encode(&raw)])).await?
            .as_str().map(str::to_owned).ok_or_else(|| "rpc_bad_response".to_owned())
    }, Instant::now).await
}

/// The selected wallet's native balance on `chain_id`, read from the verified endpoint.
async fn wallet_native_balance(chain_id: u64) -> Result<u128, String> {
    let key = load_key()?.ok_or("wallet_fee_unavailable")?;
    let endpoint = verified_endpoint(chain_id).await?;
    fee_quantity(&rpc_call_at(&endpoint, "eth_getBalance", json!([address_of(&key).as_str(), "latest"])).await?)
}

/// The wallet must hold at least what the node demands for this transaction: gas limit x max fee (plus the value, 0 here).
/// Below that the transaction would be refused, so nothing is shown for confirmation and nothing is sent.
fn ensure_gas_covered(balance: u128, needed: u128) -> Result<(), String> {
    if balance >= needed { Ok(()) } else { Err("market_gas_insufficient".into()) }
}

/// Like `execute_prepared`, but the hash of the signed transaction is handed to `persist` BEFORE the broadcast (the hub-direct
/// payment record). A `persist` that fails sends nothing. The node's answer must be that same hash.
async fn execute_persisting<R, RF, S, P, T, TF, N>(prepared: &PreparedTransaction, read: R, sign: S, persist: P, broadcast: T, now: N) -> Result<String, String>
where R: FnOnce() -> RF, RF: std::future::Future<Output = Result<(String, u64), String>>, S: FnOnce(&PreparedTransaction) -> Vec<u8>, P: FnOnce(&str) -> Result<(), String>, T: FnOnce(Vec<u8>) -> TF, TF: std::future::Future<Output = Result<String, String>>, N: Fn() -> Instant {
    execute_prepared(prepared, read, sign, |raw| async move {
        let hash = hex_encode(&keccak256(&raw));
        persist(&hash).map_err(|_| "market_store_unavailable".to_owned())?;
        let result = broadcast(raw).await?;
        if result.strip_prefix("0x").is_none_or(|payload| payload.len() != 64 || !payload.eq_ignore_ascii_case(&hash[2..])) { return Err("wallet_recovery_hash_mismatch".into()); }
        Ok(hash)
    }, now).await
}

/// A contract call that the user confirms and pays the gas for (the hub-direct USDC payment of the AI market). Same
/// confirmation, fee snapshot and signing as `send_contract_confirmed`, plus: the wallet's native balance is checked
/// against the gas cap first (`market_gas_insufficient`, nothing shown or sent), and `persist` receives the transaction
/// hash before the broadcast. Never touches Commerce's recovery index.
pub async fn send_contract_confirmed_prebroadcast<P>(app: &AppHandle, chain_id: u64, to: &str, data_hex: &str, summary: &str, symbol: &str, persist: P) -> Result<String, String>
where P: FnOnce(&str) -> Result<(), String> {
    send_market_confirmed_prebroadcast(app, chain_id, to, 0, data_hex, summary, symbol, persist).await
}

/// The native AVAX payment of the AI market: `pay(ref, validBefore)` on the seller's splitter with `value` wei. Same checks as
/// the token payment; the wallet must hold the value plus the gas cap (`value_and_execution_cap`).
pub async fn send_native_confirmed_prebroadcast<P>(app: &AppHandle, chain_id: u64, to: &str, value: u128, data_hex: &str, summary: &str, persist: P) -> Result<String, String>
where P: FnOnce(&str) -> Result<(), String> {
    if value == 0 { return Err("market_direct_signature_refused".into()); }
    let symbol = chain_info(chain_id).ok_or("wallet_chain_unsupported")?.symbol;
    send_market_confirmed_prebroadcast(app, chain_id, to, value, data_hex, summary, symbol, persist).await
}

/// The final confirmation title of a market payment: it names the asset the wallet will actually pay.
fn market_payment_title(asset_name: &str, gas_symbol: &str) -> String {
    format!("{asset_name}の支払い（ガス代は{gas_symbol}で自分負担）")
}

async fn send_market_confirmed_prebroadcast<P>(app: &AppHandle, chain_id: u64, to: &str, value: u128, data_hex: &str, summary: &str, asset_name: &str, persist: P) -> Result<String, String>
where P: FnOnce(&str) -> Result<(), String> {
    ensure_selected(chain_id)?;
    let _operation = confirmation_admission(&CONFIRMED_OPERATION)?;
    validate_confirmation_text(summary, "")?;
    let value_hex = format!("0x{value:x}");
    let (prepared, key) = match prepare_transaction(chain_id, to, &value_hex, data_hex).await {
        Ok(ready) => ready,
        // A node cannot even estimate the gas of a wallet that holds no native coin: say what is missing.
        Err(error) => return Err(if wallet_native_balance(chain_id).await.is_ok_and(|b| b == 0) { "market_gas_insufficient".into() } else { error }),
    };
    let balance = fee_quantity(&rpc_call_at(&prepared.endpoint, "eth_getBalance", json!([prepared.from.as_str(), "latest"])).await.map_err(|_| "wallet_fee_unavailable")?)?;
    ensure_gas_covered(balance, prepared.fees.value_and_execution_cap)?;
    let detail = prepared_detail(&prepared, summary)?;
    let chain = chain_info(chain_id).ok_or("wallet_chain_unsupported")?;
    let title = market_payment_title(asset_name, chain.symbol);
    if !request_confirmation(app, &title, &detail).await? {
        return Err("wallet_user_rejected".to_owned());
    }
    let endpoint = &prepared.endpoint;
    execute_persisting(&prepared, || async {
        let current_key = load_key()?.ok_or("wallet_fee_unavailable")?;
        let from = address_of(&current_key);
        let nonce = fee_quantity_u64(&rpc_call_at(endpoint, "eth_getTransactionCount", json!([from.as_str(), "pending"])).await?)?;
        Ok((from, nonce))
    }, |prepared| sign_prepared(prepared, &key), persist, |raw| async move {
        rpc_call_at(endpoint, "eth_sendRawTransaction", json!([hex_encode(&raw)])).await?
            .as_str().map(str::to_owned).ok_or_else(|| "rpc_bad_response".to_owned())
    }, Instant::now).await
}

// ------------------------------------------------------------ AI account hook (docs/hub-ai-economy/DESIGN.md)

/// The AI account: the EVM account at `m/44'/60'/1'/0/0` of the device seed. This is the one hook `ai_wallet.rs` uses. Outside this
/// file it is an address and two narrow actions: an EIP-712 signature (permit families refused, the typed data's chain must be
/// the selected one) and a zero-value contract call. The key bytes are never returned, printed or given to the window. What may
/// be signed is decided by `ai_wallet.rs` (`verify_p2p_escrow`, the market signer); this file adds no approval of its own.
pub(crate) struct AiAccount(SigningKey);

impl std::fmt::Debug for AiAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("AiAccount(..)") }
}

/// Derives the account at `path` (BIP32 over secp256k1, every index below 2^31, a trailing hardened flag per element).
fn derive_at(seed: &[u8], path: &[(u32, bool)]) -> Result<AiAccount, String> {
    use bitcoin::bip32::{ChildNumber, Xpriv};
    let failed = || "wallet_derive_failed".to_owned();
    let secp = bitcoin::secp256k1::Secp256k1::new();
    let mut master = Xpriv::new_master(bitcoin::Network::Bitcoin, seed).map_err(|_| failed())?;
    let steps = path.iter().map(|(index, hardened)| if *hardened { ChildNumber::from_hardened_idx(*index) } else { ChildNumber::from_normal_idx(*index) }).collect::<Result<Vec<_>, _>>().map_err(|_| failed())?;
    let derived = master.derive_priv(&secp, &steps).map_err(|_| failed());
    master.private_key.non_secure_erase();
    let mut child = derived?;
    let key = SigningKey::from_slice(&child.private_key.secret_bytes()).map_err(|_| failed());
    child.private_key.non_secure_erase();
    Ok(AiAccount(key?))
}

/// The AI account of this seed (`m/44'/60'/1'/0/0`).
pub(crate) fn derive_ai_account(seed: &[u8]) -> Result<AiAccount, String> {
    derive_at(seed, &[(44, true), (60, true), (1, true), (0, false), (0, false)])
}

impl AiAccount {
    pub(crate) fn address(&self) -> String { address_of(&self.0) }

    /// One EIP-712 signature. Permit families are refused, and the typed data must name the selected chain (no silent switch).
    pub(crate) fn sign_typed(&self, typed_data: &Value) -> Result<String, String> {
        reject_permit_typed_data(typed_data)?;
        ensure_typed_data_chain(typed_data)?;
        Ok(sign_digest(&self.0, &typed_data_digest(typed_data)?))
    }

    /// The one other EIP-712 type this account signs by itself: the seller's `ReferralTerms` of its own P2P listing
    /// (`HubGoodsEscrowV2`). The typed data must be exactly that type, with the domain name/version of the escrow, the given chain
    /// and the given escrow address (the caller passes the build's pin), the pinned token, a `uint16` rate of at most 10000 and a
    /// deadline. Anything else, including any other field or type, is refused.
    pub(crate) fn sign_referral_terms(&self, typed_data: &Value, chain_id: u64, escrow: &str, token: &str) -> Result<String, String> {
        check_referral_terms_shape(typed_data, chain_id, escrow, token)?;
        ensure_typed_data_chain(typed_data)?;
        Ok(sign_digest(&self.0, &typed_data_digest(typed_data)?))
    }
}

/// The exact shape a seller-terms signature accepts (everything except the device's selected network, which the caller checks).
fn check_referral_terms_shape(typed_data: &Value, chain_id: u64, escrow: &str, token: &str) -> Result<(), String> {
    {
        let refused = || "ai_signature_refused".to_owned();
        let object = typed_data.as_object().filter(|o| o.len() == 4).ok_or_else(refused)?;
        let expected_types = json!({
            "EIP712Domain": [{ "name": "name", "type": "string" }, { "name": "version", "type": "string" }, { "name": "chainId", "type": "uint256" }, { "name": "verifyingContract", "type": "address" }],
            "ReferralTerms": [{ "name": "contractId", "type": "bytes32" }, { "name": "token", "type": "address" }, { "name": "price", "type": "uint128" }, { "name": "referralBps", "type": "uint16" }, { "name": "deadline", "type": "uint48" }],
        });
        let same = |a: &str, b: &str| a.len() == 42 && a.eq_ignore_ascii_case(b);
        let text = |pointer: &str| typed_data.pointer(pointer).and_then(Value::as_str).unwrap_or("");
        let domain = object.get("domain").and_then(Value::as_object).filter(|d| d.len() == 4).ok_or_else(refused)?;
        let message = object.get("message").and_then(Value::as_object).filter(|m| m.len() == 5).ok_or_else(refused)?;
        let bps = message.get("referralBps").and_then(Value::as_u64);
        let shaped = object.get("types") == Some(&expected_types)
            && object.get("primaryType").and_then(Value::as_str) == Some("ReferralTerms")
            && domain.get("name").and_then(Value::as_str) == Some("JKAMMA Goods Escrow")
            && domain.get("version").and_then(Value::as_str) == Some("2")
            && domain.get("chainId").and_then(Value::as_u64) == Some(chain_id)
            && same(text("/domain/verifyingContract"), escrow)
            && same(text("/message/token"), token)
            && text("/message/contractId").len() == 66
            && text("/message/contractId").starts_with("0x")
            && text("/message/contractId")[2..].bytes().all(|b| b.is_ascii_hexdigit())
            && !text("/message/price").is_empty()
            && text("/message/price").len() <= 39
            && text("/message/price").bytes().all(|b| b.is_ascii_digit())
            && bps.is_some_and(|b| b <= 10_000)
            && message.get("deadline").and_then(Value::as_u64).is_some_and(|d| d < (1u64 << 48));
        if !shaped {
            return Err(refused());
        }
        Ok(())
    }
}

impl AiAccount {

    /// The one personal_sign (EIP-191) this account makes: a P2P delivery proof. The text must be exactly the four lines
    /// `hub-p2p-delivery-v1`, `chain <n>`, `escrow 0x<64 hex>`, `to <key>`; anything else is refused. There is no general message signing.
    pub(crate) fn sign_delivery_proof(&self, text: &str) -> Result<String, String> {
        let lines: Vec<&str> = text.split('\n').collect();
        let shaped = text.starts_with("hub-p2p-delivery-v1\n")
            && text.len() <= 400
            && lines.len() == 4
            && lines[1].strip_prefix("chain ").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            && lines[2].strip_prefix("escrow 0x").is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            && lines[3].strip_prefix("to ").is_some_and(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_graphic()));
        if !shaped {
            return Err("ai_signature_refused".to_owned());
        }
        let mut input = Vec::from(format!("\x19Ethereum Signed Message:\n{}", text.len()).as_bytes());
        input.extend_from_slice(text.as_bytes());
        Ok(sign_digest(&self.0, &keccak256(&input)))
    }

    /// One zero-value call to `to` on the selected chain, with the same fee snapshot and gas check as the confirmed sends.
    /// `persist` receives the transaction hash BEFORE the broadcast.
    pub(crate) async fn send(&self, chain_id: u64, to: &str, data: &str, persist: &(dyn Fn(&str) -> Result<(), String> + Sync)) -> Result<String, String> {
        ensure_selected(chain_id)?;
        let endpoint = verified_endpoint(chain_id).await.map_err(|_| "wallet_fee_unavailable".to_owned())?;
        let rpc = endpoint.clone();
        let from = self.address();
        let prepared = match prepare_transaction_with(chain_id, to, "0x0", data, endpoint, from.clone(), |method, params| rpc_call_at(&rpc, method, params), Instant::now).await {
            Ok(prepared) => prepared,
            Err(error) => {
                let empty = rpc_call_at(&rpc, "eth_getBalance", json!([from.as_str(), "latest"])).await.ok().and_then(|v| fee_quantity(&v).ok()) == Some(0);
                return Err(if empty { "market_gas_insufficient".into() } else { error });
            }
        };
        let balance = fee_quantity(&rpc_call_at(&prepared.endpoint, "eth_getBalance", json!([from.as_str(), "latest"])).await.map_err(|_| "wallet_fee_unavailable")?)?;
        ensure_gas_covered(balance, prepared.fees.value_and_execution_cap)?;
        let ep = &rpc;
        execute_persisting(&prepared, || async {
            let nonce = fee_quantity_u64(&rpc_call_at(ep, "eth_getTransactionCount", json!([from.as_str(), "pending"])).await?)?;
            Ok((from.clone(), nonce))
        }, |prepared| sign_prepared(prepared, &self.0), |hash| persist(hash), |raw| async move {
            rpc_call_at(ep, "eth_sendRawTransaction", json!([hex_encode(&raw)])).await?
                .as_str().map(str::to_owned).ok_or_else(|| "rpc_bad_response".to_owned())
        }, Instant::now).await
    }
}

#[cfg(test)]
mod ai_account_tests {
    use super::*;

    const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    fn seed() -> Vec<u8> {
        bip39::Mnemonic::parse_in_normalized(bip39::Language::English, WORDS).unwrap().to_seed("").to_vec()
    }

    #[test]
    fn the_derivation_matches_the_published_account_zero_vector() {
        // The standard "abandon ... about" account at m/44'/60'/0'/0/0 (MetaMask, Ledger Live): 0x9858EfFD...EaEda94.
        let known = derive_at(&seed(), &[(44, true), (60, true), (0, true), (0, false), (0, false)]).unwrap();
        assert_eq!(known.address(), "0x9858effd232b4033e47d90003d41ec34ecaeda94");
    }

    #[test]
    fn the_ai_account_is_its_own_account_and_a_hook_that_shows_no_key() {
        let ai = derive_ai_account(&seed()).unwrap();
        let again = derive_ai_account(&seed()).unwrap();
        assert_eq!(ai.address(), again.address());
        assert_ne!(ai.address(), "0x9858effd232b4033e47d90003d41ec34ecaeda94");
        assert!(ai.address().starts_with("0x") && ai.address().len() == 42);
        let shown = format!("{ai:?}");
        assert_eq!(shown, "AiAccount(..)");
        // The hook returns no key bytes: nothing in it is `pub fn`, and no function of it returns a key type or byte array.
        let source = include_str!("desktop_wallet.rs");
        let hook = source.split("// ------------------------------------------------------------ AI account hook").nth(1).unwrap().split("#[cfg(test)]\nmod ai_account_tests").next().unwrap();
        assert!(!hook.contains("pub fn") && !hook.contains("to_bytes") && !hook.contains("-> SigningKey") && !hook.contains("-> [u8"));
    }

    #[test]
    fn the_ai_account_personal_signs_only_a_delivery_proof_text() {
        let ai = derive_ai_account(&seed()).unwrap();
        let escrow = format!("0x{}", "ab".repeat(32));
        let text = format!("hub-p2p-delivery-v1\nchain 43113\nescrow {escrow}\nto peerKeyA");
        let signature = ai.sign_delivery_proof(&text).unwrap();
        assert_eq!(signature.len(), 132);
        for bad in [
            "hello".to_owned(),
            "login to example.com".to_owned(),
            text.replace("hub-p2p-delivery-v1\n", ""),
            format!("{text}\nextra line"),
            format!("x{text}"),
            format!("hub-p2p-delivery-v1\nchain 43113\nescrow 0x12\nto peerKeyA"),
            format!("hub-p2p-delivery-v1\nchain x\nescrow {escrow}\nto peerKeyA"),
            format!("hub-p2p-delivery-v1\nchain 1\nescrow {escrow}\nto "),
            String::new(),
        ] {
            assert_eq!(ai.sign_delivery_proof(&bad), Err("ai_signature_refused".to_owned()), "{bad:?}");
        }
    }

    fn terms_typed(chain: u64, escrow: &str, token: &str, bps: u64) -> Value {
        json!({
            "types": {
                "EIP712Domain": [{ "name": "name", "type": "string" }, { "name": "version", "type": "string" }, { "name": "chainId", "type": "uint256" }, { "name": "verifyingContract", "type": "address" }],
                "ReferralTerms": [{ "name": "contractId", "type": "bytes32" }, { "name": "token", "type": "address" }, { "name": "price", "type": "uint128" }, { "name": "referralBps", "type": "uint16" }, { "name": "deadline", "type": "uint48" }],
            },
            "primaryType": "ReferralTerms",
            "domain": { "name": "JKAMMA Goods Escrow", "version": "2", "chainId": chain, "verifyingContract": escrow },
            "message": { "contractId": format!("0x{}", "ab".repeat(32)), "token": token, "price": "1000", "referralBps": bps, "deadline": 1_900_000_000u64 },
        })
    }

    #[test]
    fn the_ai_account_signs_only_the_referral_terms_type_with_the_escrow_chain_and_token_pinned() {
        let ai = derive_ai_account(&seed()).unwrap();
        let (escrow, token) = ("0x3333333333333333333333333333333333333333", "0xd0a8511c75715e633f5f2cebf2556bd305322bd4");
        let refused = Err("ai_signature_refused".to_owned());
        // The shape passes; only the unselected chain stops it here (the selected chain is the wallet's, not the test's).
        let good = ai.sign_referral_terms(&terms_typed(43113, escrow, token, 500), 43113, escrow, token);
        assert_ne!(good, refused);
        // Wrong escrow, chain, token, rate above 100%, extra fields, another primary type or another domain are all refused.
        assert_eq!(ai.sign_referral_terms(&terms_typed(43113, "0x4444444444444444444444444444444444444444", token, 500), 43113, escrow, token), refused);
        assert_eq!(ai.sign_referral_terms(&terms_typed(1, escrow, token, 500), 43113, escrow, token), refused);
        assert_eq!(ai.sign_referral_terms(&terms_typed(43113, escrow, "0x4444444444444444444444444444444444444444", 500), 43113, escrow, token), refused);
        assert_eq!(ai.sign_referral_terms(&terms_typed(43113, escrow, token, 10_001), 43113, escrow, token), refused);
        let mut extra = terms_typed(43113, escrow, token, 500);
        extra["message"]["spender"] = json!("0x1");
        assert_eq!(ai.sign_referral_terms(&extra, 43113, escrow, token), refused);
        let mut other = terms_typed(43113, escrow, token, 500);
        other["primaryType"] = json!("Mail");
        assert_eq!(ai.sign_referral_terms(&other, 43113, escrow, token), refused);
        let mut named = terms_typed(43113, escrow, token, 500);
        named["domain"]["name"] = json!("Other");
        assert_eq!(ai.sign_referral_terms(&named, 43113, escrow, token), refused);
        let mut types = terms_typed(43113, escrow, token, 500);
        types["types"]["ReferralTerms"].as_array_mut().unwrap().pop();
        assert_eq!(ai.sign_referral_terms(&types, 43113, escrow, token), refused);
        let transfer = json!({ "primaryType": "TransferWithAuthorization", "domain": { "chainId": 43113 }, "types": {}, "message": {} });
        assert_eq!(ai.sign_referral_terms(&transfer, 43113, escrow, token), refused);
    }

    #[test]
    fn typed_data_signing_refuses_permit_families_and_an_unselected_chain() {
        let ai = derive_ai_account(&seed()).unwrap();
        let permit = json!({ "primaryType": "Permit", "domain": { "chainId": 43113 }, "types": { "Permit": [] }, "message": {} });
        assert_eq!(ai.sign_typed(&permit), Err("wallet_permit_unsupported".to_owned()));
        let other = json!({ "primaryType": "TransferWithAuthorization", "domain": { "name": "T", "version": "1", "chainId": 999_999, "verifyingContract": "0x0000000000000000000000000000000000000001" }, "types": { "EIP712Domain": [], "TransferWithAuthorization": [] }, "message": {} });
        assert!(ai.sign_typed(&other).is_err());
    }
}

/// Test keys for the ignored Fuji tests (byok/market_live.rs). Nothing here reads the wallet's own key.
#[cfg(test)]
pub(crate) mod testkey {
    use super::*;

    pub(crate) struct Key(SigningKey);

    pub(crate) fn load(path: &str) -> Key {
        let text = std::fs::read_to_string(path).expect("test key file");
        let bytes = hex_decode_fixed::<32>(text.trim()).expect("test key form");
        Key(SigningKey::from_slice(&bytes).expect("test key"))
    }

    impl Key {
        pub(crate) fn address(&self) -> String {
            address_of(&self.0)
        }
        pub(crate) fn sign_typed(&self, typed: &Value, only_chain: u64) -> Result<String, String> {
            if typed_data_chain(typed)? != Some(only_chain) {
                return Err("test_chain_only".into());
            }
            Ok(sign_digest(&self.0, &typed_data_digest(typed)?))
        }
        /// A fresh random key: it holds nothing and is never funded (the "no gas" case).
        pub(crate) fn random() -> Key {
            loop {
                let bytes: [u8; 32] = rand::random();
                if let Ok(key) = SigningKey::from_slice(&bytes) {
                    return Key(key);
                }
            }
        }
        /// The AI account of a seed (`m/44'/60'/1'/0/0`), as a test key: the isolated Fuji trial signs with the same derivation.
        pub(crate) fn ai_from_seed(seed: &[u8]) -> Key {
            Key(derive_ai_account(seed).expect("ai account").0)
        }
        /// The AI account's one personal_sign (the delivery proof), through the same shape check as the real hook.
        pub(crate) fn sign_delivery_proof(&self, text: &str) -> Result<String, String> {
            AiAccount(self.0.clone()).sign_delivery_proof(text)
        }
        /// The AI account's seller-terms signature (`ReferralTerms`), through the same shape check as the real hook.
        pub(crate) fn sign_referral_terms(&self, typed: &Value, chain_id: u64, escrow: &str, token: &str) -> Result<String, String> {
            // The same shape check as the real hook; the device's selected network does not apply to a test key.
            check_referral_terms_shape(typed, chain_id, escrow, token)?;
            Ok(sign_digest(&self.0, &typed_data_digest(typed)?))
        }
        /// A plain native-coin transfer from a test key (funding the isolated trial accounts with gas). Only on `only_chain`.
        pub(crate) async fn send_native(&self, chain_id: u64, only_chain: u64, to: &str, value_wei: u128) -> Result<String, String> {
            if chain_id != only_chain {
                return Err("test_chain_only".into());
            }
            let endpoint = verified_endpoint(chain_id).await?;
            let rpc = endpoint.clone();
            let value_hex = format!("0x{value_wei:x}");
            let prepared = prepare_transaction_with(chain_id, to, &value_hex, "0x", endpoint, self.address(), |method, params| rpc_call_at(&rpc, method, params), Instant::now).await?;
            let raw = sign_prepared(&prepared, &self.0);
            rpc_call_at(&rpc, "eth_sendRawTransaction", json!([hex_encode(&raw)])).await?.as_str().map(str::to_owned).ok_or_else(|| "rpc_bad_response".to_owned())
        }
        pub(crate) async fn native_balance(&self, chain_id: u64, only_chain: u64) -> Result<u128, String> {
            if chain_id != only_chain {
                return Err("test_chain_only".into());
            }
            let endpoint = verified_endpoint(chain_id).await?;
            fee_quantity(&rpc_call_at(&endpoint, "eth_getBalance", json!([self.address().as_str(), "latest"])).await?)
        }
        /// Like `send_contract_confirmed_prebroadcast` without the confirmation modal: the same fee snapshot, the same gas
        /// check (`market_gas_insufficient`, nothing sent), `persist` gets the hash before the broadcast.
        pub(crate) async fn send_prebroadcast(&self, chain_id: u64, only_chain: u64, to: &str, data: &str, persist: &(dyn Fn(&str) -> Result<(), String> + Sync)) -> Result<String, String> {
            if chain_id != only_chain {
                return Err("test_chain_only".into());
            }
            let endpoint = verified_endpoint(chain_id).await.map_err(|_| "wallet_fee_unavailable")?;
            let rpc = endpoint.clone();
            let prepared = match prepare_transaction_with(chain_id, to, "0x0", data, endpoint, self.address(), |method, params| rpc_call_at(&rpc, method, params), Instant::now).await {
                Ok(prepared) => prepared,
                Err(error) => {
                    // Same mapping as send_contract_confirmed_prebroadcast: no native coin at all means the gas is missing.
                    let zero = rpc_call_at(&rpc, "eth_getBalance", json!([self.address().as_str(), "latest"])).await.ok().and_then(|v| fee_quantity(&v).ok()) == Some(0);
                    return Err(if zero { "market_gas_insufficient".into() } else { error });
                }
            };
            let balance = fee_quantity(&rpc_call_at(&prepared.endpoint, "eth_getBalance", json!([prepared.from.as_str(), "latest"])).await.map_err(|_| "wallet_fee_unavailable")?)?;
            ensure_gas_covered(balance, prepared.fees.value_and_execution_cap)?;
            let from = self.address();
            let ep = &rpc;
            execute_persisting(&prepared, || async {
                let nonce = fee_quantity_u64(&rpc_call_at(ep, "eth_getTransactionCount", json!([from.as_str(), "pending"])).await?)?;
                Ok((from.clone(), nonce))
            }, |prepared| sign_prepared(prepared, &self.0), |hash| persist(hash), |raw| async move {
                rpc_call_at(ep, "eth_sendRawTransaction", json!([hex_encode(&raw)])).await?
                    .as_str().map(str::to_owned).ok_or_else(|| "rpc_bad_response".to_owned())
            }, Instant::now).await
        }
        pub(crate) async fn send(&self, chain_id: u64, only_chain: u64, to: &str, data: &str) -> Result<String, String> {
            if chain_id != only_chain {
                return Err("test_chain_only".into());
            }
            let endpoint = verified_endpoint(chain_id).await?;
            let rpc = endpoint.clone();
            let prepared = prepare_transaction_with(chain_id, to, "0x0", data, endpoint, self.address(), |method, params| rpc_call_at(&rpc, method, params), Instant::now).await?;
            let raw = sign_prepared(&prepared, &self.0);
            rpc_call_at(&rpc, "eth_sendRawTransaction", json!([hex_encode(&raw)])).await?.as_str().map(str::to_owned).ok_or_else(|| "rpc_bad_response".to_owned())
        }
    }
}

// ------------------------------------------------------------ x402 auto-approve (device only)

/// The auto-approve budget (AGENTS.md, owner-approved 2026-11-04; per token since 2026-12-07): per token, a per-payment limit
/// and a per-day limit, both in that token's own atomic units, kept only in `wallet-auto-approve.json` on this device. A token
/// is `"<chainId>:<0x lowercase address>"` (the zero address is the chain's native coin). A payment inside both signs without a
/// prompt (it still appears in the wallet's history); anything over either prompts as usual. Hub never sets, raises or reads
/// these values, and they are never converted or summed across tokens. With nothing set (the default) every payment prompts.
/// The per-day figure counts what was signed silently today (device-local calendar day).
///
/// A file written before 2026-12-07 keyed the limits and the day's spend by symbol (USDC, JPYC, EURC, AVAX). On load each such
/// entry becomes one entry per (chain, token) the API market tables know for that symbol, with the same figures; an unknown
/// symbol or a malformed figure is dropped, so a file that cannot be read gives no limit and every payment prompts.
#[derive(Debug, Clone, Default, PartialEq)]
struct AutoApprove {
    /// token key -> (per payment, per day)
    limits: std::collections::BTreeMap<String, (u128, u128)>,
    /// token key -> (symbol, decimals), shown on this device's own settings screen only; never used to decide anything
    meta: std::collections::BTreeMap<String, (String, u8)>,
    day: String,
    spent: std::collections::BTreeMap<String, u128>,
    /// Agent purchases (AGENTS.md, owner-approved 2026-12-07): may an AI agent's checked Hub marketplace purchase of a digital
    /// good or service use these same limits? Its own switch, separate from the API market, off unless set to `true`.
    agent: bool,
}

fn meta_symbol_ok(symbol: &str) -> bool {
    !symbol.is_empty() && symbol.len() <= 12 && symbol.bytes().all(|b| b.is_ascii_graphic())
}

impl AutoApprove {
    fn parse(text: &str) -> AutoApprove {
        let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        let number = |v: &Value| v.as_str().filter(|s| !s.is_empty() && s.len() <= 39 && s.bytes().all(|b| b.is_ascii_digit())).and_then(|s| s.parse::<u128>().ok());
        let mut out = AutoApprove { agent: value.get("agentPurchases") == Some(&Value::Bool(true)), ..AutoApprove::default() };
        out.day = value.get("day").and_then(Value::as_str).unwrap_or("").to_owned();
        let limits = value.get("limits").and_then(Value::as_object);
        // Entries already keyed by token first, then the old symbol-keyed ones (which never override a token entry).
        for (key, limit) in limits.into_iter().flatten() {
            let (Some(per_payment), Some(per_day)) = (number(&limit["perPayment"]), number(&limit["perDay"])) else { continue };
            if crate::run_budget::parse_token_key(key).is_none() {
                continue;
            }
            out.limits.insert(key.clone(), (per_payment, per_day));
            if let (Some(symbol), Some(decimals)) = (limit["symbol"].as_str().filter(|s| meta_symbol_ok(s)), limit["decimals"].as_u64().filter(|d| *d <= 36)) {
                out.meta.insert(key.clone(), (symbol.to_owned(), decimals as u8));
            }
        }
        for (key, amount) in value.get("spent").and_then(Value::as_object).into_iter().flatten() {
            if let (Some(amount), true) = (number(amount), crate::run_budget::parse_token_key(key).is_some()) {
                out.spent.insert(key.clone(), amount);
            }
        }
        for (symbol, limit) in limits.into_iter().flatten() {
            let Some(canonical) = crate::run_budget::ASSETS.iter().copied().find(|a| a.eq_ignore_ascii_case(symbol)) else { continue };
            let (Some(per_payment), Some(per_day)) = (number(&limit["perPayment"]), number(&limit["perDay"])) else { continue };
            for (chain_id, token, name, decimals) in crate::byok::market::market_token_keys(canonical) {
                let Some(key) = crate::run_budget::token_key(chain_id, &token) else { continue };
                out.limits.entry(key.clone()).or_insert((per_payment, per_day));
                out.meta.entry(key).or_insert((name.to_owned(), decimals));
            }
        }
        for (symbol, amount) in value.get("spent").and_then(Value::as_object).into_iter().flatten() {
            let Some(canonical) = crate::run_budget::ASSETS.iter().copied().find(|a| a.eq_ignore_ascii_case(symbol)) else { continue };
            let Some(amount) = number(amount) else { continue };
            for (chain_id, token, _, _) in crate::byok::market::market_token_keys(canonical) {
                if let Some(key) = crate::run_budget::token_key(chain_id, &token) {
                    out.spent.entry(key).or_insert(amount);
                }
            }
        }
        out
    }

    fn to_json(&self) -> Value {
        let limits: serde_json::Map<String, Value> = self
            .limits
            .iter()
            .map(|(key, (p, d))| {
                let mut entry = json!({ "perPayment": p.to_string(), "perDay": d.to_string() });
                if let Some((symbol, decimals)) = self.meta.get(key) {
                    entry["symbol"] = json!(symbol);
                    entry["decimals"] = json!(decimals);
                }
                (key.clone(), entry)
            })
            .collect();
        let spent: serde_json::Map<String, Value> = self.spent.iter().map(|(s, a)| (s.clone(), json!(a.to_string()))).collect();
        json!({ "limits": limits, "day": self.day, "spent": spent, "agentPurchases": self.agent })
    }

    fn spent_on(&self, today: &str, key: &str) -> u128 {
        if self.day == today { self.spent.get(key).copied().unwrap_or(0) } else { 0 }
    }

    /// `None`: no limit set for this token. `Some(true)`: inside both limits.
    fn question(&self, today: &str, key: &str, atomic: u128) -> Option<bool> {
        let (per_payment, per_day) = self.limits.get(key).copied().filter(|(p, d)| *p > 0 && *d > 0)?;
        Some(atomic > 0 && atomic <= per_payment && self.spent_on(today, key).saturating_add(atomic) <= per_day)
    }

    fn record(&mut self, today: &str, key: &str, atomic: u128) {
        if self.day != today {
            self.day = today.to_owned();
            self.spent.clear();
        }
        let sum = self.spent.get(key).copied().unwrap_or(0).saturating_add(atomic);
        self.spent.insert(key.to_owned(), sum);
    }
}

static AUTO_APPROVE_LOCK: Mutex<()> = Mutex::new(());

#[cfg(not(test))]
fn auto_approve_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME"))?;
    Some(std::path::PathBuf::from(base).join("jkamma-hub").join("wallet-auto-approve.json"))
}

/// Tests never read or write the real file.
#[cfg(test)]
fn auto_approve_path() -> Option<std::path::PathBuf> { None }

fn auto_today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

fn auto_load(path: &std::path::Path) -> AutoApprove {
    std::fs::read_to_string(path).map(|text| AutoApprove::parse(&text)).unwrap_or_default()
}

fn auto_save(path: &std::path::Path, state: &AutoApprove) -> Result<(), String> {
    let directory = path.parent().ok_or("wallet_settings_unavailable")?;
    std::fs::create_dir_all(directory).map_err(|_| "wallet_settings_unavailable".to_owned())?;
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, state.to_json().to_string()).map_err(|_| "wallet_settings_unavailable".to_owned())?;
    std::fs::rename(&temporary, path).map_err(|_| "wallet_settings_unavailable".to_owned())
}

/// The token key of a (chain, token) pair; the token is an address or `native`.
fn auto_key(chain_id: u64, token: &str) -> Result<String, String> {
    crate::run_budget::token_key(chain_id, token).ok_or_else(|| "market_request_invalid".to_owned())
}

/// Sets the limits of one token. For the four tokens the API market knows the per-call hard cap still clamps them (per payment
/// at the cap, per day at ten times it); any other token takes the user's own positive figures. 0 for either removes them.
/// `symbol` and `decimals` are what two RPC hosts agreed on, kept for this device's settings screen.
fn auto_set_at(path: &std::path::Path, chain_id: u64, token: &str, per_payment: u128, per_day: u128, symbol: &str, decimals: u8) -> Result<(), String> {
    let key = auto_key(chain_id, token)?;
    let _guard = AUTO_APPROVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = auto_load(path);
    if per_payment == 0 || per_day == 0 {
        state.limits.remove(&key);
        state.meta.remove(&key);
        return auto_save(path, &state);
    }
    if !meta_symbol_ok(symbol) || decimals > 36 {
        return Err("market_request_invalid".into());
    }
    let (per_payment, per_day) = match crate::byok::market::symbol_of_token(chain_id, &key[key.find(':').map_or(0, |i| i + 1)..]).and_then(crate::byok::market::hard_cap_of) {
        Some(hard) => (per_payment.min(hard), per_day.min(hard.saturating_mul(10))),
        None => (per_payment, per_day),
    };
    state.limits.insert(key.clone(), (per_payment, per_day));
    state.meta.insert(key, (symbol.to_owned(), decimals));
    auto_save(path, &state)
}

fn auto_remove_at(path: &std::path::Path, chain_id: u64, token: &str) -> Result<(), String> {
    let key = auto_key(chain_id, token)?;
    let _guard = AUTO_APPROVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = auto_load(path);
    state.limits.remove(&key);
    state.meta.remove(&key);
    auto_save(path, &state)
}

/// Sets this device's auto-approve limits for one token. Device-only; only the bundled window may call it (the command that
/// does is not Hub-reachable).
pub fn auto_approve_set(chain_id: u64, token: &str, per_payment: u128, per_day: u128, symbol: &str, decimals: u8) -> Result<(), String> {
    let path = auto_approve_path().ok_or("wallet_settings_unavailable")?;
    auto_set_at(&path, chain_id, token, per_payment, per_day, symbol, decimals)
}

/// Removes this device's limits of one token.
pub fn auto_approve_remove(chain_id: u64, token: &str) -> Result<(), String> {
    let path = auto_approve_path().ok_or("wallet_settings_unavailable")?;
    auto_remove_at(&path, chain_id, token)
}

fn auto_list_at(path: &std::path::Path) -> Vec<Value> {
    let _guard = AUTO_APPROVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let state = auto_load(path);
    state
        .limits
        .iter()
        .filter_map(|(key, (per_payment, per_day))| {
            let (chain_id, token) = crate::run_budget::parse_token_key(key)?;
            let (symbol, decimals) = state.meta.get(key).cloned().unwrap_or_default();
            Some(json!({ "chainId": chain_id, "token": token, "symbol": symbol, "decimals": decimals, "perPayment": per_payment.to_string(), "perDay": per_day.to_string() }))
        })
        .collect()
}

/// The tokens with limits, for this device's own settings screen (the bundled window only; never Hub, never an agent tool).
pub fn auto_approve_list() -> Vec<Value> {
    auto_approve_path().map(|path| auto_list_at(&path)).unwrap_or_default()
}

/// Yes/no for a payment of `atomic` of a token: `Some(true)` it would sign without a prompt, `Some(false)` it would prompt,
/// `None` no limit is set (callers say "unknown"). Never reveals the limits themselves.
pub fn auto_approve_question(chain_id: u64, token: &str, atomic: u128) -> Option<bool> {
    let path = auto_approve_path()?;
    let key = auto_key(chain_id, token).ok()?;
    let _guard = AUTO_APPROVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    auto_load(&path).question(&auto_today(), &key, atomic)
}

fn auto_sign_at<F: FnOnce() -> Result<String, String>>(path: &std::path::Path, today: &str, key: &str, atomic: u128, sign: F) -> Result<Option<String>, String> {
    let _guard = AUTO_APPROVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = auto_load(path);
    if state.question(today, key, atomic) != Some(true) {
        return Ok(None);
    }
    // The day's spend is written before the signature leaves this function: a failed write signs nothing.
    state.record(today, key, atomic);
    auto_save(path, &state)?;
    sign().map(Some)
}

/// Signs `typed_data` WITHOUT a prompt when `atomic` of the token (`chain_id`, `token`) is inside both of this device's
/// auto-approve limits; `Ok(None)` means the caller must prompt. The selected chain is still enforced. `symbol` is only for the
/// history line.
pub fn try_auto_approved_typed(typed_data: &Value, chain_id: u64, token: &str, symbol: &str, atomic: u128) -> Result<Option<String>, String> {
    let Some(path) = auto_approve_path() else { return Ok(None) };
    let Ok(key) = auto_key(chain_id, token) else { return Ok(None) };
    if auto_load(&path).question(&auto_today(), &key, atomic) != Some(true) {
        return Ok(None);
    }
    ensure_typed_data_chain(typed_data)?;
    auto_typed_at(&path, &auto_today(), typed_data, &key, symbol, atomic, sign_typed_data)
}

/// `auto_sign_at` for a typed-data payment. The wallet history entry (amount, asset, payee as the prompt shows it, time) is
/// written after the day's spend and before the signature exists: a failed write signs nothing.
fn auto_typed_at<F: FnOnce(&Value) -> Result<String, String>>(path: &std::path::Path, today: &str, typed_data: &Value, key: &str, symbol: &str, atomic: u128, sign: F) -> Result<Option<String>, String> {
    let history = payment_history_path(path);
    let line = payment_history_line("auto", symbol, atomic, typed_data, &payment_history_time());
    auto_sign_at(path, today, key, atomic, || {
        append_payment_history(&history, &line)?;
        sign(typed_data)
    })
}

/// The wallet's own record of payment signatures (x402 and prepaid-channel vouchers), next to the auto-approve file on this
/// device only: `kind` is `auto` (signed inside the auto-approve budget, no prompt) or `approved` (the user confirmed the prompt).
/// A line holds the time, kind, asset, amount, chain and the payee as the prompt shows it. Never a signature, key or typed data.
fn payment_history_path(auto_approve_file: &std::path::Path) -> std::path::PathBuf {
    auto_approve_file.with_file_name("wallet-payment-history.jsonl")
}

fn payment_history_time() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn payment_history_line(kind: &str, symbol: &str, atomic: u128, typed_data: &Value, time: &str) -> Value {
    let payee = typed_data.pointer("/message/to").and_then(Value::as_str).or_else(|| typed_data.pointer("/domain/verifyingContract").and_then(Value::as_str))
        .filter(|payee| payee.len() <= 64 && payee.bytes().all(|byte| byte.is_ascii_alphanumeric())).unwrap_or("");
    let chain_id = typed_data.pointer("/domain/chainId").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).unwrap_or(0);
    json!({ "at": time, "kind": kind, "asset": symbol, "atomic": atomic.to_string(), "chainId": chain_id, "payee": payee })
}

fn append_payment_history(path: &std::path::Path, line: &Value) -> Result<(), String> {
    use std::io::Write as _;
    let unavailable = || "wallet_settings_unavailable".to_owned();
    std::fs::create_dir_all(path.parent().ok_or_else(unavailable)?).map_err(|_| unavailable())?;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).map_err(|_| unavailable())?;
    file.write_all(format!("{line}\n").as_bytes()).and_then(|()| file.sync_all()).map_err(|_| unavailable())
}

/// Records a payment signature the user confirmed in the wallet prompt (best effort: the signature already exists).
pub fn record_payment_signature(kind: &str, symbol: &str, atomic: u128, typed_data: &Value) {
    let Some(path) = auto_approve_path() else { return };
    let _guard = AUTO_APPROVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ = append_payment_history(&payment_history_path(&path), &payment_history_line(kind, symbol, atomic, typed_data, &payment_history_time()));
}

/// The most recent payment signatures of this device, newest last (at most `limit`), for the wallet's history view.
pub fn payment_history(limit: usize) -> Vec<Value> {
    let Some(path) = auto_approve_path() else { return Vec::new() };
    read_payment_history(&payment_history_path(&path), limit)
}

/// One page of the payment history, newest first: `{ rows, total, hasMore }`. `limit` is at most 100.
pub fn payment_history_page(offset: usize, limit: usize) -> Value {
    let Some(path) = auto_approve_path() else { return json!({ "rows": [], "total": 0, "hasMore": false }) };
    payment_history_page_at(&payment_history_path(&path), offset, limit)
}

fn payment_history_page_at(path: &std::path::Path, offset: usize, limit: usize) -> Value {
    let all = read_payment_history(path, 500);
    let total = all.len();
    let rows: Vec<Value> = all.into_iter().rev().skip(offset).take(limit.clamp(1, 100)).collect();
    json!({ "rows": rows, "total": total, "hasMore": offset.saturating_add(rows.len()) < total })
}

fn read_payment_history(path: &std::path::Path, limit: usize) -> Vec<Value> {
    let _guard = AUTO_APPROVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut rows: Vec<Value> = text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
    let skip = rows.len().saturating_sub(limit.min(500));
    rows.drain(..skip);
    rows
}

// ------------------------------------------------------------ agent purchases (device only)

fn agent_set_at(path: &std::path::Path, on: bool) -> Result<(), String> {
    let _guard = AUTO_APPROVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = auto_load(path);
    state.agent = on;
    auto_save(path, &state)
}

/// Turns agent purchases on or off on this device (off by default). Only the bundled window may call it.
pub fn agent_purchases_set(on: bool) -> Result<(), String> {
    let path = auto_approve_path().ok_or("wallet_settings_unavailable")?;
    agent_set_at(&path, on)
}

/// Is the agent-purchase switch on? A missing or unreadable file is off.
pub fn agent_purchases_enabled() -> bool {
    let Some(path) = auto_approve_path() else { return false };
    let _guard = AUTO_APPROVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    auto_load(&path).agent
}

/// The wallet history line of one agent purchase: kind `agent`, the symbol, the token, the quoted amount, the chain and the
/// pinned payment contract as payee. Never an order id, a signature or calldata.
fn agent_history_line(purchase: &crate::agent_shop::VerifiedPurchase, time: &str) -> Value {
    json!({ "at": time, "kind": "agent", "asset": purchase.symbol(), "token": purchase.token(), "atomic": purchase.atomic().to_string(), "chainId": purchase.chain_id(), "payee": purchase.contract() })
}

/// Admits one checked agent purchase to the silent path, or not. `Ok(true)` only when the agent switch is on and the amount is
/// inside both auto-approve limits of its token (chain, address); then the day's spend and the wallet history line are written,
/// in that order, before anything is signed. `Ok(false)`: the caller prompts. `Err`: a write failed, nothing may be signed silently.
fn agent_admit_at(path: &std::path::Path, today: &str, purchase: &crate::agent_shop::VerifiedPurchase, time: &str) -> Result<bool, String> {
    let Some(key) = crate::run_budget::token_key(purchase.chain_id(), purchase.token()) else { return Ok(false) };
    let _guard = AUTO_APPROVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = auto_load(path);
    if !state.agent || state.question(today, &key, purchase.atomic()) != Some(true) {
        return Ok(false);
    }
    state.record(today, &key, purchase.atomic());
    auto_save(path, &state)?;
    append_payment_history(&payment_history_path(path), &agent_history_line(purchase, time))?;
    Ok(true)
}

/// Sends a checked agent purchase (`agent_shop::verify_purchase` and the chain check built it: pinned contract, exact approval
/// for an ERC-20, exact amount, the token the seller priced, digital or service item) WITHOUT a prompt when the agent switch is
/// on and the amount fits the auto-approve limits of that token. `Ok(None)` means the caller must use the normal confirmed path
/// instead; nothing was signed. The selected chain is never switched here. Each call waits for `mined` before the next one is
/// prepared. A native payment sends the amount as the transaction's value.
pub async fn send_agent_purchase<W, F>(purchase: &crate::agent_shop::VerifiedPurchase, mined: W) -> Result<Option<Vec<String>>, String>
where
    W: Fn(String) -> F,
    F: std::future::Future<Output = Result<(), String>>,
{
    let Some(path) = auto_approve_path() else { return Ok(None) };
    if ensure_selected(purchase.chain_id()).is_err() {
        return Ok(None);
    }
    let _operation = confirmation_admission(&CONFIRMED_OPERATION)?;
    let calls = purchase.calls();
    // The first transaction is prepared before admission: a fee or RPC failure counts nothing against the budget.
    let (first, key) = prepare_transaction(purchase.chain_id(), &calls[0].0, &calls[0].1, &calls[0].2).await?;
    if !first.from.eq_ignore_ascii_case(purchase.payer()) {
        return Ok(None);
    }
    match agent_admit_at(&path, &auto_today(), purchase, &payment_history_time()) {
        Ok(true) => {}
        Ok(false) | Err(_) => return Ok(None),
    }
    let mut hashes = Vec::with_capacity(calls.len());
    let mut prepared = first;
    for (index, (to, value, data)) in calls.iter().enumerate() {
        if index > 0 {
            prepared = prepare_transaction(purchase.chain_id(), to, value, data).await?.0;
        }
        let hash = send_prepared(&prepared, &key).await?;
        mined(hash.clone()).await?;
        hashes.push(hash);
    }
    Ok(Some(hashes))
}

#[cfg(test)]
mod agent_purchase_tests {
    use super::*;
    use crate::agent_shop::tests_support::{native_verified, verified};

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("wallet-agent-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("wallet-auto-approve.json")
    }

    const T: &str = "2026-12-07T00:00:00Z";
    const USDC_KEY: &str = "84532:0x036cbd53842c5426634e7929541ec2318f3dcf7e";
    const NATIVE_KEY: &str = "84532:0x0000000000000000000000000000000000000000";
    const USDC: &str = "0x036cbd53842c5426634e7929541ec2318f3dcf7e";
    const ZERO: &str = "0x0000000000000000000000000000000000000000";

    fn set_usdc(path: &std::path::Path, per_payment: u128, per_day: u128) {
        auto_set_at(path, 84532, USDC, per_payment, per_day, "USDC", 6).unwrap();
    }

    #[test]
    fn the_switch_is_off_by_default_and_survives_limit_changes() {
        let path = temp("switch");
        set_usdc(&path, 1_000_000, 5_000_000);
        assert!(!auto_load(&path).agent);
        assert_eq!(agent_admit_at(&path, "2026-12-07", &verified(1_000_000), T), Ok(false), "flag off: the purchase prompts");
        agent_set_at(&path, true).unwrap();
        set_usdc(&path, 2_000_000, 5_000_000);
        assert!(auto_load(&path).agent, "setting a limit keeps the switch");
        agent_set_at(&path, false).unwrap();
        assert!(!auto_load(&path).agent);
        assert!(read_payment_history(&payment_history_path(&path), 10).is_empty());
    }

    #[test]
    fn a_token_without_its_own_limit_prompts_even_when_another_token_has_one() {
        let path = temp("other-token");
        set_usdc(&path, 1_000_000, 5_000_000);
        agent_set_at(&path, true).unwrap();
        assert_eq!(agent_admit_at(&path, "2026-12-07", &native_verified(1_000), T), Ok(false), "the chain's coin has no limit of its own");
        auto_set_at(&path, 84532, "native", 10_000, 50_000, "ETH", 18).unwrap();
        assert_eq!(agent_admit_at(&path, "2026-12-07", &native_verified(10_000), T), Ok(true));
        let row = &read_payment_history(&payment_history_path(&path), 10)[0];
        assert_eq!((row["asset"].as_str(), row["token"].as_str(), row["atomic"].as_str(), row["chainId"].as_u64()), (Some("ETH"), Some(ZERO), Some("10000"), Some(84532)));
        assert_eq!(auto_load(&path).spent_on("2026-12-07", NATIVE_KEY), 10_000);
        assert_eq!(auto_load(&path).spent_on("2026-12-07", USDC_KEY), 0, "tokens are never summed");
    }

    #[test]
    fn over_the_per_payment_limit_prompts() {
        let path = temp("per-payment");
        set_usdc(&path, 1_000_000, 5_000_000);
        agent_set_at(&path, true).unwrap();
        assert_eq!(agent_admit_at(&path, "2026-12-07", &verified(1_000_001), T), Ok(false));
        assert_eq!(auto_load(&path).spent_on("2026-12-07", USDC_KEY), 0);
    }

    #[test]
    fn over_the_per_day_limit_prompts_and_the_api_market_shares_the_day() {
        let path = temp("per-day");
        set_usdc(&path, 1_000_000, 1_500_000);
        agent_set_at(&path, true).unwrap();
        // An API-market payment earlier today counts against the same day.
        assert_eq!(auto_sign_at(&path, "2026-12-07", USDC_KEY, 1_000_000, || Ok("sig".into())).unwrap(), Some("sig".into()));
        assert_eq!(agent_admit_at(&path, "2026-12-07", &verified(600_000), T), Ok(false), "1.6 > the per-day 1.5");
        assert_eq!(agent_admit_at(&path, "2026-12-07", &verified(500_000), T), Ok(true));
        assert_eq!(agent_admit_at(&path, "2026-12-07", &verified(1), T), Ok(false), "the day is used up");
    }

    #[test]
    fn a_history_write_failure_admits_nothing() {
        let path = temp("history-blocked");
        set_usdc(&path, 1_000_000, 5_000_000);
        agent_set_at(&path, true).unwrap();
        std::fs::create_dir_all(payment_history_path(&path)).unwrap();
        assert_eq!(agent_admit_at(&path, "2026-12-07", &verified(1_000), T), Err("wallet_settings_unavailable".to_owned()));
    }

    #[test]
    fn an_admitted_purchase_is_in_the_history_as_agent_before_anything_is_signed() {
        let path = temp("ok");
        set_usdc(&path, 1_000_000, 5_000_000);
        agent_set_at(&path, true).unwrap();
        let purchase = verified(250_000);
        assert_eq!(agent_admit_at(&path, "2026-12-07", &purchase, T), Ok(true));
        let rows = read_payment_history(&payment_history_path(&path), 10);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0]["kind"].as_str(), rows[0]["asset"].as_str(), rows[0]["atomic"].as_str(), rows[0]["token"].as_str()), (Some("agent"), Some("USDC"), Some("250000"), Some(USDC)));
        assert_eq!(rows[0]["chainId"], 84532);
        assert_eq!(rows[0]["payee"], purchase.contract());
        assert_eq!(auto_load(&path).spent_on("2026-12-07", USDC_KEY), 250_000);
    }
}

/// Declines the confirmation that is open right now, if any (a run was cancelled while its payment prompt was showing).
pub fn decline_open_confirmation() {
    let id = PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.id.clone());
    if let Some(id) = id {
        decline_pending(&id);
    }
}

#[cfg(test)]
mod auto_approve_tests {
    use super::*;

    const USDC_KEY: &str = "84532:0x036cbd53842c5426634e7929541ec2318f3dcf7e";
    const USDC: &str = "0x036cbd53842c5426634e7929541ec2318f3dcf7e";
    const AVAX_USDC: &str = "0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e";
    const AVAX_USDC_KEY: &str = "43114:0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e";
    const JPYC: &str = "0xe7c3d8c9a439fede00d2600032d5db0be71c3c29";
    const UNKNOWN: &str = "0x7777777777777777777777777777777777777777";

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("wallet-auto-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("wallet-auto-approve.json")
    }

    fn set(path: &std::path::Path, chain: u64, token: &str, per_payment: u128, per_day: u128) {
        auto_set_at(path, chain, token, per_payment, per_day, "TST", 6).unwrap();
    }

    #[test]
    fn nothing_set_means_every_payment_prompts() {
        let path = temp("none");
        let ran = std::cell::Cell::new(false);
        let out = auto_sign_at(&path, "2026-11-30", USDC_KEY, 1, || { ran.set(true); Ok("sig".into()) }).unwrap();
        assert_eq!(out, None);
        assert!(!ran.get());
        assert_eq!(auto_load(&path).question("2026-11-30", USDC_KEY, 1), None);
    }

    #[test]
    fn a_payment_over_the_per_payment_or_per_day_limit_prompts_and_tokens_never_mix() {
        let path = temp("limits");
        set(&path, 84532, "0x036CbD53842c5426634e7929541eC2318f3dCF7e", 1_000_000, 2_500_000);
        let sign = || Ok::<String, String>("sig".into());
        assert_eq!(auto_sign_at(&path, "2026-11-30", USDC_KEY, 1_000_001, sign).unwrap(), None, "over the per-payment limit");
        assert_eq!(auto_sign_at(&path, "2026-11-30", USDC_KEY, 1_000_000, sign).unwrap(), Some("sig".into()));
        assert_eq!(auto_sign_at(&path, "2026-11-30", USDC_KEY, 1_000_000, sign).unwrap(), Some("sig".into()));
        assert_eq!(auto_sign_at(&path, "2026-11-30", USDC_KEY, 600_000, sign).unwrap(), None, "2.6 > the per-day 2.5");
        assert_eq!(auto_sign_at(&path, "2026-11-30", USDC_KEY, 500_000, sign).unwrap(), Some("sig".into()));
        assert_eq!(auto_sign_at(&path, "2026-11-30", USDC_KEY, 1, sign).unwrap(), None, "the day is used up");
        assert_eq!(auto_sign_at(&path, "2026-11-30", AVAX_USDC_KEY, 1, sign).unwrap(), None, "the same symbol on another chain has no limit of its own");
        assert_eq!(auto_sign_at(&path, "2026-12-01", USDC_KEY, 1_000_000, sign).unwrap(), Some("sig".into()), "a new day starts at zero");
        let saved = auto_load(&path);
        assert_eq!(saved.spent.get(USDC_KEY), Some(&1_000_000));
    }

    #[test]
    fn a_token_the_market_does_not_know_takes_the_users_own_figures_unclamped() {
        let path = temp("unknown-token");
        set(&path, 8453, UNKNOWN, u128::MAX, u128::MAX);
        assert_eq!(auto_load(&path).limits[&format!("8453:{UNKNOWN}")], (u128::MAX, u128::MAX));
        assert_eq!(auto_set_at(&path, 8453, "not-an-address", 1, 1, "TST", 6).unwrap_err(), "market_request_invalid");
        assert_eq!(auto_set_at(&path, 0, UNKNOWN, 1, 1, "TST", 6).unwrap_err(), "market_request_invalid");
        assert_eq!(auto_set_at(&path, 8453, UNKNOWN, 1, 1, "", 6).unwrap_err(), "market_request_invalid", "no symbol read from the chain, nothing saved");
        auto_remove_at(&path, 8453, UNKNOWN).unwrap();
        assert!(auto_load(&path).limits.is_empty());
        // list: symbol, decimals and the figures in the token's own units
        set(&path, 8453, UNKNOWN, 5, 9);
        let list = auto_list_at(&path);
        assert_eq!(list, vec![json!({ "chainId": 8453, "token": UNKNOWN, "symbol": "TST", "decimals": 6, "perPayment": "5", "perDay": "9" })]);
    }

    #[test]
    fn the_old_symbol_keyed_file_migrates_to_the_same_answers() {
        let path = temp("migrate");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let old = json!({
            "limits": {
                "USDC": { "perPayment": "1000000", "perDay": "2500000" },
                "JPYC": { "perPayment": "1000000000000000000", "perDay": "5000000000000000000" },
                "AVAX": { "perPayment": "10", "perDay": "20" },
                "DOGE": { "perPayment": "1", "perDay": "1" },
                "EURC": { "perPayment": "abc", "perDay": "1" },
            },
            "day": "2026-12-07",
            "spent": { "USDC": "1000000", "DOGE": "5" },
            "agentPurchases": true,
        });
        std::fs::write(&path, old.to_string()).unwrap();
        let state = auto_load(&path);
        assert!(state.agent, "the switch carries over");
        // USDC: the market's USDC on Avalanche (and the testnets) now carries the same figures and the same spend of the day
        let before = |atomic: u128| Some(atomic > 0 && atomic <= 1_000_000 && 1_000_000 + atomic <= 2_500_000);
        for atomic in [1u128, 500_000, 1_500_000, 1_500_001, 2_000_000] {
            assert_eq!(state.question("2026-12-07", AVAX_USDC_KEY, atomic), before(atomic), "{atomic}");
            assert_eq!(state.question("2026-12-07", USDC_KEY, atomic), before(atomic), "{atomic} on Base Sepolia");
        }
        assert_eq!(state.question("2026-12-08", AVAX_USDC_KEY, 1_000_000), Some(true), "a new day starts at zero");
        assert_eq!(state.question("2026-12-07", &format!("43114:{JPYC}"), 5_000_000_000_000_000_000), Some(false), "per-payment limit of JPYC is 1");
        assert_eq!(state.question("2026-12-07", "43114:0x0000000000000000000000000000000000000000", 10), Some(true), "AVAX is the native coin of Avalanche");
        assert_eq!(state.meta[AVAX_USDC_KEY], ("USDC".to_owned(), 6));
        assert!(state.limits.keys().all(|k| crate::run_budget::parse_token_key(k).is_some()), "no symbol key survives");
        assert!(!state.limits.keys().any(|k| k.contains("DOGE")) && state.limits.len() == 3 + 2 + 2, "the unknown symbol and the malformed figure are dropped");
        // saving writes only the new shape, and a second load gives the same state
        auto_set_at(&path, 8453, UNKNOWN, 5, 9, "TST", 6).unwrap();
        let raw: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(raw["limits"].as_object().unwrap().keys().all(|k| k.contains(':')));
        assert!(raw["spent"].as_object().unwrap().keys().all(|k| k.contains(':')));
        assert_eq!(auto_load(&path).limits[AVAX_USDC_KEY], (1_000_000, 2_500_000));
    }

    #[test]
    fn a_malformed_file_or_malformed_entries_fail_closed() {
        let path = temp("malformed");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for text in ["{not json", "[]", "null", "{\"limits\": 7}", "{\"limits\": {\"USDC\": {\"perPayment\": 5}}}", "{\"limits\": {\"84532:0xZZ\": {\"perPayment\": \"1\", \"perDay\": \"1\"}}}"] {
            std::fs::write(&path, text).unwrap();
            let state = auto_load(&path);
            assert!(state.limits.is_empty() && !state.agent, "{text}");
            assert_eq!(state.question("2026-12-07", USDC_KEY, 1), None, "{text}");
        }
        assert_eq!(auto_load(&path.with_file_name("missing.json")).question("d", USDC_KEY, 1), None);
        // a key with an uppercase address or a leading zero is not canonical and is dropped
        std::fs::write(&path, json!({ "limits": { "84532:0x036CBD53842C5426634E7929541EC2318F3DCF7E": { "perPayment": "1", "perDay": "1" }, "084532:0x036cbd53842c5426634e7929541ec2318f3dcf7e": { "perPayment": "1", "perDay": "1" } } }).to_string()).unwrap();
        assert!(auto_load(&path).limits.is_empty());
    }

    fn voucher_typed() -> Value {
        json!({ "domain": { "chainId": 43114, "verifyingContract": "0x00000000000000000000000000000000000000c1" }, "message": { "to": "0x00000000000000000000000000000000000000a2", "value": "50000" } })
    }

    /// Reads the history file without the auto-approve lock (the signing closure runs while that lock is held).
    fn raw_rows(path: &std::path::Path) -> Vec<Value> {
        std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
    }

    #[test]
    fn the_history_page_is_newest_first_and_paged() {
        let path = payment_history_path(&temp("history-page"));
        let typed = json!({ "domain": { "chainId": 43113 }, "message": { "to": "0xabc" } });
        for n in 1..=5u128 {
            append_payment_history(&path, &payment_history_line(if n % 2 == 0 { "auto" } else { "approved" }, "USDC", n, &typed, "2026-11-30T00:00:00Z")).unwrap();
        }
        let first = payment_history_page_at(&path, 0, 2);
        assert_eq!((first["rows"][0]["atomic"].as_str(), first["rows"][1]["atomic"].as_str(), first["total"].as_u64(), first["hasMore"].as_bool()), (Some("5"), Some("4"), Some(5), Some(true)));
        let last = payment_history_page_at(&path, 4, 2);
        assert_eq!((last["rows"].as_array().unwrap().len(), last["rows"][0]["atomic"].as_str(), last["hasMore"].as_bool()), (1, Some("1"), Some(false)));
        assert_eq!(payment_history_page_at(&path.with_file_name("missing.jsonl"), 0, 5)["total"], 0);
    }

    #[test]
    fn an_auto_approved_payment_writes_a_wallet_history_entry_before_the_signature() {
        let path = temp("history");
        set(&path, 43114, AVAX_USDC, 100_000, 1_000_000);
        let history = payment_history_path(&path);
        let typed = voucher_typed();
        let entry_first = std::cell::Cell::new(false);
        let out = auto_typed_at(&path, "2026-11-30", &typed, AVAX_USDC_KEY, "USDC", 50_000, |_| {
            entry_first.set(raw_rows(&history).len() == 1);
            Ok("sig-0123".into())
        }).unwrap();
        assert_eq!(out, Some("sig-0123".into()));
        assert!(entry_first.get(), "the entry exists before the signature does");
        let rows = read_payment_history(&history, 10);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0]["kind"].as_str(), rows[0]["asset"].as_str(), rows[0]["atomic"].as_str()), (Some("auto"), Some("USDC"), Some("50000")));
        assert_eq!(rows[0]["payee"], "0x00000000000000000000000000000000000000a2");
        assert_eq!(rows[0]["chainId"], 43114);
        assert!(rows[0]["at"].as_str().is_some_and(|at| at.len() == 20 && at.ends_with('Z')));
        assert!(!rows[0].to_string().contains("sig-0123"), "no signature in the history");
        // over the limits: it prompts instead, so nothing is signed or written here
        let ran = std::cell::Cell::new(false);
        assert_eq!(auto_typed_at(&path, "2026-11-30", &typed, AVAX_USDC_KEY, "USDC", 100_001, |_| { ran.set(true); Ok("x".into()) }).unwrap(), None);
        assert!(!ran.get());
        assert_eq!(read_payment_history(&history, 10).len(), 1);
        // a prompted payment has the same shape, and the reader keeps only the newest rows
        let approved = payment_history_line("approved", "USDC", 7, &typed, "2026-11-30T00:00:00Z");
        assert_eq!((approved["kind"].as_str(), approved["atomic"].as_str()), (Some("approved"), Some("7")));
        append_payment_history(&history, &approved).unwrap();
        append_payment_history(&history, &approved).unwrap();
        assert_eq!(read_payment_history(&history, 2).len(), 2);
        assert_eq!(read_payment_history(&history, 2)[0]["kind"], "approved");
    }

    #[test]
    fn channel_vouchers_count_against_the_per_payment_and_per_day_limits_by_what_the_call_costs() {
        let path = temp("voucher-limits");
        set(&path, 43114, AVAX_USDC, 100_000, 250_000);
        // the voucher's own amount is cumulative (here far above every limit); the limits judge the call's price
        let mut typed = voucher_typed();
        typed["message"] = json!({ "channelId": "0x01", "cumulativeAmount": "9000000000" });
        let sign = |_: &Value| Ok::<String, String>("sig".into());
        assert_eq!(auto_typed_at(&path, "2026-11-30", &typed, AVAX_USDC_KEY, "USDC", 100_001, sign).unwrap(), None, "over the per-payment limit: the wallet prompts");
        assert_eq!(auto_typed_at(&path, "2026-11-30", &typed, AVAX_USDC_KEY, "USDC", 100_000, sign).unwrap(), Some("sig".into()));
        assert_eq!(auto_typed_at(&path, "2026-11-30", &typed, AVAX_USDC_KEY, "USDC", 100_000, sign).unwrap(), Some("sig".into()));
        assert_eq!(auto_typed_at(&path, "2026-11-30", &typed, AVAX_USDC_KEY, "USDC", 60_000, sign).unwrap(), None, "the per-day limit is counted across vouchers: the wallet prompts");
        assert_eq!(auto_load(&path).spent.get(AVAX_USDC_KEY), Some(&200_000));
        assert_eq!(read_payment_history(&payment_history_path(&path), 10).len(), 2, "each silent voucher is in the history");
        assert_eq!(read_payment_history(&payment_history_path(&path), 10)[0]["payee"], "0x00000000000000000000000000000000000000c1", "the channel contract when the data names no payee");
        // with no limit set at all every voucher prompts
        let none = temp("voucher-none");
        assert_eq!(auto_typed_at(&none, "2026-11-30", &typed, AVAX_USDC_KEY, "USDC", 1, sign).unwrap(), None);
    }

    #[test]
    fn a_history_file_that_cannot_be_written_signs_nothing() {
        let path = temp("history-blocked");
        set(&path, 43114, AVAX_USDC, 100_000, 1_000_000);
        // the history path is a folder: the append fails, so the closure that signs never runs
        std::fs::create_dir_all(payment_history_path(&path)).unwrap();
        let ran = std::cell::Cell::new(false);
        let out = auto_typed_at(&path, "2026-11-30", &voucher_typed(), AVAX_USDC_KEY, "USDC", 50_000, |_| { ran.set(true); Ok("sig".into()) });
        assert_eq!(out, Err("wallet_settings_unavailable".to_owned()));
        assert!(!ran.get());
    }

    #[test]
    fn a_failed_write_signs_nothing_and_known_tokens_are_clamped_and_removable() {
        let path = temp("clamp");
        auto_set_at(&path, 43114, "native", u128::MAX, u128::MAX, "AVAX", 18).unwrap();
        let state = auto_load(&path);
        assert_eq!(state.limits["43114:0x0000000000000000000000000000000000000000"], (10 * 10u128.pow(18), 100 * 10u128.pow(18)), "AVAX keeps its hard cap");
        auto_set_at(&path, 43114, "native", 0, 5, "AVAX", 18).unwrap();
        assert!(auto_load(&path).limits.is_empty());
        set(&path, 84532, USDC, 10, 10);
        // The directory becomes a file: the write fails, so the closure never runs.
        let blocked = path.parent().unwrap().join("blocked");
        std::fs::write(&blocked, "x").unwrap();
        let mut state = AutoApprove::default();
        state.limits.insert(USDC_KEY.into(), (10, 10));
        std::fs::write(&path, state.to_json().to_string()).unwrap();
        let ran = std::cell::Cell::new(false);
        let bad = blocked.join("inner").join("a.json");
        let out = auto_sign_at(&bad, "d", USDC_KEY, 1, || { ran.set(true); Ok("s".into()) });
        assert_eq!(out, Ok(None), "no file there, so no limit and a prompt");
        assert!(!ran.get());
    }
}

// ------------------------------------------------------------ 承認の待機

fn confirmation_admission(lock: &tokio::sync::Mutex<()>) -> Result<tokio::sync::MutexGuard<'_, ()>, String> {
    lock.try_lock().map_err(|_| "wallet_confirm_busy".into())
}

fn confirmation_deadline(now: Instant, epoch_ms: u64) -> Result<(Instant, u64), String> {
    let expires_at = epoch_ms.checked_add(CONFIRM_TTL.as_millis() as u64)
        .filter(|value| *value <= 9_007_199_254_740_991).ok_or("wallet_confirm_unavailable")?;
    let deadline = now.checked_add(CONFIRM_TTL).ok_or("wallet_confirm_unavailable")?;
    Ok((deadline, expires_at))
}

fn register_confirmation(slot: &Mutex<Option<Pending>>, id: &str, deadline: Instant) -> Result<tokio::sync::oneshot::Receiver<Decision>, String> {
    let mut pending = slot.lock().map_err(|_| "wallet_confirm_unavailable")?;
    if pending.is_some() {
        return Err("wallet_confirm_busy".into());
    }
    let (responder, receiver) = tokio::sync::oneshot::channel();
    *pending = Some(Pending { id: id.to_owned(), deadline, responder: Some(responder) });
    Ok(receiver)
}

fn resolve_pending(slot: &Mutex<Option<Pending>>, id: &str, approved: bool, now: Instant) {
    let Ok(mut pending) = slot.lock() else { return; };
    let Some(pending) = pending.as_mut().filter(|pending| pending.id == id) else { return; };
    let Some(responder) = pending.responder.take() else { return; };
    let decision = if now >= pending.deadline { Decision::Expired }
        else if approved { Decision::Approved } else { Decision::Denied };
    let _ = responder.send(decision);
}

/// Drop denies a request that is still pending, so a cancelled future never leaves the slot held.
struct ConfirmationCleanup<'a> {
    slot: &'a Mutex<Option<Pending>>,
    id: String,
}

impl Drop for ConfirmationCleanup<'_> {
    fn drop(&mut self) {
        let mut slot = self.slot.lock().unwrap_or_else(|error| error.into_inner());
        if slot.as_ref().is_some_and(|pending| pending.id == self.id) {
            if let Some(responder) = slot.take().and_then(|pending| pending.responder) {
                let _ = responder.send(Decision::Denied);
            }
        }
    }
}

/// The final approval is a native OS dialog built only from the Rust-side text. The pending id never
/// leaves Rust and no webview command can answer it. An answer after the deadline counts as denied.
pub async fn request_confirmation(
    app: &AppHandle,
    summary: &str,
    detail: &str,
) -> Result<bool, String> {
    use tauri::Manager;
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    validate_confirmation_text(summary, detail)?;
    let epoch_ms = SystemTime::now().duration_since(UNIX_EPOCH)
        .map_err(|_| "wallet_confirm_unavailable")?.as_millis();
    let (deadline, _) = confirmation_deadline(Instant::now(), u64::try_from(epoch_ms).map_err(|_| "wallet_confirm_unavailable")?)?;
    let id = uuid::Uuid::new_v4().to_string();
    let rx = register_confirmation(&PENDING, &id, deadline)?;
    let _cleanup = ConfirmationCleanup { slot: &PENDING, id: id.clone() };
    let main = app.get_webview_window("main").ok_or("wallet_confirm_unavailable")?;
    let answer_id = id.clone();
    app.dialog()
        .message(confirmation_message(summary, detail))
        .title("Hub")
        .kind(MessageDialogKind::Warning)
        .parent(&main)
        .buttons(MessageDialogButtons::OkCancel)
        .show(move |approved| resolve_pending(&PENDING, &answer_id, approved, Instant::now()));
    let answer = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), rx).await;
    match answer {
        Ok(Ok(Decision::Approved)) => Ok(Instant::now() < deadline),
        Ok(Err(_)) => Err("wallet_confirm_unavailable".into()),
        _ => Ok(false),
    }
}

fn confirmation_message(summary: &str, detail: &str) -> String {
    if detail.is_empty() { summary.to_owned() } else { format!("{summary}\n\n{detail}") }
}

/// Declines the open confirmation from Rust only (a run was cancelled). Nothing here can approve.
fn decline_pending(id: &str) {
    resolve_pending(&PENDING, id, false, Instant::now());
}

// ------------------------------------------------------------- ネイティブ

/// ネイティブUIからの型付き署名（ウォレット連携）。確認モーダルを挟む。
pub async fn sign_typed_data_confirmed(
    app: &AppHandle,
    typed_data: &Value,
) -> Result<String, String> {
    ensure_typed_data_chain(typed_data)?;
    let _operation = confirmation_admission(&CONFIRMED_OPERATION)?;
    let detail = typed_data_detail("ウォレット連携の署名", "この端末のウォレットアドレスをHubプロフィールへ紐づけます", typed_data)?;
    if !request_confirmation(
        app,
        "ウォレット連携の署名",
        &detail,
    )
    .await?
    {
        return Err("wallet_user_rejected".to_owned());
    }
    sign_typed_data(typed_data)
}

/// 用途を呼び出し側が示す型付き署名。ウォレット紐づけ以外（AI の x402
/// 支払いなど）が使う。確認モーダルには対価の人間向け表示と、署名に
/// 縛られる実値をそのまま出す。
pub async fn sign_typed_data_purpose(
    app: &AppHandle,
    summary: &str,
    detail: &str,
    typed_data: &Value,
) -> Result<String, String> {
    ensure_typed_data_chain(typed_data)?;
    let _operation = confirmation_admission(&CONFIRMED_OPERATION)?;
    let text = typed_data_detail(summary, detail, typed_data)?;
    if !request_confirmation(app, "署名の確認", &text).await? {
        return Err("wallet_user_rejected".to_owned());
    }
    sign_typed_data(typed_data)
}

/// ネイティブUIからのメッセージ署名（販売者登録の所有確認など）。
/// 確認モーダルには人間向けの概要と、署名する本文をそのまま見せる。
pub async fn sign_message_confirmed(
    app: &AppHandle,
    summary: &str,
    message: &str,
) -> Result<String, String> {
    let _operation = confirmation_admission(&CONFIRMED_OPERATION)?;
    let detail = message_detail(summary, message)?;
    if !request_confirmation(app, "メッセージ署名の確認", &detail).await? {
        return Err("wallet_user_rejected".to_owned());
    }
    sign_message(message)
}

/// ネイティブUIからのネイティブトークン送金（チップ用）。確認モーダルを挟む。
pub async fn send_native_confirmed(
    app: &AppHandle,
    chain_id: u64,
    to: &str,
    amount_wei_hex: &str,
) -> Result<String, String> {
    ensure_selected(chain_id)?;
    let _operation = confirmation_admission(&CONFIRMED_OPERATION)?;
    let (prepared, key) = prepare_transaction(chain_id, to, amount_wei_hex, "0x").await?;
    let detail = prepared_detail(&prepared, "")?;
    let chain = chain_info(chain_id).ok_or("wallet_chain_unsupported")?;
    let title = format!("{}の送金（{}）", chain.symbol, chain.name);
    if !request_confirmation(app, &title, &detail).await? {
        return Err("wallet_user_rejected".to_owned());
    }
    send_prepared(&prepared, &key).await
}

/// ネイティブUIからのコントラクト呼出し（ECのエスクロー入金など）。
/// 確認モーダルには人間向けの概要と、実際のcalldataを両方見せる。
/// 窓はcalldataを組み立てない——Commerceが返したものをそのまま通す。
pub async fn send_contract_confirmed(
    app: &AppHandle,
    chain_id: u64,
    to: &str,
    value_wei_hex: &str,
    data_hex: &str,
    summary: &str,
) -> Result<String, String> {
    ensure_selected(chain_id)?;
    let _operation = confirmation_admission(&CONFIRMED_OPERATION)?;
    validate_confirmation_text(summary, "")?;
    let (prepared, key) = prepare_transaction(chain_id, to, value_wei_hex, data_hex).await?;
    let detail = prepared_detail(&prepared, summary)?;
    if !request_confirmation(app, "コントラクト操作の確認", &detail).await? {
        return Err("wallet_user_rejected".to_owned());
    }
    send_prepared(&prepared, &key).await
}

/// 数個の連続するコントラクト呼出し（USDCの承認＋前払いチャネルの開設など）を、確認1回で送る。
/// 確認モーダルには先頭の取引の全項目と、続く取引の宛先・calldataをすべて出す。続く取引は
/// 前の取引が確定したあとに準備し直し、確認で見せた宛先・calldataのまま確認なしで送る。
/// 値はすべて0（ネイティブ送金なし）。最大3件。
pub async fn send_contract_sequence_confirmed<W, F>(
    app: &AppHandle,
    chain_id: u64,
    calls: &[(String, String)],
    summary: &str,
    mined: W,
) -> Result<Vec<String>, String>
where
    W: Fn(String) -> F,
    F: std::future::Future<Output = Result<(), String>>,
{
    if calls.is_empty() || calls.len() > 3 { return Err("wallet_params_invalid".into()); }
    ensure_selected(chain_id)?;
    let _operation = confirmation_admission(&CONFIRMED_OPERATION)?;
    validate_confirmation_text(summary, "")?;
    let (first, key) = prepare_transaction(chain_id, &calls[0].0, "0x0", &calls[0].1).await?;
    let detail = sequence_detail(&prepared_detail(&first, summary)?, &calls[1..])?;
    if !request_confirmation(app, "コントラクト操作の確認（複数手順）", &detail).await? {
        return Err("wallet_user_rejected".to_owned());
    }
    let mut hashes = Vec::with_capacity(calls.len());
    let mut prepared = first;
    for (index, (to, data)) in calls.iter().enumerate() {
        if index > 0 {
            prepared = prepare_transaction(chain_id, to, "0x0", data).await?.0;
        }
        let hash = send_prepared(&prepared, &key).await?;
        mined(hash.clone()).await?;
        hashes.push(hash);
    }
    Ok(hashes)
}

fn sequence_detail(first: &str, rest: &[(String, String)]) -> Result<String, String> {
    let mut detail = first.to_owned();
    for (index, (to, data)) in rest.iter().enumerate() {
        detail.push_str(&format!(
            "\n\n続く取引 {} / {}（前の取引の確定後に、確認なしで送ります）\n宛先 {to}\n数量 0 wei\ncalldata {data}",
            index + 2,
            rest.len() + 1
        ));
    }
    validate_confirmation_text("", &detail)?;
    Ok(detail)
}

// Commerce recovery stores identifiers only, never signed bytes or payment authority.
const TRANSACTION_INDEX_ID: &str = "83596faa-9e7d-4c32-8b79-c7625d3eb717";
const TRANSACTION_MAX_RECORDS: usize = 100;
const TRANSACTION_MAX_BYTES: usize = 256 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TransactionIndex {
    version: u8,
    records: Vec<TransactionRecord>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TransactionRecord {
    scope: String,
    order_id: String,
    phase: String,
    chain_id: u64,
    from: String,
    nonce: u64,
    target: String,
    value_hex: String,
    calldata_hash: String,
    transaction_hash: String,
    #[serde(default, skip_serializing_if = "is_false")]
    resolved: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    reverted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    escrow_split: Option<[String; 2]>,
}

fn is_false(value: &bool) -> bool { !value }

fn escrow_phase(phase: &str) -> Result<(&'static str, &'static str), String> {
    let parts: Vec<_> = phase.splitn(5, ':').collect();
    if parts.len() != 4 || parts[0] != "escrow" || uuid::Uuid::parse_str(parts[3]).ok().is_none_or(|id| id.get_version_num() != 4 || id.get_variant() != uuid::Variant::RFC4122 || id.to_string() != parts[3]) {
        return Err("wallet_escrow_invalid".into());
    }
    let role = match parts[1] { "buyer" => "buyer", "seller" => "seller", _ => return Err("wallet_escrow_invalid".into()) };
    let action = match (role, parts[2]) {
        ("buyer", "confirm") => "confirm", ("buyer", "refund_unshipped") => "refund_unshipped",
        ("seller", "ship") => "ship", ("seller", "refund_by_seller") => "refund_by_seller",
        (_, "release") => "release", (_, "dispute") => "dispute", (_, "propose_resolution") => "propose_resolution",
        (_, "accept_resolution") => "accept_resolution", (_, "finalize_expired_dispute") => "finalize_expired_dispute",
        // HubGoodsEscrowV1 (arbiter-free, owner decision 2026-12-07). Its confirm/release/reclaim/withdraw have their own
        // selectors, so they are separate actions; ship and refund_by_seller share the legacy selectors.
        ("buyer", "goods_confirm") => "goods_confirm", ("buyer", "goods_reclaim") => "goods_reclaim",
        (_, "goods_release") => "goods_release", (_, "goods_withdraw") => "goods_withdraw",
        _ => return Err("wallet_escrow_invalid".into()),
    };
    Ok((role, action))
}

pub fn escrow_role(phase: &str) -> Result<&'static str, String> { escrow_phase(phase).map(|parts| parts.0) }

fn escrow_selector(action: &str) -> &'static str {
    match action { "confirm" => "34539694", "release" => "a42f2b0c", "refund_unshipped" => "9006b145", "dispute" => "f08ef6cb",
        "propose_resolution" => "878d683d", "accept_resolution" => "2739489e", "finalize_expired_dispute" => "9d63a591",
        "ship" => "93ef8d21", "refund_by_seller" => "6c5be2a8",
        "goods_confirm" => "797af627", "goods_release" => "67d42a8b", "goods_reclaim" => "96afb365", "goods_withdraw" => "3ccfd60b",
        _ => unreachable!("validated escrow action") }
}

fn escrow_split_amount(value: &str) -> Result<u128, String> {
    value.parse::<u128>().ok().filter(|number| number.to_string() == value).ok_or_else(|| "wallet_escrow_invalid".into())
}

fn validate_escrow_split(split: &[String; 2]) -> Result<(), String> {
    escrow_split_amount(&split[0])?.checked_add(escrow_split_amount(&split[1])?).filter(|sum| *sum > 0).ok_or("wallet_escrow_invalid")?;
    Ok(())
}

fn escrow_data(phase: &str, value: u128, data: &[u8]) -> Result<Option<[String; 2]>, String> {
    if matches!(phase, "approval" | "payment") { return Ok(None); }
    if refund_quote_id(phase).is_ok() { refund_data(value,data)?; return Ok(None); }
    let (_, action) = escrow_phase(phase)?;
    let length = match action { "propose_resolution" => 100, "accept_resolution" => 164, "goods_withdraw" => 4, _ => 36 };
    if value != 0 || data.len() != length || &hex_encode(&data[..4])[2..] != escrow_selector(action) { return Err("wallet_escrow_invalid".into()); }
    if matches!(action, "propose_resolution" | "accept_resolution") {
        if data[36..52].iter().chain(&data[68..84]).any(|byte| *byte != 0) { return Err("wallet_escrow_invalid".into()); }
        let buyer = u128::from_be_bytes(data[52..68].try_into().unwrap());
        let seller = u128::from_be_bytes(data[84..100].try_into().unwrap());
        if action == "propose_resolution" {
            let split = [buyer.to_string(), seller.to_string()]; validate_escrow_split(&split)?; return Ok(Some(split));
        }
        if data[100..124].iter().any(|byte| *byte != 0) { return Err("wallet_escrow_invalid".into()); }
    }
    Ok(None)
}

fn escrow_record_valid(record: &TransactionRecord) -> bool {
    if matches!(record.phase.as_str(), "approval" | "payment") { return !record.resolved && !record.reverted && record.escrow_split.is_none(); }
    if refund_quote_id(&record.phase).is_ok() {
        let Ok(value) = fee_quantity(&json!(record.value_hex)) else { return false; };
        let empty_hash=hex_encode(&keccak256(&[]));
        return !record.reverted && record.escrow_split.is_none() && ((value>0 && record.calldata_hash==empty_hash) || (value==0 && record.calldata_hash!=empty_hash));
    }
    let Ok((_, action)) = escrow_phase(&record.phase) else { return false; };
    (!record.reverted || record.resolved) && record.value_hex == "0x0" && match (&record.escrow_split, action) {
        (Some(split), "propose_resolution") => validate_escrow_split(split).is_ok(), (None, action) => action != "propose_resolution", _ => false,
    }
}

fn unresolved_order_operation(index: &TransactionIndex, scope: &str, from: &str, order_id: &str) -> bool {
    index.records.iter().any(|record| record.scope == scope && record.from == from && record.order_id == order_id && !record.resolved && order_operation_phase(&record.phase))
}

fn refund_quote_id(phase: &str) -> Result<&str, String> {
    let quote = phase.strip_prefix("refund:").ok_or("wallet_refund_invalid")?;
    if uuid::Uuid::parse_str(quote).ok().is_none_or(|id| id.get_version_num() != 4 || id.get_variant() != uuid::Variant::RFC4122 || id.to_string() != quote) { return Err("wallet_refund_invalid".into()); }
    Ok(quote)
}

fn refund_data(value: u128, data: &[u8]) -> Result<(), String> {
    if data.is_empty() { return if value > 0 { Ok(()) } else { Err("wallet_refund_invalid".into()) }; }
    if value != 0 || data.len() != 68 || data[..4] != [0xa9,0x05,0x9c,0xbb]
        || data[4..16].iter().chain(&data[36..52]).any(|byte| *byte != 0)
        || u128::from_be_bytes(data[52..68].try_into().unwrap()) == 0 { return Err("wallet_refund_invalid".into()); }
    Ok(())
}

fn order_operation_phase(phase: &str) -> bool { phase.starts_with("escrow:") || phase.starts_with("refund:") }

fn resolution_bytes(phase: &str) -> usize {
    if phase.starts_with("escrow:") { b",\"resolved\":true".len()+b",\"reverted\":true".len() }
    else if phase.starts_with("refund:") { b",\"resolved\":true".len() } else { 0 }
}

fn recovery_context(scope: &str, order_id: &str, phase: &str) -> Result<(), String> {
    let origin = reqwest::Url::parse(scope).map_err(|_| "wallet_recovery_invalid")?;
    let local = matches!(origin.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let bare = origin.origin().ascii_serialization();
    if scope.len() > 2048 || (bare != scope && format!("{bare}/shopping/api/commerce") != scope)
        || !(origin.scheme() == "https" || origin.scheme() == "http" && local)
        || order_id.is_empty() || order_id.len() > 200
        || !order_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        || !(matches!(phase, "approval" | "payment") || escrow_phase(phase).is_ok() || refund_quote_id(phase).is_ok()) {
        return Err("wallet_recovery_invalid".into());
    }
    Ok(())
}

fn recovery_hash(value: &str) -> bool {
    value.strip_prefix("0x").is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
}

fn validate_transactions(index: &TransactionIndex) -> Result<(), String> {
    if index.version != 1 || index.records.len() > TRANSACTION_MAX_RECORDS { return Err("wallet_recovery_invalid".into()); }
    let mut operations = std::collections::HashSet::new();
    let mut nonces = std::collections::HashSet::new();
    let mut unresolved = std::collections::HashSet::new();
    for record in &index.records {
        if recovery_context(&record.scope, &record.order_id, &record.phase).is_err()
            || validate_transaction(record.chain_id, &record.from, "0x0", "0x").is_err()
            || record.from != record.from.to_ascii_lowercase()
            || validate_transaction(record.chain_id, &record.target, &record.value_hex, "0x").is_err()
            || !recovery_hash(&record.calldata_hash) || !recovery_hash(&record.transaction_hash)
            || !escrow_record_valid(record)
            || order_operation_phase(&record.phase) && !record.resolved && !unresolved.insert((&record.scope, &record.from, &record.order_id))
            || !operations.insert((&record.scope, &record.from, &record.order_id, &record.phase))
            || !nonces.insert((&record.from, record.chain_id, record.nonce)) {
            return Err("wallet_recovery_invalid".into());
        }
    }
    Ok(())
}

fn transaction_store(create_key: bool) -> Result<(std::fs::File, crate::checkpoint::CheckpointStore), String> {
    let guard = crate::checkpoint::CheckpointStore::lock_named("wallet-transactions")
        .map_err(|error| if error == "checkpoint_lock_busy" { "wallet_recovery_busy" } else { "wallet_recovery_unavailable" })?;
    let store = if create_key {
        crate::checkpoint::CheckpointStore::with_key("wallet-transactions", "wallet-transactions-key-v1")
    } else {
        crate::checkpoint::CheckpointStore::with_existing_key("wallet-transactions", "wallet-transactions-key-v1")
    }.map_err(|_| "wallet_recovery_unavailable")?;
    Ok((guard, store))
}

fn load_transactions(store: &crate::checkpoint::CheckpointStore) -> Result<TransactionIndex, String> {
    let index = store.load_optional_bounded(TRANSACTION_INDEX_ID, TRANSACTION_MAX_BYTES)
        .map_err(|_| "wallet_recovery_invalid")?.unwrap_or(TransactionIndex { version: 1, records: Vec::new() });
    validate_transactions(&index)?;
    Ok(index)
}

fn save_transactions(store: &crate::checkpoint::CheckpointStore, index: &TransactionIndex) -> Result<(), String> {
    validate_transactions(index)?;
    if serde_json::to_vec(index).map_err(|_| "wallet_recovery_invalid")?.len() > TRANSACTION_MAX_BYTES {
        return Err("wallet_recovery_limit".into());
    }
    store.save(TRANSACTION_INDEX_ID, index).map_err(|_| "wallet_recovery_unavailable".into())
}

fn recovery_lookup(index: &TransactionIndex, scope: &str, from: &str, order_id: &str, phase: &str) -> Value {
    let record = index.records.iter().find(|record| record.scope == scope && record.from == from && record.order_id == order_id && record.phase == phase);
    json!({ "orderId": order_id, "phase": phase, "chainId": record.map(|record| record.chain_id), "transactionHash": record.map(|record| &record.transaction_hash) })
}

fn transaction_record(prepared: &PreparedTransaction, scope: &str, order_id: &str, phase: &str, hash: String) -> Result<TransactionRecord, String> {
    Ok(TransactionRecord {
        scope: scope.into(), order_id: order_id.into(), phase: phase.into(), chain_id: prepared.chain_id,
        from: prepared.from.clone(), nonce: prepared.nonce, target: prepared.to.clone(), value_hex: format!("0x{:x}", prepared.value),
        calldata_hash: hex_encode(&keccak256(&prepared.data)), transaction_hash: hash,
        resolved: false, reverted: false, escrow_split: escrow_data(phase, prepared.value, &prepared.data)?,
    })
}

fn recovery_admission(index: &TransactionIndex, prepared: &PreparedTransaction, scope: &str, order_id: &str, phase: &str) -> Result<(), String> {
    recovery_context(scope, order_id, phase)?;
    validate_transactions(index)?;
    escrow_data(phase, prepared.value, &prepared.data)?;
    if order_operation_phase(phase) && unresolved_order_operation(index, scope, &prepared.from, order_id) { return Err("wallet_recovery_pending".into()); }
    if index.records.iter().any(|record|
        record.from == prepared.from && (record.scope == scope && record.order_id == order_id && record.phase == phase
            || record.chain_id == prepared.chain_id && record.nonce == prepared.nonce)) {
        return Err("wallet_recovery_pending".into());
    }
    let bytes = serde_json::to_vec(index).map_err(|_| "wallet_recovery_invalid")?.len();
    let record_bytes = serde_json::to_vec(&transaction_record(prepared, scope, order_id, phase, format!("0x{}", "0".repeat(64)))?).map_err(|_| "wallet_recovery_invalid")?.len();
    if index.records.len() >= TRANSACTION_MAX_RECORDS
        || bytes.checked_add(record_bytes).and_then(|bytes| bytes.checked_add(usize::from(!index.records.is_empty())))
            .and_then(|bytes| bytes.checked_add(index.records.iter().filter(|record| !record.resolved).map(|record| resolution_bytes(&record.phase)).sum::<usize>() + resolution_bytes(phase))).is_none_or(|bytes| bytes > TRANSACTION_MAX_BYTES) {
        return Err("wallet_recovery_limit".into());
    }
    Ok(())
}

async fn execute_recoverable<R, RF, S, P, T, TF, N>(index: &mut TransactionIndex, prepared: &PreparedTransaction, scope: &str, order_id: &str, phase: &str, read: R, sign: S, persist: P, broadcast: T, now: N) -> Result<String, String>
where R: FnOnce() -> RF, RF: std::future::Future<Output = Result<(String, u64), String>>, S: FnOnce(&PreparedTransaction) -> Vec<u8>, P: FnOnce(&TransactionIndex) -> Result<(), String>, T: FnOnce(Vec<u8>) -> TF, TF: std::future::Future<Output = Result<String, String>>, N: Fn() -> Instant {
    recovery_admission(index, prepared, scope, order_id, phase)?;
    execute_prepared(prepared, read, sign, |raw| async move {
        let hash = hex_encode(&keccak256(&raw));
        index.records.push(transaction_record(prepared, scope, order_id, phase, hash.clone())?);
        persist(index).map_err(|_| "wallet_recovery_unavailable")?;
        let result = broadcast(raw).await?;
        if result.strip_prefix("0x").is_none_or(|payload| payload.len() != 64 || !payload.eq_ignore_ascii_case(&hash[2..])) { return Err("wallet_recovery_hash_mismatch".into()); }
        Ok(hash)
    }, now).await
}

pub fn recover_contract(scope: &str, order_id: &str, phase: &str) -> Result<Value, String> {
    recovery_context(scope, order_id, phase)?;
    let (_guard, store) = transaction_store(false)?;
    let index = load_transactions(&store)?;
    let key = load_key().map_err(|_| "wallet_recovery_unavailable")?.ok_or("wallet_recovery_unavailable")?;
    Ok(recovery_lookup(&index, scope, &address_of(&key), order_id, phase))
}

fn refund_send_gate(expected_sender: Option<[u8; 20]>, from: &str, expires_at: Option<i64>, now: i64) -> Result<(), String> {
    if let Some(expected) = expected_sender {
        let actual = approval_hex::<20>(&json!(from)).map_err(|_| "wallet_fee_unavailable")?;
        if actual != expected { return Err("wallet_fee_stale".into()); }
    }
    if expires_at.is_some_and(|expiry| now >= expiry) { return Err("wallet_fee_expired".into()); }
    Ok(())
}

pub async fn send_contract_confirmed_recoverable(app: &AppHandle, chain_id: u64, to: &str, value_hex: &str, data_hex: &str, summary: &str, scope: &str, order_id: &str, phase: &str, expected_sender: Option<&str>, refund_expires_at: Option<i64>) -> Result<String, String> {
    ensure_selected(chain_id)?;
    let _operation = confirmation_admission(&CONFIRMED_OPERATION)?;
    recovery_context(scope, order_id, phase)?;
    let expected_sender = expected_sender.map(|sender| approval_hex::<20>(&json!(sender)).map_err(|_| "wallet_params_invalid".to_owned())).transpose()?;
    let (_, value, data) = validate_transaction(chain_id, to, value_hex, data_hex)?;
    escrow_data(phase, value, &data)?;
    validate_confirmation_text(summary, "")?;
    let (_store_guard, store) = transaction_store(true)?;
    let mut index = load_transactions(&store)?;
    let key = load_key().map_err(|_| "wallet_recovery_unavailable")?.ok_or("wallet_recovery_unavailable")?;
    let from = address_of(&key);
    refund_send_gate(expected_sender, &from, refund_expires_at, chrono::Utc::now().timestamp_millis())?;
    if recovery_lookup(&index, scope, &from, order_id, phase)["transactionHash"].is_string() || order_operation_phase(phase) && unresolved_order_operation(&index, scope, &from, order_id) { return Err("wallet_recovery_pending".into()); }
    if index.records.len() >= TRANSACTION_MAX_RECORDS { return Err("wallet_recovery_limit".into()); }
    let (prepared, signing_key) = prepare_transaction(chain_id, to, value_hex, data_hex).await?;
    if prepared.from != from { return Err("wallet_fee_stale".into()); }
    refund_send_gate(expected_sender, &prepared.from, refund_expires_at, chrono::Utc::now().timestamp_millis())?;
    recovery_admission(&index, &prepared, scope, order_id, phase)?;
    let detail = prepared_detail(&prepared, summary)?;
    if !request_confirmation(app, "コントラクト操作の確認", &detail).await? { return Err("wallet_user_rejected".into()); }
    refund_send_gate(expected_sender, &prepared.from, refund_expires_at, chrono::Utc::now().timestamp_millis())?;
    let endpoint = &prepared.endpoint;
    execute_recoverable(&mut index, &prepared, scope, order_id, phase, || async {
        let current_key = load_key()?.ok_or("wallet_fee_unavailable")?;
        let from = address_of(&current_key);
        let nonce = fee_quantity_u64(&rpc_call_at(endpoint, "eth_getTransactionCount", json!([from.as_str(), "pending"])).await?)?;
        refund_send_gate(expected_sender, &from, refund_expires_at, chrono::Utc::now().timestamp_millis())?;
        Ok((from, nonce))
    }, |prepared| sign_prepared(prepared, &signing_key), |index| save_transactions(&store, index), |raw| async move {
        rpc_call_at(endpoint, "eth_sendRawTransaction", json!([hex_encode(&raw)])).await?
            .as_str().map(str::to_owned).ok_or_else(|| "rpc_bad_response".to_owned())
    }, Instant::now).await
}

fn escrow_operation_value(record: &TransactionRecord) -> Result<Value, String> {
    let (role, action) = escrow_phase(&record.phase)?;
    let extra = record.escrow_split.as_ref().map_or(json!({}), |split| json!({ "buyerAmountAtomic": split[0], "sellerAmountAtomic": split[1] }));
    Ok(json!({ "phase": record.phase, "role": role, "action": action, "chainId": record.chain_id, "transactionHash": record.transaction_hash, "extra": extra }))
}

fn escrow_pending_value(index: &TransactionIndex, scope: &str, order_id: &str, owner: &str) -> Result<Value, String> {
    recovery_context(scope, order_id, "approval")?;
    validate_transactions(index)?;
    let operations = index.records.iter().filter(|record| record.scope == scope && record.from == owner && record.order_id == order_id && record.phase.starts_with("escrow:") && !record.resolved)
        .map(escrow_operation_value).collect::<Result<Vec<Value>, String>>()?;
    Ok(json!({ "orderId": order_id, "operations": operations }))
}

fn escrow_open(scope: &str, order_id: &str, create_key: bool) -> Result<Value, String> {
    recovery_context(scope, order_id, "approval")?;
    let (_guard, store) = transaction_store(create_key)?;
    let index = load_transactions(&store)?;
    let key = load_key().map_err(|_| "wallet_escrow_unavailable")?.ok_or("wallet_escrow_unavailable")?;
    let owner=address_of(&key);
    if create_key && index.records.iter().any(|record| record.scope==scope && record.from==owner && record.order_id==order_id && !record.resolved && record.phase.starts_with("refund:")) { return Err("wallet_recovery_pending".into()); }
    escrow_pending_value(&index, scope, order_id, &owner)
}

pub fn escrow_begin(scope: &str, order_id: &str) -> Result<Value, String> { escrow_open(scope, order_id, true) }
pub fn escrow_pending(scope: &str, order_id: &str) -> Result<Value, String> { escrow_open(scope, order_id, false) }

fn escrow_confirmation(record: &TransactionRecord, detail: &Value) -> Result<(), String> {
    let (role, action) = escrow_phase(&record.phase)?;
    if detail["order"]["id"].as_str() != Some(record.order_id.as_str()) || detail["order"]["chainId"].as_u64() != Some(record.chain_id)
        || approval_hex::<20>(&detail["physicalEscrow"]["contractAddress"]).map_err(|_| "wallet_escrow_mismatch")?
            != approval_hex::<20>(&json!(record.target)).map_err(|_| "wallet_escrow_mismatch")? { return Err("wallet_escrow_mismatch".into()); }
    let submissions = detail["escrowSubmissions"].as_array().filter(|rows| rows.len() <= 20).ok_or("wallet_escrow_mismatch")?;
    let hash = approval_hex::<32>(&json!(record.transaction_hash)).map_err(|_| "wallet_escrow_mismatch")?;
    let matches = submissions.iter().map(|row| {
        if approval_hex::<32>(&row["transactionHash"]).map_err(|_| "wallet_escrow_mismatch")? != hash { return Ok(None); }
        // Commerce names the goods escrow actions confirm/release/refund_unshipped/withdraw; the wallet phase says goods_*.
        let row_action = match action { "goods_confirm" => "confirm", "goods_release" => "release", "goods_reclaim" => "refund_unshipped", "goods_withdraw" => "withdraw", other => other };
        if row["actorRole"].as_str() != Some(role) || row["action"].as_str() != Some(row_action) { return Err("wallet_escrow_mismatch".into()); }
        match row["status"].as_str() { Some(status @ ("confirmed" | "submitted" | "failed")) => Ok(Some(status)), _ => Err("wallet_escrow_mismatch".into()) }
    }).collect::<Result<Vec<Option<&str>>, String>>()?;
    let mut matches = matches.into_iter().flatten();
    let status = matches.next().ok_or("wallet_escrow_not_confirmed")?;
    if matches.next().is_some() { return Err("wallet_escrow_mismatch".into()); }
    if status != "confirmed" { return Err("wallet_escrow_not_confirmed".into()); }
    Ok(())
}

async fn finish_escrow_with<R, F, W, P>(index: &mut TransactionIndex, scope: &str, order_id: &str, phase: &str, owner: &str, read: R, current_wallet: W, persist: P) -> Result<Value, String>
where R: FnOnce() -> F, F: std::future::Future<Output = Result<Value, String>>, W: FnOnce() -> Result<String, String>, P: FnOnce(&TransactionIndex) -> Result<(), String> {
    recovery_context(scope, order_id, phase)?;
    escrow_phase(phase)?;
    validate_transactions(index)?;
    let position = index.records.iter().position(|record| record.scope == scope && record.from == owner && record.order_id == order_id && record.phase == phase).ok_or("wallet_escrow_invalid")?;
    if index.records[position].reverted { return Err("wallet_escrow_reverted".into()); }
    let detail = read().await.map_err(|_| "wallet_escrow_unavailable")?;
    let proof = escrow_confirmation(&index.records[position], &detail);
    if current_wallet().map_err(|_| "wallet_escrow_unavailable")? != owner { return Err("wallet_escrow_mismatch".into()); }
    proof?;
    let was_resolved = index.records[position].resolved;
    index.records[position].resolved = true;
    if persist(index).is_err() { index.records[position].resolved = was_resolved; return Err("wallet_escrow_unavailable".into()); }
    Ok(json!({ "orderId": order_id, "phase": phase, "transactionHash": index.records[position].transaction_hash, "resolved": true }))
}

pub async fn finish_escrow<R, F>(scope: &str, order_id: &str, phase: &str, read: R) -> Result<Value, String>
where R: FnOnce() -> F, F: std::future::Future<Output = Result<Value, String>> {
    recovery_context(scope, order_id, phase)?;
    escrow_phase(phase)?;
    let (_guard, store) = transaction_store(false)?;
    let mut index = load_transactions(&store)?;
    let key = load_key().map_err(|_| "wallet_escrow_unavailable")?.ok_or("wallet_escrow_unavailable")?;
    finish_escrow_with(&mut index, scope, order_id, phase, &address_of(&key), read,
        || load_key().map_err(|_| "wallet_escrow_unavailable".to_owned())?.map(|key| address_of(&key)).ok_or_else(|| "wallet_escrow_unavailable".into()),
        |index| save_transactions(&store, index)).await
}

const MAX_BLOCK_TRANSACTIONS: usize = 10_000;

#[derive(Debug, PartialEq)]
struct FailedInclusion { number: u64, hash: [u8; 32], index: usize }

fn escrow_rpc_hex<const N: usize>(value: &Value) -> Result<[u8; N], String> {
    approval_hex(value).map_err(|_| "wallet_escrow_mismatch".into())
}

fn escrow_rpc_quantity(value: &Value) -> Result<u64, String> {
    fee_quantity_u64(value).map_err(|_| "wallet_escrow_mismatch".into())
}

fn failure_receipt(record: &TransactionRecord, receipt: &Value) -> Result<FailedInclusion, String> {
    if receipt.is_null() { return Err("wallet_escrow_unavailable".into()); }
    let status = fee_quantity(&receipt["status"]).map_err(|_| "wallet_escrow_mismatch")?;
    if status != 0 { return Err("wallet_escrow_not_reverted".into()); }
    if escrow_rpc_hex::<32>(&receipt["transactionHash"])? != escrow_rpc_hex::<32>(&json!(record.transaction_hash))?
        || escrow_rpc_hex::<20>(&receipt["from"])? != escrow_rpc_hex::<20>(&json!(record.from))?
        || escrow_rpc_hex::<20>(&receipt["to"])? != escrow_rpc_hex::<20>(&json!(record.target))? { return Err("wallet_escrow_mismatch".into()); }
    let index = usize::try_from(escrow_rpc_quantity(&receipt["transactionIndex"])?).map_err(|_| "wallet_escrow_mismatch")?;
    if index >= MAX_BLOCK_TRANSACTIONS { return Err("wallet_escrow_mismatch".into()); }
    Ok(FailedInclusion { number: escrow_rpc_quantity(&receipt["blockNumber"])?, hash: escrow_rpc_hex(&receipt["blockHash"])?, index })
}

fn failure_header(block: &Value) -> Result<(u64, [u8; 32]), String> {
    Ok((escrow_rpc_quantity(&block["number"])?, escrow_rpc_hex(&block["hash"])?))
}

fn failure_block(record: &TransactionRecord, inclusion: &FailedInclusion, block: &Value) -> Result<(), String> {
    if failure_header(block)? != (inclusion.number, inclusion.hash) { return Err("wallet_escrow_mismatch".into()); }
    let hashes = block["transactions"].as_array().filter(|hashes| hashes.len() <= MAX_BLOCK_TRANSACTIONS).ok_or("wallet_escrow_mismatch")?;
    let mut seen = std::collections::HashSet::new();
    hashes.iter().try_for_each(|hash| if seen.insert(escrow_rpc_hex::<32>(hash)?) { Ok(()) } else { Err("wallet_escrow_mismatch".to_owned()) })?;
    if escrow_rpc_hex::<32>(hashes.get(inclusion.index).ok_or("wallet_escrow_mismatch")?)? != escrow_rpc_hex::<32>(&json!(record.transaction_hash))? { return Err("wallet_escrow_mismatch".into()); }
    Ok(())
}

async fn failure_proof_with<R, F>(record: &TransactionRecord, rpc: &mut R) -> Result<(), String>
where R: FnMut(&'static str, Value) -> F, F: std::future::Future<Output = Result<Value, String>> {
    let unavailable = |_| "wallet_escrow_unavailable".to_owned();
    if escrow_rpc_quantity(&rpc("eth_chainId", json!([])).await.map_err(unavailable)?)? != record.chain_id { return Err("wallet_escrow_mismatch".into()); }
    let transaction = rpc("eth_getTransactionByHash", json!([record.transaction_hash])).await.map_err(unavailable)?;
    let data = transaction["input"].as_str().and_then(|hex| hex.strip_prefix("0x"))
        .filter(|hex| hex.len() <= MAX_CALLDATA_BYTES * 2).and_then(hex_decode).ok_or("wallet_escrow_mismatch")?;
    if escrow_rpc_hex::<32>(&transaction["hash"])? != escrow_rpc_hex::<32>(&json!(record.transaction_hash))?
        || escrow_rpc_hex::<20>(&transaction["from"])? != escrow_rpc_hex::<20>(&json!(record.from))?
        || escrow_rpc_hex::<20>(&transaction["to"])? != escrow_rpc_hex::<20>(&json!(record.target))?
        || escrow_rpc_quantity(&transaction["value"])? != 0 || escrow_rpc_quantity(&transaction["nonce"])? != record.nonce
        || hex_encode(&keccak256(&data)) != record.calldata_hash
        || escrow_data(&record.phase, 0, &data)? != record.escrow_split { return Err("wallet_escrow_mismatch".into()); }
    let receipt = rpc("eth_getTransactionReceipt", json!([record.transaction_hash])).await.map_err(unavailable)?;
    let inclusion = failure_receipt(record, &receipt)?;
    let number = format!("0x{:x}", inclusion.number);
    let block = rpc("eth_getBlockByNumber", json!([number, false])).await.map_err(unavailable)?;
    failure_block(record, &inclusion, &block)?;
    let finalized = failure_header(&rpc("eth_getBlockByNumber", json!(["finalized", false])).await.map_err(unavailable)?)?;
    if finalized.0 < inclusion.number { return Err("wallet_escrow_unavailable".into()); }
    if finalized.0 == inclusion.number && finalized.1 != inclusion.hash { return Err("wallet_escrow_mismatch".into()); }
    let canonical = failure_header(&rpc("eth_getBlockByNumber", json!([format!("0x{:x}", finalized.0), false])).await.map_err(unavailable)?)?;
    if canonical != finalized { return Err("wallet_escrow_mismatch".into()); }
    let again = rpc("eth_getTransactionReceipt", json!([record.transaction_hash])).await.map_err(unavailable)?;
    if failure_receipt(record, &again)? != inclusion { return Err("wallet_escrow_mismatch".into()); }
    let block = rpc("eth_getBlockByNumber", json!([number, false])).await.map_err(unavailable)?;
    failure_block(record, &inclusion, &block)?;
    let head = failure_header(&rpc("eth_getBlockByNumber", json!(["finalized", false])).await.map_err(unavailable)?)?;
    if head.0 < finalized.0 || head.0 == finalized.0 && head.1 != finalized.1 || head.0 == inclusion.number && head.1 != inclusion.hash { return Err("wallet_escrow_mismatch".into()); }
    let canonical = failure_header(&rpc("eth_getBlockByNumber", json!([format!("0x{:x}", head.0), false])).await.map_err(unavailable)?)?;
    if canonical != head || escrow_rpc_quantity(&rpc("eth_chainId", json!([])).await.map_err(unavailable)?)? != record.chain_id { return Err("wallet_escrow_mismatch".into()); }
    Ok(())
}

async fn check_escrow_failure_with<R, RF, Q, QF, W, P>(index: &mut TransactionIndex, scope: &str, order_id: &str, phase: &str, owner: &str, read: R, mut rpc: Q, current_wallet: W, persist: P) -> Result<Value, String>
where R: FnOnce() -> RF, RF: std::future::Future<Output = Result<Value, String>>, Q: FnMut(&'static str, Value) -> QF, QF: std::future::Future<Output = Result<Value, String>>, W: FnOnce() -> Result<String, String>, P: FnOnce(&TransactionIndex) -> Result<(), String> {
    recovery_context(scope, order_id, phase)?; escrow_phase(phase)?; validate_transactions(index)?;
    let position = index.records.iter().position(|record| record.scope == scope && record.from == owner && record.order_id == order_id && record.phase == phase).ok_or("wallet_escrow_invalid")?;
    if index.records[position].resolved && !index.records[position].reverted { return Err("wallet_escrow_mismatch".into()); }
    let detail = read().await.map_err(|_| "wallet_escrow_unavailable")?;
    match escrow_confirmation(&index.records[position], &detail) {
        Err(error) if error == "wallet_escrow_not_confirmed" => (),
        _ => return Err("wallet_escrow_mismatch".into()),
    }
    failure_proof_with(&index.records[position], &mut rpc).await?;
    if current_wallet().map_err(|_| "wallet_escrow_unavailable")? != owner { return Err("wallet_escrow_mismatch".into()); }
    let old = (index.records[position].resolved, index.records[position].reverted);
    index.records[position].resolved = true; index.records[position].reverted = true;
    if persist(index).is_err() { index.records[position].resolved = old.0; index.records[position].reverted = old.1; return Err("wallet_escrow_unavailable".into()); }
    Ok(json!({ "orderId": order_id, "phase": phase, "transactionHash": index.records[position].transaction_hash, "status": "reverted" }))
}

pub async fn check_escrow_failure<R, F>(scope: &str, order_id: &str, phase: &str, read: R) -> Result<Value, String>
where R: FnOnce() -> F, F: std::future::Future<Output = Result<Value, String>> {
    recovery_context(scope, order_id, phase)?; escrow_phase(phase)?;
    let (_guard, store) = transaction_store(false)?;
    let mut index = load_transactions(&store)?;
    let key = load_key().map_err(|_| "wallet_escrow_unavailable")?.ok_or("wallet_escrow_unavailable")?;
    let owner = address_of(&key);
    let record = index.records.iter().find(|record| record.scope == scope && record.from == owner && record.order_id == order_id && record.phase == phase).ok_or("wallet_escrow_invalid")?;
    let endpoint = chain_rpc(record.chain_id).map_err(|_| "wallet_escrow_unavailable")?;
    check_escrow_failure_with(&mut index, scope, order_id, phase, &owner, read, |method, params| rpc_call_at(&endpoint, method, params),
        || load_key().map_err(|_| "wallet_escrow_unavailable".to_owned())?.map(|key| address_of(&key)).ok_or_else(|| "wallet_escrow_unavailable".into()),
        |index| save_transactions(&store, index)).await
}

pub fn escrow_history(scope: &str, order_id: &str) -> Result<Value, String> {
    recovery_context(scope, order_id, "approval")?;
    let (_guard, store) = transaction_store(false)?;
    let index = load_transactions(&store)?;
    let key = load_key().map_err(|_| "wallet_escrow_unavailable")?.ok_or("wallet_escrow_unavailable")?;
    escrow_history_value(&index, scope, order_id, &address_of(&key))
}

fn escrow_history_value(index: &TransactionIndex, scope: &str, order_id: &str, owner: &str) -> Result<Value, String> {
    recovery_context(scope, order_id, "approval")?; validate_transactions(index)?;
    let operations = index.records.iter().filter(|record| record.scope == scope && record.from == owner && record.order_id == order_id && record.resolved && record.reverted)
        .map(escrow_operation_value).collect::<Result<Vec<Value>, String>>()?;
    Ok(json!({ "orderId": order_id, "verifiedReverted": operations }))
}

fn refund_pending_value(index: &TransactionIndex, scope: &str, order_id: &str, owner: &str) -> Result<Value,String> {
    recovery_context(scope,order_id,"payment")?; validate_transactions(index)?;
    let operations=index.records.iter().filter(|record|record.scope==scope && record.from==owner && record.order_id==order_id && !record.resolved && record.phase.starts_with("refund:"))
        .map(|record|Ok(json!({"phase":record.phase,"quoteId":refund_quote_id(&record.phase)?,"chainId":record.chain_id,"transactionHash":record.transaction_hash}))).collect::<Result<Vec<Value>,String>>()?;
    Ok(json!({"orderId":order_id,"operations":operations}))
}

fn refund_open(scope: &str, order_id: &str, create_key: bool) -> Result<Value,String> {
    recovery_context(scope,order_id,"payment")?;
    let (_guard,store)=transaction_store(create_key)?; let index=load_transactions(&store)?;
    let key=load_key().map_err(|_|"wallet_refund_unavailable")?.ok_or("wallet_refund_unavailable")?; let owner=address_of(&key);
    if create_key && index.records.iter().any(|record|record.scope==scope && record.from==owner && record.order_id==order_id && !record.resolved && record.phase.starts_with("escrow:")) {return Err("wallet_recovery_pending".into());}
    refund_pending_value(&index,scope,order_id,&owner)
}

pub fn refund_begin(scope: &str, order_id: &str) -> Result<Value,String> {refund_open(scope,order_id,true)}
pub fn refund_pending(scope: &str, order_id: &str) -> Result<Value,String> {refund_open(scope,order_id,false)}

fn refund_id(value: &Value) -> Result<&str,String> {
    value.as_str().filter(|id|!id.is_empty() && id.len()<=200 && id.bytes().all(|byte|byte.is_ascii_alphanumeric() || matches!(byte,b'_'|b'-'))).ok_or_else(||"wallet_refund_mismatch".into())
}

fn refund_confirmation(record: &TransactionRecord, detail: &Value) -> Result<(),String> {
    refund_quote_id(&record.phase)?;
    let order=&detail["order"];
    if order["id"].as_str()!=Some(record.order_id.as_str()) || order["chainId"].as_u64()!=Some(record.chain_id)
        || detail.get("physicalEscrow")!=Some(&Value::Null)
        || escrow_rpc_hex::<20>(&order["payoutWallet"]).map_err(|_|"wallet_refund_mismatch")? != escrow_rpc_hex::<20>(&json!(record.from)).map_err(|_|"wallet_refund_mismatch")? {return Err("wallet_refund_mismatch".into());}
    let buyer=escrow_rpc_hex::<20>(&order["buyerWallet"]).map_err(|_|"wallet_refund_mismatch")?;
    let target=escrow_rpc_hex::<20>(&json!(record.target)).map_err(|_|"wallet_refund_mismatch")?;
    let value=fee_quantity(&json!(record.value_hex)).map_err(|_|"wallet_refund_mismatch")?;
    match order["assetKind"].as_str() {
        Some("native") if value>0 && target==buyer && record.calldata_hash==hex_encode(&keccak256(&[]))=>(),
        Some("erc20") if value==0 && target==escrow_rpc_hex::<20>(&order["tokenContract"]).map_err(|_|"wallet_refund_mismatch")? && record.calldata_hash!=hex_encode(&keccak256(&[]))=>(),
        _=>return Err("wallet_refund_mismatch".into()),
    }
    let refunds=detail["refunds"].as_array().filter(|rows|rows.len()<=100).ok_or("wallet_refund_mismatch")?;
    let attempts=detail["refundAttempts"].as_array().filter(|rows|rows.len()<=100).ok_or("wallet_refund_mismatch")?;
    let hash=escrow_rpc_hex::<32>(&json!(record.transaction_hash)).map_err(|_|"wallet_refund_mismatch")?;
    let mut ids=std::collections::HashSet::new();let mut hashes=std::collections::HashSet::new();let mut matched=None;
    for row in refunds {
        let id=refund_id(&row["id"])?; let row_hash=escrow_rpc_hex::<32>(&row["sellerRefundTransactionHash"]).map_err(|_|"wallet_refund_mismatch")?;
        let amount=row["amountAtomic"].as_str().and_then(|amount|escrow_split_amount(amount).ok()).filter(|amount|*amount>0).ok_or("wallet_refund_mismatch")?;
        let status=row["status"].as_str().filter(|status|matches!(*status,"submitted"|"confirmed"|"rejected")).ok_or("wallet_refund_mismatch")?;
        if !ids.insert(id) || !hashes.insert(row_hash) {return Err("wallet_refund_mismatch".into());}
        if row_hash==hash { if value>amount{return Err("wallet_refund_mismatch".into());} matched=Some((id,status)); }
    }
    let matched_id=matched.map(|entry|entry.0);
    let mut hashes=std::collections::HashSet::new();let mut confirmed=None;
    for row in attempts {
        let id=refund_id(&row["refundId"])?;
        let row_hash=escrow_rpc_hex::<32>(&row["transactionHash"]).map_err(|_|"wallet_refund_mismatch")?;
        let role=row["role"].as_str().filter(|role|matches!(*role,"seller"|"hub_fee")).ok_or("wallet_refund_mismatch")?;
        let state=row["status"].as_str().filter(|status|matches!(*status,"submitted"|"confirmed"|"rejected")).ok_or("wallet_refund_mismatch")?;
        if !ids.contains(id) || !hashes.insert(row_hash) {return Err("wallet_refund_mismatch".into());}
        if row_hash==hash {if Some(id)!=matched_id || role!="seller" {return Err("wallet_refund_mismatch".into());}confirmed=Some(state);}
    }
    let (_,status)=matched.ok_or("wallet_refund_not_confirmed")?;
    if status=="rejected" || confirmed!=Some("confirmed") {return Err("wallet_refund_not_confirmed".into());}
    // ERC20 recipient/amount were checked before signing. Commerce confirms the
    // saved exact hash; its detail does not expose the seller amount to rebuild it.
    Ok(())
}

async fn finish_refund_with<R,F,W,P>(index: &mut TransactionIndex, scope: &str, order_id: &str, phase: &str, owner: &str, read:R, current_wallet:W, persist:P)->Result<Value,String>
where R:FnOnce()->F,F:std::future::Future<Output=Result<Value,String>>,W:FnOnce()->Result<String,String>,P:FnOnce(&TransactionIndex)->Result<(),String>{
    recovery_context(scope,order_id,phase)?;refund_quote_id(phase)?;validate_transactions(index)?;
    let position=index.records.iter().position(|record|record.scope==scope && record.from==owner && record.order_id==order_id && record.phase==phase).ok_or("wallet_refund_invalid")?;
    let detail=read().await.map_err(|_|"wallet_refund_unavailable")?;let proof=refund_confirmation(&index.records[position],&detail);
    if current_wallet().map_err(|_|"wallet_refund_unavailable")?!=owner {return Err("wallet_refund_mismatch".into());}proof?;
    let old=index.records[position].resolved;index.records[position].resolved=true;
    if persist(index).is_err(){index.records[position].resolved=old;return Err("wallet_refund_unavailable".into());}
    Ok(json!({"orderId":order_id,"phase":phase,"transactionHash":index.records[position].transaction_hash,"resolved":true,"sellerTransferConfirmed":true}))
}

pub async fn finish_refund<R,F>(scope: &str, order_id: &str, phase: &str, read:R)->Result<Value,String>
where R:FnOnce()->F,F:std::future::Future<Output=Result<Value,String>>{
    recovery_context(scope,order_id,phase)?;refund_quote_id(phase)?;
    let (_guard,store)=transaction_store(false)?;let mut index=load_transactions(&store)?;
    let key=load_key().map_err(|_|"wallet_refund_unavailable")?.ok_or("wallet_refund_unavailable")?;
    finish_refund_with(&mut index,scope,order_id,phase,&address_of(&key),read,||load_key().map_err(|_|"wallet_refund_unavailable".to_owned())?.map(|key|address_of(&key)).ok_or_else(||"wallet_refund_unavailable".into()),|index|save_transactions(&store,index)).await
}

struct ApprovalInput {
    token: [u8; 20],
    spender: [u8; 20],
    amount: [u8; 32],
    data: Vec<u8>,
}

fn approval_hex<const N: usize>(value: &Value) -> Result<[u8; N], String> {
    value.as_str().and_then(|text| text.strip_prefix("0x"))
        .filter(|hex| hex.len() == N * 2).and_then(hex_decode_fixed::<N>).ok_or_else(|| "wallet_approval_invalid".into())
}

fn approval_input(chain_id: u64, token: &str, spender: &str, amount: &str, data: &str) -> Result<ApprovalInput, String> {
    let (token, value, data) = validate_transaction(chain_id, token, "0x0", data)?;
    let spender = approval_hex::<20>(&json!(spender))?;
    let amount = amount.parse::<u128>().ok().filter(|value| *value > 0 && value.to_string() == amount).ok_or("wallet_approval_invalid")?;
    let mut word = [0; 32];
    word[16..].copy_from_slice(&amount.to_be_bytes());
    let expected = [vec![0x09, 0x5e, 0xa7, 0xb3], vec![0; 12], spender.to_vec(), word.to_vec()].concat();
    if value != 0 || data != expected { return Err("wallet_approval_invalid".into()); }
    Ok(ApprovalInput { token, spender, amount: word, data })
}

fn approval_receipt(receipt: &Value, record: &TransactionRecord, input: &ApprovalInput) -> Result<(u64, [u8; 32], u128), String> {
    let hash = approval_hex::<32>(&receipt["transactionHash"])?;
    let from = approval_hex::<20>(&receipt["from"])?;
    let to = approval_hex::<20>(&receipt["to"])?;
    let block_hash = approval_hex::<32>(&receipt["blockHash"])?;
    let block = fee_quantity_u64(&receipt["blockNumber"]).map_err(|_| "wallet_approval_invalid")?;
    let status = fee_quantity(&receipt["status"]).map_err(|_| "wallet_approval_invalid")?;
    if hash != approval_hex::<32>(&json!(record.transaction_hash))? || from != approval_hex::<20>(&json!(record.from))?
        || to != input.token || status > 1 { return Err("wallet_approval_mismatch".into()); }
    Ok((block, block_hash, status))
}

async fn approval_proof_with<R, F>(record: &TransactionRecord, input: &ApprovalInput, rpc: &mut R) -> Result<&'static str, String>
where R: FnMut(&'static str, Value) -> F, F: std::future::Future<Output = Result<Value, String>> {
    let unavailable = |_| "wallet_approval_unavailable".to_owned();
    let chain = fee_quantity_u64(&rpc("eth_chainId", json!([])).await.map_err(unavailable)?).map_err(|_| "wallet_approval_invalid")?;
    if chain != record.chain_id { return Err("wallet_approval_mismatch".into()); }
    let transaction = rpc("eth_getTransactionByHash", json!([record.transaction_hash])).await.map_err(unavailable)?;
    let data = transaction["input"].as_str().and_then(|hex| hex.strip_prefix("0x"))
        .filter(|hex| hex.len() == input.data.len() * 2).and_then(hex_decode).ok_or("wallet_approval_invalid")?;
    if approval_hex::<32>(&transaction["hash"])? != approval_hex::<32>(&json!(record.transaction_hash))?
        || approval_hex::<20>(&transaction["from"])? != approval_hex::<20>(&json!(record.from))?
        || approval_hex::<20>(&transaction["to"])? != input.token
        || fee_quantity(&transaction["value"]).map_err(|_| "wallet_approval_invalid")? != 0
        || fee_quantity_u64(&transaction["nonce"]).map_err(|_| "wallet_approval_invalid")? != record.nonce
        || data != input.data { return Err("wallet_approval_mismatch".into()); }
    let receipt = rpc("eth_getTransactionReceipt", json!([record.transaction_hash])).await.map_err(unavailable)?;
    if receipt.is_null() { return Ok("pending"); }
    let included = approval_receipt(&receipt, record, input)?;
    if included.2 == 0 { return Ok("failed"); }
    let block = rpc("eth_getBlockByNumber", json!([format!("0x{:x}", included.0), false])).await.map_err(unavailable)?;
    if approval_hex::<32>(&block["hash"])? != included.1
        || fee_quantity_u64(&block["number"]).map_err(|_| "wallet_approval_invalid")? != included.0 { return Err("wallet_approval_mismatch".into()); }
    let owner = approval_hex::<20>(&json!(record.from))?;
    let call_data = hex_encode(&[vec![0xdd, 0x62, 0xed, 0x3e], vec![0; 12], owner.to_vec(), vec![0; 12], input.spender.to_vec()].concat());
    let allowance = approval_hex::<32>(&rpc("eth_call", json!([{"to": hex_encode(&input.token), "data": call_data}, "latest"])).await.map_err(unavailable)?)?;
    let again = rpc("eth_getTransactionReceipt", json!([record.transaction_hash])).await.map_err(unavailable)?;
    if approval_receipt(&again, record, input)? != included { return Err("wallet_approval_mismatch".into()); }
    Ok(if allowance >= input.amount { "ready" } else { "insufficient" })
}

async fn check_approval_with<R, F, W>(index: &TransactionIndex, scope: &str, order_id: &str, chain_id: u64, token: &str, spender: &str, amount: &str, data: &str, owner: &str, mut rpc: R, current_wallet: W) -> Result<Value, String>
where R: FnMut(&'static str, Value) -> F, F: std::future::Future<Output = Result<Value, String>>, W: FnOnce() -> Result<String, String> {
    recovery_context(scope, order_id, "approval")?;
    let input = approval_input(chain_id, token, spender, amount, data)?;
    validate_transactions(index)?;
    if index.records.iter().any(|record| record.scope == scope && record.from == owner && record.order_id == order_id && record.phase == "payment") { return Err("wallet_approval_payment_pending".into()); }
    let record = index.records.iter().find(|record| record.scope == scope && record.from == owner && record.order_id == order_id && record.phase == "approval");
    let status = if let Some(record) = record {
        if record.chain_id != chain_id || approval_hex::<20>(&json!(record.target))? != input.token
            || fee_quantity(&json!(record.value_hex)).map_err(|_| "wallet_approval_invalid")? != 0
            || record.calldata_hash != hex_encode(&keccak256(&input.data)) { return Err("wallet_approval_mismatch".into()); }
        approval_proof_with(record, &input, &mut rpc).await?
    } else { "missing" };
    if current_wallet().map_err(|_| "wallet_approval_unavailable")? != owner { return Err("wallet_approval_mismatch".into()); }
    Ok(json!({ "orderId": order_id, "chainId": chain_id, "approvalHash": record.map(|record| &record.transaction_hash), "status": status }))
}

pub async fn check_approval(scope: &str, order_id: &str, chain_id: u64, token_contract: &str, spender: &str, amount_atomic: &str, approval_data: &str) -> Result<Value, String> {
    recovery_context(scope, order_id, "approval")?;
    approval_input(chain_id, token_contract, spender, amount_atomic, approval_data)?;
    let (_guard, store) = transaction_store(false)?;
    let index = load_transactions(&store)?;
    let key = load_key().map_err(|_| "wallet_approval_unavailable")?.ok_or("wallet_approval_unavailable")?;
    let owner = address_of(&key);
    let endpoint = chain_rpc(chain_id).map_err(|_| "wallet_approval_unavailable")?;
    check_approval_with(&index, scope, order_id, chain_id, token_contract, spender, amount_atomic, approval_data, &owner,
        |method, params| rpc_call_at(&endpoint, method, params),
        || load_key().map_err(|_| "wallet_approval_unavailable".to_owned())?.map(|key| address_of(&key)).ok_or_else(|| "wallet_approval_unavailable".into())).await
}

/// ウォレット面の状態表示用。
pub fn status() -> Result<Value, String> {
    Ok(status_value(&wallet_address()?, settings()))
}

/// 選べるネットワーク。テスト網は開発者設定がオンのときだけ並ぶ。
fn selectable_chains(settings: WalletSettings) -> impl Iterator<Item = &'static ChainInfo> {
    CHAINS.iter().filter(move |chain| chain.mainnet || settings.developer)
}

fn status_value(address: &str, settings: WalletSettings) -> Value {
    let selected = chain_info(settings.chain_id).unwrap_or(&CHAINS[0]);
    json!({
        "address": address,
        "chainId": selected.id,
        "chainName": selected.name,
        "symbol": selected.symbol,
        "mainnet": selected.mainnet,
        "developer": settings.developer,
        "chains": selectable_chains(settings)
            .map(|chain| json!({"chainId": chain.id, "name": chain.name, "symbol": chain.symbol, "mainnet": chain.mainnet}))
            .collect::<Vec<_>>(),
        "tokens": KNOWN_TOKENS.iter().filter(|token| token.chain_id == selected.id)
            .map(|token| json!({"symbol": token.symbol, "address": token.address, "decimals": token.decimals}))
            .collect::<Vec<_>>(),
    })
}

/// ネットワークの切り替え。窓からの明示操作だけが呼ぶ。許可リスト外、
/// および開発者設定の無いテスト網は拒否する。
pub fn select_chain(chain_id: u64) -> Result<Value, String> {
    let next = update_settings(|current| current.select(chain_id))?;
    Ok(json!({"chainId": next.chain_id, "developer": next.developer}))
}

/// 開発者設定がオンか（ソラナ・ビットコインの試験網を選べるか）。
pub fn developer_enabled() -> bool { settings().developer }

/// 開発者設定（テスト網を選べるようにする）。切るとテスト網の選択は既定へ戻る。
pub fn set_developer(enabled: bool) -> Result<Value, String> {
    let next = update_settings(|current| Ok(current.with_developer(enabled)))?;
    Ok(json!({"chainId": next.chain_id, "developer": next.developer}))
}

/// 選択中チェーンのネイティブ残高（wei、10進文字列）と、そのチェーンID。
/// 窓は返ったチェーンIDが表示中のものと同じときだけ表示する。
/// RPCが落ちているときは呼び出し側で「取得できません」表示にする。
pub async fn native_balance_wei() -> Result<(u64, String), String> {
    let chain = current_chain();
    let address = wallet_address()?;
    let value = read_rpc(chain, "eth_getBalance", json!([address, "latest"])).await?;
    Ok((chain, quantity_decimal(&value)?))
}

fn quantity_decimal(value: &Value) -> Result<String, String> {
    let hex = value.as_str().ok_or_else(|| "rpc_bad_response".to_owned())?;
    fee_quantity(&json!(hex)).map(|wei| wei.to_string()).map_err(|_| "rpc_bad_response".to_owned())
}

/// ERC-20 balanceOf(address) の呼び出しデータ。
fn balance_of_data(address: &str) -> Result<String, String> {
    let bytes = address.strip_prefix("0x").filter(|body| body.len() == 40)
        .and_then(hex_decode_fixed::<20>).ok_or("wallet_params_invalid")?;
    Ok(format!("0x70a08231{}{}", "0".repeat(24), &hex_encode(&bytes)[2..]))
}

/// eth_call が返す32バイトの数量を10進文字列にする。幅が違えば失敗。
fn token_amount(value: &Value) -> Result<String, String> {
    let word = value.as_str().and_then(hex_decode_fixed::<32>).ok_or("rpc_bad_response")?;
    let (high, low) = word.split_at(16);
    if high.iter().any(|byte| *byte != 0) { return Err("rpc_bad_response".into()); }
    Ok(u128::from_be_bytes(low.try_into().expect("16 bytes")).to_string())
}

/// 選択中チェーンの既知トークン残高（読み取りのみ）。トークンごとに失敗しうるので、
/// 取れなかったものは balanceRaw を null にして残す。
pub async fn token_balances() -> Result<Value, String> {
    let chain = current_chain();
    let address = wallet_address()?;
    let data = balance_of_data(&address)?;
    let mut rows = Vec::new();
    for token in KNOWN_TOKENS.iter().filter(|token| token.chain_id == chain) {
        let call = json!([{ "to": token.address, "data": data }, "latest"]);
        let raw = read_rpc(chain, "eth_call", call).await.and_then(|value| token_amount(&value)).ok();
        rows.push(json!({"symbol": token.symbol, "address": token.address, "decimals": token.decimals, "balanceRaw": raw}));
    }
    Ok(json!({"chainId": chain, "tokens": rows}))
}

// ----------------------------------------------------- 全ネットワークの残高（読み取りのみ）

/// 同時に読むチェーン数。公開RPCへ一度に押し寄せない。
const PORTFOLIO_CONCURRENCY: usize = 4;
/// 1チェーンあたりの上限。超えたチェーンだけがエラー行になる。
const PORTFOLIO_CHAIN_TIMEOUT: Duration = Duration::from_secs(25);
/// 同じアドレス・チェーンの読み取り結果を使い回す時間。メモリ内だけ。
const PORTFOLIO_CACHE_TTL: Duration = Duration::from_secs(30);
const PORTFOLIO_MAX_CHAINS: usize = 32;

#[derive(Default)]
struct PortfolioCache(std::collections::HashMap<(String, u64), (Instant, Value)>);

impl PortfolioCache {
    fn get(&mut self, address: &str, chain_id: u64, now: Instant) -> Option<Value> {
        self.0.retain(|_, (at, _)| now.saturating_duration_since(*at) < PORTFOLIO_CACHE_TTL);
        self.0.get(&(address.to_ascii_lowercase(), chain_id)).map(|(_, value)| value.clone())
    }
    fn put(&mut self, address: &str, chain_id: u64, now: Instant, value: Value) {
        self.0.insert((address.to_ascii_lowercase(), chain_id), (now, value));
    }
}

static PORTFOLIO_CACHE: Mutex<Option<PortfolioCache>> = Mutex::new(None);

fn portfolio_head(chain: &ChainInfo) -> serde_json::Map<String, Value> {
    let mut entry = serde_json::Map::new();
    entry.insert("chainId".into(), json!(chain.id));
    entry.insert("chainName".into(), json!(chain.name));
    entry.insert("symbol".into(), json!(chain.symbol));
    entry.insert("mainnet".into(), json!(chain.mainnet));
    entry
}

fn portfolio_token_rows(chain_id: u64, mut read: impl FnMut(&KnownToken) -> Result<String, String>) -> Vec<Value> {
    KNOWN_TOKENS.iter().filter(|token| token.chain_id == chain_id).map(|token| {
        let mut row = json!({"symbol": token.symbol, "address": token.address, "decimals": token.decimals});
        match read(token) {
            Ok(raw) => row["balanceRaw"] = json!(raw),
            Err(error) => row["error"] = json!(error),
        }
        row
    }).collect()
}

/// 1チェーン分の読み取り。ネイティブが読めなければトークンは読まずにエラー行にする（RPCが落ちている）。
async fn read_portfolio_chain<R, F>(chain: &'static ChainInfo, address: &str, data: &str, read: &R) -> Value
where R: Fn(u64, &'static str, Value) -> F, F: std::future::Future<Output = Result<Value, String>> {
    let mut entry = portfolio_head(chain);
    match read(chain.id, "eth_getBalance", json!([address, "latest"])).await.and_then(|value| quantity_decimal(&value)) {
        Err(error) => {
            entry.insert("native".into(), json!({"error": error}));
            entry.insert("tokens".into(), json!(portfolio_token_rows(chain.id, |_| Err(error.clone()))));
        }
        Ok(wei) => {
            entry.insert("native".into(), json!({"balanceWei": wei}));
            let mut raws = Vec::new();
            for token in KNOWN_TOKENS.iter().filter(|token| token.chain_id == chain.id) {
                let call = json!([{ "to": token.address, "data": data }, "latest"]);
                raws.push(read(chain.id, "eth_call", call).await.and_then(|value| token_amount(&value)));
            }
            let mut raws = raws.into_iter();
            entry.insert("tokens".into(), json!(portfolio_token_rows(chain.id, |_| raws.next().unwrap_or_else(|| Err("rpc_bad_response".into())))));
        }
    }
    Value::Object(entry)
}

fn portfolio_complete(entry: &Value) -> bool {
    entry["native"].get("error").is_none() && entry["tokens"].as_array().is_some_and(|rows| rows.iter().all(|row| row.get("error").is_none()))
}

async fn portfolio_one<R, F>(chain: &'static ChainInfo, address: &str, data: &str, cache: &Mutex<Option<PortfolioCache>>, timeout: Duration, read: &R) -> Value
where R: Fn(u64, &'static str, Value) -> F, F: std::future::Future<Output = Result<Value, String>> {
    let hit = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_or_insert_with(PortfolioCache::default).get(address, chain.id, Instant::now());
    if let Some(hit) = hit { return hit; }
    let entry = match tokio::time::timeout(timeout, read_portfolio_chain(chain, address, data, read)).await {
        Ok(entry) => entry,
        Err(_) => {
            let mut entry = portfolio_head(chain);
            entry.insert("native".into(), json!({"error": "rpc_timeout"}));
            entry.insert("tokens".into(), json!(portfolio_token_rows(chain.id, |_| Err("rpc_timeout".into()))));
            Value::Object(entry)
        }
    };
    if portfolio_complete(&entry) {
        cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_or_insert_with(PortfolioCache::default).put(address, chain.id, Instant::now(), entry.clone());
    }
    entry
}

/// 残高の一覧。チェーンごとに独立して失敗でき、順序は渡されたチェーンの並びのまま。
/// 同時に読むのは PORTFOLIO_CONCURRENCY チェーンずつ。完全に読めたチェーンだけを30秒キャッシュする（エラー行は次の呼び出しで読み直す）。
async fn portfolio_with<R, F>(address: &str, chains: Vec<&'static ChainInfo>, cache: &Mutex<Option<PortfolioCache>>, timeout: Duration, read: R) -> Result<Value, String>
where R: Fn(u64, &'static str, Value) -> F, F: std::future::Future<Output = Result<Value, String>> {
    let data = balance_of_data(address)?;
    let mut entries = Vec::with_capacity(chains.len());
    for group in chains.chunks(PORTFOLIO_CONCURRENCY) {
        let mut pending = Vec::with_capacity(group.len());
        for chain in group { pending.push(portfolio_one(chain, address, &data, cache, timeout, &read)); }
        entries.extend(futures_util::future::join_all(pending).await);
    }
    Ok(json!({"chains": entries}))
}

/// 許可リストの全ネットワーク（テスト網は開発者設定がオンのときだけ）のネイティブ残高と既知トークン残高。
/// 読み取りのみで、選択中のチェーンは変えない。`chain_ids` を渡すと、そのうち選べるものだけを読み直す。
/// 読み取りは read_rpc を通る（chainId一致・予備RPC・429の休止・匿名モードのTor）。
pub async fn portfolio(chain_ids: Option<Vec<u64>>) -> Result<Value, String> {
    if chain_ids.as_ref().is_some_and(|ids| ids.len() > PORTFOLIO_MAX_CHAINS) { return Err("wallet_params_invalid".into()); }
    let address = wallet_address()?;
    let chains: Vec<&'static ChainInfo> = selectable_chains(settings())
        .filter(|chain| chain_ids.as_ref().map_or(true, |ids| ids.contains(&chain.id))).collect();
    portfolio_with(&address, chains, &PORTFOLIO_CACHE, PORTFOLIO_CHAIN_TIMEOUT, |chain_id, method, params| async move { read_rpc(chain_id, method, params).await }).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn chain_table_ids_are_unique_and_rpcs_are_https() {
        let mut seen = std::collections::HashSet::new();
        for chain in super::CHAINS {
            assert!(seen.insert(chain.id), "duplicate chain id {}", chain.id);
            for url in std::iter::once(chain.rpc).chain(chain.fallback_rpc) {
                assert!(url.starts_with("https://"), "{} {url}", chain.id);
            }
            if let Some(fallback) = chain.fallback_rpc { assert_ne!(fallback, chain.rpc, "{}", chain.id); }
        }
    }

    #[test]
    fn realdex_swap_chains_are_mainnets_with_two_rpcs_and_in_the_execution_list() {
        // Copy of V2_EXECUTION_CHAIN_IDS in apps/hub/lib/realdex/v2-route.ts (2026-12-03). Update both together.
        const V2_EXECUTION_CHAIN_IDS: &[u64] = &[84532, 8453, 42161, 1, 137, 56, 43114, 10, 130, 480, 42220, 7777777, 324, 143, 59144, 57073, 100, 999];
        for id in [130u64, 480, 42_220, 7_777_777, 143, 59_144, 57_073, 100, 999] {
            let chain = super::chain_info(id).unwrap_or_else(|| panic!("missing chain {id}"));
            assert!(chain.mainnet, "{id}");
            assert!(chain.fallback_rpc.is_some(), "{id} needs a second RPC");
            assert!(V2_EXECUTION_CHAIN_IDS.contains(&id), "{id} is not a RealDEX execution chain");
        }
    }

    #[test]
    fn major_evm_chains_are_mainnets_with_their_native_symbol() {
        // 2本のRPCを実測で確かめたもの。Blast だけは1本（理由は表の注）。
        for (id, symbol, two_rpcs) in [(56u64, "BNB", true), (146, "S", true), (5_000, "MNT", true), (534_352, "ETH", true), (80_094, "BERA", true), (1_329, "SEI", true), (999, "HYPE", true)] {
            let chain = super::chain_info(id).unwrap_or_else(|| panic!("missing chain {id}"));
            assert!(chain.mainnet && chain.symbol == symbol, "{id}");
            assert_eq!(chain.fallback_rpc.is_some(), two_rpcs, "{id}");
        }
    }

    #[test]
    fn market_payment_title_names_the_paid_asset_only() {
        for (paid, others) in [("USDC", ["JPYC", "EURC"]), ("JPYC", ["USDC", "EURC"]), ("EURC", ["USDC", "JPYC"])] {
            let title = super::market_payment_title(paid, "AVAX");
            assert!(title.starts_with(paid), "{title}");
            for other in others { assert!(!title.contains(other), "{title}"); }
        }
    }

    use super::*;

    fn test_key() -> SigningKey {
        let mut secret = [0u8; 32];
        secret[31] = 1;
        SigningKey::from_slice(&secret).unwrap()
    }

    #[test]
    fn default_rpc_endpoints_are_not_retired_hosts() {
        // 既定チェーンのRPCが廃止ホストだと、残高も送金も常に失敗する。
        assert_eq!(WalletSettings::DEFAULT.chain_id, DEFAULT_CHAIN);
        for chain in CHAINS {
            for rpc in std::iter::once(chain.rpc).chain(chain.fallback_rpc) {
                assert!(rpc.starts_with("https://"), "{}", chain.id);
                assert!(!rpc.contains("rpc-amoy.polygon.technology"), "{}: retired RPC host", chain.id);
            }
        }
        assert_eq!(chain_rpc(80_002).unwrap_or_default().contains("publicnode.com") || std::env::var("HUB_WALLET_RPC_80002").is_ok(), true);
    }

    #[test]
    fn address_derivation_matches_known_vector() {
        assert_eq!(
            address_of(&test_key()),
            "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf"
        );
    }

    #[test]
    fn signature_recovers_to_signer() {
        // keyring ではなく固定鍵で検証（sign_digest のみ）
        let digest = keccak256(b"hello");
        let signature = sign_digest(&test_key(), &digest);
        let raw = hex_decode(&signature).unwrap();
        assert_eq!(raw.len(), 65);
        let sig = k256::ecdsa::Signature::from_slice(&raw[..64]).unwrap();
        let recovery = k256::ecdsa::RecoveryId::from_byte(raw[64] - 27).unwrap();
        let recovered = k256::ecdsa::VerifyingKey::recover_from_prehash(&digest, &sig, recovery)
            .unwrap();
        assert_eq!(
            format!("0x{}", &hex_encode(&keccak256(&recovered.to_encoded_point(false).as_bytes()[1..])[12..])[2..]),
            address_of(&test_key())
        );
    }

    #[test]
    fn eip712_domain_and_struct_hash_known_vector() {
        // "JKamma Hub Wallet Link" ドメイン + ProfileWalletLink の固定値で
        // viem の hashTypedData と照合したい既知ベクトル。
        let typed = json!({
            "domain": {
                "name": "JKamma Hub Wallet Link",
                "version": "1",
                "chainId": 80002,
                "verifyingContract": "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf"
            },
            "primaryType": "ProfileWalletLink",
            "types": {
                "ProfileWalletLink": [
                    { "name": "purpose", "type": "string" },
                    { "name": "audience", "type": "string" },
                    { "name": "profileId", "type": "string" },
                    { "name": "profileHandle", "type": "string" },
                    { "name": "wallet", "type": "address" },
                    { "name": "chainId", "type": "uint256" },
                    { "name": "nonce", "type": "string" },
                    { "name": "issuedAt", "type": "uint64" },
                    { "name": "expiresAt", "type": "uint64" }
                ]
            },
            "message": {
                "purpose": "hub_profile_wallet_link_v1",
                "audience": "hub_desktop",
                "profileId": "profile-1",
                "profileHandle": "noa",
                "wallet": "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf",
                "chainId": "80002",
                "nonce": "nonce-1",
                "issuedAt": "1700000000",
                "expiresAt": "1700000300"
            }
        });
        // sign_typed_data は keyring を読むので、内部のハッシュ手順だけ
        // ドメインと構造体のエンコードで検証する。
        let domain = domain_separator(&typed).unwrap();
        let fields = typed["types"]["ProfileWalletLink"].clone();
        let struct_hash = hash_struct(
            "ProfileWalletLink",
            &fields,
            &typed["message"],
            &typed["types"],
            "ProfileWalletLink",
        )
        .unwrap();
        assert_ne!(domain, [0u8; 32]);
        assert_ne!(struct_hash, [0u8; 32]);
    }

    #[test]
    fn eip712_matches_spec_example() {
        // EIP-712仕様書の "Ether Mail" 例。domain separator・struct hash・
        // 最終ダイジェストが仕様記載値と一致することを確認する。
        let typed = json!({
            "domain": {
                "name": "Ether Mail",
                "version": "1",
                "chainId": 1,
                "verifyingContract": "0xCcCCccccCCCCcCCCCCCcCcCccCcCCCcCcccccccC"
            },
            "primaryType": "Mail",
            "types": {
                "Mail": [
                    { "name": "from", "type": "Person" },
                    { "name": "to", "type": "Person" },
                    { "name": "contents", "type": "string" }
                ],
                "Person": [
                    { "name": "name", "type": "string" },
                    { "name": "wallet", "type": "address" }
                ]
            },
            "message": {
                "from": { "name": "Cow", "wallet": "0xCD2a3d9F938E13CD947Ec05AbC7FE734Df8DD826" },
                "to": { "name": "Bob", "wallet": "0xbBbBBBBbbBBBbbbBbbBbbbbBBbBbbbbBbBbbBBbB" },
                "contents": "Hello, Bob!"
            }
        });
        assert_eq!(
            hex_encode(&domain_separator(&typed).unwrap()),
            "0xf2cee375fa42b42143804025fc449deafd50cc031ca257e0b194a650a912090f"
        );
        let struct_hash = hash_struct(
            "Mail",
            &typed["types"]["Mail"],
            &typed["message"],
            &typed["types"],
            "Mail",
        )
        .unwrap();
        assert_eq!(
            hex_encode(&struct_hash),
            "0xc52c0ee5d84264471806290a3f2c4cecfc5490626bf912d01f240d7a274b371e"
        );
        let mut input = vec![0x19, 0x01];
        input.extend(domain_separator(&typed).unwrap());
        input.extend(struct_hash);
        assert_eq!(
            hex_encode(&keccak256(&input)),
            "0xbe609aee343fb3c4b28e1df9e632fca64fcfaede20f02e86244efddf30957bd2"
        );
    }

    #[test]
    fn encode_type_terminates_on_cyclic_types() {
        // A→B→A の循環でも終わること。依存は頭部のみ・名前順。
        let types = json!({
            "A": [{ "name": "next", "type": "B" }],
            "B": [{ "name": "next", "type": "A" }]
        });
        assert_eq!(
            encode_type("A", &types, "A").unwrap(),
            "A(B next)B(A next)"
        );
    }

    #[test]
    fn abi_uint_handles_full_uint256() {
        // u128を超える値も通ること。2^256-1。
        let max = dec_to_word(
            "115792089237316195423570985008687907853269984665640564039457584007913129639935",
        )
        .unwrap();
        assert_eq!(max, [0xffu8; 32]);
        // 溢れは拒否。
        assert!(dec_to_word(
            "115792089237316195423570985008687907853269984665640564039457584007913129639936",
        )
        .is_none());
        assert_eq!(dec_to_word("0").unwrap(), [0u8; 32]);
        // hex は 32バイト超を弾く。
        assert!(abi_uint(&json!("0x")).is_ok());
        assert!(abi_uint(&json!(format!("0x{}", "ff".repeat(33)))).is_err());
    }

    #[test]
    fn abi_int_sign_extends() {
        let types = json!({});
        // -1 は全ビット1で符号拡張される。
        assert_eq!(
            encode_atomic("int256", &json!(-1), &types, "").unwrap(),
            [0xffu8; 32].to_vec()
        );
        assert_eq!(
            encode_atomic("int8", &json!("-1"), &types, "").unwrap(),
            [0xffu8; 32].to_vec()
        );
    }

    #[test]
    fn rlp_matches_known_encodings() {
        assert_eq!(rlp_item(&[]), vec![0x80]);
        assert_eq!(rlp_item(&[0x05]), vec![0x05]);
        assert_eq!(rlp_item(b"cat"), vec![0x83, b'c', b'a', b't']);
        assert_eq!(
            rlp_list(&[rlp_item(b"cat"), rlp_item(b"dog")]),
            vec![0xc8, 0x83, b'c', b'a', b't', 0x83, b'd', b'o', b'g']
        );
        assert_eq!(rlp_uint(0), vec![0x80]);
        assert_eq!(rlp_uint(1024), vec![0x82, 0x04, 0x00]);
    }

}

#[cfg(test)]
mod confirmation_tests {
    use super::*;
    const ADDRESS: &str = "0x1234567890aBCDEF1234567890abcdef12345678";
    const ID_A: &str = "12345678-1234-4234-8234-123456789abc";
    const ID_B: &str = "12345678-1234-4234-8234-123456789def";

    fn typed(body: &str) -> Value {
        json!({"domain":{},"primaryType":"Proof","types":{"Proof":[{"name":"body","type":"string"}]},"message":{"body":body}})
    }

    #[test]
    fn transaction_preview_keeps_full_maximum_calldata_and_actual_arguments() {
        let data = format!("0x{}D00D", "ab".repeat(MAX_CALLDATA_BYTES - 2));
        let value = format!("0x{:x}", u128::MAX);
        let (to, wei, decoded) = validate_transaction(80002, ADDRESS, &value, &data).unwrap();
        assert_eq!(to, hex_decode_fixed::<20>(ADDRESS).unwrap());
        assert_eq!(wei, u128::MAX);
        assert_eq!(decoded.len(), MAX_CALLDATA_BYTES);
        assert_eq!(&decoded[MAX_CALLDATA_BYTES - 2..], &[0xd0, 0x0d]);
        let detail = transaction_detail(80002, ADDRESS, &value, &data, "caller context").unwrap();
        assert!(detail.contains("Polygon Amoy (chain ID 80002)"));
        assert!(detail.contains(ADDRESS));
        assert!(detail.contains(&u128::MAX.to_string()));
        assert!(detail.contains("calldata 32768 bytes:"));
        assert!(detail.contains(&data));
        // 本物のお金かどうかの警告が先頭。呼び出し側の説明は警告の後ろに来る。
        assert!(detail.starts_with("【テストネット】"));
        assert!(detail.contains("呼び出し側の説明:\ncaller context\n\n"));
        assert!(detail.ends_with(&data));
        assert!(validate_transaction(80002, ADDRESS, "0x0", "0x").is_ok());
    }

    #[test]
    fn malformed_untrimmed_transaction_inputs_never_reach_confirmation() {
        for to in [ADDRESS[2..].to_owned(), format!(" {ADDRESS}"), format!("{ADDRESS}\n"), "0x1234".into(), format!("0x{}", "ff".repeat(21))] {
            assert!(transaction_detail(80002, &to, "0x1", "0x", "").is_err());
        }
        for value in ["1", "0x", "0x+1", "0x00", "0x01", "0x0x1", " 0x1", "0x1 ", "0x1\n", "0x100000000000000000000000000000000"] {
            assert!(transaction_detail(80002, ADDRESS, value, "0x", "").is_err(), "{value}");
        }
        for data in ["00".to_owned(), "0x0".into(), "0xＦＦ".into(), "0xgg".into(), " 0xab".into(), "0xab ".into(), format!("0x{}", "ab".repeat(MAX_CALLDATA_BYTES + 1))] {
            assert!(transaction_detail(80002, ADDRESS, "0x0", &data, "").is_err());
        }
        assert_eq!(transaction_detail(250, ADDRESS, "0x1", "0x", "").unwrap_err(), "wallet_chain_unsupported");
    }

    #[test]
    fn typed_data_preview_round_trips_full_values_and_validates_before_prompting() {
        let body = format!("{}\n\"\\末尾", "文".repeat(20000));
        let data = typed(&body);
        let before = data.clone();
        let detail = typed_data_detail("purpose", "context", &data).unwrap();
        let encoded = detail.split_once("署名する型付きデータ:\n").unwrap().1;
        assert_eq!(serde_json::from_str::<Value>(encoded).unwrap(), data);
        assert_eq!(data, before);
        assert!(detail.contains("末尾"));
        assert!(typed_data_detail("", "", &typed(&"x".repeat(MAX_CONFIRM_DETAIL_BYTES))).is_err());
        assert!(typed_data_detail("", "", &json!({})).is_err());
    }

    #[test]
    fn confirmation_text_and_message_limits_count_utf8_bytes() {
        let summary = "🧪".repeat(MAX_CONFIRM_SUMMARY_BYTES / 4);
        let detail = "🧪".repeat(MAX_CONFIRM_DETAIL_BYTES / 4);
        assert!(validate_confirmation_text(&summary, &detail).is_ok());
        assert!(validate_confirmation_text(&(summary + "x"), "").is_err());
        assert!(validate_confirmation_text("", &(detail + "x")).is_err());
        let message = format!("{}TAIL", "🧪".repeat((64 * 1024 - 4) / 4));
        assert!(message_detail("context", &message).unwrap().contains(&message));
        assert!(message_detail("", &(message + "x")).is_err());
        assert!(message_detail("", "").is_err());
    }

    #[test]
    fn operation_admission_stays_busy_until_the_whole_operation_drops() {
        let lock = tokio::sync::Mutex::new(());
        let signing_or_sending = confirmation_admission(&lock).unwrap();
        assert_eq!(confirmation_admission(&lock).err().unwrap(), "wallet_confirm_busy");
        drop(signing_or_sending);
        assert!(confirmation_admission(&lock).is_ok());
    }

    #[test]
    fn a_matching_decision_is_once_and_does_not_admit_another_pending_request() {
        let slot = Mutex::new(None);
        let now = Instant::now();
        let mut receiver = register_confirmation(&slot, ID_A, now + CONFIRM_TTL).unwrap();
        assert_eq!(register_confirmation(&slot, ID_B, now + CONFIRM_TTL).err().unwrap(), "wallet_confirm_busy");
        resolve_pending(&slot, ID_B, true, now);
        assert_eq!(receiver.try_recv().unwrap_err(), tokio::sync::oneshot::error::TryRecvError::Empty);
        resolve_pending(&slot, ID_A, false, now);
        resolve_pending(&slot, ID_A, true, now);
        assert_eq!(receiver.try_recv().unwrap(), Decision::Denied);
        assert!(slot.lock().unwrap().as_ref().unwrap().responder.is_none());
        assert_eq!(register_confirmation(&slot, ID_B, now + CONFIRM_TTL).err().unwrap(), "wallet_confirm_busy");
    }

    #[test]
    fn native_deadline_rejects_approvals_at_or_after_expiry() {
        let now = Instant::now();
        let (deadline, expiry) = confirmation_deadline(now, 1700000000000).unwrap();
        assert_eq!(expiry, 1700000120000);
        for (when, expected) in [(deadline - Duration::from_nanos(1), Decision::Approved), (deadline, Decision::Expired), (deadline + Duration::from_nanos(1), Decision::Expired)] {
            let slot = Mutex::new(None);
            let mut receiver = register_confirmation(&slot, ID_A, deadline).unwrap();
            resolve_pending(&slot, ID_A, true, when);
            assert_eq!(receiver.try_recv().unwrap(), expected);
        }
        assert!(confirmation_deadline(now, u64::MAX).is_err());
        assert!(confirmation_deadline(now, 9_007_199_254_740_991 - 120_000).is_ok());
        assert!(confirmation_deadline(now, 9_007_199_254_740_991 - 119_999).is_err());
    }

    #[test]
    fn cleanup_drop_denies_a_pending_request_and_frees_the_slot() {
        let slot = Mutex::new(None);
        let mut receiver = register_confirmation(&slot, ID_A, Instant::now() + CONFIRM_TTL).unwrap();
        drop(ConfirmationCleanup { slot: &slot, id: ID_A.to_owned() });
        assert_eq!(receiver.try_recv().unwrap(), Decision::Denied);
        assert!(slot.lock().unwrap().is_none());
    }

    #[test]
    fn completed_cleanup_does_not_duplicate_the_decision_or_leave_pending_state() {
        let slot = Mutex::new(None);
        let now = Instant::now();
        let mut receiver = register_confirmation(&slot, ID_A, now + CONFIRM_TTL).unwrap();
        let cleanup = ConfirmationCleanup { slot: &slot, id: ID_A.to_owned() };
        resolve_pending(&slot, ID_A, true, now);
        assert_eq!(receiver.try_recv().unwrap(), Decision::Approved);
        drop(cleanup);
        assert!(slot.lock().unwrap().is_none());
    }

    #[test]
    fn late_cleanup_and_reply_cannot_remove_or_answer_a_new_request() {
        let slot = Mutex::new(None);
        let now = Instant::now();
        let _old = register_confirmation(&slot, ID_A, now + CONFIRM_TTL).unwrap();
        let cleanup = ConfirmationCleanup { slot: &slot, id: ID_A.to_owned() };
        *slot.lock().unwrap() = None;
        let mut new = register_confirmation(&slot, ID_B, now + CONFIRM_TTL).unwrap();
        drop(cleanup);
        resolve_pending(&slot, ID_A, true, now);
        assert_eq!(new.try_recv().unwrap_err(), tokio::sync::oneshot::error::TryRecvError::Empty);
        resolve_pending(&slot, ID_B, true, now);
        assert_eq!(new.try_recv().unwrap(), Decision::Approved);
    }

    #[test]
    fn open_ended_approvals_are_refused_before_signing() {
        let spender = format!("{}{}", "0".repeat(24), "12".repeat(20));
        let call = |selector: &str, words: &[String]| format!("0x{selector}{}", words.concat());
        let exact = format!("{:064x}", 100u128);
        let max = "f".repeat(64);
        let to = "0x1111111111111111111111111111111111111111";
        let ok = |data: String| validate_transaction(80002, to, "0x0", &data).is_ok();
        assert!(ok(call("095ea7b3", &[spender.clone(), exact.clone()])));
        assert!(!ok(call("095ea7b3", &[spender.clone(), max.clone()])));
        assert!(!ok(call("39509351", &[spender.clone(), max.clone()])));
        assert!(!ok(call("87517c45", &[spender.clone(), spender.clone(), format!("{}{}", "0".repeat(24), "f".repeat(40))])));
        assert!(ok(call("a22cb465", &[spender.clone(), format!("{:064x}", 0)])));
        assert!(!ok(call("a22cb465", &[spender, format!("{:064x}", 1)])));
    }

    #[test]
    fn approval_threshold_is_two_to_the_128_and_truncated_calldata_fails_closed() {
        let spender = format!("{}{}", "0".repeat(24), "12".repeat(20));
        let to = "0x1111111111111111111111111111111111111111";
        let code = |data: String| validate_transaction(80002, to, "0x0", &data).err();
        let just_below = format!("{:064x}", u128::MAX);
        let two_128 = format!("{}1{}", "0".repeat(31), "0".repeat(32));
        assert_eq!(two_128.len(), 64);
        for selector in ["095ea7b3", "39509351"] {
            assert_eq!(code(format!("0x{selector}{spender}{just_below}")), None);
            assert_eq!(code(format!("0x{selector}{spender}{two_128}")).as_deref(), Some("wallet_approval_unlimited"));
            // truncated: the amount word is missing
            assert_eq!(code(format!("0x{selector}{spender}")).as_deref(), Some("wallet_approval_unlimited"));
        }
        let permit2_approve = |amount: &str| format!("0x87517c45{spender}{spender}{amount}");
        assert_eq!(code(permit2_approve(&just_below)), None);
        assert_eq!(code(permit2_approve(&two_128)).as_deref(), Some("wallet_approval_unlimited"));
        assert_eq!(code(format!("0x87517c45{spender}{spender}")).as_deref(), Some("wallet_approval_unlimited"));
    }

    fn td(primary: &str, domain_name: &str, types: Value, message: Value) -> Value {
        json!({ "domain": { "name": domain_name, "chainId": 80002 }, "primaryType": primary, "types": types, "message": message })
    }

    #[test]
    fn off_chain_permit_signatures_are_refused_in_every_shape() {
        let refused = |value: &Value| assert_eq!(reject_permit_typed_data(value).err().as_deref(), Some("wallet_permit_unsupported"), "{value}");
        let eip2612 = json!({ "Permit": [
            { "name": "owner", "type": "address" }, { "name": "spender", "type": "address" }, { "name": "value", "type": "uint256" },
            { "name": "nonce", "type": "uint256" }, { "name": "deadline", "type": "uint256" } ] });
        refused(&td("Permit", "USD Coin", eip2612.clone(), json!({})));
        refused(&td("permit", "USD Coin", eip2612.clone(), json!({})));
        refused(&td(" PERMIT ", "USD Coin", eip2612, json!({})));
        let dai = json!({ "Permit": [ { "name": "holder", "type": "address" }, { "name": "spender", "type": "address" },
            { "name": "nonce", "type": "uint256" }, { "name": "expiry", "type": "uint256" }, { "name": "allowed", "type": "bool" } ] });
        refused(&td("Permit", "Dai", dai, json!({ "allowed": true })));
        // Permit2: nested details, batch, transfer-from; the primary type is checked and so is every declared type
        let single = json!({
            "PermitSingle": [ { "name": "details", "type": "PermitDetails" }, { "name": "spender", "type": "address" }, { "name": "sigDeadline", "type": "uint256" } ],
            "PermitDetails": [ { "name": "token", "type": "address" }, { "name": "amount", "type": "uint160" }, { "name": "expiration", "type": "uint48" }, { "name": "nonce", "type": "uint48" } ] });
        refused(&td("PermitSingle", "Permit2", single, json!({})));
        let batch = json!({ "PermitBatch": [ { "name": "details", "type": "PermitDetails[]" }, { "name": "spender", "type": "address" }, { "name": "sigDeadline", "type": "uint256" } ],
            "PermitDetails": [ { "name": "token", "type": "address" } ] });
        refused(&td("PermitBatch", "Permit2", batch, json!({})));
        let transfer_from = json!({ "PermitTransferFrom": [ { "name": "permitted", "type": "TokenPermissions" }, { "name": "spender", "type": "address" }, { "name": "nonce", "type": "uint256" }, { "name": "deadline", "type": "uint256" } ],
            "TokenPermissions": [ { "name": "token", "type": "address" }, { "name": "amount", "type": "uint256" } ] });
        refused(&td("PermitTransferFrom", "Permit2", transfer_from, json!({})));
        // Renamed primary type: caught by the domain name, by a nested type name, or by the spender field
        refused(&td("Approval", "Permit2", json!({ "Approval": [ { "name": "x", "type": "uint256" } ] }), json!({})));
        refused(&td("Order", "Shop", json!({ "Order": [ { "name": "x", "type": "uint256" } ], "TokenPermissions": [ { "name": "token", "type": "address" } ] }), json!({})));
        refused(&td("Grant", "Shop", json!({ "Grant": [ { "name": "Spender", "type": "address" }, { "name": "value", "type": "uint256" } ] }), json!({})));
        // sign_typed_data itself refuses before it reads the key, so a script cannot reach the signer
        assert_eq!(sign_typed_data(&td("Permit", "USD Coin", json!({ "Permit": [] }), json!({}))).err().as_deref(), Some("wallet_permit_unsupported"));
        assert_eq!(typed_data_detail("s", "d", &td("PermitSingle", "Permit2", json!({ "PermitSingle": [] }), json!({}))).err().as_deref(), Some("wallet_permit_unsupported"));
    }

    #[test]
    fn the_typed_data_hub_signs_still_passes_the_permit_guard() {
        let ok = |value: &Value| assert_eq!(reject_permit_typed_data(value), Ok(()), "{value}");
        ok(&td("TransferWithAuthorization", "USD Coin", json!({ "TransferWithAuthorization": [
            { "name": "from", "type": "address" }, { "name": "to", "type": "address" }, { "name": "value", "type": "uint256" },
            { "name": "validAfter", "type": "uint256" }, { "name": "validBefore", "type": "uint256" }, { "name": "nonce", "type": "bytes32" } ] }), json!({})));
        ok(&td("ProfileWalletLink", "Hub", json!({ "ProfileWalletLink": [ { "name": "wallet", "type": "address" }, { "name": "nonce", "type": "string" } ] }), json!({})));
        ok(&td("Voucher", "Hub Channel", json!({ "Voucher": [ { "name": "channelId", "type": "bytes32" }, { "name": "cumulativeAmount", "type": "uint256" } ] }), json!({})));
        ok(&td("Mail", "Ether Mail", json!({ "Mail": [ { "name": "from", "type": "Person" } ], "Person": [ { "name": "name", "type": "string" } ] }), json!({})));
        ok(&td("Proof", "Hub", json!({ "Proof": [ { "name": "body", "type": "string" } ] }), json!({})));
    }

    #[test]
    fn the_native_dialog_text_is_built_from_the_rust_strings_only() {
        assert_eq!(confirmation_message("要約", "詳細"), "要約\n\n詳細");
        assert_eq!(confirmation_message("要約", ""), "要約");
    }

    #[test]
    fn declining_from_rust_denies_and_never_approves() {
        let id = "55555555-5555-4555-8555-555555555555";
        let mut receiver = register_confirmation(&PENDING, id, Instant::now() + CONFIRM_TTL).unwrap();
        decline_open_confirmation();
        assert_eq!(receiver.try_recv().unwrap(), Decision::Denied);
        *PENDING.lock().unwrap() = None;
    }
}

#[cfg(test)]
mod fee_tests {
    use super::*;
    use std::{cell::Cell, future::ready};

    const ADDRESS: &str = "0x1111111111111111111111111111111111111111";

    fn fixture(now: Instant) -> PreparedTransaction {
        PreparedTransaction {
            chain_id: 80002, endpoint: "https://frozen.invalid".into(), from: ADDRESS.into(), nonce: 7,
            to: ADDRESS.into(), to_bytes: [0x11; 20], value: 100, data_hex: "0x1234".into(), data: vec![0x12, 0x34],
            fees: execution_fees(21000, 20_000_000_000, 2_000_000_000, 100).unwrap(), deadline: now + CONFIRM_TTL,
        }
    }

    fn reply(method: &str) -> Result<Value, String> {
        Ok(json!(match method {
            "eth_chainId" => "0x13882",
            "eth_getTransactionCount" => "0x7",
            "eth_gasPrice" => "0x4a817c800",
            "eth_maxPriorityFeePerGas" => "0x77359400",
            "eth_estimateGas" => "0x5208",
            _ => panic!("unexpected RPC"),
        }))
    }

    #[test]
    fn fees_match_independent_literal_rlp_reference_and_decimal_cap() {
        let prepared = fixture(Instant::now());
        assert_eq!(hex_encode(&unsigned_prepared(&prepared)), "0x02ed830138820784773594008509c765240082627094111111111111111111111111111111111111111164821234c0");
        assert_eq!(prepared.fees.gas_limit, 25200);
        assert_eq!(prepared.fees.max_fee, 42_000_000_000);
        assert_eq!(prepared.fees.execution_cap, 1_058_400_000_000_000);
        assert_eq!(prepared.fees.value_and_execution_cap, 1_058_400_000_000_100);
        assert_eq!(native_amount(prepared.fees.execution_cap), "0.001058400000000000");
        assert_eq!(native_amount(u128::MAX), "340282366920938463463.374607431768211455");
        assert_eq!(native_amount(1), "0.000000000000000001");
    }

    #[test]
    fn signature_scalars_use_canonical_integer_rlp_without_changing_prepared_fields() {
        assert_eq!(rlp_integer_bytes(&[]), vec![0x80]);
        assert_eq!(rlp_integer_bytes(&[0; 32]), vec![0x80]);
        let mut one = [0; 32];
        one[31] = 1;
        assert_eq!(rlp_integer_bytes(&one), vec![1]);
        assert_eq!(rlp_integer_bytes(&[0, 0x80]), vec![0x81, 0x80]);
        assert_eq!(rlp_integer_bytes(&[0xff; 32]), [vec![0xa0], vec![0xff; 32]].concat());
        let prepared = fixture(Instant::now());
        let fields = signed_prepared_fields(&prepared, &[0, 0x80], &one, true);
        assert_eq!(&fields[..9], prepared_fields(&prepared));
        assert_eq!(&fields[9..], &[vec![1], vec![0x81, 0x80], vec![1]]);
        let mut s_scalar = [0; 32];
        s_scalar[31] = 0x80;
        let reference_fields = signed_prepared_fields(&prepared, &one, &s_scalar, true);
        assert_eq!(hex_encode(&[vec![0x02], rlp_list(&reference_fields)].concat()), "0x02f1830138820784773594008509c765240082627094111111111111111111111111111111111111111164821234c001018180");
        let zero_fields = signed_prepared_fields(&prepared, &[0; 32], &[0; 32], false);
        assert_eq!(&zero_fields[..9], prepared_fields(&prepared));
        assert_eq!(&zero_fields[9..], &[vec![0x80], vec![0x80], vec![0x80]]);
    }

    #[test]
    fn fee_widths_rounding_and_all_overflows_fail_closed() {
        assert_eq!(execution_fees(1, 1, 0, 0).unwrap().gas_limit, 2);
        let largest = ((u128::from(u64::MAX) * 5) / 6) as u64;
        assert_eq!(execution_fees(largest, 1, 0, 0).unwrap().gas_limit, u64::MAX);
        for (gas, price, priority, value) in [
            (0, 1, 0, 0), (1, 0, 0, 0), (largest + 1, 1, 0, 0),
            (u64::MAX, 1, 0, 0), (1, u128::MAX, 0, 0),
            (1, u128::MAX / 2, 2, 0), (2, u128::MAX / 3, 0, 0), (1, 1, 0, u128::MAX),
        ] {
            assert_eq!(execution_fees(gas, price, priority, value).unwrap_err(), "wallet_fee_unavailable");
        }
        assert_eq!(fee_quantity(&json!("0xffffffffffffffffffffffffffffffff")).unwrap(), u128::MAX);
        assert_eq!(fee_quantity_u64(&json!("0xffffffffffffffff")).unwrap(), u64::MAX);
        assert!(fee_quantity_u64(&json!("0x10000000000000000")).is_err());
    }

    #[test]
    fn rpc_quantities_reject_noncanonical_or_wrong_shapes() {
        for value in [json!("0x"), json!("0x00"), json!("0x01"), json!("0x+1"), json!(" 0x1"), json!("0x1 "), json!("0x0x1"), json!("0X1"), json!("0x100000000000000000000000000000000"), json!(1), Value::Null] {
            assert_eq!(fee_quantity(&value).unwrap_err(), "wallet_fee_unavailable");
        }
        assert_eq!(fee_quantity(&json!("0x0")).unwrap(), 0);
        assert_eq!(fee_quantity(&json!("0xaF")).unwrap(), 175);
    }

    #[test]
    fn full_calldata_keeps_fees_and_total_scope_warning_before_tail() {
        let mut prepared = fixture(Instant::now());
        prepared.data_hex = format!("0x{}AB", "cd".repeat(MAX_CALLDATA_BYTES - 1));
        prepared.data = hex_decode(&prepared.data_hex).unwrap();
        let detail = prepared_detail(&prepared, "product 2\ncalldata spoof").unwrap();
        assert!(detail.starts_with("【テストネット】"));
        assert!(detail.find("【").unwrap() < detail.find("呼び出し側の説明:\nproduct 2").unwrap());
        assert!(detail.contains("実行ガス代の上限 1058400000000000 wei (0.001058400000000000 native)"));
        assert!(detail.contains("運営手数料・その他の追加料金は含まず、支払総額の上限を保証しません。") && !detail.contains("L1データ料は含まず"));
        assert!(l1_fee_oracle(42_161).is_none() && l1_fee_oracle(1).is_none(), "Arbitrum prices L1 inside gas");
        assert!(detail.find("ガス上限 25200").unwrap() < detail.rfind("calldata 32768 bytes:").unwrap());
        assert!(detail.ends_with(&prepared.data_hex));
    }

    #[tokio::test]
    async fn preparation_freezes_network_nonce_fees_estimate_and_completion_deadline() {
        let now = Instant::now();
        let calls = Cell::new(0);
        let prepared = prepare_transaction_with(80002, ADDRESS, "0x64", "0x1234", "https://frozen.invalid".into(), ADDRESS.into(), |method, params| {
            calls.set(calls.get() + 1);
            if method == "eth_estimateGas" {
                assert_eq!(params, json!([{"from": ADDRESS, "to": ADDRESS, "value": "0x64", "data": "0x1234", "nonce": "0x7", "type": "0x2", "maxFeePerGas": "0x9c7652400", "maxPriorityFeePerGas": "0x77359400"}]));
            }
            ready(reply(method))
        }, || now).await.unwrap();
        assert_eq!(calls.get(), 5);
        assert_eq!(prepared.endpoint, "https://frozen.invalid");
        assert_eq!(prepared.deadline, now + CONFIRM_TTL);
        assert_eq!(unsigned_prepared(&prepared), unsigned_prepared(&fixture(now)));
    }

    /// Scroll と Mantle は L1データ料を別に取る。オラクルに署名前の取引を渡して見積もりを取り、合計上限と画面に入れる。
    #[tokio::test]
    async fn l1_data_fee_is_read_from_the_oracle_and_added_to_the_total_cap() {
        let op = "0x420000000000000000000000000000000000000f";
        for (chain, oracle) in [(534_352u64, "0x5300000000000000000000000000000000000002"), (5_000, op), (8_453, op), (10, op), (130, op), (480, op), (42_220, op), (7_777_777, op), (57_073, op), (84_532, op)] {
            let seen = std::cell::RefCell::new(Vec::new());
            let operator_calls = std::cell::Cell::new(0);
            let prepared = prepare_transaction_with(chain, ADDRESS, "0x64", "0x1234", "https://frozen.invalid".into(), ADDRESS.into(), |method, params| {
                if method == "eth_call" {
                    // Isthmus のオペレーター料は別の呼び出し（getOperatorFee）。ここでは 5000 wei と答える。
                    if params[0]["data"].as_str().unwrap().starts_with("0x275aedd2") { operator_calls.set(operator_calls.get() + 1); return ready(Ok(json!(format!("0x{:064x}", 5_000u64)))); }
                    seen.borrow_mut().push(params.clone());
                    return ready(Ok(json!(format!("0x{:064x}", 777_000u64))));
                }
                ready(Ok(json!(match method {
                    "eth_chainId" => format!("0x{chain:x}"),
                    "eth_getTransactionCount" => "0x7".to_owned(),
                    "eth_gasPrice" => "0x4a817c800".to_owned(),
                    "eth_maxPriorityFeePerGas" => "0x77359400".to_owned(),
                    "eth_estimateGas" => "0x5208".to_owned(),
                    _ => panic!("unexpected RPC"),
                })))
            }, Instant::now).await.unwrap();
            assert_eq!(prepared.fees.l1_fee, 777_000);
            let operator = if chain == 534_352 { 0 } else { 5_000 };
            assert_eq!(operator_calls.get(), usize::from(chain != 534_352));
            assert_eq!(prepared.fees.operator_fee, operator);
            assert_eq!(prepared.fees.value_and_execution_cap, 100 + prepared.fees.execution_cap + 777_000 + operator);
            let calls = seen.borrow();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0][0]["to"], oracle);
            let data = calls[0][0]["data"].as_str().unwrap();
            assert!(data.starts_with("0x49948e0e"), "getL1Fee(bytes) selector");
            assert!(data.contains(&hex_encode(&unsigned_prepared(&prepared))[2..]), "the unsigned transaction is passed to the oracle");
            let detail = prepared_detail(&prepared, "test").unwrap();
            assert!(detail.contains("L1データ料の見積もり 777000 wei"), "{detail}");
            assert_eq!(detail.contains("オペレーター料の見積もり 5000 wei"), chain != 534_352, "{detail}");
        }
        // L1 料が 0 のオラクルは、壊れているとして止める。
        let zero = prepare_transaction_with(8_453, ADDRESS, "0x64", "0x1234", "x".into(), ADDRESS.into(), |method, _| {
            ready(Ok(json!(match method {
                "eth_chainId" => "0x2105",
                "eth_getTransactionCount" => "0x7",
                "eth_gasPrice" => "0x4a817c800",
                "eth_maxPriorityFeePerGas" => "0x77359400",
                "eth_estimateGas" => "0x5208",
                _ => "0x0000000000000000000000000000000000000000000000000000000000000000",
            })))
        }, Instant::now).await;
        assert_eq!(zero.err().as_deref(), Some("wallet_fee_unavailable"));
        // オペレーター料の関数が無い古いオラクルは revert する（0 として進む）。通信の失敗は止める。
        assert_eq!(operator_fee_answer(Err("execution reverted".into())), Ok(0));
        assert_eq!(operator_fee_answer(Ok(json!("0x"))), Ok(0));
        assert!(operator_fee_answer(Err("rpc_unreachable".into())).is_err());
        assert!(operator_fee_answer(Ok(json!("0x1"))).is_err());
        // オラクルが答えない・壊れた答えのときは止める（L1データ料を含めずに出さない）。
        for bad in [Err("rpc_unreachable".to_owned()), Ok(json!("0x1")), Ok(json!(format!("0x{}{}", "1".repeat(32), "0".repeat(32))))] {
            let result = prepare_transaction_with(534_352, ADDRESS, "0x64", "0x1234", "x".into(), ADDRESS.into(), |method, _| {
                if method == "eth_call" { return ready(bad.clone()); }
                ready(Ok(json!(match method {
                    "eth_chainId" => "0x82750",
                    "eth_getTransactionCount" => "0x7",
                    "eth_gasPrice" => "0x4a817c800",
                    "eth_maxPriorityFeePerGas" => "0x77359400",
                    _ => "0x5208",
                })))
            }, Instant::now).await;
            assert_eq!(result.err().as_deref(), Some("wallet_fee_unavailable"));
        }
    }

    #[tokio::test]
    async fn preparation_rejects_wrong_network_or_invalid_input_before_further_reads() {
        for value in [json!("0x1"), json!("0x013882"), Value::Null] {
            let calls = Cell::new(0);
            let result = prepare_transaction_with(80002, ADDRESS, "0x64", "0x", "fixed".into(), ADDRESS.into(), |method, _| {
                calls.set(calls.get() + 1);
                assert_eq!(method, "eth_chainId");
                ready(Ok(value.clone()))
            }, Instant::now).await;
            assert_eq!(result.err().unwrap(), "wallet_fee_unavailable");
            assert_eq!(calls.get(), 1);
        }
        let calls = Cell::new(0);
        let result = prepare_transaction_with(80002, ADDRESS, "0x01", "0x", "fixed".into(), ADDRESS.into(), |method, _| {
            calls.set(calls.get() + 1); ready(reply(method))
        }, Instant::now).await;
        assert_eq!(result.err().unwrap(), "wallet_params_invalid");
        assert_eq!(calls.get(), 0);
    }

    #[tokio::test]
    async fn unavailable_gas_price_never_reaches_estimation_or_execution() {
        for price in [Err("offline".into()), Ok(json!("0x0")), Ok(json!("0x01"))] {
            let estimate_calls = Cell::new(0);
            let result = prepare_transaction_with(80002, ADDRESS, "0x0", "0x", "fixed".into(), ADDRESS.into(), |method, _| {
                if method == "eth_estimateGas" { estimate_calls.set(estimate_calls.get() + 1); }
                ready(if method == "eth_gasPrice" { price.clone() } else { reply(method) })
            }, Instant::now).await;
            assert_eq!(result.err().unwrap(), "wallet_fee_unavailable");
            assert_eq!(estimate_calls.get(), 0);
        }
        let prepared = prepare_transaction_with(80002, ADDRESS, "0x0", "0x", "fixed".into(), ADDRESS.into(), |method, _| {
            ready(if method == "eth_maxPriorityFeePerGas" { Err("offline".into()) } else { reply(method) })
        }, Instant::now).await.unwrap();
        assert_eq!(prepared.fees.priority, 4_000_000_000);
        assert_eq!(prepared.fees.max_fee, 44_000_000_000);
    }

    #[tokio::test]
    async fn expiration_during_postapproval_read_prevents_sign_and_submit() {
        let start = Instant::now();
        let prepared = fixture(start);
        let reads = Cell::new(0);
        let clocks = Cell::new(0);
        let signs = Cell::new(0);
        let submits = Cell::new(0);
        let result = execute_prepared(&prepared, || {
            reads.set(reads.get() + 1); ready(Ok((ADDRESS.into(), 7)))
        }, |_| { signs.set(signs.get() + 1); vec![] }, |_| {
            submits.set(submits.get() + 1); ready(Ok("hash".into()))
        }, || { let call = clocks.get(); clocks.set(call + 1); if call == 0 { start } else { prepared.deadline } }).await;
        assert_eq!(result.unwrap_err(), "wallet_fee_expired");
        assert_eq!((reads.get(), signs.get(), submits.get()), (1, 0, 0));
    }

    #[tokio::test]
    async fn stale_unavailable_and_already_expired_never_sign_or_submit() {
        let start = Instant::now();
        let prepared = fixture(start);
        for (current, clock, expected, read_count) in [
            (Ok((ADDRESS.into(), 8)), start, "wallet_fee_stale", 1),
            (Ok(("changed sender".into(), 7)), start, "wallet_fee_stale", 1),
            (Err("offline".into()), start, "wallet_fee_unavailable", 1),
            (Ok((ADDRESS.into(), 7)), prepared.deadline, "wallet_fee_expired", 0),
        ] {
            let reads = Cell::new(0);
            let signs = Cell::new(0);
            let submits = Cell::new(0);
            let result = execute_prepared(&prepared, || { reads.set(reads.get() + 1); ready(current) }, |_| { signs.set(signs.get() + 1); vec![] }, |_| { submits.set(submits.get() + 1); ready(Ok("hash".into())) }, || clock).await;
            assert_eq!(result.unwrap_err(), expected);
            assert_eq!((reads.get(), signs.get(), submits.get()), (read_count, 0, 0));
        }
    }

    #[tokio::test]
    async fn successful_gate_uses_snapshot_once_and_postsign_errors_are_never_retry_codes() {
        let start = Instant::now();
        let prepared = fixture(start);
        for error in ["wallet_fee_unavailable", "wallet_fee_expired", "wallet_fee_stale", "rpc:unknown"] {
            let signs = Cell::new(0);
            let submits = Cell::new(0);
            let result = execute_prepared(&prepared, || ready(Ok((ADDRESS.into(), 7))), |snapshot| {
                signs.set(signs.get() + 1);
                assert_eq!(snapshot.endpoint, "https://frozen.invalid");
                unsigned_prepared(snapshot)
            }, |raw| { submits.set(submits.get() + 1); assert_eq!(raw, unsigned_prepared(&prepared)); ready(Err(error.into())) }, || start).await;
            assert_eq!(result.unwrap_err(), if error.starts_with("wallet_fee_") { "rpc_unavailable" } else { error });
            assert_eq!((signs.get(), submits.get()), (1, 1));
        }
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::checkpoint::CheckpointStore;
    use std::{cell::Cell, future::ready, path::PathBuf};

    const SCOPE: &str = "https://commerce.example";
    const ADDRESS: &str = "0x1111111111111111111111111111111111111111";

    struct Fixture { directory: PathBuf, store: CheckpointStore }
    impl Fixture {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!("hub-wallet-recovery-{}", uuid::Uuid::new_v4()));
            let store = CheckpointStore::test(directory.clone(), [29; 32]);
            Self { directory, store }
        }
        fn path(&self) -> PathBuf { self.directory.join(format!("{TRANSACTION_INDEX_ID}.jkcp")) }
    }
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.directory); }
    }

    fn prepared(now: Instant) -> PreparedTransaction {
        PreparedTransaction { chain_id: 80002, endpoint: "https://frozen.invalid".into(), from: ADDRESS.into(), nonce: 7,
            to: ADDRESS.into(), to_bytes: [0x11; 20], value: 100, data_hex: "0x1234".into(), data: vec![0x12, 0x34],
            fees: execution_fees(21000, 20_000_000_000, 2_000_000_000, 100).unwrap(), deadline: now + CONFIRM_TTL }
    }
    fn empty() -> TransactionIndex { TransactionIndex { version: 1, records: Vec::new() } }
    fn raw() -> Vec<u8> { vec![0x02, 0xf1, 0x80, 0x01, 0x81, 0x80] }
    fn saved_record() -> TransactionRecord { transaction_record(&prepared(Instant::now()), SCOPE, "order_1", "payment", hex_encode(&keccak256(&raw()))).unwrap() }

    #[test]
    fn recovery_context_and_minimal_record_are_strict() {
        assert_eq!(hex_encode(&keccak256(&raw())), "0x781332c0195889868bf4fabaf6ab88b25a9fb5eea5af9a44b022019453dcbe6a");
        for scope in [SCOPE, "http://127.0.0.1:3020", "http://localhost:3020", "http://[::1]:3020"] { recovery_context(scope, "a_1-X", "payment").unwrap(); }
        for scope in ["http://remote.example", "https://commerce.example/", "https://commerce.example?q=x", "https://user@commerce.example", "https://commerce.example/path"] { assert!(recovery_context(scope, "order_1", "payment").is_err()); }
        for id in ["", "a b", "a/b", "日本", " x"] { assert!(recovery_context(SCOPE, id, "payment").is_err()); }
        assert!(recovery_context(SCOPE, &"a".repeat(201), "payment").is_err());
        recovery_context(SCOPE, &"a".repeat(200), "approval").unwrap();
        assert!(recovery_context(SCOPE, "order_1", "retry").is_err());
        let encoded = serde_json::to_value(saved_record()).unwrap();
        assert_eq!(encoded.as_object().unwrap().len(), 10);
        assert!(encoded.get("data").is_none() && encoded.get("raw").is_none() && encoded.get("key").is_none());
        assert_eq!(encoded["calldata_hash"], hex_encode(&keccak256(&[0x12, 0x34])));
        assert_eq!(encoded["value_hex"], "0x64");
    }

    #[tokio::test]
    async fn lost_broadcast_response_is_persisted_before_send_and_survives_reopen() {
        let fixture = Fixture::new();
        let now = Instant::now();
        let prepared = prepared(now);
        let mut index = load_transactions(&fixture.store).unwrap();
        let signs = Cell::new(0);
        let sends = Cell::new(0);
        let result = execute_recoverable(&mut index, &prepared, SCOPE, "order_1", "payment", || ready(Ok((ADDRESS.into(), 7))), |_| { signs.set(signs.get() + 1); raw() }, |index| save_transactions(&fixture.store, index), |bytes| {
            sends.set(sends.get() + 1);
            assert_eq!(bytes, raw());
            let durable = load_transactions(&fixture.store).unwrap();
            assert_eq!(durable.records[0].transaction_hash, hex_encode(&keccak256(&bytes)));
            ready(Err("rpc_unreachable".into()))
        }, || now).await;
        assert_eq!(result.unwrap_err(), "rpc_unreachable");
        assert_eq!((signs.get(), sends.get()), (1, 1));
        let reopened = CheckpointStore::test(fixture.directory.clone(), [29; 32]);
        let recovered = recovery_lookup(&load_transactions(&reopened).unwrap(), SCOPE, ADDRESS, "order_1", "payment");
        assert_eq!(recovered, json!({"orderId":"order_1", "phase":"payment", "chainId":80002, "transactionHash":hex_encode(&keccak256(&raw()))}));
        let encrypted = std::fs::read(fixture.path()).unwrap();
        assert!(!String::from_utf8_lossy(&encrypted).contains("order_1"));
    }

    #[tokio::test]
    async fn failed_persistence_prevents_broadcast_and_never_emits_fee_retry_code() {
        let now = Instant::now();
        let prepared = prepared(now);
        let mut index = empty();
        let signs = Cell::new(0);
        let sends = Cell::new(0);
        let result = execute_recoverable(&mut index, &prepared, SCOPE, "order_1", "payment", || ready(Ok((ADDRESS.into(), 7))), |_| { signs.set(signs.get() + 1); raw() }, |_| Err("disk failure".into()), |_| { sends.set(sends.get() + 1); ready(Ok("unused".into())) }, || now).await;
        assert_eq!(result.unwrap_err(), "wallet_recovery_unavailable");
        assert_eq!((signs.get(), sends.get()), (1, 0));
    }

    #[tokio::test]
    async fn mismatch_retains_local_hash_while_matching_response_returns_it() {
        for response in [0, 1, 2, 3] {
            let fixture = Fixture::new();
            let now = Instant::now();
            let prepared = prepared(now);
            let mut index = empty();
            let expected = hex_encode(&keccak256(&raw()));
            let result = execute_recoverable(&mut index, &prepared, SCOPE, "order_1", "payment", || ready(Ok((ADDRESS.into(), 7))), |_| raw(), |index| save_transactions(&fixture.store, index), |_| ready(Ok(match response { 1 => expected.clone(), 2 => format!("0x{}", expected[2..].to_ascii_uppercase()), 3 => format!("0X{}", &expected[2..]), _ => format!("0x{}", "f".repeat(64)) })), || now).await;
            if matches!(response, 1 | 2) { assert_eq!(result.unwrap(), expected); } else { assert_eq!(result.unwrap_err(), "wallet_recovery_hash_mismatch"); }
            assert_eq!(load_transactions(&fixture.store).unwrap().records[0].transaction_hash, expected);
        }
    }

    #[tokio::test]
    async fn existing_order_or_nonce_blocks_all_reads_signing_and_broadcast() {
        let now = Instant::now();
        let prepared = prepared(now);
        for (order, phase) in [("order_1", "payment"), ("different", "approval")] {
            let mut index = TransactionIndex { version: 1, records: vec![saved_record()] };
            let callbacks = Cell::new(0);
            let result = execute_recoverable(&mut index, &prepared, SCOPE, order, phase, || { callbacks.set(callbacks.get() + 1); ready(Ok((ADDRESS.into(), 7))) }, |_| { callbacks.set(callbacks.get() + 1); raw() }, |_| { callbacks.set(callbacks.get() + 1); Ok(()) }, |_| { callbacks.set(callbacks.get() + 1); ready(Ok("unused".into())) }, || now).await;
            assert_eq!(result.unwrap_err(), "wallet_recovery_pending");
            assert_eq!(callbacks.get(), 0);
        }
        let mut different_nonce = prepared;
        different_nonce.nonce = 8;
        assert_eq!(recovery_admission(&TransactionIndex { version: 1, records: vec![saved_record()] }, &different_nonce, SCOPE, "order_1", "payment").unwrap_err(), "wallet_recovery_pending");
    }

    #[test]
    fn lookup_is_origin_wallet_order_and_phase_scoped_and_absence_is_null() {
        let index = TransactionIndex { version: 1, records: vec![saved_record()] };
        for (scope, wallet, order, phase) in [("https://other.example", ADDRESS, "order_1", "payment"), (SCOPE, "0x2222222222222222222222222222222222222222", "order_1", "payment"), (SCOPE, ADDRESS, "other", "payment"), (SCOPE, ADDRESS, "order_1", "approval")] {
            assert_eq!(recovery_lookup(&index, scope, wallet, order, phase), json!({"orderId":order, "phase":phase, "chainId":null, "transactionHash":null}));
        }
        assert!(recovery_lookup(&index, SCOPE, ADDRESS, "order_1", "payment")["transactionHash"].is_string());
    }

    #[test]
    fn encrypted_store_rejects_corruption_wrong_key_oversize_and_unknown_fields() {
        let fixture = Fixture::new();
        let index = TransactionIndex { version: 1, records: vec![saved_record()] };
        save_transactions(&fixture.store, &index).unwrap();
        let wrong_key = CheckpointStore::test(fixture.directory.clone(), [30; 32]);
        assert_eq!(load_transactions(&wrong_key).err().unwrap(), "wallet_recovery_invalid");
        let mut damaged = std::fs::read(fixture.path()).unwrap();
        damaged[20] ^= 1;
        std::fs::write(fixture.path(), damaged).unwrap();
        assert_eq!(load_transactions(&fixture.store).err().unwrap(), "wallet_recovery_invalid");
        std::fs::write(fixture.path(), vec![0; TRANSACTION_MAX_BYTES + 30]).unwrap();
        assert_eq!(load_transactions(&fixture.store).err().unwrap(), "wallet_recovery_invalid");
        let mut encoded = serde_json::to_value(&index).unwrap();
        encoded["records"][0]["raw"] = json!("forbidden");
        fixture.store.save(TRANSACTION_INDEX_ID, &encoded).unwrap();
        assert_eq!(load_transactions(&fixture.store).err().unwrap(), "wallet_recovery_invalid");
    }

    #[test]
    fn invalid_metadata_duplicates_and_capacity_are_closed() {
        let fixture = Fixture::new();
        let valid = TransactionIndex { version: 1, records: vec![saved_record()] };
        for (field, value) in [("transaction_hash", json!("0x1")), ("calldata_hash", json!("0x0")), ("chain_id", json!(250)), ("value_hex", json!("0x00")), ("scope", json!("https://commerce.example/path")), ("nonce", json!(-1))] {
            let mut encoded = serde_json::to_value(&valid).unwrap();
            encoded["records"][0][field] = value;
            fixture.store.save(TRANSACTION_INDEX_ID, &encoded).unwrap();
            assert_eq!(load_transactions(&fixture.store).err().unwrap(), "wallet_recovery_invalid");
        }
        let duplicate = TransactionIndex { version: 1, records: vec![saved_record(), saved_record()] };
        assert_eq!(validate_transactions(&duplicate).unwrap_err(), "wallet_recovery_invalid");
        let records = (0..100).map(|nonce| { let mut record = saved_record(); record.nonce = nonce; record.order_id = format!("order_{nonce}"); record }).collect();
        let full = TransactionIndex { version: 1, records };
        save_transactions(&fixture.store, &full).unwrap();
        let mut prepared = prepared(Instant::now()); prepared.nonce = 101;
        assert_eq!(recovery_admission(&full, &prepared, SCOPE, "new_order", "payment").unwrap_err(), "wallet_recovery_limit");
        let large_scope = format!("https://{}.example", "a".repeat(2032));
        assert_eq!(large_scope.len(), 2048);
        let mut large = TransactionIndex { version: 1, records: (0..99).map(|offset| {
            let mut record = saved_record(); record.nonce = u64::MAX - offset;
            record.order_id = format!("{offset:020}{}", "a".repeat(180));
            record.scope = large_scope.clone(); record.value_hex = format!("0x{:x}", u128::MAX); record
        }).collect() };
        validate_transactions(&large).unwrap();
        assert!(serde_json::to_vec(&large).unwrap().len() > TRANSACTION_MAX_BYTES);
        assert_eq!(save_transactions(&fixture.store, &large).unwrap_err(), "wallet_recovery_limit");
        large.records.pop();
        assert!(serde_json::to_vec(&large).unwrap().len() <= TRANSACTION_MAX_BYTES);
        save_transactions(&fixture.store, &large).unwrap();
        prepared.nonce = 1; prepared.value = u128::MAX;
        assert_eq!(recovery_admission(&large, &prepared, &large_scope, &"b".repeat(200), "payment").unwrap_err(), "wallet_recovery_limit");
        large.version = 2;
        assert_eq!(validate_transactions(&large).unwrap_err(), "wallet_recovery_invalid");
    }

    #[tokio::test]
    async fn fee_expiration_preserves_presign_semantics_without_persist_or_send() {
        let now = Instant::now();
        let prepared = prepared(now);
        let mut index = empty();
        let callbacks = Cell::new(0);
        let result = execute_recoverable(&mut index, &prepared, SCOPE, "order_1", "payment", || { callbacks.set(callbacks.get() + 1); ready(Ok((ADDRESS.into(), 7))) }, |_| { callbacks.set(callbacks.get() + 1); raw() }, |_| { callbacks.set(callbacks.get() + 1); Ok(()) }, |_| { callbacks.set(callbacks.get() + 1); ready(Ok("unused".into())) }, || prepared.deadline).await;
        assert_eq!(result.unwrap_err(), "wallet_fee_expired");
        assert_eq!(callbacks.get(), 0);
        assert!(index.records.is_empty());
    }
}

#[cfg(test)]
mod approval_tests {
    use super::*;
    use std::{cell::RefCell, collections::VecDeque, future::ready};

    const SCOPE: &str = "https://commerce.example";
    const TOKEN: &str = "0x5656565656565656565656565656565656565656";
    const SPENDER: &str = "0x1212121212121212121212121212121212121212";
    const OWNER: &str = "0x3434343434343434343434343434343434343434";
    const APPROVE: &str = "0x095ea7b300000000000000000000000012121212121212121212121212121212121212120000000000000000000000000000000000000000000000000000000000000064";
    const ALLOWANCE: &str = "0xdd62ed3e00000000000000000000000034343434343434343434343434343434343434340000000000000000000000001212121212121212121212121212121212121212";

    fn hash() -> String { format!("0x{}", "a".repeat(64)) }
    fn block_hash() -> String { format!("0x{}", "b".repeat(64)) }
    fn index() -> TransactionIndex {
        TransactionIndex { version: 1, records: vec![TransactionRecord {
            scope: SCOPE.into(), order_id: "order_1".into(), phase: "approval".into(), chain_id: 80002,
            from: OWNER.into(), nonce: 7, target: TOKEN.into(), value_hex: "0x0".into(),
            calldata_hash: "0x148f157a199fd784cdcea9c61339ea6ab04562ab590b1bcd05efb72d806b77f6".into(), transaction_hash: hash(), resolved: false, reverted: false, escrow_split: None,
        }] }
    }
    fn receipt() -> Value { json!({"transactionHash":hash(), "from":OWNER, "to":TOKEN, "blockNumber":"0x9", "blockHash":block_hash(), "status":"0x1"}) }
    fn replies() -> Vec<Result<Value, String>> {
        vec![Ok(json!("0x13882")), Ok(json!({"hash":hash(), "from":OWNER, "to":TOKEN, "value":"0x0", "nonce":"0x7", "input":APPROVE})), Ok(receipt()), Ok(json!({"number":"0x9", "hash":block_hash()})), Ok(json!("0x0000000000000000000000000000000000000000000000000000000000000064")), Ok(receipt())]
    }
    async fn inspect(index: &TransactionIndex, responses: Vec<Result<Value, String>>, current: &str) -> (Result<Value, String>, Vec<(&'static str, Value)>) {
        let queue = RefCell::new(VecDeque::from(responses));
        let calls = RefCell::new(Vec::new());
        let result = check_approval_with(index, SCOPE, "order_1", 80002, TOKEN, SPENDER, "100", APPROVE, OWNER, |method, params| {
            calls.borrow_mut().push((method, params));
            ready(queue.borrow_mut().pop_front().expect("unexpected RPC"))
        }, || Ok(current.into())).await;
        (result, calls.into_inner())
    }

    #[test]
    fn canonical_amount_and_abi_match_independent_viem_reference() {
        let input = approval_input(80002, TOKEN, SPENDER, "100", APPROVE).unwrap();
        assert_eq!(hex_encode(&input.data), APPROVE);
        assert_eq!(hex_encode(&keccak256(&input.data)), "0x148f157a199fd784cdcea9c61339ea6ab04562ab590b1bcd05efb72d806b77f6");
        for amount in ["0", "01", "+1", "-1", " 100", "100 ", "１00", "0x64", "340282366920938463463374607431768211456"] { assert!(approval_input(80002, TOKEN, SPENDER, amount, APPROVE).is_err()); }
        let max_data = format!("0x095ea7b3{}{}{}{:032x}", "0".repeat(24), &SPENDER[2..], "0".repeat(32), u128::MAX);
        let max = approval_input(80002, TOKEN, SPENDER, &u128::MAX.to_string(), &max_data).unwrap();
        assert_eq!(&max.amount[..16], &[0; 16]); assert_eq!(&max.amount[16..], &[0xff; 16]);
        for data in [APPROVE.replacen("095ea7b3", "deadbeef", 1), APPROVE.replacen("000000000000000000000000", "100000000000000000000000", 1), format!("{APPROVE}00"), APPROVE[..APPROVE.len()-2].into(), APPROVE.replacen("0x", "0X", 1)] { assert!(approval_input(80002, TOKEN, SPENDER, "100", &data).is_err()); }
        assert!(approval_input(80002, TOKEN, OWNER, "100", APPROVE).is_err());
        assert!(approval_input(250, TOKEN, SPENDER, "100", APPROVE).is_err());
    }

    #[tokio::test]
    async fn ready_uses_exact_read_only_allowance_call_and_full_uint256_comparison() {
        for allowance in [format!("0x{:064x}", 100), format!("0x{}", "f".repeat(64)), format!("0x1{}", "0".repeat(63))] {
            let mut responses = replies(); responses[4] = Ok(json!(allowance));
            let (result, calls) = inspect(&index(), responses, OWNER).await;
            assert_eq!(result.unwrap(), json!({"orderId":"order_1", "chainId":80002, "approvalHash":hash(), "status":"ready"}));
            assert_eq!(calls.iter().map(|call| call.0).collect::<Vec<_>>(), ["eth_chainId", "eth_getTransactionByHash", "eth_getTransactionReceipt", "eth_getBlockByNumber", "eth_call", "eth_getTransactionReceipt"]);
            assert_eq!(calls[4].1, json!([{"to":TOKEN, "data":ALLOWANCE}, "latest"]));
        }
    }

    #[tokio::test]
    async fn pending_failed_insufficient_and_missing_never_claim_ready() {
        let mut pending = replies(); pending[2] = Ok(Value::Null); pending.truncate(3);
        let (result, calls) = inspect(&index(), pending, OWNER).await;
        assert_eq!(result.unwrap()["status"], "pending"); assert_eq!(calls.len(), 3);
        let mut failed = replies(); failed[2].as_mut().unwrap()["status"] = json!("0x0"); failed.truncate(3);
        assert_eq!(inspect(&index(), failed, OWNER).await.0.unwrap()["status"], "failed");
        let mut insufficient = replies(); insufficient[4] = Ok(json!(format!("0x{:064x}", 99)));
        assert_eq!(inspect(&index(), insufficient, OWNER).await.0.unwrap()["status"], "insufficient");
        let (missing, calls) = inspect(&TransactionIndex { version: 1, records: vec![] }, vec![], OWNER).await;
        assert_eq!(missing.unwrap(), json!({"orderId":"order_1", "chainId":80002, "approvalHash":null, "status":"missing"})); assert!(calls.is_empty());
    }

    #[tokio::test]
    async fn payment_and_journal_binding_fail_before_any_rpc() {
        for field in ["payment", "chain", "target", "value", "digest", "duplicate"] {
            let mut journal = index();
            match field { "payment" => journal.records[0].phase = "payment".into(), "chain" => journal.records[0].chain_id = 1, "target" => journal.records[0].target = OWNER.into(), "value" => journal.records[0].value_hex = "0x1".into(), "digest" => journal.records[0].calldata_hash = format!("0x{}", "c".repeat(64)), _ => journal.records.push(index().records.remove(0)) }
            let (result, calls) = inspect(&journal, vec![], OWNER).await;
            assert!(result.is_err(), "{field}"); assert!(calls.is_empty());
        }
        for isolated in ["scope", "wallet", "order"] {
            let mut journal = index();
            match isolated { "scope" => journal.records[0].scope = "https://other.example".into(), "wallet" => journal.records[0].from = TOKEN.into(), _ => journal.records[0].order_id = "other".into() }
            let (result, calls) = inspect(&journal, vec![], OWNER).await;
            assert_eq!(result.unwrap()["status"], "missing"); assert!(calls.is_empty());
        }
    }

    #[tokio::test]
    async fn wrong_rpc_chain_and_transaction_identity_are_rejected() {
        let mut wrong_chain = replies(); wrong_chain[0] = Ok(json!("0x1"));
        assert!(inspect(&index(), wrong_chain, OWNER).await.0.is_err());
        for (field, value) in [("hash", json!(block_hash())), ("from", json!(TOKEN)), ("to", json!(OWNER)), ("value", json!("0x1")), ("nonce", json!("0x8")), ("nonce", json!("0x07")), ("input", json!("0x")), ("input", Value::Null)] {
            let mut responses = replies(); responses[1].as_mut().unwrap()[field] = value;
            let (result, calls) = inspect(&index(), responses, OWNER).await;
            assert!(result.is_err(), "{field}"); assert_eq!(calls.len(), 2);
        }
        let mut absent = replies(); absent[1] = Ok(Value::Null);
        assert!(inspect(&index(), absent, OWNER).await.0.is_err());
    }

    #[tokio::test]
    async fn receipt_fields_and_inclusion_block_must_match() {
        for (field, value) in [("transactionHash", json!(block_hash())), ("from", json!(TOKEN)), ("to", json!(OWNER)), ("blockHash", Value::Null), ("blockNumber", json!("0x09")), ("status", json!("0x2")), ("status", Value::Null)] {
            let mut responses = replies(); responses[2].as_mut().unwrap()[field] = value;
            assert!(inspect(&index(), responses, OWNER).await.0.is_err(), "{field}");
        }
        for (field, value) in [("hash", json!(hash())), ("number", json!("0xa")), ("hash", Value::Null)] {
            let mut responses = replies(); responses[3].as_mut().unwrap()[field] = value;
            assert!(inspect(&index(), responses, OWNER).await.0.is_err(), "block {field}");
        }
    }

    #[tokio::test]
    async fn allowance_is_exactly_32_bytes_without_prefix_or_width_fallback() {
        for value in [json!("0x64"), json!(format!("0x{}", "f".repeat(66))), json!(format!("0X{}", "0".repeat(64))), json!(format!("0x{} ", "0".repeat(64))), Value::Null, json!(100)] {
            let mut responses = replies(); responses[4] = Ok(value);
            assert!(inspect(&index(), responses, OWNER).await.0.is_err());
        }
    }

    #[tokio::test]
    async fn receipt_replacement_and_wallet_switch_after_reads_are_rejected() {
        for (field, value) in [("blockHash", json!(hash())), ("blockNumber", json!("0xa")), ("status", json!("0x0")), ("transactionHash", json!(block_hash()))] {
            let mut responses = replies(); responses[5].as_mut().unwrap()[field] = value;
            assert!(inspect(&index(), responses, OWNER).await.0.is_err());
        }
        let mut vanished = replies(); vanished[5] = Ok(Value::Null);
        assert!(inspect(&index(), vanished, OWNER).await.0.is_err());
        let (changed, calls) = inspect(&index(), replies(), TOKEN).await;
        assert_eq!(changed.unwrap_err(), "wallet_approval_mismatch"); assert_eq!(calls.len(), 6);
    }

    #[tokio::test]
    async fn rpc_failure_at_every_stage_is_unavailable_without_fallback() {
        for position in 0..6 {
            let mut responses = replies(); responses[position] = Err("offline".into());
            let (result, calls) = inspect(&index(), responses, OWNER).await;
            assert_eq!(result.unwrap_err(), "wallet_approval_unavailable"); assert_eq!(calls.len(), position + 1);
        }
    }
}

#[cfg(test)]
mod escrow_tests {
    use super::*;
    use crate::checkpoint::CheckpointStore;
    use std::{cell::Cell, future::ready, path::PathBuf};

    const SCOPE: &str = "https://commerce.example";
    const OWNER: &str = "0x3434343434343434343434343434343434343434";
    const TARGET: &str = "0x5656565656565656565656565656565656565656";
    const ID: &str = "00000000-0000-4000-8000-000000000001";
    const NEXT: &str = "00000000-0000-4000-8000-000000000002";
    fn phase(role: &str, action: &str, id: &str) -> String { format!("escrow:{role}:{action}:{id}") }
    fn word(value: u128) -> Vec<u8> { [vec![0; 16], value.to_be_bytes().to_vec()].concat() }
    fn data(selector: &str, tail: Vec<u8>) -> Vec<u8> { [hex_decode(selector).unwrap(), vec![0x11; 32], tail].concat() }
    fn prepared(data: Vec<u8>, nonce: u64) -> PreparedTransaction {
        PreparedTransaction { chain_id: 80002, endpoint: "https://frozen.invalid".into(), from: OWNER.into(), nonce, to: TARGET.into(), to_bytes: [0x56; 20], value: 0,
            data_hex: hex_encode(&data), data, fees: execution_fees(21000, 20_000_000_000, 2_000_000_000, 0).unwrap(), deadline: Instant::now() + CONFIRM_TTL }
    }
    fn record() -> TransactionRecord { transaction_record(&prepared(data("f08ef6cb", vec![]), 7), SCOPE, "order_1", &phase("buyer", "dispute", ID), format!("0x{}", "a".repeat(64))).unwrap() }
    fn index() -> TransactionIndex { TransactionIndex { version: 1, records: vec![record()] } }
    fn detail(record: &TransactionRecord, status: &str) -> Value {
        let (role, action) = escrow_phase(&record.phase).unwrap();
        json!({"order":{"id":record.order_id,"chainId":record.chain_id},"physicalEscrow":{"contractAddress":record.target},"escrowSubmissions":[{"actorRole":role,"action":action,"transactionHash":record.transaction_hash,"status":status}]})
    }
    struct Fixture { directory: PathBuf, store: CheckpointStore }
    impl Fixture {
        fn new() -> Self { let directory = std::env::temp_dir().join(format!("hub-wallet-escrow-{}", uuid::Uuid::new_v4())); let store = CheckpointStore::test(directory.clone(), [37; 32]); Self { directory, store } }
    }
    impl Drop for Fixture { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.directory); } }

    #[test]
    fn goods_escrow_actions_use_the_new_contract_selectors_and_exact_lengths() {
        // withdraw() takes no argument; every other action takes the 32-byte escrow id.
        let call = |selector: &str, withdraw: bool, extra: usize| -> Vec<u8> {
            if withdraw { [hex_decode(selector).unwrap(), vec![0; extra]].concat() } else { data(selector, vec![0; extra]) }
        };
        for (role, action, selector) in [("buyer","goods_confirm","797af627"),("buyer","goods_reclaim","96afb365"),("buyer","goods_release","67d42a8b"),("buyer","goods_withdraw","3ccfd60b"),
                                         ("seller","goods_release","67d42a8b"),("seller","goods_withdraw","3ccfd60b"),("seller","ship","93ef8d21"),("seller","refund_by_seller","6c5be2a8")] {
            let withdraw = action == "goods_withdraw";
            let phase = phase(role, action, ID);
            assert_eq!(escrow_role(&phase).unwrap(), role);
            assert!(escrow_data(&phase, 0, &call(selector, withdraw, 0)).unwrap().is_none(), "{action}");
            // a legacy selector, a wrong length and a value are all refused
            assert!(escrow_data(&phase, 0, &call("34539694", withdraw, 0)).is_err(), "{action}");
            assert!(escrow_data(&phase, 0, &call(selector, withdraw, 32)).is_err(), "{action}");
            assert!(escrow_data(&phase, 1, &call(selector, withdraw, 0)).is_err(), "{action}");
        }
        for bad in [phase("seller","goods_confirm",ID), phase("seller","goods_reclaim",ID), phase("buyer","ship",ID), phase("buyer","goods_dispute",ID)] { assert!(escrow_role(&bad).is_err(), "{bad}"); }
    }

    #[test]
    fn all_fourteen_role_actions_use_independent_selector_literals_and_strict_phase() {
        for (role, action, selector) in [("buyer","confirm","34539694"),("buyer","release","a42f2b0c"),("buyer","refund_unshipped","9006b145"),("buyer","dispute","f08ef6cb"),("buyer","propose_resolution","878d683d"),("buyer","accept_resolution","2739489e"),("buyer","finalize_expired_dispute","9d63a591"),("seller","ship","93ef8d21"),("seller","release","a42f2b0c"),("seller","refund_by_seller","6c5be2a8"),("seller","dispute","f08ef6cb"),("seller","propose_resolution","878d683d"),("seller","accept_resolution","2739489e"),("seller","finalize_expired_dispute","9d63a591")] {
            let tail = match action { "propose_resolution" => [word(0), word(100)].concat(), "accept_resolution" => [word(40), word(60), word(u64::MAX as u128), vec![0x22; 32]].concat(), _ => vec![] };
            let phase = phase(role, action, ID);
            assert_eq!(escrow_role(&phase).unwrap(), role);
            escrow_data(&phase, 0, &data(selector, tail)).unwrap();
        }
        for bad in [phase("buyer","ship",ID),phase("seller","confirm",ID),phase("buyer","resolve",ID),phase("Buyer","dispute",ID),format!("{}:extra",phase("buyer","dispute",ID)),phase("buyer","dispute","00000000-0000-1000-8000-000000000001"),phase("buyer","dispute","00000000-0000-4000-7000-000000000001"),phase("buyer","dispute","00000000-0000-4000-c000-000000000001")] { assert!(escrow_role(&bad).is_err(), "{bad}"); }
        for variant in ["8000","9000","a000","b000"] { escrow_role(&phase("buyer","dispute",&format!("00000000-0000-4000-{variant}-000000000001"))).unwrap(); }
    }

    #[test]
    fn abi_size_selector_uint_widths_and_actual_split_are_checked() {
        let propose = phase("buyer", "propose_resolution", ID);
        assert_eq!(escrow_data(&propose, 0, &data("878d683d", [word(3),word(7)].concat())).unwrap(), Some(["3".into(),"7".into()]));
        escrow_data(&propose, 0, &data("878d683d", [word(u128::MAX),word(0)].concat())).unwrap();
        for split in [[word(0),word(0)].concat(), [word(u128::MAX),word(1)].concat()] { assert!(escrow_data(&propose, 0, &data("878d683d",split)).is_err()); }
        let good = data("878d683d",[word(3),word(7)].concat());
        for bad in [vec![],good[..99].to_vec(),[good.clone(),vec![0]].concat(),data("2739489e",[word(3),word(7)].concat())] { assert!(escrow_data(&propose,0,&bad).is_err()); }
        assert!(escrow_data(&propose,1,&good).is_err());
        let mut wide = good; wide[36] = 1; assert!(escrow_data(&propose,0,&wide).is_err());
        let accept = phase("seller","accept_resolution",ID);
        let mut wide_version = data("2739489e",[word(3),word(7),word(u64::MAX as u128),vec![0x22;32]].concat());
        escrow_data(&accept,0,&wide_version).unwrap(); wide_version[123] = 1; assert!(escrow_data(&accept,0,&wide_version).is_err());
        for pair in [["01","1"],["-1","1"],["0","0"],[" 0","1"]] { assert!(validate_escrow_split(&pair.map(String::from)).is_err()); }
    }

    #[test]
    fn legacy_serialization_defaults_and_escrow_pending_shapes_remain_compatible() {
        let legacy = transaction_record(&prepared(vec![],7),SCOPE,"order_1","payment",format!("0x{}","a".repeat(64))).unwrap();
        let encoded = serde_json::to_value(&legacy).unwrap(); assert_eq!(encoded.as_object().unwrap().len(),10);
        let loaded: TransactionRecord = serde_json::from_value(encoded).unwrap(); assert!(!loaded.resolved && loaded.escrow_split.is_none());
        let phase = phase("buyer","propose_resolution",ID);
        let proposal = transaction_record(&prepared(data("878d683d",[word(3),word(7)].concat()),8),SCOPE,"order_1",&phase,format!("0x{}","b".repeat(64))).unwrap();
        let journal = TransactionIndex { version:1, records:vec![proposal] };
        assert_eq!(escrow_pending_value(&journal,SCOPE,"order_1",OWNER).unwrap(),json!({"orderId":"order_1","operations":[{"phase":phase,"role":"buyer","action":"propose_resolution","chainId":80002,"transactionHash":format!("0x{}","b".repeat(64)),"extra":{"buyerAmountAtomic":"3","sellerAmountAtomic":"7"}}]}));
        assert_eq!(escrow_pending_value(&journal,"https://other.example","order_1",OWNER).unwrap()["operations"],json!([]));
        assert_eq!(escrow_pending_value(&journal,SCOPE,"other",OWNER).unwrap()["operations"],json!([]));
        assert_eq!(escrow_pending_value(&journal,SCOPE,"order_1",TARGET).unwrap()["operations"],json!([]));
        let mut legacy = loaded; legacy.resolved=true; assert!(!escrow_record_valid(&legacy));
        legacy.resolved=false; legacy.escrow_split=Some(["0".into(),"1".into()]); assert!(!escrow_record_valid(&legacy));
    }

    #[test]
    fn unresolved_order_blocks_cross_role_action_and_resolved_history_keeps_nonce_and_phase() {
        let mut journal = index();
        let next_phase=phase("seller","ship",NEXT);
        let mut next = prepared(data("93ef8d21",vec![]),8);
        assert_eq!(recovery_admission(&journal,&next,SCOPE,"order_1",&next_phase).unwrap_err(),"wallet_recovery_pending");
        journal.records.push(transaction_record(&next,SCOPE,"order_1",&next_phase,format!("0x{}","b".repeat(64))).unwrap());
        assert!(validate_transactions(&journal).is_err()); journal.records.pop();
        journal.records[0].resolved=true;
        recovery_admission(&journal,&next,SCOPE,"order_1",&next_phase).unwrap();
        next.nonce=7; assert_eq!(recovery_admission(&journal,&next,SCOPE,"order_1",&next_phase).unwrap_err(),"wallet_recovery_pending");
        let old=prepared(data("f08ef6cb",vec![]),8);
        assert_eq!(recovery_admission(&journal,&old,SCOPE,"order_1",&phase("buyer","dispute",ID)).unwrap_err(),"wallet_recovery_pending");
        assert_eq!(escrow_pending_value(&journal,SCOPE,"order_1",OWNER).unwrap()["operations"],json!([]));
    }

    #[tokio::test]
    async fn confirmed_finish_saves_before_return_and_fresh_uuid_can_repeat_after_restart() {
        let fixture=Fixture::new();
        let initial_phase=phase("buyer","propose_resolution",ID);
        let proposal=transaction_record(&prepared(data("878d683d",[word(3),word(7)].concat()),7),SCOPE,"order_1",&initial_phase,format!("0x{}","a".repeat(64))).unwrap();
        let mut journal=TransactionIndex{version:1,records:vec![proposal]}; save_transactions(&fixture.store,&journal).unwrap();
        let current_phase=journal.records[0].phase.clone(); let proof=detail(&journal.records[0],"confirmed");
        for _ in 0..2 {
            let result=finish_escrow_with(&mut journal,SCOPE,"order_1",&current_phase,OWNER,||ready(Ok(proof.clone())),||Ok(OWNER.into()),|index|save_transactions(&fixture.store,index)).await.unwrap();
            assert_eq!(result,json!({"orderId":"order_1","phase":current_phase,"transactionHash":format!("0x{}","a".repeat(64)),"resolved":true}));
            assert!(load_transactions(&fixture.store).unwrap().records[0].resolved);
        }
        let reopened=CheckpointStore::test(fixture.directory.clone(),[37;32]); let journal=load_transactions(&reopened).unwrap();
        recovery_admission(&journal,&prepared(data("878d683d",[word(4),word(6)].concat()),8),SCOPE,"order_1",&phase("buyer","propose_resolution",NEXT)).unwrap();
        assert_eq!(journal.records.len(),1); assert_eq!(journal.records[0].nonce,7);
    }

    #[tokio::test]
    async fn missing_submitted_failed_and_callback_errors_never_resolve_or_claim_safe_retry() {
        for status in ["missing","submitted","failed","callback"] {
            let mut journal=index(); let current_phase=journal.records[0].phase.clone(); let mut proof=detail(&journal.records[0],status);
            if status=="missing" { proof["escrowSubmissions"]=json!([]); }
            let saves=Cell::new(0);
            let result=finish_escrow_with(&mut journal,SCOPE,"order_1",&current_phase,OWNER,||ready(if status=="callback" { Err("wallet_escrow_not_confirmed".into()) } else { Ok(proof) }),||Ok(OWNER.into()),|_|{saves.set(saves.get()+1);Ok(())}).await;
            assert_eq!(result.unwrap_err(),if status=="callback" {"wallet_escrow_unavailable"} else {"wallet_escrow_not_confirmed"});
            assert_eq!(saves.get(),0); assert!(!journal.records[0].resolved);
        }
    }

    #[tokio::test]
    async fn identity_duplicates_wallet_change_and_save_failure_reject_even_resolved_records() {
        for mutation in ["order","chain","contract","role","action","duplicate","contradictory","hash","status","wallet","save"] {
            let mut journal=index(); let current_phase=journal.records[0].phase.clone(); let mut proof=detail(&journal.records[0],"confirmed");
            match mutation {
                "order"=>proof["order"]["id"]=json!("other"), "chain"=>proof["order"]["chainId"]=json!(1), "contract"=>proof["physicalEscrow"]["contractAddress"]=json!(OWNER),
                "role"=>proof["escrowSubmissions"][0]["actorRole"]=json!("seller"), "action"=>proof["escrowSubmissions"][0]["action"]=json!("ship"),
                "duplicate"|"contradictory"=>{let mut duplicate=proof["escrowSubmissions"][0].clone();if mutation=="contradictory"{duplicate["status"]=json!("failed");}proof["escrowSubmissions"].as_array_mut().unwrap().push(duplicate);},
                "hash"=>proof["escrowSubmissions"][0]["transactionHash"]=json!("0x1"), "status"=>proof["escrowSubmissions"][0]["status"]=json!("dropped"), _=>{}
            }
            let saves=Cell::new(0);
            let result=finish_escrow_with(&mut journal,SCOPE,"order_1",&current_phase,OWNER,||ready(Ok(proof)),||Ok(if mutation=="wallet"{TARGET}else{OWNER}.into()),|_|{saves.set(saves.get()+1);if mutation=="save"{Err("disk".into())}else{Ok(())}}).await;
            assert!(result.is_err(),"{mutation}"); assert!(!journal.records[0].resolved); assert_eq!(saves.get(),usize::from(mutation=="save"));
        }
        let mut journal=index(); journal.records[0].resolved=true; let current_phase=journal.records[0].phase.clone(); let proof=detail(&journal.records[0],"failed");
        assert_eq!(finish_escrow_with(&mut journal,SCOPE,"order_1",&current_phase,OWNER,||ready(Ok(proof)),||Ok(OWNER.into()),|_|Ok(())).await.unwrap_err(),"wallet_escrow_not_confirmed");
        let callbacks=Cell::new(0); let wrong=phase("seller","ship",NEXT);
        assert!(finish_escrow_with(&mut journal,SCOPE,"order_1",&wrong,OWNER,||{callbacks.set(callbacks.get()+1);ready(Ok(json!({})))},||Ok(OWNER.into()),|_|Ok(())).await.is_err()); assert_eq!(callbacks.get(),0);
    }

    #[test]
    fn goods_escrow_actions_confirm_against_the_rows_commerce_returns() {
        // Commerce lists goods actions under its own names; the wallet phase uses goods_*.
        for (role, wallet_action, commerce_action, selector) in [("seller","ship","ship","93ef8d21"),("buyer","goods_confirm","confirm","797af627"),("buyer","goods_reclaim","refund_unshipped","96afb365"),
                                                                 ("seller","goods_release","release","67d42a8b"),("buyer","goods_withdraw","withdraw","3ccfd60b"),("seller","refund_by_seller","refund_by_seller","6c5be2a8")] {
            let withdraw = wallet_action == "goods_withdraw";
            let body = if withdraw { hex_decode(selector).unwrap() } else { data(selector, vec![]) };
            let record = transaction_record(&prepared(body, 7), SCOPE, "order_1", &phase(role, wallet_action, ID), format!("0x{}", "a".repeat(64))).unwrap();
            let row = |action: &str, status: &str| json!({"order":{"id":"order_1","chainId":80002},"physicalEscrow":{"contractAddress":record.target},
                "escrowSubmissions":[{"actorRole":role,"action":action,"transactionHash":record.transaction_hash,"status":status}]});
            assert!(escrow_confirmation(&record, &row(commerce_action, "confirmed")).is_ok(), "{wallet_action}");
            assert_eq!(escrow_confirmation(&record, &row(commerce_action, "submitted")).unwrap_err(), "wallet_escrow_not_confirmed");
            if wallet_action != commerce_action { assert_eq!(escrow_confirmation(&record, &row(wallet_action, "confirmed")).unwrap_err(), "wallet_escrow_mismatch"); }
        }
    }

    #[test]
    fn malformed_optional_metadata_is_rejected_and_missing_history_cannot_resolve() {
        let fixture=Fixture::new();
        let valid=index();
        for (key,value) in [("resolved",json!("yes")),("escrow_split",json!(["0","1"])),("value_hex",json!("0x1")),("phase",json!("escrow:buyer:dispute:00000000-0000-4000-c000-000000000001"))] {
            let mut encoded=serde_json::to_value(&valid).unwrap(); encoded["records"][0][key]=value;
            fixture.store.save(TRANSACTION_INDEX_ID,&encoded).unwrap(); assert!(load_transactions(&fixture.store).is_err());
        }
        let mut proof=detail(&valid.records[0],"confirmed");
        proof["escrowSubmissions"]=json!([]);
        assert_eq!(escrow_confirmation(&valid.records[0],&proof).unwrap_err(),"wallet_escrow_not_confirmed");
        proof["escrowSubmissions"]=json!((0..21).map(|_|detail(&valid.records[0],"confirmed")["escrowSubmissions"][0].clone()).collect::<Vec<_>>());
        assert_eq!(escrow_confirmation(&valid.records[0],&proof).unwrap_err(),"wallet_escrow_mismatch");
    }

    #[test]
    fn future_resolved_bytes_are_reserved_before_send_including_existing_unresolved() {
        let mut first=record(); let before=serde_json::to_vec(&first).unwrap().len(); first.resolved=true;
        assert_eq!(serde_json::to_vec(&first).unwrap().len()-before,b",\"resolved\":true".len());
        for existing_unresolved in [false,true] {
            let large_scope=format!("https://{}.example","a".repeat(2032));
            let mut journal=TransactionIndex{version:1,records:(0..98).map(|offset|{let mut record=transaction_record(&prepared(vec![],u64::MAX-offset),&large_scope,&format!("{offset:020}{}","a".repeat(180)),"payment",format!("0x{}","a".repeat(64))).unwrap();record.value_hex=format!("0x{:x}",u128::MAX);record}).collect()};
            if existing_unresolved {
                journal.records[0].scope="https://small.example".into();
                let mut prior=record(); prior.nonce=0; journal.records.push(prior);
            }
            let candidate=prepared(if existing_unresolved {vec![]}else{data("f08ef6cb",vec![])},1);
            let candidate_phase=if existing_unresolved {"payment".into()}else{phase("buyer","dispute",NEXT)};
            let order="b".repeat(200); let base_scope="https://a.example";
            let record=transaction_record(&candidate,base_scope,&order,&candidate_phase,format!("0x{}","a".repeat(64))).unwrap();
            let prospective=serde_json::to_vec(&journal).unwrap().len()+serde_json::to_vec(&record).unwrap().len()+1;
            let target_bytes=TRANSACTION_MAX_BYTES-15; assert!(prospective<target_bytes);
            let scope=format!("https://{}.example","a".repeat(1+target_bytes-prospective));assert!(scope.len()<=2048);
            assert_eq!(recovery_admission(&journal,&candidate,&scope,&order,&candidate_phase).unwrap_err(),"wallet_recovery_limit");
            journal.records.push(transaction_record(&candidate,&scope,&order,&candidate_phase,format!("0x{}","a".repeat(64))).unwrap());
            assert_eq!(serde_json::to_vec(&journal).unwrap().len(),target_bytes);
            let fixture=Fixture::new(); save_transactions(&fixture.store,&journal).unwrap();
        }
    }
}

#[cfg(test)]
mod escrow_failure_tests {
    use super::*;
    use crate::checkpoint::CheckpointStore;
    use std::{cell::{Cell,RefCell},collections::VecDeque,future::ready,path::PathBuf};
    const SCOPE:&str="https://commerce.example";
    const OWNER:&str="0x3434343434343434343434343434343434343434";
    const TARGET:&str="0x5656565656565656565656565656565656565656";
    const PHASE:&str="escrow:buyer:dispute:00000000-0000-4000-8000-000000000001";
    const NEXT:&str="escrow:buyer:dispute:00000000-0000-4000-8000-000000000002";
    fn hash(ch:&str)->String{format!("0x{}",ch.repeat(64))}
    fn calldata()->Vec<u8>{[vec![0xf0,0x8e,0xf6,0xcb],vec![0x11;32]].concat()}
    fn prepared(nonce:u64)->PreparedTransaction{PreparedTransaction{chain_id:80002,endpoint:"https://frozen.invalid".into(),from:OWNER.into(),nonce,to:TARGET.into(),to_bytes:[0x56;20],value:0,data_hex:hex_encode(&calldata()),data:calldata(),fees:execution_fees(21000,20_000_000_000,2_000_000_000,0).unwrap(),deadline:Instant::now()+CONFIRM_TTL}}
    fn index()->TransactionIndex{TransactionIndex{version:1,records:vec![transaction_record(&prepared(7),SCOPE,"order_1",PHASE,hash("a")).unwrap()]}}
    fn detail(status:&str)->Value{json!({"order":{"id":"order_1","chainId":80002},"physicalEscrow":{"contractAddress":TARGET},"escrowSubmissions":[{"actorRole":"buyer","action":"dispute","transactionHash":hash("a"),"status":status}]})}
    fn receipt()->Value{json!({"transactionHash":hash("a"),"from":OWNER,"to":TARGET,"status":"0x0","blockNumber":"0x9","blockHash":hash("b"),"transactionIndex":"0x0"})}
    fn block()->Value{json!({"number":"0x9","hash":hash("b"),"transactions":[hash("a")]})}
    fn replies()->Vec<Result<Value,String>>{let head=json!({"number":"0xa","hash":hash("c")});vec![Ok(json!("0x13882")),Ok(json!({"hash":hash("a"),"from":OWNER,"to":TARGET,"value":"0x0","nonce":"0x7","input":hex_encode(&calldata())})),Ok(receipt()),Ok(block()),Ok(head.clone()),Ok(head.clone()),Ok(receipt()),Ok(block()),Ok(head.clone()),Ok(head),Ok(json!("0x13882"))]}
    async fn inspect(journal:&mut TransactionIndex,responses:Vec<Result<Value,String>>,body:Result<Value,String>,wallet:&str,save_failure:bool)->(Result<Value,String>,Vec<(&'static str,Value)>,usize,usize){
        let queue=RefCell::new(VecDeque::from(responses));let calls=RefCell::new(Vec::new());let saves=Cell::new(0);let reads=Cell::new(0);
        let result=check_escrow_failure_with(journal,SCOPE,"order_1",PHASE,OWNER,||{reads.set(reads.get()+1);ready(body)},|method,params|{calls.borrow_mut().push((method,params));ready(queue.borrow_mut().pop_front().expect("unexpected RPC"))},||Ok(wallet.into()),|_|{saves.set(saves.get()+1);if save_failure{Err("disk".into())}else{Ok(())}}).await;
        (result,calls.into_inner(),saves.get(),reads.get())
    }
    struct Fixture{directory:PathBuf,store:CheckpointStore}
    impl Fixture{fn new()->Self{let directory=std::env::temp_dir().join(format!("hub-wallet-revert-{}",uuid::Uuid::new_v4()));let store=CheckpointStore::test(directory.clone(),[41;32]);Self{directory,store}}}
    impl Drop for Fixture{fn drop(&mut self){let _=std::fs::remove_dir_all(&self.directory);}}

    #[tokio::test]
    async fn finalized_status_zero_is_read_only_and_reinspection_checks_all_evidence(){
        let mut journal=index();
        for progress in [false,true]{
            let mut responses=replies();if progress{responses[8]=Ok(json!({"number":"0xb","hash":hash("d")}));responses[9]=responses[8].clone();}
            let(result,calls,saves,reads)=inspect(&mut journal,responses,Ok(detail("failed")),OWNER,false).await;
            assert_eq!(result.unwrap(),json!({"orderId":"order_1","phase":PHASE,"transactionHash":hash("a"),"status":"reverted"}));
            assert_eq!((calls.len(),saves,reads),(11,1,1));assert!(journal.records[0].resolved&&journal.records[0].reverted);
            assert_eq!(calls[4].1,json!(["finalized",false]));assert_eq!(calls[8].1,json!(["finalized",false]));
            assert!(calls.iter().all(|call|matches!(call.0,"eth_chainId"|"eth_getTransactionByHash"|"eth_getTransactionReceipt"|"eth_getBlockByNumber")));
        }
    }

    #[tokio::test]
    async fn equal_height_finality_must_match_inclusion_in_both_reads(){
        for conflict in [0,1,2]{
            let mut responses=replies();let head=json!({"number":"0x9","hash":hash("b")});
            for position in [4,5,8,9]{responses[position]=Ok(head.clone());}
            if conflict==1{responses[4].as_mut().unwrap()["hash"]=json!(hash("c"));responses[5]=responses[4].clone();}
            if conflict==2{responses[8].as_mut().unwrap()["hash"]=json!(hash("c"));responses[9]=responses[8].clone();}
            let mut journal=index();let(result,_,saves,_)=inspect(&mut journal,responses,Ok(detail("failed")),OWNER,false).await;
            assert_eq!(result.is_ok(),conflict==0);assert_eq!(saves,usize::from(conflict==0));
        }
    }

    #[tokio::test]
    async fn callback_confirmed_identity_duplicates_and_positive_resolution_block_before_rpc(){
        for variant in ["confirmed","duplicate","order","chain","contract","callback","resolved"]{
            let mut journal=index();let mut body=detail("failed");
            match variant{"confirmed"=>body=detail("confirmed"),"duplicate"=>{let row=body["escrowSubmissions"][0].clone();body["escrowSubmissions"].as_array_mut().unwrap().push(row);},"order"=>body["order"]["id"]=json!("other"),"chain"=>body["order"]["chainId"]=json!(1),"contract"=>body["physicalEscrow"]["contractAddress"]=json!(OWNER),"resolved"=>journal.records[0].resolved=true,_=>{}}
            let(result,calls,saves,reads)=inspect(&mut journal,vec![],if variant=="callback"{Err("wallet_escrow_not_confirmed".into())}else{Ok(body)},OWNER,false).await;
            assert_eq!(result.unwrap_err(),if variant=="callback"{"wallet_escrow_unavailable"}else{"wallet_escrow_mismatch"});assert!(calls.is_empty());assert_eq!(saves,0);assert_eq!(reads,usize::from(variant!="resolved"));assert!(!journal.records[0].reverted);
        }
        let mut body=detail("submitted");body["escrowSubmissions"]=json!([]);
        assert!(inspect(&mut index(),replies(),Ok(body),OWNER,false).await.0.is_ok());
    }

    #[tokio::test]
    async fn null_status_one_unfinalized_and_malformed_fields_never_release_operation(){
        for(position,field,value)in[(2,"",Value::Null),(2,"status",json!("0x1")),(2,"status",json!("0x00")),(2,"transactionIndex",json!("0x10000000000000000")),(4,"",Value::Null),(4,"number",json!("0x8")),(4,"number",json!("0x0a")),(4,"hash",Value::Null),(5,"hash",json!(hash("d")))]{
            let mut responses=replies();if field.is_empty(){responses[position]=Ok(value);}else{responses[position].as_mut().unwrap()[field]=value;}
            let mut journal=index();let(result,_,saves,_)=inspect(&mut journal,responses,Ok(detail("failed")),OWNER,false).await;assert!(result.is_err());assert_eq!(saves,0);assert!(!journal.records[0].resolved);
        }
        let mut responses=replies();responses[4]=Ok(json!({"number":"0x9","hash":hash("c")}));responses[5]=responses[4].clone();
        assert!(inspect(&mut index(),responses,Ok(detail("failed")),OWNER,false).await.0.is_err());
    }

    #[tokio::test]
    async fn exact_transaction_hash_address_value_nonce_input_and_phase_are_required(){
        for(field,value)in[("hash",json!(hash("b"))),("from",json!(TARGET)),("to",json!(OWNER)),("value",json!("0x1")),("nonce",json!("0x8")),("nonce",json!("0x07")),("input",json!("0x")),("input",Value::Null)]{
            let mut responses=replies();responses[1].as_mut().unwrap()[field]=value;let mut journal=index();let(result,_,saves,_)=inspect(&mut journal,responses,Ok(detail("failed")),OWNER,false).await;assert!(result.is_err(),"{field}");assert_eq!(saves,0);
        }
        let mut journal=index();journal.records[0].phase="escrow:buyer:confirm:00000000-0000-4000-8000-000000000001".into();let body=json!({"order":{"id":"order_1","chainId":80002},"physicalEscrow":{"contractAddress":TARGET},"escrowSubmissions":[]});
        assert!(check_escrow_failure_with(&mut journal,SCOPE,"order_1","escrow:buyer:confirm:00000000-0000-4000-8000-000000000001",OWNER,||ready(Ok(body)),{let queue=RefCell::new(VecDeque::from(replies()));move|_,_|ready(queue.borrow_mut().pop_front().unwrap())},||Ok(OWNER.into()),|_|Ok(())).await.is_err());
    }

    #[test]
    fn inclusion_index_hash_array_and_u64_boundaries_are_checked_without_overflow(){
        let journal=index();let record=&journal.records[0];let inclusion=failure_receipt(record,&receipt()).unwrap();
        for bad in [json!({"number":"0x9","hash":hash("b"),"transactions":[]}),json!({"number":"0x9","hash":hash("b"),"transactions":[hash("c")]}),json!({"number":"0x9","hash":hash("b"),"transactions":[hash("a"),hash("a")]}),json!({"number":"0x9","hash":hash("b"),"transactions":[{"hash":hash("a")}]}),json!({"number":"0x9","hash":hash("b"),"transactions":vec![hash("a");MAX_BLOCK_TRANSACTIONS+1]})]{assert!(failure_block(record,&inclusion,&bad).is_err());}
        for index in ["0x1","0x2710","0xffffffffffffffff"]{let mut value=receipt();value["transactionIndex"]=json!(index);if let Ok(inclusion)=failure_receipt(record,&value){assert!(failure_block(record,&inclusion,&block()).is_err());}}
        let mut receipt=receipt();receipt["blockNumber"]=json!("0xffffffffffffffff");assert_eq!(failure_receipt(record,&receipt).unwrap().number,u64::MAX);
        assert_eq!(failure_header(&json!({"number":"0xffffffffffffffff","hash":hash("b")})).unwrap().0,u64::MAX);
    }

    #[tokio::test]
    async fn reread_receipt_inclusion_finality_and_chain_changes_are_blocked(){
        for(position,field,value)in[(6,"",Value::Null),(8,"",Value::Null),(9,"",Value::Null),(6,"status",json!("0x1")),(6,"blockHash",json!(hash("c"))),(6,"transactionIndex",json!("0x1")),(6,"transactionHash",json!(hash("b"))),(7,"hash",json!(hash("c"))),(7,"transactions",json!([hash("c")])),(8,"number",json!("0x9")),(8,"hash",json!(hash("d"))),(9,"hash",json!(hash("d"))),(10,"",json!("0x1"))]{
            let mut responses=replies();if field.is_empty(){responses[position]=Ok(value);}else{responses[position].as_mut().unwrap()[field]=value;}
            let mut journal=index();let(result,_,saves,_)=inspect(&mut journal,responses,Ok(detail("failed")),OWNER,false).await;assert!(result.is_err(),"{position}/{field}");assert_eq!(saves,0);assert!(!journal.records[0].reverted);
        }
    }

    #[tokio::test]
    async fn rpc_failure_each_stage_wallet_switch_and_save_failure_keep_flags(){
        for position in 0..11{let mut responses=replies();responses[position]=Err("unsupported".into());let mut journal=index();let(result,calls,saves,_)=inspect(&mut journal,responses,Ok(detail("failed")),OWNER,false).await;assert_eq!(result.unwrap_err(),"wallet_escrow_unavailable");assert_eq!(calls.len(),position+1);assert_eq!(saves,0);assert!(!journal.records[0].resolved);}
        for save_failure in [false,true]{let mut journal=index();let(result,_,saves,_)=inspect(&mut journal,replies(),Ok(detail("failed")),if save_failure{OWNER}else{TARGET},save_failure).await;assert!(result.is_err());assert_eq!(saves,usize::from(save_failure));assert!(!journal.records[0].resolved&&!journal.records[0].reverted);}
    }

    #[tokio::test]
    async fn durable_history_reopens_and_new_uuid_only_is_allowed_positive_finish_is_blocked(){
        let fixture=Fixture::new();let mut journal=index();let queue=RefCell::new(VecDeque::from(replies()));
        check_escrow_failure_with(&mut journal,SCOPE,"order_1",PHASE,OWNER,||ready(Ok(detail("failed"))),|_,_|ready(queue.borrow_mut().pop_front().unwrap()),||Ok(OWNER.into()),|index|save_transactions(&fixture.store,index)).await.unwrap();
        let reopened=CheckpointStore::test(fixture.directory.clone(),[41;32]);let mut journal=load_transactions(&reopened).unwrap();
        assert_eq!(escrow_history_value(&journal,SCOPE,"order_1",OWNER).unwrap(),json!({"orderId":"order_1","verifiedReverted":[{"phase":PHASE,"role":"buyer","action":"dispute","chainId":80002,"transactionHash":hash("a"),"extra":{}}]}));
        for(scope,order,owner)in[("https://other.example","order_1",OWNER),(SCOPE,"other",OWNER),(SCOPE,"order_1",TARGET)]{assert_eq!(escrow_history_value(&journal,scope,order,owner).unwrap()["verifiedReverted"],json!([]));}
        recovery_admission(&journal,&prepared(8),SCOPE,"order_1",NEXT).unwrap();assert!(recovery_admission(&journal,&prepared(7),SCOPE,"order_1",NEXT).is_err());assert!(recovery_admission(&journal,&prepared(8),SCOPE,"order_1",PHASE).is_err());
        let callbacks=Cell::new(0);let result=finish_escrow_with(&mut journal,SCOPE,"order_1",PHASE,OWNER,||{callbacks.set(callbacks.get()+1);ready(Ok(detail("confirmed")))},||Ok(OWNER.into()),|_|Ok(())).await;
        assert_eq!(result.unwrap_err(),"wallet_escrow_reverted");assert_eq!(callbacks.get(),0);assert_eq!(journal.records.len(),1);
    }

    #[test]
    fn old_schema_invalid_reverted_flags_and_two_flag_capacity_are_closed(){
        let mut journal=index();let old=serde_json::to_value(&journal).unwrap();assert!(old["records"][0].get("reverted").is_none());let loaded:TransactionIndex=serde_json::from_value(old).unwrap();assert!(!loaded.records[0].reverted);
        journal.records[0].reverted=true;assert!(validate_transactions(&journal).is_err());journal.records[0].resolved=true;validate_transactions(&journal).unwrap();
        journal.records[0].phase="payment".into();assert!(validate_transactions(&journal).is_err());
        let initial=serde_json::to_vec(&index()).unwrap().len();let mut resolved=index();resolved.records[0].resolved=true;resolved.records[0].reverted=true;assert_eq!(serde_json::to_vec(&resolved).unwrap().len()-initial,32);
        let scope=format!("https://{}.example","a".repeat(2032));let mut journal=TransactionIndex{version:1,records:(0..98).map(|offset|{let mut record=transaction_record(&prepared(u64::MAX-offset),&scope,&format!("{offset:020}{}","a".repeat(180)),"payment",hash("a")).unwrap();record.value_hex=format!("0x{:x}",u128::MAX);record}).collect()};
        let candidate=prepared(1);let order="b".repeat(200);let base=transaction_record(&candidate,"https://a.example",&order,NEXT,hash("a")).unwrap();let prospective=serde_json::to_vec(&journal).unwrap().len()+serde_json::to_vec(&base).unwrap().len()+1;let target=TRANSACTION_MAX_BYTES-31;
        assert!(prospective<target);let candidate_scope=format!("https://{}.example","a".repeat(1+target-prospective));assert_eq!(recovery_admission(&journal,&candidate,&candidate_scope,&order,NEXT).unwrap_err(),"wallet_recovery_limit");
        journal.records.push(transaction_record(&candidate,&candidate_scope,&order,NEXT,hash("a")).unwrap());assert_eq!(serde_json::to_vec(&journal).unwrap().len(),target);
    }
}

#[cfg(test)]
mod refund_tests {
    use super::*;
    use crate::checkpoint::CheckpointStore;
    use std::{cell::Cell,future::ready,path::PathBuf};
    const SCOPE:&str="https://commerce.example";
    const OWNER:&str="0x3434343434343434343434343434343434343434";
    const BUYER:&str="0x7878787878787878787878787878787878787878";
    const TOKEN:&str="0x5656565656565656565656565656565656565656";
    const QUOTE:&str="00000000-0000-4000-8000-000000000001";
    const PHASE:&str="refund:00000000-0000-4000-8000-000000000001";
    const NEXT:&str="refund:00000000-0000-4000-8000-000000000002";
    fn hash()->String{format!("0x{}","a".repeat(64))}
    fn transfer()->Vec<u8>{hex_decode(&format!("a9059cbb{}{}{:064x}","0".repeat(24),&BUYER[2..],90)).unwrap()}
    fn prepared(erc20:bool,nonce:u64)->PreparedTransaction{let data=if erc20{transfer()}else{vec![]};PreparedTransaction{chain_id:80002,endpoint:"https://frozen.invalid".into(),from:OWNER.into(),nonce,to:if erc20{TOKEN}else{BUYER}.into(),to_bytes:if erc20{[0x56;20]}else{[0x78;20]},value:if erc20{0}else{90},data_hex:hex_encode(&data),data,fees:execution_fees(21000,20_000_000_000,2_000_000_000,90).unwrap(),deadline:Instant::now()+CONFIRM_TTL}}
    fn index(erc20:bool)->TransactionIndex{TransactionIndex{version:1,records:vec![transaction_record(&prepared(erc20,7),SCOPE,"order_1",PHASE,hash()).unwrap()]}}
    fn detail(erc20:bool)->Value{json!({"order":{"id":"order_1","chainId":80002,"payoutWallet":OWNER,"buyerWallet":BUYER,"assetKind":if erc20{"erc20"}else{"native"},"tokenContract":if erc20{json!(TOKEN)}else{Value::Null}},"physicalEscrow":null,"refunds":[{"id":"refund_1","status":"submitted","amountAtomic":"100","sellerRefundTransactionHash":hash()}],"refundAttempts":[{"refundId":"refund_1","role":"seller","transactionHash":hash(),"status":"confirmed"}]})}
    struct Fixture{directory:PathBuf,store:CheckpointStore}
    impl Fixture{fn new()->Self{let directory=std::env::temp_dir().join(format!("hub-wallet-refund-{}",uuid::Uuid::new_v4()));let store=CheckpointStore::test(directory.clone(),[43;32]);Self{directory,store}}}
    impl Drop for Fixture{fn drop(&mut self){let _=std::fs::remove_dir_all(&self.directory);}}

    #[test]
    fn native_and_exact_erc20_transfer_validate_before_signing(){
        assert_eq!(refund_quote_id(PHASE).unwrap(),QUOTE);refund_data(u128::MAX,&[]).unwrap();refund_data(0,&transfer()).unwrap();
        assert!(refund_data(0,&[]).is_err());assert!(refund_data(1,&transfer()).is_err());
        for position in [0,4,36]{let mut data=transfer();data[position]=1;assert!(refund_data(0,&data).is_err());}
        let mut zero=transfer();zero[52..68].fill(0);assert!(refund_data(0,&zero).is_err());
        assert!(refund_data(0,&transfer()[..67]).is_err());assert!(refund_data(0,&[transfer(),vec![0]].concat()).is_err());
        for phase in ["refund:00000000-0000-1000-8000-000000000001","refund:00000000-0000-4000-c000-000000000001","refund:00000000-0000-4000-8000-000000000001:more","refund:FFFFFFFF-FFFF-4FFF-8FFF-FFFFFFFFFFFF"]{assert!(refund_quote_id(phase).is_err());}
    }

    #[test]
    fn pending_metadata_and_legacy_flags_remain_strict_and_scoped(){
        let mut journal=index(false);validate_transactions(&journal).unwrap();
        assert_eq!(refund_pending_value(&journal,SCOPE,"order_1",OWNER).unwrap(),json!({"orderId":"order_1","operations":[{"phase":PHASE,"quoteId":QUOTE,"chainId":80002,"transactionHash":hash()}]}));
        for(scope,order,owner)in[("https://other.example","order_1",OWNER),(SCOPE,"other",OWNER),(SCOPE,"order_1",TOKEN)]{assert_eq!(refund_pending_value(&journal,scope,order,owner).unwrap()["operations"],json!([]));}
        let encoded=serde_json::to_value(&journal.records[0]).unwrap();assert_eq!(encoded.as_object().unwrap().len(),10);
        journal.records[0].resolved=true;validate_transactions(&journal).unwrap();assert_eq!(refund_pending_value(&journal,SCOPE,"order_1",OWNER).unwrap()["operations"],json!([]));
        journal.records[0].reverted=true;assert!(validate_transactions(&journal).is_err());journal.records[0].reverted=false;journal.records[0].escrow_split=Some(["1".into(),"1".into()]);assert!(validate_transactions(&journal).is_err());
    }

    #[tokio::test]
    async fn save_before_broadcast_lost_response_and_write_failure_never_resend(){
        for save_failure in [false,true]{let fixture=Fixture::new();let mut journal=TransactionIndex{version:1,records:vec![]};let prepared=prepared(false,7);let now=Instant::now();let sends=Cell::new(0);let signs=Cell::new(0);
            let result=execute_recoverable(&mut journal,&prepared,SCOPE,"order_1",PHASE,||ready(Ok((OWNER.into(),7))),|_|{signs.set(signs.get()+1);vec![2,1]},|index|if save_failure{Err("disk".into())}else{save_transactions(&fixture.store,index)},|raw|{sends.set(sends.get()+1);let saved=load_transactions(&fixture.store).unwrap();assert_eq!(saved.records[0].transaction_hash,hex_encode(&keccak256(&raw)));ready(Err("rpc_unreachable".into()))},||now).await;
            assert!(result.is_err());assert_eq!(signs.get(),1);assert_eq!(sends.get(),usize::from(!save_failure));
            if !save_failure{let reopened=CheckpointStore::test(fixture.directory.clone(),[43;32]);let journal=load_transactions(&reopened).unwrap();assert!(recovery_admission(&journal,&prepared,SCOPE,"order_1",PHASE).is_err());assert!(refund_pending_value(&journal,SCOPE,"order_1",OWNER).unwrap()["operations"][0]["transactionHash"].is_string());}
        }
    }

    #[test]
    fn unresolved_refund_and_escrow_block_each_other_but_resolved_history_keeps_nonce(){
        let mut journal=index(false);let mut escrow=prepared(true,8);escrow.value=0;escrow.data=[vec![0xf0,0x8e,0xf6,0xcb],vec![0x11;32]].concat();escrow.data_hex=hex_encode(&escrow.data);
        let phase="escrow:buyer:dispute:00000000-0000-4000-8000-000000000003";
        assert_eq!(recovery_admission(&journal,&escrow,SCOPE,"order_1",phase).unwrap_err(),"wallet_recovery_pending");
        let other=transaction_record(&escrow,SCOPE,"order_1",phase,format!("0x{}","b".repeat(64))).unwrap();journal.records.push(other);assert!(validate_transactions(&journal).is_err());journal.records.remove(0);
        assert_eq!(recovery_admission(&journal,&prepared(false,9),SCOPE,"order_1",NEXT).unwrap_err(),"wallet_recovery_pending");
        journal.records[0].resolved=true;recovery_admission(&journal,&prepared(false,9),SCOPE,"order_1",NEXT).unwrap();
        let mut journal=index(false);journal.records[0].resolved=true;assert!(recovery_admission(&journal,&prepared(false,7),SCOPE,"order_1",NEXT).is_err());assert!(recovery_admission(&journal,&prepared(false,8),SCOPE,"order_1",PHASE).is_err());
    }

    #[tokio::test]
    async fn seller_transfer_confirmed_with_fee_pending_is_durable_and_idempotent(){
        for erc20 in [false,true]{let fixture=Fixture::new();let mut journal=index(erc20);save_transactions(&fixture.store,&journal).unwrap();
            for _ in 0..2{let result=finish_refund_with(&mut journal,SCOPE,"order_1",PHASE,OWNER,||ready(Ok(detail(erc20))),||Ok(OWNER.into()),|index|save_transactions(&fixture.store,index)).await.unwrap();assert_eq!(result,json!({"orderId":"order_1","phase":PHASE,"transactionHash":hash(),"resolved":true,"sellerTransferConfirmed":true}));assert!(load_transactions(&fixture.store).unwrap().records[0].resolved);}
            let reopened=CheckpointStore::test(fixture.directory.clone(),[43;32]);let journal=load_transactions(&reopened).unwrap();recovery_admission(&journal,&prepared(erc20,8),SCOPE,"order_1",NEXT).unwrap();assert_eq!(journal.records.len(),1);
        }
    }

    #[tokio::test]
    async fn missing_submitted_rejected_callback_and_changed_wallet_never_resolve(){
        for variant in ["missing","submitted","rejected","refund_rejected","callback","wallet","save"]{let mut journal=index(false);let mut body=detail(false);
            match variant{"missing"=>{body["refunds"]=json!([]);body["refundAttempts"]=json!([]);},"submitted"|"rejected"=>body["refundAttempts"][0]["status"]=json!(variant),"refund_rejected"=>body["refunds"][0]["status"]=json!("rejected"),_=>{}}
            let saves=Cell::new(0);let result=finish_refund_with(&mut journal,SCOPE,"order_1",PHASE,OWNER,||ready(if variant=="callback"{Err("wallet_refund_not_confirmed".into())}else{Ok(body)}),||Ok(if variant=="wallet"{TOKEN}else{OWNER}.into()),|_|{saves.set(saves.get()+1);if variant=="save"{Err("disk".into())}else{Ok(())}}).await;
            assert_eq!(result.unwrap_err(),match variant{"callback"|"save"=>"wallet_refund_unavailable","wallet"=>"wallet_refund_mismatch",_=>"wallet_refund_not_confirmed"});assert_eq!(saves.get(),usize::from(variant=="save"));assert!(!journal.records[0].resolved);
        }
    }

    #[test]
    fn order_asset_hash_amount_roles_duplicates_and_limits_are_fail_closed(){
        for erc20 in [false,true]{for variant in ["order","chain","seller","target","escrow","amount","duplicate_refund","duplicate_attempt","role","hash","oversized_refunds","oversized_attempts","malformed","missing_escrow"]{let journal=index(erc20);let mut body=detail(erc20);
            match variant{"order"=>body["order"]["id"]=json!("other"),"chain"=>body["order"]["chainId"]=json!(1),"seller"=>body["order"]["payoutWallet"]=json!(BUYER),"target"=>{body["order"][if erc20{"tokenContract"}else{"buyerWallet"}]=json!(OWNER);},"escrow"=>body["physicalEscrow"]=json!({}),"amount"=>body["refunds"][0]["amountAtomic"]=json!("00"),"duplicate_refund"=>{let row=body["refunds"][0].clone();body["refunds"].as_array_mut().unwrap().push(row);},"duplicate_attempt"=>{let row=body["refundAttempts"][0].clone();body["refundAttempts"].as_array_mut().unwrap().push(row);},"role"=>body["refundAttempts"][0]["role"]=json!("hub_fee"),"hash"=>body["refundAttempts"][0]["transactionHash"]=json!("0x1"),"oversized_refunds"=>{let row=body["refunds"][0].clone();body["refunds"]=json!(vec![row;101]);},"oversized_attempts"=>{let row=body["refundAttempts"][0].clone();body["refundAttempts"]=json!(vec![row;101]);},"malformed"=>body["refundAttempts"][0]["refundId"]=json!("wrong/refund"),_=>{body.as_object_mut().unwrap().remove("physicalEscrow");}}
            assert!(refund_confirmation(&journal.records[0],&body).is_err(),"{erc20}/{variant}");
        }}
        let journal=index(false);let mut body=detail(false);body["refunds"][0]["amountAtomic"]=json!("89");assert!(refund_confirmation(&journal.records[0],&body).is_err());
        body["refunds"]=json!([]);body["refundAttempts"][0]["status"]=json!("invalid");assert_eq!(refund_confirmation(&journal.records[0],&body).unwrap_err(),"wallet_refund_mismatch");
    }

    #[test]
    fn refund_resolution_bytes_are_reserved_without_changing_legacy_or_escrow_budget(){
        assert_eq!(resolution_bytes(PHASE),16);assert_eq!(resolution_bytes("escrow:buyer:dispute:00000000-0000-4000-8000-000000000003"),32);assert_eq!(resolution_bytes("payment"),0);
        let initial=serde_json::to_vec(&index(false)).unwrap().len();let mut finished=index(false);finished.records[0].resolved=true;assert_eq!(serde_json::to_vec(&finished).unwrap().len()-initial,16);
        let large_scope=format!("https://{}.example","a".repeat(2032));let mut journal=TransactionIndex{version:1,records:(0..98).map(|offset|{let mut record=transaction_record(&prepared(false,u64::MAX-offset),&large_scope,&format!("{offset:020}{}","a".repeat(180)),"payment",hash()).unwrap();record.value_hex=format!("0x{:x}",u128::MAX);record}).collect()};
        let candidate=prepared(false,1);let order="b".repeat(200);let base=transaction_record(&candidate,"https://a.example",&order,NEXT,hash()).unwrap();let prospective=serde_json::to_vec(&journal).unwrap().len()+serde_json::to_vec(&base).unwrap().len()+1;let target=TRANSACTION_MAX_BYTES-15;assert!(prospective<target);let scope=format!("https://{}.example","a".repeat(1+target-prospective));assert!(scope.len()<=2048);
        assert_eq!(recovery_admission(&journal,&candidate,&scope,&order,NEXT).unwrap_err(),"wallet_recovery_limit");journal.records.push(transaction_record(&candidate,&scope,&order,NEXT,hash()).unwrap());assert_eq!(serde_json::to_vec(&journal).unwrap().len(),target);
    }
    #[tokio::test]
    async fn trusted_sender_and_quote_deadline_are_checked_before_signing(){
        let expected = Some(approval_hex::<20>(&json!(OWNER)).unwrap());
        refund_send_gate(None, OWNER, None, i64::MAX).unwrap();
        refund_send_gate(expected, OWNER, Some(100), 99).unwrap();
        let mixed = format!("0x{}", "aB".repeat(20));
        refund_send_gate(Some([0xab;20]), &mixed, None, 0).unwrap();
        assert_eq!(refund_send_gate(expected, BUYER, Some(100), 99).unwrap_err(), "wallet_fee_stale");
        for now in [100,101,i64::MAX] { assert_eq!(refund_send_gate(expected, OWNER, Some(100), now).unwrap_err(), "wallet_fee_expired"); }
        for sender in ["0X3434343434343434343434343434343434343434", " 0x3434343434343434343434343434343434343434", "0x34", "0xＧ434343434343434343434343434343434343434"] { assert!(approval_hex::<20>(&json!(sender)).is_err()); }
        for changed in [false,true] {
            let mut journal=TransactionIndex{version:1,records:vec![]};let prepared=prepared(false,7);let signs=Cell::new(0);let sends=Cell::new(0);let saves=Cell::new(0);let now=Instant::now();
            let result=execute_recoverable(&mut journal,&prepared,SCOPE,"order_1",PHASE,||async {
                // The injected postapproval RPC completes after expiry or with a changed wallet.
                refund_send_gate(expected,if changed{BUYER}else{OWNER},Some(100),if changed{99}else{100})?;
                Ok((OWNER.into(),7))
            },|_|{signs.set(signs.get()+1);vec![2,1]},|_|{saves.set(saves.get()+1);Ok(())},|_|{sends.set(sends.get()+1);ready(Ok(hash()))},||now).await;
            // Shared execution normalizes read errors before any signing.
            assert_eq!(result.unwrap_err(),"wallet_fee_unavailable");
            assert_eq!((signs.get(),saves.get(),sends.get()),(0,0,0));assert!(journal.records.is_empty());
        }

    }

}

#[cfg(test)]
#[path = "desktop_wallet_network_tests.rs"]
mod network_tests;

#[cfg(test)]
mod voucher_sequence_tests {
    use super::*;

    fn word_u(value: u128) -> Vec<u8> {
        let mut w = vec![0u8; 16];
        w.extend_from_slice(&value.to_be_bytes());
        w
    }

    /// The typed-data digest of a channel voucher equals keccak(0x1901 || domainSeparator || structHash)
    /// built by hand exactly as ApiPaymentChannelV2 (OpenZeppelin EIP712) does.
    #[test]
    fn a_channel_voucher_digest_matches_the_contract_construction() {
        let contract = "0xa5e4707344b624a7217b7814da1b3611bf4b4559";
        let id = format!("0x{}", "ab".repeat(32));
        let typed = json!({
            "types": {
                "EIP712Domain": [
                    { "name": "name", "type": "string" }, { "name": "version", "type": "string" },
                    { "name": "chainId", "type": "uint256" }, { "name": "verifyingContract", "type": "address" }
                ],
                "Voucher": [ { "name": "channelId", "type": "bytes32" }, { "name": "cumulativeAmount", "type": "uint256" } ]
            },
            "primaryType": "Voucher",
            "domain": { "name": "ApiPaymentChannel", "version": "1", "chainId": 43113, "verifyingContract": contract },
            "message": { "channelId": id, "cumulativeAmount": "2500" }
        });
        let mut domain = keccak256(b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)").to_vec();
        domain.extend(keccak256(b"ApiPaymentChannel"));
        domain.extend(keccak256(b"1"));
        domain.extend(word_u(43113));
        let mut addr = vec![0u8; 12];
        addr.extend((0..20).map(|i| u8::from_str_radix(&contract[2 + 2 * i..4 + 2 * i], 16).unwrap()));
        domain.extend(addr);
        let mut voucher = keccak256(b"Voucher(bytes32 channelId,uint256 cumulativeAmount)").to_vec();
        voucher.extend(vec![0xab; 32]);
        voucher.extend(word_u(2500));
        let mut input = vec![0x19, 0x01];
        input.extend(keccak256(&domain));
        input.extend(keccak256(&voucher));
        assert_eq!(typed_data_digest(&typed).unwrap(), keccak256(&input));
    }

    #[test]
    fn a_sequence_confirmation_lists_every_following_call() {
        let rest = vec![("0x1111111111111111111111111111111111111111".to_owned(), "0xdeadbeef".to_owned())];
        let detail = sequence_detail("first", &rest).unwrap();
        assert!(detail.starts_with("first") && detail.contains("続く取引 2 / 2") && detail.contains("0xdeadbeef") && detail.contains("0x1111111111111111111111111111111111111111"));
        assert_eq!(sequence_detail("only", &[]).unwrap(), "only");
        let huge = vec![("0x1".to_owned(), "a".repeat(MAX_CONFIRM_DETAIL_BYTES))];
        assert!(sequence_detail("x", &huge).is_err());
    }
}

#[cfg(test)]
mod prebroadcast_tests {
    use super::*;
    use std::{cell::{Cell, RefCell}, future::ready};

    const ADDRESS: &str = "0x1111111111111111111111111111111111111111";

    fn prepared(now: Instant) -> PreparedTransaction {
        PreparedTransaction { chain_id: 43113, endpoint: "https://frozen.invalid".into(), from: ADDRESS.into(), nonce: 7,
            to: ADDRESS.into(), to_bytes: [0x11; 20], value: 0, data_hex: "0x1234".into(), data: vec![0x12, 0x34],
            fees: execution_fees(60_000, 25_000_000_000, 2_000_000_000, 0).unwrap(), deadline: now + CONFIRM_TTL }
    }
    fn raw() -> Vec<u8> { vec![0x02, 0xf1, 0x80, 0x01, 0x81, 0x80] }

    #[test]
    fn the_wallet_needs_the_full_gas_cap_and_below_it_nothing_is_sent() {
        let need = prepared(Instant::now()).fees.value_and_execution_cap;
        assert!(need > 0);
        assert_eq!(ensure_gas_covered(need - 1, need).unwrap_err(), "market_gas_insufficient");
        assert_eq!(ensure_gas_covered(0, need).unwrap_err(), "market_gas_insufficient");
        assert!(ensure_gas_covered(need, need).is_ok());
        assert!(ensure_gas_covered(need + 1, need).is_ok());
    }

    #[tokio::test]
    async fn the_hash_is_stored_before_the_broadcast_and_a_failed_store_sends_nothing() {
        let now = Instant::now();
        let prepared = prepared(now);
        let order = RefCell::new(Vec::<String>::new());
        let expected = hex_encode(&keccak256(&raw()));
        let result = execute_persisting(&prepared, || ready(Ok((ADDRESS.into(), 7))), |_| raw(), |hash| { order.borrow_mut().push(format!("store {hash}")); Ok(()) }, |bytes| {
            order.borrow_mut().push("broadcast".into());
            ready(Ok(hex_encode(&keccak256(&bytes))))
        }, || now).await;
        assert_eq!(result.unwrap(), expected);
        assert_eq!(*order.borrow(), vec![format!("store {expected}"), "broadcast".to_owned()]);
        // the record cannot be written: nothing leaves the device
        let sends = Cell::new(0);
        let result = execute_persisting(&prepared, || ready(Ok((ADDRESS.into(), 7))), |_| raw(), |_| Err("disk".into()), |_| { sends.set(sends.get() + 1); ready(Ok("unused".into())) }, || now).await;
        assert_eq!(result.unwrap_err(), "market_store_unavailable");
        assert_eq!(sends.get(), 0);
        // a node that answers with another hash is not believed
        let result = execute_persisting(&prepared, || ready(Ok((ADDRESS.into(), 7))), |_| raw(), |_| Ok(()), |_| ready(Ok(format!("0x{}", "f".repeat(64)))), || now).await;
        assert_eq!(result.unwrap_err(), "wallet_recovery_hash_mismatch");
    }

    #[tokio::test]
    async fn a_changed_wallet_or_nonce_stops_before_anything_is_stored() {
        let now = Instant::now();
        let prepared = prepared(now);
        let stored = Cell::new(0);
        let result = execute_persisting(&prepared, || ready(Ok((ADDRESS.into(), 8))), |_| raw(), |_| { stored.set(stored.get() + 1); Ok(()) }, |_| ready(Ok("unused".into())), || now).await;
        assert_eq!(result.unwrap_err(), "wallet_fee_stale");
        assert_eq!(stored.get(), 0);
    }
}
