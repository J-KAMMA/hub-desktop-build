//! P2P マーケットの窓口（p2p_market.rs の決まりを、端末のチェーン読み取りとウォレットの確認につなぐ）。docs/hub-p2p-market/DESIGN.md。
//!
//! 窓から来る命令は主窓だけ（`native_pi`）。窓が渡せるのは、売り手の題・本文・種別・金額・自分の actor URL と、出品の ID・版、注文の ID、操作の名前。
//! エスクローとトークンの宛先・calldata・受取人は、すべて Rust が固定表と検査済みの出品から作る。窓の値は宛先にも金額にも使われない。
//! 払いは毎回ウォレットの確認を通る（`send_contract_sequence_confirmed` / `send_contract_confirmed`）。自動承認の予算にも、エージェントの
//! 購入の道にも載らない。状態は2本の公開RPCが一致したときだけ読み、食い違い・不達は閉じる。Hub のサーバーは何も受け取らない。

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::{json, Value};

use crate::agent_chain_check::{ChainReader, RpcReader};
use crate::object_post::Store;
use crate::object_swarm as swarm;
use crate::p2p_market::{self as market, Action, EscrowState, Listing, Pin};

type Check<T> = Result<T, &'static str>;
type State<'a> = tauri::State<'a, std::sync::Arc<crate::RunnerState>>;

// ---------------------------------------------------------------------------
// 2本の公開RPCでの読み取り
// ---------------------------------------------------------------------------

fn chain_of(value: &Value) -> Option<u64> {
    u64::from_str_radix(value.as_str()?.strip_prefix("0x")?, 16).ok()
}

/// 固定した2本のホストのどちらも、`eth_chainId` が一致し、同じ `eth_call` の答えを返したときだけ、その答え。それ以外は閉じる。
pub async fn read_two<R: ChainReader>(reader: &R, pin: &Pin, to: &str, data: &str) -> Check<String> {
    let mut answers: Vec<String> = Vec::new();
    for host in pin.hosts {
        let chain = reader.call(host, "eth_chainId", json!([])).await.map_err(|_| "p2p_chain_unavailable")?;
        if chain_of(&chain) != Some(pin.chain_id) {
            return Err("p2p_chain_mismatch");
        }
        let answer = reader.call(host, "eth_call", json!([{ "to": to, "data": data }, "latest"])).await.map_err(|_| "p2p_chain_unavailable")?;
        answers.push(answer.as_str().ok_or("p2p_chain_bad_answer")?.to_ascii_lowercase());
    }
    match answers.as_slice() {
        [first, second] if first == second => Ok(first.clone()),
        _ => Err("p2p_chain_disagree"),
    }
}

/// 注文の ID が載っているエスクロー：まず V1、無ければ（V2 が固定されているときだけ）V2。ID は買い手ごとの乱数で決まるので重ならない。
/// 返すのは（固定表の宛先, 状態）。どちらにも無ければ状態 0 の V1。
pub async fn locate_escrow<R: ChainReader>(reader: &R, pin: &Pin, escrow_id: &[u8; 32]) -> Check<(&'static str, EscrowState)> {
    let data = market::escrow_read_data(escrow_id);
    let first = market::parse_escrow(&read_two(reader, pin, pin.escrow, &data).await?)?;
    if first.state != 0 {
        return Ok((pin.escrow, first));
    }
    if let Some(v2) = pin.escrow_v2 {
        let second = market::parse_escrow(&read_two(reader, pin, v2, &data).await?)?;
        if second.state != 0 {
            return Ok((v2, second));
        }
    }
    Ok((pin.escrow, first))
}

pub async fn read_escrow<R: ChainReader>(reader: &R, pin: &Pin, escrow_id: &[u8; 32]) -> Check<EscrowState> {
    Ok(locate_escrow(reader, pin, escrow_id).await?.1)
}

pub async fn read_claimable_at<R: ChainReader>(reader: &R, pin: &Pin, escrow: &str, address: &str) -> Check<u128> {
    let data = market::claimable_read_data(address).ok_or("p2p_bad_address")?;
    market::parse_uint(&read_two(reader, pin, escrow, &data).await?)
}

pub async fn read_claimable<R: ChainReader>(reader: &R, pin: &Pin, address: &str) -> Check<u128> {
    read_claimable_at(reader, pin, pin.escrow, address).await
}

/// 固定したエスクローが、固定したトークンのエスクローであること（`token()`）。外れたら払う前に止める。
pub async fn check_pin_on_chain<R: ChainReader>(reader: &R, pin: &Pin) -> Check<()> {
    check_escrow_token(reader, pin, pin.escrow).await
}

