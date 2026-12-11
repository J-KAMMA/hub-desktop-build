//! 端末ウォレットのソラナ。仕様: docs/hub-desktop-wallet/SOL_BTC.md。
//! 鍵は wallet_seed の24語から SLIP-0010（m/44'/501'/0'/0'）で端末の中で導く。
//! 取引は自前で組む（旧形式のメッセージ、SystemProgram の転送、SPL Token の transfer_checked、
//! 関連トークン口座の冪等な作成）。署名の前に、公開 RPC 2つで simulateTransaction を試し、
//! 残高の動きが画面に出した額どおりかを確かめる。違えば署名しない。外の dApp の任意の取引は扱わない。

use std::collections::BTreeMap;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::wallet_confirm::{dialog_text, Confirm};
use crate::wallet_net::{agree, format_units, json_rpc, parse_u64, Net};
use crate::wallet_seed::{seed_bytes, slip10_ed25519, SeedStore};

pub const SYSTEM_PROGRAM: &str = "11111111111111111111111111111111";
pub const TOKEN_PROGRAM: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
pub const TOKEN_2022_PROGRAM: &str = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";
pub const ASSOCIATED_TOKEN_PROGRAM: &str = "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL";
const FEE_PER_SIGNATURE: u64 = 5000;
const SOL_DECIMALS: u32 = 9;

pub type Pubkey = [u8; 32];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SolNet { Main, Devnet }

impl SolNet {
    pub fn mainnet(self) -> bool { self == SolNet::Main }
    fn endpoints(self) -> [&'static str; 2] {
        match self {
            SolNet::Main => ["https://api.mainnet-beta.solana.com", "https://solana-rpc.publicnode.com"],
            SolNet::Devnet => ["https://api.devnet.solana.com", "https://solana-devnet-rpc.publicnode.com"],
        }
    }
    pub fn label(self) -> &'static str { match self { SolNet::Main => "Solana", SolNet::Devnet => "Solana devnet（試験網）" } }
}

/// 試験網は開発者設定がオンのときだけ。
pub fn parse_net(name: Option<&str>, developer: bool) -> Result<SolNet, String> {
    match name {
        None | Some("main") | Some("mainnet") => Ok(SolNet::Main),
        Some("devnet") | Some("test") if developer => Ok(SolNet::Devnet),
        _ => Err("wallet_network_unsupported".into()),
    }
}

// ------------------------------------------------------------------ 鍵とアドレス

pub fn pubkey_from(text: &str) -> Result<Pubkey, String> {
    let bytes = bs58::decode(text.trim()).into_vec().map_err(|_| "wallet_params_invalid".to_owned())?;
    bytes.try_into().map_err(|_| "wallet_params_invalid".to_owned())
}

pub fn pubkey_text(key: &Pubkey) -> String { bs58::encode(key).into_string() }

fn signing_key(seed: &[u8]) -> Result<SigningKey, String> {
    let secret = slip10_ed25519(seed, &[44, 501, 0, 0])?;
    let bytes: [u8; 32] = secret.0.as_slice().try_into().map_err(|_| "wallet_derive_failed".to_owned())?;
    Ok(SigningKey::from_bytes(&bytes))
}

fn key_from(store: &dyn SeedStore) -> Result<SigningKey, String> {
    let seed = seed_bytes(store)?;
    signing_key(&seed.0)
}

pub fn address_of(key: &SigningKey) -> Pubkey { key.verifying_key().to_bytes() }

/// 書き出し用の鍵（Phantom・Solflare と同じ64バイト = 秘密32 + 公開32 の base58）。
/// 呼ぶのは wallet_transfer.rs の表示の口だけで、その前に OS の本人確認を通る。
pub(crate) fn keypair_base58(store: &dyn SeedStore) -> Result<zeroize::Zeroizing<String>, String> {
    use zeroize::Zeroize;
    let key = key_from(store)?;
    let mut bytes = [0u8; 64];
    bytes[..32].copy_from_slice(key.as_bytes());
    bytes[32..].copy_from_slice(&address_of(&key));
    let text = zeroize::Zeroizing::new(bs58::encode(&bytes).into_string());
    bytes.zeroize();
    Ok(text)
}

/// 曲線の上にない点（PDA になれる）か。
fn off_curve(bytes: &[u8; 32]) -> bool { ed25519_dalek::VerifyingKey::from_bytes(bytes).is_err() }

pub fn find_program_address(seeds: &[&[u8]], program: &Pubkey) -> Result<(Pubkey, u8), String> {
    for bump in (0u8..=255).rev() {
        let mut hasher = Sha256::new();
        for seed in seeds { hasher.update(seed); }
        hasher.update([bump]);
        hasher.update(program);
        hasher.update(b"ProgramDerivedAddress");
        let digest: [u8; 32] = hasher.finalize().into();
        if off_curve(&digest) { return Ok((digest, bump)); }
    }
    Err("wallet_derive_failed".into())
}

pub fn associated_token_address(owner: &Pubkey, mint: &Pubkey, token_program: &Pubkey) -> Result<Pubkey, String> {
    let ata_program = pubkey_from(ASSOCIATED_TOKEN_PROGRAM)?;
    Ok(find_program_address(&[owner, token_program, mint], &ata_program)?.0)
}

// ------------------------------------------------------------------ 取引の組み立て

#[derive(Clone, Debug)]
pub struct Ix { pub program: Pubkey, pub accounts: Vec<(Pubkey, bool, bool)>, pub data: Vec<u8> }

pub fn system_transfer(from: &Pubkey, to: &Pubkey, lamports: u64) -> Result<Ix, String> {
    let mut data = 2u32.to_le_bytes().to_vec();
    data.extend_from_slice(&lamports.to_le_bytes());
    Ok(Ix { program: pubkey_from(SYSTEM_PROGRAM)?, accounts: vec![(*from, true, true), (*to, false, true)], data })
}

/// 関連トークン口座の冪等な作成（既にあっても失敗しない）。
pub fn create_ata_idempotent(payer: &Pubkey, ata: &Pubkey, owner: &Pubkey, mint: &Pubkey, token_program: &Pubkey) -> Result<Ix, String> {
    Ok(Ix {
        program: pubkey_from(ASSOCIATED_TOKEN_PROGRAM)?,
        accounts: vec![(*payer, true, true), (*ata, false, true), (*owner, false, false), (*mint, false, false), (pubkey_from(SYSTEM_PROGRAM)?, false, false), (*token_program, false, false)],
        data: vec![1],
    })
}

pub fn transfer_checked(source: &Pubkey, mint: &Pubkey, dest: &Pubkey, authority: &Pubkey, amount: u64, decimals: u8, token_program: &Pubkey) -> Ix {
    let mut data = vec![12u8];
    data.extend_from_slice(&amount.to_le_bytes());
    data.push(decimals);
    Ix { program: *token_program, accounts: vec![(*source, false, true), (*mint, false, false), (*dest, false, true), (*authority, true, false)], data }
}

fn compact_u16(mut value: usize, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 { out.push(byte); return; }
        out.push(byte | 0x80);
    }
}

/// 旧形式（legacy）のメッセージ。手数料を払う人（署名者）が先頭。
pub fn compile_message(payer: &Pubkey, ixs: &[Ix], blockhash: &[u8; 32]) -> Vec<u8> {
    let mut metas: Vec<(Pubkey, bool, bool)> = vec![(*payer, true, true)];
    let mut touch = |key: Pubkey, signer: bool, writable: bool| {
        if let Some(meta) = metas.iter_mut().find(|m| m.0 == key) { meta.1 |= signer; meta.2 |= writable; } else { metas.push((key, signer, writable)); }
    };
    for ix in ixs {
        for (key, signer, writable) in &ix.accounts { touch(*key, *signer, *writable); }
        touch(ix.program, false, false);
    }
    let group = |m: &(Pubkey, bool, bool)| match (m.1, m.2) { (true, true) => 0, (true, false) => 1, (false, true) => 2, (false, false) => 3 };
    metas.sort_by_key(group);
    let signers = metas.iter().filter(|m| m.1).count() as u8;
    let readonly_signed = metas.iter().filter(|m| m.1 && !m.2).count() as u8;
    let readonly_unsigned = metas.iter().filter(|m| !m.1 && !m.2).count() as u8;
    let mut out = vec![signers, readonly_signed, readonly_unsigned];
    compact_u16(metas.len(), &mut out);
    for meta in &metas { out.extend_from_slice(&meta.0); }
    out.extend_from_slice(blockhash);
    compact_u16(ixs.len(), &mut out);
    for ix in ixs {
        let index = |key: &Pubkey| metas.iter().position(|m| &m.0 == key).unwrap_or(0) as u8;
        out.push(index(&ix.program));
        compact_u16(ix.accounts.len(), &mut out);
        for (key, _, _) in &ix.accounts { out.push(index(key)); }
        compact_u16(ix.data.len(), &mut out);
        out.extend_from_slice(&ix.data);
    }
    out
}

pub fn wire_transaction(signatures: &[[u8; 64]], message: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    compact_u16(signatures.len(), &mut out);
    for signature in signatures { out.extend_from_slice(signature); }
    out.extend_from_slice(message);
    out
}

// ------------------------------------------------------------------ 読み取り

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snap { pub lamports: u64, pub owner: String, pub data: Vec<u8>, pub executable: bool }

fn parse_snap(value: &Value) -> Result<Option<Snap>, String> {
    if value.is_null() { return Ok(None); }
    let data = value.get("data").and_then(Value::as_array).and_then(|d| d.first()).and_then(Value::as_str).ok_or("rpc_bad_response")?;
    Ok(Some(Snap {
        lamports: value.get("lamports").and_then(Value::as_u64).ok_or("rpc_bad_response")?,
        owner: value.get("owner").and_then(Value::as_str).ok_or("rpc_bad_response")?.to_owned(),
        data: B64.decode(data).map_err(|_| "rpc_bad_response".to_owned())?,
        // 実行可能（プログラム）の印。RPC が付けなければ偽として扱い、持ち主のローダーでも別に見る。
        executable: value.get("executable").and_then(Value::as_bool).unwrap_or(false),
    }))
}

fn parse_snaps(values: &Value) -> Result<Vec<Option<Snap>>, String> {
    values.as_array().ok_or("rpc_bad_response")?.iter().map(parse_snap).collect()
}

async fn accounts<N: Net>(net: &N, endpoint: &str, keys: &[Pubkey]) -> Result<Vec<Option<Snap>>, String> {
    let list: Vec<String> = keys.iter().map(pubkey_text).collect();
    let result = json_rpc(net, endpoint, "getMultipleAccounts", json!([list, {"encoding": "base64", "commitment": "confirmed"}])).await?;
    let snaps = parse_snaps(result.get("value").ok_or("rpc_bad_response")?)?;
    if snaps.len() != keys.len() { return Err("rpc_bad_response".into()); }
    Ok(snaps)
}

fn known_symbol(mint: &str) -> Option<&'static str> {
    match mint {
        "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v" => Some("USDC"),
        "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB" => Some("USDT"),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct TokenBalance { mint: String, amount: u64, decimals: u8 }

async fn token_balances_at<N: Net>(net: &N, endpoint: &str, owner: &str) -> Result<Vec<TokenBalance>, String> {
    let mut sums: BTreeMap<String, (u64, u8)> = BTreeMap::new();
    for program in [TOKEN_PROGRAM, TOKEN_2022_PROGRAM] {
        let result = json_rpc(net, endpoint, "getTokenAccountsByOwner",
            json!([owner, {"programId": program}, {"encoding": "jsonParsed", "commitment": "finalized"}])).await?;
        for item in result.get("value").and_then(Value::as_array).ok_or("rpc_bad_response")? {
            let info = item.get("account").and_then(|a| a.get("data")).and_then(|d| d.get("parsed")).and_then(|p| p.get("info")).ok_or("rpc_bad_response")?;
            let mint = info.get("mint").and_then(Value::as_str).ok_or("rpc_bad_response")?;
            let amount = parse_u64(info.get("tokenAmount").and_then(|t| t.get("amount")).and_then(Value::as_str).ok_or("rpc_bad_response")?)?;
            let decimals = info.get("tokenAmount").and_then(|t| t.get("decimals")).and_then(Value::as_u64).and_then(|d| u8::try_from(d).ok()).ok_or("rpc_bad_response")?;
            let entry = sums.entry(mint.to_owned()).or_insert((0, decimals));
            entry.0 = entry.0.checked_add(amount).ok_or("rpc_bad_response")?;
        }
    }
    Ok(sums.into_iter().filter(|(_, (amount, _))| *amount > 0).map(|(mint, (amount, decimals))| TokenBalance { mint, amount, decimals }).collect())
}

pub fn account(store: &dyn SeedStore) -> Result<Value, String> {
    Ok(json!({ "address": pubkey_text(&address_of(&key_from(store)?)) }))
}

pub async fn balances<N: Net>(net: &N, store: &dyn SeedStore, sol: SolNet) -> Result<Value, String> {
    let owner = pubkey_text(&address_of(&key_from(store)?));
    let [first, second] = sol.endpoints();
    let lamports = |endpoint: &'static str| {
        let owner = owner.clone();
        async move {
            let result = json_rpc(net, endpoint, "getBalance", json!([owner, {"commitment": "finalized"}])).await?;
            result.get("value").and_then(Value::as_u64).ok_or_else(|| "rpc_bad_response".to_owned())
        }
    };
    let lamports = agree(lamports(first).await, lamports(second).await)?;
    let tokens = agree(token_balances_at(net, first, &owner).await, token_balances_at(net, second, &owner).await)?;
    Ok(json!({
        "sol": lamports.to_string(),
        "tokens": tokens.iter().map(|t| {
            let mut item = json!({"mint": t.mint, "amount": t.amount.to_string(), "decimals": t.decimals});
            if let Some(symbol) = known_symbol(&t.mint) { item["symbol"] = json!(symbol); }
            item
        }).collect::<Vec<_>>(),
    }))
}