/// `escrow`（V1 か V2 の固定アドレス）が固定したトークンのものであること。
pub async fn check_escrow_token<R: ChainReader>(reader: &R, pin: &Pin, escrow: &str) -> Check<()> {
    let token = market::parse_address(&read_two(reader, pin, escrow, &market::token_read_data()).await?)?;
    if token.eq_ignore_ascii_case(pin.token) { Ok(()) } else { Err("p2p_chain_pin_mismatch") }
}

/// V2 の手数料の受取先（紹介者にできないアドレス）。
pub async fn read_fee_recipient<R: ChainReader>(reader: &R, pin: &Pin, escrow: &str) -> Check<String> {
    market::parse_address(&read_two(reader, pin, escrow, &market::fee_recipient_read_data()).await?)
}

async fn mined(chain_id: u64, hash: String) -> Result<(), String> {
    use crate::byok::market_channel::{wait_mined, RpcChain};
    wait_mined(&RpcChain, chain_id, &hash, 45, Duration::from_secs(2)).await
}

fn now_secs() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp()).unwrap_or(0)
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub(crate) fn hub_base() -> String {
    crate::hub_window::hub_url(std::env::var("HUB_APP_URL").ok().as_deref())
}

async fn storage_of(state: &State<'_>) -> Result<String, String> {
    let node = state.node.as_ref().ok_or("media_unavailable:node_storage")?;
    let path = node.status().await.storage_path;
    if path.is_empty() {
        return Err("media_unavailable:node_storage".into());
    }
    Ok(path)
}

fn own_of(state: &State<'_>) -> Option<String> {
    state.node.as_ref().and_then(|n| crate::media_declaration::own_did(n).ok())
}

/// 許す作者（自分とフォロー中）。文脈を更新してから読む。
pub(crate) async fn allowed_for(storage: &str, own: Option<String>) -> BTreeSet<String> {
    swarm::refresh_context(storage, &hub_base(), own.clone()).await;
    let mut allowed = swarm::allowed_authors();
    allowed.extend(own);
    allowed
}

// ---------------------------------------------------------------------------
// 窓へ返す形
// ---------------------------------------------------------------------------

fn listing_json(listing: &Listing, own: Option<&str>) -> Value {
    let pin = market::pin_for(listing.chain_id);
    let decimals = pin.map_or(18, |p| p.decimals);
    json!({
        "cid": listing.cid, "listingId": listing.listing_id, "revision": listing.revision, "author": listing.author, "actor": listing.actor,
        "title": listing.title, "body": listing.body, "kind": listing.kind, "chainId": listing.chain_id,
        "network": pin.map(|p| p.name), "symbol": pin.map(|p| p.symbol),
        "price": listing.price.to_string(), "priceText": market::format_amount(listing.price, decimals),
        "payTo": listing.pay_to, "issuedAt": listing.issued_at, "expiresAt": listing.expires_at, "own": Some(listing.author.as_str()) == own,
        "fee": "0", "referralBps": listing.referral_bps,
    })
}

/// 買える出品の一覧（毎回、署名・固定値・期限・許可を確かめ直した物）。`sync` なら先に仲間の端末へ取りに行く（設定がオンのときだけ）。
pub async fn list(storage: &str, own: Option<String>, sync: bool) -> Value {
    let enabled = crate::media_cache::MediaCache::open(storage).map(|c| c.settings().posts).unwrap_or(false);
    let allowed = allowed_for(storage, own.clone()).await;
    let mut taken = 0;
    if sync && enabled {
        taken = swarm::sync_from_peers(storage, &hub_base()).await.unwrap_or(0);
    }
    let mut store = Store::load(storage);
    let dropped = market::prune(&mut store, &allowed);
    if dropped > 0 {
        let _ = store.save(storage);
    }
    let items: Vec<Value> = market::live(&store, &allowed).iter().take(200).map(|l| listing_json(l, own.as_deref())).collect();
    json!({ "enabled": enabled, "taken": taken, "items": items, "referral": market::referral_enabled() })
}

// ---------------------------------------------------------------------------
// 売り手：出品と取り下げ
// ---------------------------------------------------------------------------

pub struct PublishInput {
    pub title: String,
    pub body: String,
    pub kind: String,
    pub price: String,
    pub actor: String,
    pub listing_id: Option<String>,
    /// 紹介率（1/10000）。0 は紹介なし。0 より大きいときは V2 が固定されていて、売り手の財布が `terms` に署名する。
    pub referral_bps: u16,
}

/// 売り手の財布（`payTo`）が `ReferralTerms` に署名する道。主財布は確認ダイアログを通り、AI アカウントは細い専用の手を通る。
#[allow(async_fn_in_trait)]
pub trait TermsSigner {
    async fn sign(&self, typed: &Value) -> Result<String, String>;
}