async fn history_at<N: Net>(net: &N, endpoint: &str, owner: &str) -> Result<Vec<(String, u64, bool, u64)>, String> {
    let result = json_rpc(net, endpoint, "getSignaturesForAddress", json!([owner, {"limit": 20, "commitment": "finalized"}])).await?;
    result.as_array().ok_or("rpc_bad_response")?.iter().map(|item| Ok((
        item.get("signature").and_then(Value::as_str).ok_or("rpc_bad_response")?.to_owned(),
        item.get("slot").and_then(Value::as_u64).ok_or("rpc_bad_response")?,
        !item.get("err").map_or(true, Value::is_null),
        item.get("blockTime").and_then(Value::as_u64).unwrap_or(0),
    ))).collect()
}

pub async fn history<N: Net>(net: &N, store: &dyn SeedStore, sol: SolNet) -> Result<Value, String> {
    let owner = pubkey_text(&address_of(&key_from(store)?));
    let [first, second] = sol.endpoints();
    let items = agree(history_at(net, first, &owner).await, history_at(net, second, &owner).await)?;
    Ok(Value::Array(items.into_iter().map(|(signature, slot, failed, time)| json!({"signature": signature, "slot": slot, "failed": failed, "time": time})).collect()))
}

// ------------------------------------------------------------------ 送る

#[derive(Clone, Debug)]
enum Kind {
    Sol,
    Spl { mint: Pubkey, token_program: Pubkey, decimals: u8, source_ata: Pubkey, dest_ata: Pubkey, create_ata: bool, dest_owner: Pubkey },
}

#[derive(Debug, PartialEq, Eq)]
pub struct Effects { pub created_rent: u64, pub fee: u64 }

fn token_amount(snap: &Option<Snap>) -> Result<u64, String> {
    match snap {
        None => Ok(0),
        Some(s) if s.data.len() >= 72 => Ok(u64::from_le_bytes(s.data[64..72].try_into().unwrap_or([0; 8]))),
        Some(_) => Err("wallet_sol_simulation_mismatch".into()),
    }
}

fn lamports(snap: &Option<Snap>) -> u64 { snap.as_ref().map_or(0, |s| s.lamports) }

/// 試した結果（post）が、試す前（pre）から見て画面に出した額どおりの動きかを確かめる。
/// `pre`/`post` の並びは SOL が [送り主, 宛先]、トークンが [送り主, 送り元の関連口座, 宛先の関連口座]。
/// 送り主の SOL の減りは「額 + 口座作成費」か、それに手数料を足した額（RPC により手数料が試した結果に入る・入らないがある）。
fn check_effects(kind: &Kind, amount: u64, pre: &[Option<Snap>], post: &[Option<Snap>]) -> Result<Effects, String> {
    let bad = || "wallet_sol_simulation_mismatch".to_owned();
    if pre.len() != post.len() { return Err(bad()); }
    let sol_out = lamports(&pre[0]).checked_sub(lamports(&post[0])).ok_or_else(bad)?;
    match kind {
        Kind::Sol => {
            if post[1].is_none() || lamports(&post[1]).checked_sub(lamports(&pre[1])) != Some(amount) { return Err(bad()); }
            if sol_out != amount && sol_out != amount + FEE_PER_SIGNATURE { return Err(bad()); }
            Ok(Effects { created_rent: 0, fee: FEE_PER_SIGNATURE })
        }
        Kind::Spl { mint, create_ata, dest_owner, .. } => {
            let (src_pre, src_post) = (token_amount(&pre[1])?, token_amount(&post[1])?);
            let (dst_pre, dst_post) = (token_amount(&pre[2])?, token_amount(&post[2])?);
            if src_pre.checked_sub(src_post) != Some(amount) || dst_post.checked_sub(dst_pre) != Some(amount) { return Err(bad()); }
            let dest = post[2].as_ref().ok_or_else(bad)?;
            if dest.data.len() < 72 || dest.data[..32] != mint[..] || dest.data[32..64] != dest_owner[..] { return Err(bad()); }
            let created_rent = if *create_ata { dest.lamports } else { 0 };
            if sol_out != created_rent && sol_out != created_rent + FEE_PER_SIGNATURE { return Err(bad()); }
            Ok(Effects { created_rent, fee: FEE_PER_SIGNATURE })
        }
    }
}

async fn simulate_at<N: Net>(net: &N, endpoint: &str, tx_b64: &str, addresses: &[Pubkey]) -> Result<Vec<Option<Snap>>, String> {
    let list: Vec<String> = addresses.iter().map(pubkey_text).collect();
    let result = json_rpc(net, endpoint, "simulateTransaction", json!([tx_b64, {
        "encoding": "base64", "sigVerify": false, "replaceRecentBlockhash": true, "commitment": "confirmed",
        "accounts": {"encoding": "base64", "addresses": list},
    }])).await?;
    let value = result.get("value").ok_or("rpc_bad_response")?;
    if !value.get("err").map_or(true, Value::is_null) { return Err("wallet_sol_simulation_failed".into()); }
    let snaps = parse_snaps(value.get("accounts").ok_or("rpc_bad_response")?)?;
    if snaps.len() != addresses.len() { return Err("rpc_bad_response".into()); }
    Ok(snaps)
}