/// 主財布：通常の確認ダイアログ（署名する値がそのまま出る）を通す。
pub struct WalletTerms<'a> {
    pub app: &'a tauri::AppHandle,
}

impl TermsSigner for WalletTerms<'_> {
    async fn sign(&self, typed: &Value) -> Result<String, String> {
        let bps = typed.pointer("/message/referralBps").and_then(Value::as_u64).unwrap_or(0);
        crate::desktop_wallet::sign_typed_data_purpose(self.app, "P2P出品の紹介率の署名（送金なし）", &format!("紹介率 {}.{:02} %", bps / 100, bps % 100), typed).await
    }
}

fn own_revision(store: &Store, author: &str, listing_id: &str) -> Option<u64> {
    store.listings.iter().filter(|d| d.get("author").and_then(Value::as_str) == Some(author) && d.get("listingId").and_then(Value::as_str) == Some(listing_id)).filter_map(|d| d.get("revision").and_then(Value::as_u64)).max()
}

pub async fn publish<S: TermsSigner>(node: &crate::personal_node::PersonalNodeService, storage: &str, wallet: &str, input: PublishInput, signer: &S) -> Result<Value, String> {
    // 根鍵が無い端末では出品しない（署名できない）。
    let (jwk, _) = node.public_identity().ok_or("no_root_key")?;
    let did = crate::portable_identity::did_key_from_jwk(&jwk).ok_or("no_root_key")?;
    let pin = market::listing_pin();
    let price = market::parse_human_price(&input.price, pin.decimals).filter(|p| *p <= pin.hard_cap).ok_or("listing_price")?;
    let allowed = allowed_for(storage, Some(did.clone())).await;
    let mut store = Store::load(storage);
    let (listing_id, revision) = match input.listing_id.as_deref() {
        Some(id) if market::listing_id_ok(id) => (id.to_owned(), own_revision(&store, &did, id).ok_or("listing_unknown")? + 1),
        Some(_) => return Err("listing_malformed".into()),
        None => (crate::media_swarm_net::random_hex(16), 1),
    };
    let issued = now_iso();
    let expires_at = chrono::Utc::now() + chrono::Duration::milliseconds(market::MAX_LIFETIME_MS - 60_000);
    let expires = expires_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let new = market::NewListing { author: &did, actor: input.actor.trim(), listing_id: &listing_id, title: input.title.trim(), body: &input.body, kind: &input.kind, price, pay_to: wallet, revision };
    if input.referral_bps > market::MAX_BPS {
        return Err("listing_referral".into());
    }
    let statement = match pin.escrow_v2 {
        // V2 が固定されているあいだ、新しい出品は V2・版 2。率が 0 でも同じ（紹介者なしで買える）。
        Some(escrow_v2) => {
            let terms = if input.referral_bps > 0 {
                let contract = market::terms_contract_id(&listing_id, revision).ok_or("listing_malformed")?;
                let typed = market::terms_typed_data(pin.chain_id, escrow_v2, &contract, pin.token, price, input.referral_bps, market::terms_deadline(expires_at.timestamp_millis()));
                Some(signer.sign(&typed).await?)
            } else {
                None
            };
            market::listing_statement_v2(&new, pin, &issued, &expires, input.referral_bps, terms.as_deref()).ok_or("listing_malformed")?
        }
        None if input.referral_bps > 0 => return Err("referral_unavailable".into()),
        None => market::listing_statement(&new, pin, &issued, &expires),
    };
    let signed = node.sign_document(&did, statement, &issued).ok_or("portable_identity_unavailable")?;
    // 自分の検査（形・固定値・価格・期限・署名）を通る物だけを置く。
    let listing = market::verify_listing(&signed, chrono::Utc::now().timestamp_millis()).map_err(String::from)?;
    let out = store.absorb(std::slice::from_ref(&signed), &[], &allowed, None);
    if out.posts != 1 {
        return Err(format!("object_refused:{}", out.refused.keys().next().copied().unwrap_or("invalid")));
    }
    store.save(storage)?;
    let _ = swarm::announce_feeds(storage, &hub_base()).await;
    Ok(json!({ "listingId": listing.listing_id, "revision": listing.revision, "cid": listing.cid }))
}

pub async fn withdraw(node: &crate::personal_node::PersonalNodeService, storage: &str, listing_id: &str) -> Result<Value, String> {
    let (jwk, _) = node.public_identity().ok_or("no_root_key")?;
    let did = crate::portable_identity::did_key_from_jwk(&jwk).ok_or("no_root_key")?;
    if !market::listing_id_ok(listing_id) {
        return Err("listing_malformed".into());
    }
    let allowed = allowed_for(storage, Some(did.clone())).await;
    let mut store = Store::load(storage);
    let revision = own_revision(&store, &did, listing_id).ok_or("listing_unknown")?;
    let issued = now_iso();
    let signed = node.sign_document(&did, market::tombstone_statement(&did, listing_id, revision, &issued), &issued).ok_or("portable_identity_unavailable")?;
    market::verify_listing_tombstone(&signed).map_err(String::from)?;
    let out = store.absorb(&[], std::slice::from_ref(&signed), &allowed, None);
    if out.tombstones != 1 {
        return Err(format!("object_refused:{}", out.refused.keys().next().copied().unwrap_or("invalid")));
    }
    store.save(storage)?;
    let _ = swarm::announce_feeds(storage, &hub_base()).await;
    Ok(json!({ "withdrawn": true }))
}

// ---------------------------------------------------------------------------
// 買い手：承認 → fundDirect
// ---------------------------------------------------------------------------

/// 買いの組み立て（読み取りだけ）：出品の版に合うエスクローの `token()` を確かめ、V2 で紹介者があれば手数料の受取先を読み、
/// 紹介者の検査（買い手・売り手・受取先でない）を通した calldata を返す。外れた紹介者は捨てて紹介者なしで進む。
pub async fn plan_purchase<R: ChainReader>(reader: &R, pins: &'static [Pin], listing: &Listing, buyer: &str, nonce: &[u8; 16], referrer: Option<&str>) -> Check<market::Purchase> {
    let pin = market::pin_in(pins, listing.chain_id).ok_or("listing_chain")?;
    let escrow = if listing.version == 2 { pin.escrow_v2.ok_or("listing_escrow_unpinned")? } else { pin.escrow };
    check_escrow_token(reader, pin, escrow).await?;
    let fee_recipient = match referrer {
        Some(_) if listing.version == 2 && listing.referral_bps > 0 => Some(read_fee_recipient(reader, pin, escrow).await?),
        _ => None,
    };
    market::build_purchase_in(pins, listing, buyer, nonce, referrer, fee_recipient.as_deref())
}

pub async fn buy(app: &tauri::AppHandle, storage: &str, own: Option<String>, listing_id: &str, revision: u64, referrer: Option<&str>) -> Result<Value, String> {
    let allowed = allowed_for(storage, own).await;
    let store = Store::load(storage);
    // 窓の渡した本文は使わない。いま表示してよい出品（署名・固定値・期限・ブロック・取り消しを確かめ直した物）を ID と版で探す。
    let listing = market::find_live(&store, &allowed, listing_id, revision).ok_or("p2p_listing_unavailable")?;
    let pin = market::pin_for(listing.chain_id).ok_or("listing_chain")?;
    let buyer = crate::desktop_wallet::wallet_address()?;
    let mut nonce = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
    let purchase = plan_purchase(&RpcReader, market::all_pins(), &listing, &buyer, &nonce, referrer).await.map_err(String::from)?;
    let chain_id = purchase.chain_id;
    // 承認（今回の価格ちょうど）と入金を、ウォレットの確認1回で。確認には、ネットワーク・支払先・金額・手数料0・実際の calldata が出る。
    let hashes = crate::desktop_wallet::send_contract_sequence_confirmed(app, chain_id, &purchase.calls, &purchase.summary, move |hash| mined(chain_id, hash)).await?;
    let escrow_id = market::hex32(&purchase.escrow_id).ok_or("p2p_bad_id")?;
    // 入金が実際に載ったかを、2本のRPCで確かめてから「済み」とする（紹介者を使ったなら、紹介者と紹介額まで）。
    let state = read_escrow(&RpcReader, pin, &escrow_id).await.map_err(String::from)?;
    if !market::funded_matches(&state, &buyer, &listing, &purchase) {
        return Err("p2p_fund_not_confirmed".into());
    }
    Ok(json!({ "contractId": purchase.contract_id, "escrowId": purchase.escrow_id, "chainId": chain_id, "txHashes": hashes, "state": market::state_name(state.state), "referrer": purchase.referrer }))
}

/// 紹介リンク（主財布のアドレスを紹介者に入れる）。V2 が固定されていないあいだは作らない。
pub fn referral_link_for(listing_id: &str, revision: u64, referrer: &str) -> Result<Value, String> {
    if !market::referral_enabled() {
        return Err("referral_unavailable".into());
    }
    let link = market::referral_link(&hub_base(), listing_id, revision, referrer).ok_or("listing_malformed")?;
    Ok(json!({ "link": link }))
}