/// 送り先にしてはいけないアドレス（組み込みプログラム・焼却口・システム変数）。
const DENIED_DESTINATIONS: &[&str] = &[
    SYSTEM_PROGRAM, TOKEN_PROGRAM, TOKEN_2022_PROGRAM, ASSOCIATED_TOKEN_PROGRAM,
    "1nc1nerator11111111111111111111111111111111",
    "Stake11111111111111111111111111111111111111",
    "Vote111111111111111111111111111111111111111",
    "Config1111111111111111111111111111111111111",
    "BPFLoader1111111111111111111111111111111111",
    "BPFLoader2111111111111111111111111111111111",
    "BPFLoaderUpgradeab1e11111111111111111111111",
    "LoaderV411111111111111111111111111111111111",
    "NativeLoader1111111111111111111111111111111",
    "ComputeBudget111111111111111111111111111111",
    "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr",
    "Ed25519SigVerify111111111111111111111111111",
    "KeccakSecp256k11111111111111111111111111111",
];
/// 持ち主がこれらなら、そのアドレスはプログラム（コードの口座）。
const LOADER_OWNERS: &[&str] = &[
    "NativeLoader1111111111111111111111111111111",
    "BPFLoader1111111111111111111111111111111111",
    "BPFLoader2111111111111111111111111111111111",
    "BPFLoaderUpgradeab1e11111111111111111111111",
    "LoaderV411111111111111111111111111111111111",
];

fn denied_destination(text: &str) -> bool { DENIED_DESTINATIONS.contains(&text) || text.starts_with("Sysvar") }

/// 送り先の口座の、RPC どうしで食い違わない部分（残高は含めない）。
#[derive(Debug, PartialEq, Eq)]
struct DestInfo { exists: bool, executable: bool, owner: String, token_mint: Option<Pubkey>, token_owner: Option<Pubkey> }

async fn destination_at<N: Net>(net: &N, endpoint: &str, to: &Pubkey) -> Result<DestInfo, String> {
    let snap = accounts(net, endpoint, &[*to]).await?.into_iter().next().flatten();
    Ok(match snap {
        None => DestInfo { exists: false, executable: false, owner: String::new(), token_mint: None, token_owner: None },
        Some(s) => {
            let token = s.data.len() >= 72 && (s.owner == TOKEN_PROGRAM || s.owner == TOKEN_2022_PROGRAM);
            DestInfo {
                exists: true, executable: s.executable,
                token_mint: token.then(|| s.data[..32].try_into().unwrap_or([0; 32])),
                token_owner: token.then(|| s.data[32..64].try_into().unwrap_or([0; 32])),
                owner: s.owner,
            }
        }
    })
}

/// プログラム・実行可能な口座・組み込みアドレスへは送らない。両方の RPC で読んで一致したものだけ返す。
async fn destination<N: Net>(net: &N, endpoints: [&str; 2], to_text: &str, to: &Pubkey) -> Result<DestInfo, String> {
    if denied_destination(to_text) { return Err("wallet_sol_destination_refused".into()); }
    let info = agree(destination_at(net, endpoints[0], to).await, destination_at(net, endpoints[1], to).await)?;
    if info.executable || LOADER_OWNERS.contains(&info.owner.as_str()) { return Err("wallet_sol_destination_refused".into()); }
    Ok(info)
}

async fn mint_info<N: Net>(net: &N, endpoint: &str, mint: &Pubkey) -> Result<(String, u8), String> {
    let snaps = accounts(net, endpoint, &[*mint]).await?;
    let snap = snaps.into_iter().next().flatten().ok_or("wallet_sol_mint_unknown")?;
    if snap.owner != TOKEN_PROGRAM && snap.owner != TOKEN_2022_PROGRAM { return Err("wallet_sol_mint_unknown".into()); }
    if snap.data.len() < 82 { return Err("wallet_sol_mint_unknown".into()); }
    Ok((snap.owner, snap.data[44]))
}