// ---------------------------------------------------------------------------
// 注文の状態と、次の操作
// ---------------------------------------------------------------------------

fn pin_arg(chain_id: u64) -> Check<&'static Pin> {
    market::pin_for(chain_id).ok_or("listing_chain")
}

pub async fn order<R: ChainReader>(reader: &R, chain_id: u64, escrow_id: &str, me: &str, now: u64) -> Result<Value, String> {
    let pin = pin_arg(chain_id)?;
    let id = market::hex32(escrow_id).ok_or("p2p_bad_id")?;
    let (escrow, state) = locate_escrow(reader, pin, &id).await?;
    let role = market::role_of(me, &state);
    let claimable = if role.is_some() { read_claimable_at(reader, pin, escrow, me).await? } else { 0 };
    let actions: Vec<Value> = role.map(|r| market::available_actions(r, &state, claimable, now)).unwrap_or_default().into_iter().map(|a| json!({ "name": a.name(), "label": a.label() })).collect();
    Ok(json!({
        "chainId": chain_id, "escrowId": escrow_id, "state": market::state_name(state.state), "role": role,
        "buyer": state.buyer, "seller": state.seller, "amount": state.amount.to_string(), "amountText": market::format_amount(state.amount, pin.decimals), "symbol": pin.symbol,
        "referrer": state.referrer, "referralText": market::format_amount(state.referral_amount, pin.decimals),
        "shipBy": state.ship_by, "releaseAt": state.release_at, "claimable": claimable.to_string(), "claimableText": market::format_amount(claimable, pin.decimals), "actions": actions,
    }))
}

/// 注文後の操作。いまの状態を2本のRPCで読み直し、この財布がその側で、いま押せる操作だけを、固定したエスクローへ、ウォレットの確認を通して送る。
pub async fn act(app: &tauri::AppHandle, chain_id: u64, action: &str, escrow_id: Option<&str>) -> Result<Value, String> {
    let pin = pin_arg(chain_id)?;
    let action = Action::parse(action).ok_or("p2p_action_invalid")?;
    let me = crate::desktop_wallet::wallet_address()?;
    let id = match (action, escrow_id) {
        (Action::Withdraw, _) => [0u8; 32],
        (_, Some(text)) => market::hex32(text).ok_or("p2p_bad_id")?,
        _ => return Err("p2p_bad_id".into()),
    };
    // 注文が載っているエスクロー（V1 か V2）。引き出しで ID が無いときは V1。
    let escrow = match escrow_id.and_then(market::hex32) {
        Some(real) => locate_escrow(&RpcReader, pin, &real).await?.0,
        None => pin.escrow,
    };
    let allowed_now = if action == Action::Withdraw {
        read_claimable_at(&RpcReader, pin, escrow, &me).await? > 0
    } else {
        let state = read_escrow(&RpcReader, pin, &id).await?;
        let role = market::role_of(&me, &state).ok_or("p2p_not_your_order")?;
        let claimable = read_claimable_at(&RpcReader, pin, escrow, &me).await?;
        market::available_actions(role, &state, claimable, now_secs()).contains(&action)
    };
    if !allowed_now {
        return Err("p2p_action_unavailable".into());
    }
    let data = market::action_calldata(action, &id);
    let summary = format!("P2P注文の操作（手数料0）\n{}\nネットワーク {} ({})\n宛先 {}", action.label(), pin.name, pin.chain_id, escrow);
    let hash = crate::desktop_wallet::send_contract_confirmed(app, chain_id, escrow, "0x0", &data, &summary).await?;
    mined(chain_id, hash.clone()).await?;
    Ok(json!({ "txHash": hash, "action": action.name() }))
}

// ---------------------------------------------------------------------------
// 受け取りの依頼（配達の証明を売り手へ DM で送る）
// ---------------------------------------------------------------------------

fn same_url(a: &reqwest::Url, b: &reqwest::Url) -> bool {
    a.origin() == b.origin() && a.path().trim_end_matches('/') == b.path().trim_end_matches('/') && a.query() == b.query()
}

/// 出品のアクター URL から、売り手の DM 連絡先（鍵）を決める。Hub が返したプロフィールが同じアクター URL の外部アクター（自分の Hub なら内部の人）
/// であるときだけ採る。決められなければ `p2p_dm_unresolved`。
pub async fn resolve_seller_peer(actor: &str) -> Result<String, String> {
    let fail = || "p2p_dm_unresolved".to_owned();
    let target = reqwest::Url::parse(actor).map_err(|_| fail())?;
    if !matches!(target.scheme(), "https" | "http") {
        return Err(fail());
    }
    let name = target.path_segments().and_then(|mut parts| parts.rfind(|part| !part.is_empty())).unwrap_or("");
    if name.is_empty() || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) {
        return Err(fail());
    }
    let base = hub_base();
    let own = reqwest::Url::parse(&base).map_err(|_| fail())?.origin() == target.origin();
    let host = match (target.host_str(), target.port()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (Some(host), None) => host.to_owned(),
        _ => return Err(fail()),
    };
    let handle = if own { name.to_owned() } else { format!("{name}@{host}") };
    let found = crate::hub_client::fetch_detail(&base, "profile", &[handle]).await.map_err(|_| fail())?;
    let id = found.pointer("/profile/id").and_then(Value::as_str).filter(|id| !id.is_empty()).ok_or_else(fail)?;
    let remote = found.get("isRemote").and_then(Value::as_bool) == Some(true);
    if own {
        if remote {
            return Err(fail());
        }
    } else {
        let reported = found.pointer("/profile/actorUrl").and_then(Value::as_str).and_then(|url| reqwest::Url::parse(url).ok());
        if !remote || !reported.is_some_and(|url| same_url(&url, &target)) {
            return Err(fail());
        }
    }
    crate::dm_p2p::peer_key_for_profile(id).await
}

/// 出品のアクター URL の持ち主へ、端末どうしの DM を1通送る。
pub async fn send_to_seller_actor(actor: &str, body: &str) -> Result<(), String> {
    let peer = resolve_seller_peer(actor).await?;
    crate::dm_p2p::send_to_peer(peer, body.to_owned(), None).await.map(|_| ())
}

/// 受け取りの依頼に端末が要るもの。実物は [`AppEnv`]、試験は台本。
#[allow(async_fn_in_trait)]
pub trait DeliveryEnv {
    /// この端末が DM を書くときの自分の鍵。
    async fn own_dm_key(&self) -> Result<String, String>;
    /// 支払先がこのアドレスの、いま見せてよい出品のアクター URL（版が新しい方）。
    async fn actor_paid_to(&self, seller: &str) -> Option<String>;
    /// 本文をそのまま確認ダイアログに見せ、承認されたときだけメッセージ署名（EIP-191）を返す。
    async fn sign(&self, text: &str) -> Result<String, String>;
    async fn send_to_actor(&self, actor: &str, body: &str) -> Result<(), String>;
}

/// 買い手の「受け取りを依頼」。入金済みの注文（2本のRPCで読む）の買い手が自分の財布であることを確かめ、`delivery_text`（鎖・注文・この端末の鍵）
/// だけを確認ダイアログで見せて署名し、出品者へ DM で送る。宛先が決まる前には署名しない。窓が渡すのは網と注文 ID だけ。
pub async fn request_delivery<R: ChainReader, E: DeliveryEnv>(reader: &R, env: &E, chain_id: u64, escrow_id: &str, me: &str) -> Result<Value, String> {
    let pin = pin_arg(chain_id)?;
    let escrow_hex = escrow_id.to_ascii_lowercase();
    let id = market::hex32(&escrow_hex).ok_or("p2p_bad_id")?;
    let state = read_escrow(reader, pin, &id).await?;
    let own_key = env.own_dm_key().await?;
    let verified = crate::ai_wallet::p2p::verify_delivery_request(me, chain_id, &escrow_hex, &state, &own_key)?;
    let actor = env.actor_paid_to(verified.seller()).await.ok_or("p2p_dm_unresolved")?;
    let signature = env.sign(verified.text()).await?;
    env.send_to_actor(&actor, &crate::ai_wallet::p2p::proof_message(&escrow_hex, &signature)).await?;
    Ok(json!({ "escrowId": escrow_hex, "deliveryRequested": true }))
}

struct AppEnv<'a> {
    app: &'a tauri::AppHandle,
    storage: String,
    own: Option<String>,
}

impl DeliveryEnv for AppEnv<'_> {
    async fn own_dm_key(&self) -> Result<String, String> {
        crate::dm_p2p::own_dm_key().await
    }
    async fn actor_paid_to(&self, seller: &str) -> Option<String> {
        let allowed = allowed_for(&self.storage, self.own.clone()).await;
        let store = Store::load(&self.storage);
        market::live(&store, &allowed).into_iter().filter(|l| l.pay_to.eq_ignore_ascii_case(seller)).max_by_key(|l| l.revision).map(|l| l.actor)
    }
    async fn sign(&self, text: &str) -> Result<String, String> {
        crate::desktop_wallet::sign_message_confirmed(self.app, "P2P受け取りの依頼（送金なし）", text).await
    }
    async fn send_to_actor(&self, actor: &str, body: &str) -> Result<(), String> {
        send_to_seller_actor(actor, body).await
    }
}