/// 送金。署名の前に、確認ダイアログで承認されることと、2つの RPC の試し実行が画面の額どおりであることが要る。
/// `amount` は最小単位（lamports またはトークンの最小単位）の10進文字列。
pub async fn send<N: Net, C: Confirm>(net: &N, confirm: &C, store: &dyn SeedStore, sol: SolNet, to: &str, mint: Option<&str>, amount: &str) -> Result<Value, String> {
    let key = key_from(store)?;
    let from = address_of(&key);
    let to_key = pubkey_from(to)?;
    let amount = parse_u64(amount)?;
    if amount == 0 || to_key == from { return Err("wallet_params_invalid".into()); }
    let [first, second] = sol.endpoints();
    // 署名も試し実行も、宛先がプログラムでないと分かってから。
    let dest_info = destination(net, [first, second], &pubkey_text(&to_key), &to_key).await?;

    let (kind, addresses, ixs, symbol, decimals) = match mint {
        None => (Kind::Sol, vec![from, to_key], vec![system_transfer(&from, &to_key, amount)?], "SOL".to_owned(), SOL_DECIMALS),
        Some(mint_text) => {
            // 文字列は1回だけ trim し、以降は trim 済みの同じ文字列を使う。
            let mint_text = mint_text.trim();
            let mint = pubkey_from(mint_text)?;
            let (program_text, decimals) = agree(mint_info(net, first, &mint).await, mint_info(net, second, &mint).await)?;
            let token_program = pubkey_from(&program_text)?;
            let source_ata = associated_token_address(&from, &mint, &token_program)?;
            let (dest_ata, exists, dest_owner) = if off_curve(&to_key) {
                // 曲線の外のアドレス（PDA やトークン口座そのもの）には、関連トークン口座を作らない。
                // この mint の既存のトークン口座に限り、そこへ直接送る。
                let is_token_account = dest_info.exists && dest_info.owner == program_text
                    && dest_info.token_mint == Some(mint) && dest_info.token_owner.is_some();
                if !is_token_account { return Err("wallet_sol_destination_unsupported".into()); }
                (to_key, true, dest_info.token_owner.unwrap_or(to_key))
            } else {
                let dest_ata = associated_token_address(&to_key, &mint, &token_program)?;
                let exists = agree(
                    accounts(net, first, &[dest_ata]).await.map(|s| s[0].is_some()),
                    accounts(net, second, &[dest_ata]).await.map(|s| s[0].is_some()),
                )?;
                (dest_ata, exists, to_key)
            };
            if dest_ata == source_ata { return Err("wallet_params_invalid".into()); }
            let mut ixs = Vec::new();
            if !exists { ixs.push(create_ata_idempotent(&from, &dest_ata, &to_key, &mint, &token_program)?); }
            ixs.push(transfer_checked(&source_ata, &mint, &dest_ata, &from, amount, decimals, &token_program));
            let symbol = known_symbol(mint_text).map_or_else(|| format!("{}…", mint_text.chars().take(6).collect::<String>()), str::to_owned);
            (Kind::Spl { mint, token_program, decimals, source_ata, dest_ata, create_ata: !exists, dest_owner }, vec![from, source_ata, dest_ata], ixs, symbol, decimals as u32)
        }
    };

    // 試し実行。署名は付けず（sigVerify なし）、最近のブロックハッシュは RPC に差し替えさせる。
    let message = compile_message(&from, &ixs, &[0u8; 32]);
    let unsigned = B64.encode(wire_transaction(&[[0u8; 64]], &message));
    let observe = |endpoint: &'static str| {
        let (addresses, unsigned, kind) = (addresses.clone(), unsigned.clone(), kind.clone());
        async move {
            let pre = accounts(net, endpoint, &addresses).await?;
            if let Kind::Spl { .. } = kind {
                // 送り元の口座に、送る分のトークンがあること。
                if token_amount(&pre[1])? < amount { return Err("wallet_sol_insufficient_funds".to_owned()); }
            }
            let post = simulate_at(net, endpoint, &unsigned, &addresses).await?;
            check_effects(&kind, amount, &pre, &post)
        }
    };
    let effects = agree(observe(first).await, observe(second).await)?;

    let fee_text = {
        let mut text = format!("{} SOL（ネットワーク手数料）", format_units(effects.fee as u128, SOL_DECIMALS));
        if effects.created_rent > 0 { text.push_str(&format!(" + {} SOL（受け取り口座の作成費）", format_units(effects.created_rent as u128, SOL_DECIMALS))); }
        text
    };
    let mut extra = Vec::new();
    if let Some(mint_text) = mint { extra.push(format!("トークン: {}", mint_text.trim())); }
    if let Kind::Spl { dest_ata, create_ata: false, dest_owner, .. } = &kind {
        if *dest_ata == to_key { extra.push(format!("宛先はトークン口座です（持ち主 {}）", pubkey_text(dest_owner))); }
    }
    let (summary, detail) = dialog_text(
        "ソラナを送ります", sol.label(), sol.mainnet(), &pubkey_text(&to_key),
        &format!("{} {symbol}", format_units(amount as u128, decimals)), &fee_text, &extra,
    );
    if !confirm.confirm(&summary, &detail).await? { return Err("wallet_declined".into()); }

    // 承認のあとで最近のブロックハッシュを取る（確認に時間がかかっても期限切れにしない）。中身は試した取引と同じ。
    let blockhash_at = |endpoint: &'static str| async move {
        let result = json_rpc(net, endpoint, "getLatestBlockhash", json!([{"commitment": "finalized"}])).await?;
        result.get("value").and_then(|v| v.get("blockhash")).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| "rpc_bad_response".to_owned())
    };
    let blockhash = blockhash_at(first).await?;
    let known = json_rpc(net, second, "isBlockhashValid", json!([blockhash, {"commitment": "finalized"}])).await?;
    if known.get("value").and_then(Value::as_bool) != Some(true) { return Err("wallet_providers_disagree".into()); }
    let message = compile_message(&from, &ixs, &pubkey_from(&blockhash)?);
    let signature = sign_message(&key, &message);
    let wire = B64.encode(wire_transaction(&[signature], &message));
    let expected = bs58::encode(signature).into_string();
    let mut last = "rpc_unreachable".to_owned();
    let mut accepted = false;
    for endpoint in [first, second] {
        match json_rpc(net, endpoint, "sendTransaction", json!([wire, {"encoding": "base64", "skipPreflight": false, "preflightCommitment": "confirmed"}])).await {
            Ok(Value::String(text)) if text == expected => accepted = true,
            Ok(_) => last = "rpc_bad_response".to_owned(),
            Err(error) => last = error,
        }
    }
    if accepted { Ok(json!({ "signature": expected })) } else { Err(last) }
}

fn sign_message(key: &SigningKey, message: &[u8]) -> [u8; 64] { key.sign(message).to_bytes() }

#[cfg(test)]
mod wallet_sol_tests {
    use super::*;
    use crate::wallet_confirm::Answer;
    use crate::wallet_net::fake::Fake;
    use crate::wallet_seed::{MemStore, TEST_WORDS_12};
    use std::sync::Arc;

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