// ---------------------------------------------------------------------------
// Tauri コマンド（主窓だけ）
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn p2p_market_list(webview: tauri::Webview, state: State<'_>, sync: Option<bool>) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    let storage = storage_of(&state).await?;
    Ok(list(&storage, own_of(&state), sync.unwrap_or(false)).await)
}

#[tauri::command]
pub async fn p2p_market_publish(webview: tauri::Webview, app: tauri::AppHandle, state: State<'_>, title: String, body: String, kind: String, price: String, actor: String, listing_id: Option<String>, referral_bps: Option<u32>) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    let node = state.node.as_ref().ok_or("no_root_key")?;
    let storage = storage_of(&state).await?;
    let wallet = crate::desktop_wallet::wallet_address()?;
    let referral_bps = u16::try_from(referral_bps.unwrap_or(0)).map_err(|_| "listing_referral")?;
    publish(node, &storage, &wallet, PublishInput { title, body, kind, price, actor, listing_id, referral_bps }, &WalletTerms { app: &app }).await
}

/// 紹介リンクの作成（主財布のアドレスを紹介者にする）。
#[tauri::command]
pub async fn p2p_market_referral_link(webview: tauri::Webview, listing_id: String, revision: u64) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    if !market::listing_id_ok(&listing_id) {
        return Err("listing_malformed".into());
    }
    referral_link_for(&listing_id, revision, &crate::desktop_wallet::wallet_address()?)
}

#[tauri::command]
pub async fn p2p_market_withdraw(webview: tauri::Webview, state: State<'_>, listing_id: String) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    let node = state.node.as_ref().ok_or("no_root_key")?;
    withdraw(node, &storage_of(&state).await?, &listing_id).await
}

#[tauri::command]
pub async fn p2p_market_buy(webview: tauri::Webview, app: tauri::AppHandle, state: State<'_>, listing_id: String, revision: u64, referrer: Option<String>) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    if !market::listing_id_ok(&listing_id) {
        return Err("listing_malformed".into());
    }
    buy(&app, &storage_of(&state).await?, own_of(&state), &listing_id, revision, referrer.as_deref()).await
}

#[tauri::command]
pub async fn p2p_market_order(webview: tauri::Webview, chain_id: u64, escrow_id: String) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    let me = crate::desktop_wallet::wallet_address()?;
    order(&RpcReader, chain_id, &escrow_id, &me, now_secs()).await
}

#[tauri::command]
pub async fn p2p_market_act(webview: tauri::Webview, app: tauri::AppHandle, chain_id: u64, action: String, escrow_id: Option<String>) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    act(&app, chain_id, &action, escrow_id.as_deref()).await
}