    fn test_key() -> SigningKey {
        let mnemonic = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, TEST_WORDS_12).unwrap();
        signing_key(&mnemonic.to_seed("")).unwrap()
    }

    #[test]
    fn wallet_sol_derivation_vector() {
        // 12語の標準の試験語、m/44'/501'/0'/0'（Phantom 等の既定の導出）。
        assert_eq!(pubkey_text(&address_of(&test_key())), "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk");
    }

    #[test]
    fn wallet_sol_program_ids_decode() {
        assert_eq!(pubkey_from(SYSTEM_PROGRAM).unwrap(), [0u8; 32]);
        for id in [TOKEN_PROGRAM, TOKEN_2022_PROGRAM, ASSOCIATED_TOKEN_PROGRAM] { assert_eq!(pubkey_text(&pubkey_from(id).unwrap()), id); }
        assert!(pubkey_from("not base58 0OIl").is_err());
        assert!(pubkey_from("1111").is_err());
    }

    #[test]
    fn wallet_sol_instruction_bytes() {
        let (from, to) = ([1u8; 32], [2u8; 32]);
        let ix = system_transfer(&from, &to, 1_000_000).unwrap();
        assert_eq!(hex(&ix.data), "020000004042 0f0000000000".replace(' ', ""));
        let ix = transfer_checked(&[3; 32], &[4; 32], &[5; 32], &[6; 32], 258, 6, &[7; 32]);
        assert_eq!(hex(&ix.data), "0c0201000000000000" .to_owned() + "06");
        assert_eq!(ix.accounts.iter().map(|a| (a.1, a.2)).collect::<Vec<_>>(), vec![(false, true), (false, false), (false, true), (true, false)]);
    }

    #[test]
    fn wallet_sol_transfer_message_bytes() {
        // 旧形式のメッセージを、別実装（Python）で組んだ値と突き合わせる。
        let (from, to) = ([1u8; 32], [2u8; 32]);
        let message = compile_message(&from, &[system_transfer(&from, &to, 1_000_000).unwrap()], &[9u8; 32]);
        let expected = format!(
            "010001 03 {} {} {} {} 01 02 02 0001 0c 020000004042 0f0000000000",
            "01".repeat(32), "02".repeat(32), "00".repeat(32), "09".repeat(32)
        ).replace(' ', "");
        assert_eq!(hex(&message), expected);
        let wire = wire_transaction(&[[0u8; 64]], &message);
        assert_eq!(wire[0], 1);
        assert_eq!(wire.len(), 1 + 64 + message.len());
    }

    #[test]
    fn wallet_sol_message_account_ordering_and_dedup() {
        let payer = [1u8; 32];
        let (mint, src, dst, token) = ([2u8; 32], [3u8; 32], [4u8; 32], [5u8; 32]);
        let ixs = [transfer_checked(&src, &mint, &dst, &payer, 5, 6, &token)];
        let m = compile_message(&payer, &ixs, &[0u8; 32]);
        // header: 1 署名、署名の読み取り専用 0、署名なしの読み取り専用 2（mint, token program）
        assert_eq!(&m[..3], &[1, 0, 2]);
        assert_eq!(m[3], 5); // 口座 5 件: payer, src, dst, mint, token
        assert_eq!(&m[4..36], &payer);
        assert_eq!(&m[36..68], &src);
        assert_eq!(&m[68..100], &dst);
        assert_eq!(&m[100..132], &mint);
        assert_eq!(&m[132..164], &token);
    }

    #[test]
    fn wallet_sol_associated_token_address_is_off_curve_and_stable() {
        let (owner, mint, token) = (pubkey_from("HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk").unwrap(), pubkey_from("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v").unwrap(), pubkey_from(TOKEN_PROGRAM).unwrap());
        let ata = associated_token_address(&owner, &mint, &token).unwrap();
        assert!(off_curve(&ata));
        assert_eq!(ata, associated_token_address(&owner, &mint, &token).unwrap());
        assert_ne!(ata, associated_token_address(&owner, &mint, &pubkey_from(TOKEN_2022_PROGRAM).unwrap()).unwrap());
        assert_eq!(pubkey_text(&ata), ATA_EXPECTED);
    }

    // 別実装（Python の hashlib と素朴な曲線判定）で求めた値。
    const ATA_EXPECTED: &str = "5N3f1tj9v1vc5TUZ8S7mCAnVmjVKrfnzXWhxLaxyZAgt";

    #[test]
    fn wallet_sol_spl_message_with_ata_creation_matches_independent_build() {
        let owner = pubkey_from("HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk").unwrap();
        let (mint, token, to) = (pubkey_from("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v").unwrap(), pubkey_from(TOKEN_PROGRAM).unwrap(), [2u8; 32]);
        let (src, dst) = (associated_token_address(&owner, &mint, &token).unwrap(), associated_token_address(&to, &mint, &token).unwrap());
        assert_eq!(pubkey_text(&dst), "8Ae4vjYTZ5Z8mq2GJMUXpU2LDKMsqDaA7Tg7sZ85Gz9T");
        let ixs = [create_ata_idempotent(&owner, &dst, &to, &mint, &token).unwrap(), transfer_checked(&src, &mint, &dst, &owner, 1_234_567, 6, &token)];
        assert_eq!(hex(&compile_message(&owner, &ixs, &[9u8; 32])), MSG_SPL);
    }

    // 別実装（Python）で組んだメッセージ。口座の並びは「最初に出た順」。
    const MSG_SPL: &str = "01000508f036276246a75b9de3349ed42b15e232f6518fc20f5fcd4f1d64e81f9bd258f76a79f2c6bd46b8300e2d46f1b734bdd937141df9be10ff49d0a3ffc43c88fbe640d2f27c461f29e9feba1ab8acd39496a9c65b0ae62a713f01f941a993bf55ed0202020202020202020202020202020202020202020202020202020202020202c6fa7af3bedbad3a3d65f36aabc97431b1bbe4c2d2f6e0e47ca60203452f5d61000000000000000000000000000000000000000000000000000000000000000006ddf6e1d765a193d9cbe146ceeb79ac1cb485ed5f5b37913a8cf5857eff00a98c97258f4e2489f1bb3d1029148e0d830b5a1399daff1084048e7bd8dbe9f859090909090909090909090909090909090909090909090909090909090909090902070600010304050601010604020401000a0c87d612000000000006";

    // ---------------------------------------------------- 試し実行の照合（実通信なし）

    fn snap_sol(lamports: u64) -> Option<Snap> { Some(Snap { lamports, owner: SYSTEM_PROGRAM.into(), data: vec![], executable: false }) }
    fn snap_token(mint: &Pubkey, owner: &Pubkey, amount: u64, lamports: u64) -> Option<Snap> {
        let mut data = vec![0u8; 165];
        data[..32].copy_from_slice(mint);
        data[32..64].copy_from_slice(owner);
        data[64..72].copy_from_slice(&amount.to_le_bytes());
        Some(Snap { lamports, owner: TOKEN_PROGRAM.into(), data, executable: false })
    }

    #[test]
    fn wallet_sol_effects_match_sol_transfer() {
        let pre = [snap_sol(10_000_000), snap_sol(0)];
        // 手数料が試した結果に入る RPC と、入らない RPC の、どちらも通る。
        for out in [1_000_000u64, 1_005_000] {
            let post = [snap_sol(10_000_000 - out), snap_sol(1_000_000)];
            assert_eq!(check_effects(&Kind::Sol, 1_000_000, &pre, &post).unwrap().fee, 5000);
        }
        // 宛先に着く額が違う、送り主から余分に出る、は拒否。
        let short = [snap_sol(8_000_000), snap_sol(999_999)];
        assert!(check_effects(&Kind::Sol, 1_000_000, &pre, &short).is_err());
        let drained = [snap_sol(1_000_000), snap_sol(1_000_000)];
        assert!(check_effects(&Kind::Sol, 1_000_000, &pre, &drained).is_err());
        let missing = [snap_sol(8_995_000), None];
        assert!(check_effects(&Kind::Sol, 1_000_000, &pre, &missing).is_err());
    }

    #[test]
    fn wallet_sol_effects_match_spl_transfer_with_account_creation() {
        let (mint, to, from) = ([4u8; 32], [2u8; 32], [1u8; 32]);
        let kind = Kind::Spl { mint, token_program: [7; 32], decimals: 6, source_ata: [8; 32], dest_ata: [9; 32], create_ata: true, dest_owner: to };
        let pre = [snap_sol(5_000_000), snap_token(&mint, &from, 500, 2_039_280), None];
        let post = [snap_sol(5_000_000 - 2_039_280 - 5000), snap_token(&mint, &from, 400, 2_039_280), snap_token(&mint, &to, 100, 2_039_280)];
        let effects = check_effects(&kind, 100, &pre, &post).unwrap();
        assert_eq!(effects, Effects { created_rent: 2_039_280, fee: 5000 });
        // 受け取り口座の持ち主が宛先でない、トークンの額が違う、SOL が余分に出る、は拒否。
        let wrong_owner = [post[0].clone(), post[1].clone(), snap_token(&mint, &from, 100, 2_039_280)];
        assert!(check_effects(&kind, 100, &pre, &wrong_owner).is_err());
        let wrong_amount = [post[0].clone(), snap_token(&mint, &from, 399, 2_039_280), post[2].clone()];
        assert!(check_effects(&kind, 100, &pre, &wrong_amount).is_err());
        let sol_drain = [snap_sol(1_000), post[1].clone(), post[2].clone()];
        assert!(check_effects(&kind, 100, &pre, &sol_drain).is_err());
    }

    // ---------------------------------------------------- 送金の通し（RPC は試験用の台本）

    const A: &str = "https://api.mainnet-beta.solana.com";
    const B: &str = "https://solana-rpc.publicnode.com";

    fn sol_rpc_script(drift_on_second: bool, sent: Arc<std::sync::Mutex<Vec<String>>>) -> Fake {
        let net = Fake::new();
        let to = [2u8; 32];
        let snaps = |lamports_to: u64, lamports_from: u64| json!({"context": {"slot": 1}, "value": [
            {"lamports": lamports_from, "owner": SYSTEM_PROGRAM, "data": ["", "base64"]},
            if lamports_to == 0 { Value::Null } else { json!({"lamports": lamports_to, "owner": SYSTEM_PROGRAM, "data": ["", "base64"]}) }
        ]});
        let _ = to;
        *net.rpc.lock().unwrap() = Some(Box::new(move |url: &str, method: &str, _params: &Value| {
            let second = url == B;
            match method {
                "getMultipleAccounts" if _params[0].as_array().map_or(0, Vec::len) == 1 => Ok(json!({"value": [Value::Null]})),
                "getMultipleAccounts" => Ok(snaps(0, 10_000_000)),
                "simulateTransaction" => {
                    let got = if drift_on_second && second { 999_999 } else { 1_000_000 };
                    Ok(json!({"context": {"slot": 1}, "value": {"err": null, "accounts": [
                        {"lamports": 10_000_000u64 - 1_000_000, "owner": SYSTEM_PROGRAM, "data": ["", "base64"]},
                        {"lamports": got, "owner": SYSTEM_PROGRAM, "data": ["", "base64"]}
                    ]}}))
                }
                "getLatestBlockhash" => Ok(json!({"value": {"blockhash": bs58::encode([9u8; 32]).into_string(), "lastValidBlockHeight": 1}})),
                "isBlockhashValid" => Ok(json!({"value": true})),
                "sendTransaction" => { sent.lock().unwrap().push(url.to_owned()); Err("rpc:unexpected".into()) }
                other => Err(format!("fake_no_route:{other}")),
            }
        }));
        net
    }

    #[test]
    fn wallet_sol_send_declined_never_signs_or_sends() {
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let net = sol_rpc_script(false, sent.clone());
        let store = MemStore::with(TEST_WORDS_12);
        let no = Answer::no();
        let to = pubkey_text(&[2u8; 32]);
        assert_eq!(block_on(send(&net, &no, &store, SolNet::Main, &to, None, "1000000")).unwrap_err(), "wallet_declined");
        assert_eq!(no.asked(), 1);
        assert!(sent.lock().unwrap().is_empty());
        assert!(!net.log.lock().unwrap().iter().any(|k| k.contains("getLatestBlockhash")), "承認の前にブロックハッシュを取らない");
    }

    #[test]
    fn wallet_sol_simulation_drift_between_providers_refuses_before_dialog() {
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let net = sol_rpc_script(true, sent.clone());
        let store = MemStore::with(TEST_WORDS_12);
        let yes = Answer::yes();
        let to = pubkey_text(&[2u8; 32]);
        let err = block_on(send(&net, &yes, &store, SolNet::Main, &to, None, "1000000")).unwrap_err();
        assert_eq!(err, "wallet_sol_simulation_mismatch");
        assert_eq!(yes.asked(), 0);
        assert!(sent.lock().unwrap().is_empty());
    }

    #[test]
    fn wallet_sol_send_shows_dialog_signs_and_sends_same_signature_to_both() {
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let net = sol_rpc_script(false, sent.clone());
        let store = MemStore::with(TEST_WORDS_12);
        let yes = Answer::yes();
        let to = pubkey_text(&[2u8; 32]);
        // 送信の応答は台本が拒否する。送ったことと確認が先に出たことを見る。
        let err = block_on(send(&net, &yes, &store, SolNet::Main, &to, None, "1000000")).unwrap_err();
        assert_eq!(err, "rpc:unexpected");
        assert_eq!(*sent.lock().unwrap(), vec![A.to_owned(), B.to_owned()]);
        let asked = yes.1.lock().unwrap();
        let lines: Vec<&str> = asked[0].1.lines().collect();
        assert_eq!(lines[0], "ネットワーク: Solana");
        assert_eq!(lines[1], format!("宛先: {to}"));
        assert_eq!(lines[2], "金額: 0.001 SOL");
        assert!(lines[3].starts_with("手数料: 0.000005 SOL"));
        assert_eq!(lines[4], "本物のお金が動きます");
    }

    #[test]
    fn wallet_sol_denied_destinations_decode_and_are_refused_before_the_network() {
        for text in DENIED_DESTINATIONS.iter().chain(LOADER_OWNERS.iter()) {
            assert_eq!(pubkey_from(text).map(|k| k.len()), Ok(32), "{text}");
        }
        assert!(denied_destination("SysvarC1ock11111111111111111111111111111111"));
        let net = Fake::new();
        let store = MemStore::with(TEST_WORDS_12);
        let yes = Answer::yes();
        for to in ["11111111111111111111111111111111", "1nc1nerator11111111111111111111111111111111", TOKEN_PROGRAM, "SysvarC1ock11111111111111111111111111111111"] {
            for mint in [None, Some("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v")] {
                assert_eq!(block_on(send(&net, &yes, &store, SolNet::Main, to, mint, "1")).unwrap_err(), "wallet_sol_destination_refused", "{to}");
            }
        }
        assert_eq!(yes.asked(), 0);
        assert!(net.log.lock().unwrap().is_empty(), "拒否にネットワークは要らない");
    }

    #[test]
    fn wallet_sol_executable_or_loader_owned_destination_is_refused() {
        for (executable, owner) in [(true, SYSTEM_PROGRAM), (false, "BPFLoaderUpgradeab1e11111111111111111111111")] {
            let net = Fake::new();
            *net.rpc.lock().unwrap() = Some(Box::new(move |_u: &str, method: &str, _p: &Value| match method {
                "getMultipleAccounts" => Ok(json!({"value": [{"lamports": 1_141_440, "owner": owner, "executable": executable, "data": ["", "base64"]}]})),
                other => Err(format!("fake_no_route:{other}")),
            }));
            let yes = Answer::yes();
            let to = pubkey_text(&[2u8; 32]);
            assert_eq!(block_on(send(&net, &yes, &MemStore::with(TEST_WORDS_12), SolNet::Main, &to, None, "1000000")).unwrap_err(), "wallet_sol_destination_refused");
            assert_eq!(yes.asked(), 0);
            assert!(!net.log.lock().unwrap().iter().any(|k| k.contains("simulateTransaction")), "試し実行の前に断る");
        }
    }

    /// 既存のトークン口座（曲線の外のアドレス）への直接送付。mint が違う口座や、口座が無いアドレスは断る。
    #[test]
    fn wallet_sol_spl_to_an_existing_token_account_goes_direct_and_others_are_refused() {
        const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
        let mint = pubkey_from(USDC).unwrap();
        let owner = address_of(&SigningKey::from_bytes(&[7u8; 32]));
        let token_program = pubkey_from(TOKEN_PROGRAM).unwrap();
        let target = associated_token_address(&owner, &mint, &token_program).unwrap();
        assert!(off_curve(&target), "関連トークン口座は曲線の外");
        let from = address_of(&test_key());
        let source_ata = associated_token_address(&from, &mint, &token_program).unwrap();
        let token = |mint: &Pubkey, owner: &Pubkey, amount: u64| {
            let mut data = vec![0u8; 165];
            data[..32].copy_from_slice(mint);
            data[32..64].copy_from_slice(owner);
            data[64..72].copy_from_slice(&amount.to_le_bytes());
            json!({"lamports": 2_039_280u64, "owner": TOKEN_PROGRAM, "data": [B64.encode(&data), "base64"]})
        };
        let run = |target_account: Value| {
            let net = Fake::new();
            let (target_text, target_for_script) = (pubkey_text(&target), target_account.clone());
            let mut mint_data = vec![0u8; 82];
            mint_data[44] = 6;
            let token = token.clone();
            *net.rpc.lock().unwrap() = Some(Box::new(move |_url: &str, method: &str, params: &Value| {
                let list: Vec<String> = params[0].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default();
                match method {
                    "getMultipleAccounts" if list.len() == 1 && list[0] == USDC => Ok(json!({"value": [{"lamports": 1_461_600, "owner": TOKEN_PROGRAM, "data": [B64.encode(&mint_data), "base64"]}]})),
                    "getMultipleAccounts" if list.len() == 1 => Ok(json!({"value": [target_for_script.clone()]})),
                    "getMultipleAccounts" => Ok(json!({"value": [
                        {"lamports": 10_000_000, "owner": SYSTEM_PROGRAM, "data": ["", "base64"]},
                        token(&mint, &from, 1_000), target_for_script.clone()]})),
                    "simulateTransaction" => Ok(json!({"value": {"err": null, "accounts": [
                        {"lamports": 9_995_000, "owner": SYSTEM_PROGRAM, "data": ["", "base64"]},
                        token(&mint, &from, 900), token(&mint, &owner, 105)]}})),
                    other => Err(format!("fake_no_route:{other}")),
                }
            }));
            let _ = target_text;
            let no = Answer::no();
            let err = block_on(send(&net, &no, &MemStore::with(TEST_WORDS_12), SolNet::Main, &pubkey_text(&target), Some(USDC), "100")).unwrap_err();
            let detail = no.1.lock().unwrap().first().map(|d| d.1.clone());
            (err, detail)
        };
        // 同じ mint の既存のトークン口座: 関連口座の作成なしで、確認まで進む。
        let (err, detail) = run(token(&mint, &owner, 5));
        assert_eq!(err, "wallet_declined");
        let detail = detail.unwrap();
        assert!(detail.contains("宛先はトークン口座です") && !detail.contains("受け取り口座の作成費"), "{detail}");
        // 別の mint の口座、口座が無いアドレス、は断る。
        let other_mint = token(&[9u8; 32], &owner, 5);
        assert_eq!(run(other_mint), ("wallet_sol_destination_unsupported".to_owned(), None));
        assert_eq!(run(Value::Null), ("wallet_sol_destination_unsupported".to_owned(), None));
    }

    #[test]
    fn wallet_sol_rejects_self_transfer_zero_and_bad_addresses() {
        let net = Fake::new();
        let store = MemStore::with(TEST_WORDS_12);
        let yes = Answer::yes();
        let me = pubkey_text(&address_of(&test_key()));
        for (to, amount) in [(me.as_str(), "1"), ("11111111111111111111111111111111", "0"), ("zzz", "1"), ("11111111111111111111111111111111", "1.5")] {
            assert!(block_on(send(&net, &yes, &store, SolNet::Main, to, None, amount)).is_err(), "{to} {amount}");
        }
        assert_eq!(yes.asked(), 0);
    }

    #[test]
    fn wallet_sol_testnet_requires_developer_flag() {
        assert_eq!(parse_net(None, false).unwrap(), SolNet::Main);
        assert!(parse_net(Some("devnet"), false).is_err());
        assert_eq!(parse_net(Some("devnet"), true).unwrap(), SolNet::Devnet);
    }

    #[test]
    fn wallet_sol_balances_disagreement_is_an_error() {
        let net = Fake::new();
        let store = MemStore::with(TEST_WORDS_12);
        *net.rpc.lock().unwrap() = Some(Box::new(|url: &str, method: &str, _p: &Value| match method {
            "getBalance" => Ok(json!({"value": if url == B { 6 } else { 5 }})),
            _ => Ok(json!({"value": []})),
        }));
        assert_eq!(block_on(balances(&net, &store, SolNet::Main)).unwrap_err(), "wallet_providers_disagree");
    }

    #[test]
    fn wallet_sol_balances_with_tokens() {
        let net = Fake::new();
        let store = MemStore::with(TEST_WORDS_12);
        *net.rpc.lock().unwrap() = Some(Box::new(|_url: &str, method: &str, params: &Value| match method {
            "getBalance" => Ok(json!({"value": 2_500_000_000u64})),
            "getTokenAccountsByOwner" if params[1]["programId"] == TOKEN_PROGRAM => Ok(json!({"value": [
                {"account": {"data": {"parsed": {"info": {"mint": "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v", "tokenAmount": {"amount": "1500000", "decimals": 6}}}}}},
                {"account": {"data": {"parsed": {"info": {"mint": "Zero1111111111111111111111111111111111111111", "tokenAmount": {"amount": "0", "decimals": 6}}}}}},
            ]})),
            _ => Ok(json!({"value": []})),
        }));
        let out = block_on(balances(&net, &store, SolNet::Main)).unwrap();
        assert_eq!(out["sol"], "2500000000");
        assert_eq!(out["tokens"], json!([{"mint": "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v", "amount": "1500000", "decimals": 6, "symbol": "USDC"}]));
    }
}