#[tauri::command]
pub async fn p2p_market_request_delivery(webview: tauri::Webview, app: tauri::AppHandle, state: State<'_>, chain_id: u64, escrow_id: String) -> Result<Value, String> {
    crate::native_pi(&webview)?;
    let me = crate::desktop_wallet::wallet_address()?;
    let env = AppEnv { app: &app, storage: storage_of(&state).await?, own: own_of(&state) };
    request_delivery(&RpcReader, &env, chain_id, &escrow_id, &me).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 台本どおりに答える読み手。ホストごとに別の答えを返せる。`call` が空の文字列のホストは落ちている扱い。
    /// `by_selector` があれば、eth_call の先頭4バイト（selector）で答えを選ぶ。
    struct Script {
        chain: [&'static str; 2],
        call: [String; 2],
        by_selector: Vec<(String, String)>,
        seen: Mutex<Vec<(String, String)>>,
    }

    impl ChainReader for Script {
        async fn call(&self, host: &str, method: &str, params: Value) -> Result<Value, String> {
            self.seen.lock().unwrap().push((host.to_owned(), method.to_owned()));
            let index = market::default_pin().hosts.iter().position(|h| *h == host).ok_or("unknown_host")?;
            match method {
                "eth_chainId" => Ok(json!(self.chain[index])),
                "eth_call" => {
                    let data = params[0]["data"].as_str().unwrap_or_default();
                    if let Some((_, answer)) = self.by_selector.iter().find(|(selector, _)| data.starts_with(selector.as_str())) {
                        return Ok(json!(answer));
                    }
                    if self.call[index].is_empty() { Err("down".into()) } else { Ok(json!(self.call[index])) }
                }
                _ => Err("unscripted".into()),
            }
        }
    }

    fn script(chain: [&'static str; 2], call: [&str; 2]) -> Script {
        Script { chain, call: [call[0].to_owned(), call[1].to_owned()], by_selector: Vec::new(), seen: Mutex::new(Vec::new()) }
    }

    fn selector_of(data: String) -> String {
        data[..10].to_owned()
    }

    fn word(n: u128) -> String {
        format!("{n:064x}")
    }

    fn escrow_answer(buyer: &str, seller: &str, amount: u128, state: u128) -> String {
        format!("0x{:0>64}{:0>64}{}{}{}{}{}", buyer.trim_start_matches("0x"), seller.trim_start_matches("0x"), word(amount), word(0), word(1000), word(2000), word(state))
    }

    const BUYER: &str = "0x1111111111111111111111111111111111111111";
    const SELLER: &str = "0x2222222222222222222222222222222222222222";

    #[tokio::test]
    async fn state_is_read_only_when_both_hosts_agree_on_chain_and_answer() {
        let pin = market::default_pin();
        let answer = escrow_answer(BUYER, SELLER, 5, 1);
        let ok = script(["0xa869", "0xa869"], [&answer, &answer]);
        let state = read_escrow(&ok, pin, &[7u8; 32]).await.unwrap();
        assert_eq!((state.state, state.amount, state.buyer.as_str(), state.seller.as_str()), (1, 5, BUYER, SELLER));
        // 2本のホストの両方に問い合わせている
        assert_eq!(ok.seen.lock().unwrap().iter().filter(|(_, m)| m == "eth_call").count(), 2);
        // 答えが食い違う・どちらかが落ちている・チェーンが違う、は全部閉じる
        let other = escrow_answer(BUYER, SELLER, 6, 1);
        assert_eq!(read_escrow(&script(["0xa869", "0xa869"], [&answer, &other]), pin, &[7u8; 32]).await, Err("p2p_chain_disagree"));
        assert_eq!(read_escrow(&script(["0xa869", "0xa869"], [&answer, ""]), pin, &[7u8; 32]).await, Err("p2p_chain_unavailable"));
        assert_eq!(read_escrow(&script(["0xa869", "0x1"], [&answer, &answer]), pin, &[7u8; 32]).await, Err("p2p_chain_mismatch"));
    }

    #[tokio::test]
    async fn the_pinned_escrow_must_report_the_pinned_token() {
        let pin = market::default_pin();
        let good = format!("0x{:0>64}", pin.token.trim_start_matches("0x"));
        assert_eq!(check_pin_on_chain(&script(["0xa869", "0xa869"], [&good, &good]), pin).await, Ok(()));
        let wrong = format!("0x{:0>64}", "3333333333333333333333333333333333333333");
        assert_eq!(check_pin_on_chain(&script(["0xa869", "0xa869"], [&wrong, &wrong]), pin).await, Err("p2p_chain_pin_mismatch"));
    }

    #[tokio::test]
    async fn the_order_view_names_the_role_and_the_actions_that_can_be_pressed_now() {
        let funded = escrow_answer(BUYER, SELLER, 5, 1);
        let id = format!("0x{}", "ab".repeat(32));
        let mut reader = script(["0xa869", "0xa869"], ["", ""]);
        reader.by_selector = vec![(selector_of(market::escrow_read_data(&[0xab; 32])), funded.clone()), (selector_of(market::claimable_read_data(SELLER).unwrap()), format!("0x{}", word(0)))];
        // 入金済み・出荷期限の前：売り手は「出荷済みにする」と「買い手へ返金する」。買い手側の操作は出ない。
        let seller = order(&reader, 43113, &id, SELLER, 100).await.unwrap();
        assert_eq!((seller["role"].as_str(), seller["state"].as_str()), (Some("seller"), Some("funded")));
        let names: Vec<&str> = seller["actions"].as_array().unwrap().iter().filter_map(|a| a["name"].as_str()).collect();
        assert_eq!(names, vec!["markShipped", "refundBySeller"]);
        // 出荷期限（1000）を過ぎると、買い手は返金を請求でき、売り手の「出荷済みにする」は消える
        let buyer = order(&reader, 43113, &id, BUYER, 1001).await.unwrap();
        let names: Vec<&str> = buyer["actions"].as_array().unwrap().iter().filter_map(|a| a["name"].as_str()).collect();
        assert_eq!(names, vec!["reclaim"]);
        // 当事者でなければ claimable は読まず、役割も操作も無い
        let stranger = order(&reader, 43113, &id, "0x3333333333333333333333333333333333333333", 100).await.unwrap();
        assert_eq!((stranger["role"].is_null(), stranger["actions"].as_array().map(Vec::len)), (true, Some(0)));
        // 未対応のチェーンは読まない
        assert!(order(&reader, 8453, &id, SELLER, 100).await.is_err());
        // 形の悪い注文 ID は読まない
        assert!(order(&reader, 43113, "0x12", SELLER, 100).await.is_err());
    }
}
