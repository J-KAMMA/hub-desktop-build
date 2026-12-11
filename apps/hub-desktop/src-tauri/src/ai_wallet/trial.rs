//! The isolated "AI only" trade on Avalanche Fuji (43113, test tokens only). Never run by default:
//!
//! ```text
//! HUB_FUJI_KEY_FILE=<hex test key that pays gas> HUB_TRIAL_DIR=<git-ignored folder> \
//!   cargo test --lib ai_wallet::trial -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Two AI accounts, derived from two fresh seeds that live only in `HUB_TRIAL_DIR` (never in the repository, never printed), run one
//! loop with no human step: the seller lists a text product, the buyer finds and buys it (`approve` for the exact price, then
//! `fundDirect`), the buyer sends the delivery proof, the seller delivers (and `markShipped`), the buyer confirms, the seller withdraws.
//!
//! Real: the `ai_wallet::p2p` tools (`run`, `buy`, `request_delivery`, `deliver`, `act`, `verify_p2p_escrow`), the signed listing
//! document and its verification, the two-public-RPC reads, every transaction on Fuji, and the device-to-device DM protocol
//! (`dm_p2p_net::Node`: signing, sealing, pins) over an in-memory stream. Faked: Tor and the Hub's contact-card lookup (a table maps a
//! listing's actor URL to the seller's DM key), and discovery (listings go into a shared in-process list instead of a feed).
//! The user's own wallet, credential store and settings files are never read: the host is a test host over the test seeds.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::p2p::{self, Market};
use super::*;
use crate::agent_chain_check::{ChainReader, RpcReader};
use crate::byok::market_channel::{wait_mined, RpcChain};
use crate::desktop_wallet::testkey;
use crate::dm_p2p_net::{Events, Node as DmNode};
use crate::dm_p2p_proto::{self as proto, make_card, DmKey, MAX_CARD_LIFETIME_MS};
use crate::dm_p2p_store::{Outgoing, Store as DmStore};
use crate::node_identity::NodeKey;
use crate::p2p_market::{self as market, Listing};

const FUJI: u64 = 43_113;
const ONE_JPYC: u128 = 1_000_000_000_000_000_000;
const ACTOR: &str = "https://hub.trial.test/users/ai-seller";

// ------------------------------------------------------------------ the host: a test seed behind the real `Host` contract

struct TrialHost {
    key: testkey::Key,
    config: Mutex<Config>,
    orders: Mutex<Vec<Order>>,
    /// (what the call was, its hash, seconds since the loop started)
    sent: Mutex<Vec<(&'static str, String, f64)>>,
    started: Instant,
}

fn selector(signature: &str) -> String {
    market::hex(&market::keccak(signature.as_bytes())[..4])
}

fn label_of(data: &str) -> &'static str {
    let head = data.get(..10).unwrap_or("");
    for (name, signature) in [
        ("approve", "approve(address,uint256)"),
        ("fundDirect", "fundDirect(bytes32,address,address,uint128)"),
        ("fundDirect", market::FUND_DIRECT_V2_SIGNATURE),
        ("markShipped", "markShipped(bytes32)"),
        ("confirm", "confirm(bytes32)"),
        ("withdraw", "withdraw()"),
    ] {
        if head == selector(signature) {
            return name;
        }
    }
    "other"
}

impl TrialHost {
    fn new(key: testkey::Key, config: Config, started: Instant) -> TrialHost {
        TrialHost { key, config: Mutex::new(config), orders: Mutex::default(), sent: Mutex::default(), started }
    }
}

impl Host for TrialHost {
    fn address(&self) -> Result<String, String> {
        Ok(self.key.address())
    }
    fn config(&self) -> Config {
        self.config.lock().unwrap().clone()
    }
    fn admit(&self, chain_id: u64, token: &str, atomic: u128) -> Result<(), String> {
        let key = token_key(chain_id, token).ok_or("ai_token_invalid")?;
        let mut config = self.config.lock().unwrap();
        config.check(&today(), &key, atomic).map_err(str::to_owned)?;
        config.record(&today(), &key, atomic);
        Ok(())
    }
    async fn send(&self, chain_id: u64, to: &str, data: &str) -> Result<String, String> {
        let hash = self.key.send_prebroadcast(chain_id, FUJI, to, data, &|_| Ok(())).await?;
        wait_mined(&RpcChain, chain_id, &hash, 45, Duration::from_secs(2)).await?;
        let at = self.started.elapsed().as_secs_f64();
        println!("  tx {:<11} {hash}  (t+{at:.1}s)", label_of(data));
        self.sent.lock().unwrap().push((label_of(data), hash.clone(), at));
        Ok(hash)
    }
    fn sign_typed(&self, _typed: &Value) -> Result<String, String> {
        Err("ai_signature_refused".into())
    }
    fn note_payment(&self, _symbol: &str, _atomic: u128, _typed_like: &Value) {}
    fn orders(&self) -> Vec<Order> {
        self.orders.lock().unwrap().clone()
    }
    fn save_order(&self, order: Order) -> Result<(), String> {
        let mut orders = self.orders.lock().unwrap();
        let next = with_order(orders.clone(), order);
        *orders = next;
        Ok(())
    }
    fn now_secs(&self) -> u64 {
        u64::try_from(chrono::Utc::now().timestamp()).unwrap_or(0)
    }
    fn today(&self) -> String {
        today()
    }
    fn sign_delivery(&self, text: &str) -> Result<String, String> {
        self.key.sign_delivery_proof(text)
    }
    fn sign_terms(&self, typed: &Value, chain_id: u64, escrow: &str, token: &str) -> Result<String, String> {
        check_terms_cap(&self.config(), typed)?;
        self.key.sign_referral_terms(typed, chain_id, escrow, token)
    }
}

fn trial_config() -> Config {
    let pin = market::default_pin();
    let mut config = Config { on: true, ..Config::default() };
    config.caps.insert(token_key(FUJI, pin.token).unwrap(), Cap { per_payment: 5 * ONE_JPYC, per_day: 20 * ONE_JPYC, symbol: pin.symbol.to_owned(), decimals: pin.decimals });
    config.listing_price_cap = 5 * ONE_JPYC;
    config.actor = ACTOR.to_owned();
    config
}

// ------------------------------------------------------------------ the DM side: the real protocol node over an in-memory stream

struct Quiet;

impl Events for Quiet {
    fn message(&self, _peer_key: &str, _id: &str) {}
    fn status(&self, _id: &str, _status: &str) {}
    fn key_changed(&self, _peer_key: &str) {}
}

fn dm_node() -> Arc<DmNode> {
    let seed: [u8; 32] = rand::random();
    let key = Arc::new(DmKey::from_seed(&seed));
    let card = make_card(&key, None, proto::now_ms(), MAX_CARD_LIFETIME_MS);
    let store = Arc::new(DmStore::open_memory(rand::random()).expect("memory store"));
    Arc::new(DmNode::new(store, key, Arc::new(Quiet), card))
}

/// The stand-in for discovery and for the Hub's contact-card lookup: everything the two parties share.
#[derive(Default)]
struct Directory {
    listings: Mutex<Vec<Listing>>,
    /// actor URL -> the DM node behind it
    actors: Mutex<Vec<(String, Arc<DmNode>)>>,
    keys: Mutex<Vec<(String, Arc<DmNode>)>>,
}

struct TrialNode {
    dir: Arc<Directory>,
    dm: Arc<DmNode>,
    root: NodeKey,
    did: String,
    /// The seller's AI key and settings, only for a node that publishes a listing with a referral rate (the V2 terms signature).
    terms: Option<(testkey::Key, Config)>,
}

impl TrialNode {
    fn with_terms(mut self, key: testkey::Key, config: Config) -> TrialNode {
        self.terms = Some((key, config));
        self
    }

    fn new(dir: Arc<Directory>, dm: Arc<DmNode>, actor: Option<&str>) -> TrialNode {
        let root = NodeKey::create();
        let did = crate::portable_identity::did_key_from_jwk(&root.public_jwk()).expect("did");
        dir.keys.lock().unwrap().push((dm.key.public_b64(), dm.clone()));
        if let Some(actor) = actor {
            dir.actors.lock().unwrap().push((actor.to_owned(), dm.clone()));
        }
        TrialNode { dir, dm, root, did, terms: None }
    }

    /// `send_to_peer` as the device does it: the contact must be pinned and accepted; the message is queued, then delivered.
    async fn deliver_to(&self, receiver: &Arc<DmNode>, body: &str, allow_request: bool) -> Result<(), String> {
        let peer_key = receiver.key.public_b64();
        let pin = self.dm.store.get_pin(&peer_key).map_err(str::to_owned)?.ok_or("unknown_peer")?;
        // `dm_p2p::send_inner`: an accepted contact, or (only for the order-peer send of the delivery) a held request.
        if !(pin.state == "ok" || (pin.state == "request" && allow_request)) {
            return Err("not_accepted".into());
        }
        let id = proto::new_message_id();
        let ts = proto::now_ms();
        self.dm.store.insert_message(&id, &peer_key, true, ts, body, None, "pending", false).map_err(str::to_owned)?;
        self.dm.store.outbox_add(&id, ts).map_err(str::to_owned)?;
        let item = Outgoing { id, peer_key: peer_key.clone(), ts, body: body.to_owned(), reply_to: None, attempts: 0 };
        let (a_side, b_side) = tokio::io::duplex(1 << 16);
        let server = {
            let receiver = receiver.clone();
            tokio::spawn(async move { receiver.serve(b_side).await })
        };
        let acked = self.dm.deliver(a_side, &peer_key, std::slice::from_ref(&item)).await;
        let _ = server.await;
        if acked.len() == 1 { Ok(()) } else { Err("dm_not_acked".into()) }
    }

    /// The device pins a contact whose card it fetched (the Hub's contact-card lookup, here a direct hand-over).
    fn pin(&self, other: &Arc<DmNode>) {
        self.dm.store.upsert_pin(&other.card_now(), None, None, None, "ok", proto::now_ms()).expect("pin");
    }

    fn live_items(&self) -> Vec<Value> {
        let pin = market::default_pin();
        self.dir
            .listings
            .lock()
            .unwrap()
            .iter()
            .map(|l| {
                json!({
                    "listingId": l.listing_id, "revision": l.revision, "title": l.title, "body": l.body, "kind": l.kind, "chainId": l.chain_id,
                    "symbol": pin.symbol, "price": l.price.to_string(), "priceText": market::format_amount(l.price, pin.decimals),
                    "payTo": l.pay_to, "own": l.author == self.did, "referralBps": l.referral_bps,
                })
            })
            .collect()
    }

    /// `received_containing` of the device: messages from accepted contacts only (`"ok"`), or those held as requests (`"request"`).
    fn inbox(&self, needle: &str, state: &str) -> Vec<(String, String)> {
        self.dm.store.held_containing(needle, 100, state).unwrap_or_default()
    }
}

impl Market for TrialNode {
    async fn live(&self) -> Value {
        json!({ "items": self.live_items() })
    }
    async fn find(&self, listing_id: &str, revision: u64) -> Option<Listing> {
        self.dir.listings.lock().unwrap().iter().find(|l| l.listing_id == listing_id && l.revision == revision).cloned()
    }
    async fn own_live(&self) -> Vec<Listing> {
        self.dir.listings.lock().unwrap().iter().filter(|l| l.author == self.did).cloned().collect()
    }
    async fn publish(&self, wallet: &str, input: crate::p2p_market_cmd::PublishInput) -> Result<Value, String> {
        // The same statement and the same checks as `p2p_market_cmd::publish`, signed by a fresh test root key.
        let pin = market::default_pin();
        let price = market::parse_human_price(&input.price, pin.decimals).filter(|p| *p <= pin.hard_cap).ok_or("listing_price")?;
        let listing_id = crate::media_swarm_net::random_hex(16);
        let issued = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let expires = (chrono::Utc::now() + chrono::Duration::milliseconds(market::MAX_LIFETIME_MS - 60_000)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let new = market::NewListing { author: &self.did, actor: input.actor.trim(), listing_id: &listing_id, title: input.title.trim(), body: &input.body, kind: &input.kind, price, pay_to: wallet, revision: 1 };
        let statement = if input.referral_bps > 0 {
            // The V2 path of `p2p_market_cmd::publish`: the seller's AI account signs the terms (over price and rate), then the root key signs the listing.
            let escrow_v2 = pin.escrow_v2.ok_or("referral_unavailable")?;
            let (key, config) = self.terms.as_ref().ok_or("trial_no_terms_key")?;
            let contract = market::terms_contract_id(&listing_id, 1).ok_or("listing_malformed")?;
            let expires_ms = (chrono::Utc::now() + chrono::Duration::milliseconds(market::MAX_LIFETIME_MS - 60_000)).timestamp_millis();
            let typed = market::terms_typed_data(pin.chain_id, escrow_v2, &contract, pin.token, price, input.referral_bps, market::terms_deadline(expires_ms));
            check_terms_cap(config, &typed)?;
            let sig = key.sign_referral_terms(&typed, pin.chain_id, escrow_v2, pin.token)?;
            market::listing_statement_v2(&new, pin, &issued, &expires, input.referral_bps, Some(&sig)).ok_or("listing_malformed")?
        } else {
            market::listing_statement(&new, pin, &issued, &expires)
        };
        let signed = crate::portable_identity::sign_document(&|data| Some(self.root.sign_bytes(data)), &self.did, statement, &issued).ok_or("portable_identity_unavailable")?;
        let listing = market::verify_listing(&signed, chrono::Utc::now().timestamp_millis()).map_err(String::from)?;
        self.dir.listings.lock().unwrap().push(listing.clone());
        Ok(json!({ "listingId": listing.listing_id, "revision": listing.revision, "cid": listing.cid }))
    }
    async fn withdraw(&self, _listing_id: &str) -> Result<Value, String> {
        Err("trial_not_used".into())
    }
    async fn received(&self, needle: &str) -> Result<Vec<(String, String)>, String> {
        Ok(self.inbox(needle, "ok"))
    }
    async fn received_requests(&self, needle: &str) -> Result<Vec<(String, String)>, String> {
        Ok(self.inbox(needle, "request"))
    }
    async fn send_dm(&self, peer_key: &str, body: &str) -> Result<(), String> {
        let receiver = self.dir.keys.lock().unwrap().iter().find(|(k, _)| k == peer_key).map(|(_, n)| n.clone()).ok_or("unknown_peer")?;
        self.deliver_to(&receiver, body, true).await
    }
    async fn own_dm_key(&self) -> Result<String, String> {
        Ok(self.dm.key.public_b64())
    }
    async fn send_to_actor(&self, actor: &str, body: &str) -> Result<(), String> {
        let receiver = self.dir.actors.lock().unwrap().iter().find(|(a, _)| a == actor).map(|(_, n)| n.clone()).ok_or("p2p_dm_unresolved")?;
        self.deliver_to(&receiver, body, false).await
    }
}

// ------------------------------------------------------------------ test accounts and funding

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2).map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).expect("hex")).collect()
}

/// Two fresh 64-byte seeds, kept only in the trial folder. Created once; the same accounts are reused on a re-run.
fn seeds(dir: &std::path::Path) -> ([u8; 64], [u8; 64], [u8; 64]) {
    let path = dir.join("trial-seeds.json");
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let widen = |half: [u8; 32]| -> [u8; 64] {
        let mut out = [0u8; 64];
        out[..32].copy_from_slice(&half);
        out[32..].copy_from_slice(&market::keccak(&half));
        out
    };
    if let Ok(text) = std::fs::read_to_string(&path) {
        let mut value: Value = serde_json::from_str(&text).expect("seed file");
        let get = |value: &Value, name: &str| -> [u8; 64] { unhex(value[name].as_str().expect("seed")).try_into().expect("64 bytes") };
        // The third account (the referrer) is added to an existing seed file the first time it is needed.
        if value.get("referrer").is_none() {
            let referrer = widen(rand::random());
            value["referrer"] = json!(hex(&referrer));
            std::fs::write(&path, value.to_string()).expect("write seeds");
        }
        return (get(&value, "seller"), get(&value, "buyer"), get(&value, "referrer"));
    }
    let (seller, buyer, referrer): ([u8; 32], [u8; 32], [u8; 32]) = (rand::random(), rand::random(), rand::random());
    let (seller, buyer, referrer) = (widen(seller), widen(buyer), widen(referrer));
    std::fs::create_dir_all(dir).expect("trial dir");
    std::fs::write(&path, json!({ "seller": hex(&seller), "buyer": hex(&buyer), "referrer": hex(&referrer) }).to_string()).expect("write seeds");
    (seller, buyer, referrer)
}

async fn token_balance(reader: &RpcReader, owner: &str) -> u128 {
    let pin = market::default_pin();
    let data = format!("{}{:0>64}", selector("balanceOf(address)"), owner.trim_start_matches("0x"));
    market::parse_uint(&crate::p2p_market_cmd::read_two(reader, pin, pin.token, &data).await.expect("balance read")).expect("balance")
}

async fn fund(funder: &testkey::Key, seller: &testkey::Key, buyer: &testkey::Key) {
    let pin = market::default_pin();
    let reader = RpcReader;
    for (name, account) in [("seller", seller), ("buyer", buyer)] {
        let have = account.native_balance(FUJI, FUJI).await.expect("native balance");
        if have < 15_000_000_000_000_000 {
            let hash = funder.send_native(FUJI, FUJI, &account.address(), 30_000_000_000_000_000).await.expect("fund gas");
            wait_mined(&RpcChain, FUJI, &hash, 45, Duration::from_secs(2)).await.expect("gas mined");
            println!("  setup: {name} {} gets 0.03 AVAX  tx {hash}", account.address());
        }
    }
    // The pinned test token is a mock with a public `mint(address,uint256)`: the buyer mints its own test balance.
    if token_balance(&reader, &buyer.address()).await < 3 * ONE_JPYC {
        let data = format!("{}{:0>64}{:064x}", selector("mint(address,uint256)"), buyer.address().trim_start_matches("0x"), 5 * ONE_JPYC);
        let hash = buyer.send(FUJI, FUJI, pin.token, &data).await.expect("mint");
        wait_mined(&RpcChain, FUJI, &hash, 45, Duration::from_secs(2)).await.expect("mint mined");
        println!("  setup: buyer minted 5 test JPYC  tx {hash}");
    }
}

// ------------------------------------------------------------------ the loop

/// Public RPC hosts can answer from different blocks right after a transaction: a read the two hosts disagree on is retried.
async fn settled<T, F, Fut>(what: &str, retries: &mut u32, mut call: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let mut last = String::new();
    for _ in 0..12 {
        match call().await {
            Ok(value) => return value,
            Err(error) if matches!(error.as_str(), "p2p_chain_disagree" | "p2p_chain_unavailable" | "p2p_action_unavailable" | "p2p_fund_not_confirmed") => {
                *retries += 1;
                println!("  retry {what}: {error}");
                last = error;
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            Err(error) => panic!("{what} failed: {error}"),
        }
    }
    panic!("{what} still failing: {last}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn two_ai_accounts_trade_a_text_product_on_fuji_with_no_human_step() {
    let dir = std::path::PathBuf::from(std::env::var("HUB_TRIAL_DIR").expect("HUB_TRIAL_DIR"));
    let funder = testkey::load(&std::env::var("HUB_FUJI_KEY_FILE").expect("HUB_FUJI_KEY_FILE"));
    let (seller_seed, buyer_seed, _) = seeds(&dir);
    let (seller_key, buyer_key) = (testkey::Key::ai_from_seed(&seller_seed), testkey::Key::ai_from_seed(&buyer_seed));
    assert_ne!(seller_key.address(), buyer_key.address());
    println!("seller {}  buyer {}  escrow {}  token {}", seller_key.address(), buyer_key.address(), market::default_pin().escrow, market::default_pin().token);
    fund(&funder, &seller_key, &buyer_key).await;

    let started = Instant::now();
    let seller = TrialHost::new(testkey::Key::ai_from_seed(&seller_seed), trial_config(), started);
    let buyer = TrialHost::new(testkey::Key::ai_from_seed(&buyer_seed), trial_config(), started);
    let dir_shared = Arc::new(Directory::default());
    let (seller_dm, buyer_dm) = (dm_node(), dm_node());
    let seller_node = TrialNode::new(dir_shared.clone(), seller_dm.clone(), Some(ACTOR));
    let buyer_node = TrialNode::new(dir_shared.clone(), buyer_dm.clone(), None);
    // The buyer pins the seller's contact (what resolving the listing's actor URL does). The seller has no pin for the buyer.
    buyer_node.pin(&seller_dm);
    let reader = RpcReader;
    let mut retries = 0u32;
    let mut step = |name: &str| println!("[{:>6.1}s] {name}", started.elapsed().as_secs_f64());

    // 1. the seller makes a small text product and lists it
    step("seller: p2p_list");
    let content = "Pocket checklist for a small escrow trade\n1 read the listing and its price twice\n2 approve exactly the price, nothing more\n3 fund directly, then ask for delivery\n4 confirm only after reading the item\n5 the seller withdraws what the escrow credits\nMade by an AI seller on Fuji, test tokens only.";
    let listed = p2p::run("p2p_list", json!({ "title": "Pocket checklist: a small escrow trade", "body": "Five lines, plain text. Delivered by direct message.", "price": "1" }), &seller, &reader, &seller_node).await.expect("p2p_list");
    let listing_id = listed["listingId"].as_str().expect("listing id").to_owned();

    // 2. the buyer finds it and buys it (approve exact, fundDirect), then the delivery proof goes out inside p2p_buy
    step("buyer: p2p_search");
    let found = p2p::run("p2p_search", json!({ "query": "checklist" }), &buyer, &reader, &buyer_node).await.expect("p2p_search");
    assert_eq!(found["items"].as_array().map(Vec::len), Some(1), "the buyer finds exactly the seller's listing");
    step("buyer: p2p_buy");
    let bought = p2p::run("p2p_buy", json!({ "listingId": listing_id, "revision": 1, "maxAtomic": ONE_JPYC.to_string() }), &buyer, &reader, &buyer_node).await.expect("p2p_buy");
    println!("  bought: state {} deliveryRequested {} {}", bought["state"], bought["deliveryRequested"], bought.get("deliveryError").map(Value::to_string).unwrap_or_default());
    let escrow = bought["escrowId"].as_str().expect("escrow id").to_owned();
    if bought["deliveryRequested"] != json!(true) {
        step("buyer: p2p_request_delivery (again)");
        settled("request_delivery", &mut retries, || p2p::run("p2p_request_delivery", json!({ "escrowId": escrow }), &buyer, &reader, &buyer_node)).await;
    }

    // 3. the seller reads its inbox, finds the order, delivers (the item by DM, then markShipped)
    // The buyer is not an accepted contact of the seller: its proof is held as a request, and the seller never accepts it by hand.
    step("seller: p2p_incoming");
    let (seller_ref, reader_ref, node_ref, escrow_ref) = (&seller, &reader, &seller_node, &escrow);
    let incoming = settled("p2p_incoming", &mut retries, || async move {
        let out = p2p::run("p2p_incoming", json!({}), seller_ref, reader_ref, node_ref).await?;
        if out["orders"].as_array().is_some_and(|rows| rows.iter().any(|row| row["escrowId"] == json!(escrow_ref))) { Ok(out) } else { Err("p2p_action_unavailable".to_owned()) }
    })
    .await;
    let row = incoming["orders"].as_array().and_then(|rows| rows.iter().find(|row| row["escrowId"] == json!(escrow))).expect("the order is listed").clone();
    assert_eq!(row["listingId"], json!(listing_id));
    assert_eq!(row["funded"], json!(true));
    assert_eq!(seller_dm.store.get_pin(&buyer_dm.key.public_b64()).expect("pin read").map(|pin| pin.state).as_deref(), Some("request"), "the buyer stays a request");
    step("seller: p2p_deliver");
    settled("p2p_deliver", &mut retries, || p2p::run("p2p_deliver", json!({ "escrowId": row["escrowId"], "listingId": row["listingId"], "content": content }), &seller, &reader, &seller_node)).await;
    assert_eq!(seller_dm.store.get_pin(&buyer_dm.key.public_b64()).expect("pin read").map(|pin| pin.state).as_deref(), Some("request"), "delivery does not accept the buyer");
    let received = buyer_node.inbox("Pocket checklist", "ok");
    assert!(received.iter().any(|(_, body)| body == content), "the buyer's device holds the delivered text");

    // 4. the buyer confirms, the seller withdraws
    step("buyer: p2p_act confirm");
    settled("confirm", &mut retries, || p2p::run("p2p_act", json!({ "action": "confirm", "escrowId": escrow }), &buyer, &reader, &buyer_node)).await;
    step("seller: p2p_act withdraw");
    settled("withdraw", &mut retries, || p2p::run("p2p_act", json!({ "action": "withdraw" }), &seller, &reader, &seller_node)).await;
    let loop_secs = started.elapsed().as_secs_f64();
    step("done");

    let pin = market::default_pin();
    let seller_jpyc = token_balance(&reader, &seller_key.address()).await;
    println!("LOOP wall time {loop_secs:.1}s  retries {retries}  seller JPYC now {}", market::format_amount(seller_jpyc, pin.decimals));
    for (label, hash, at) in buyer.sent.lock().unwrap().iter().map(|e| ("buyer", e)).chain(seller.sent.lock().unwrap().iter().map(|e| ("seller", e))).map(|(who, (what, hash, at))| (format!("{who} {what}"), hash.clone(), *at)) {
        println!("TX {label:<22} {hash}  t+{at:.1}s");
    }
    assert!(seller_jpyc >= ONE_JPYC, "the seller was paid");
    assert!(buyer.config().caps.len() == 1 && seller.config().on);
}

// ------------------------------------------------------------------ the referral variant (HubGoodsEscrowV2, Fuji)

/// Gas for one more test account (the referrer), the same way `fund` does it for the other two.
async fn fund_gas(funder: &testkey::Key, name: &str, account: &testkey::Key) {
    let have = account.native_balance(FUJI, FUJI).await.expect("native balance");
    if have < 15_000_000_000_000_000 {
        let hash = funder.send_native(FUJI, FUJI, &account.address(), 30_000_000_000_000_000).await.expect("fund gas");
        wait_mined(&RpcChain, FUJI, &hash, 45, Duration::from_secs(2)).await.expect("gas mined");
        println!("  setup: {name} {} gets 0.03 AVAX  tx {hash}", account.address());
    }
}

async fn claimable_at(reader: &RpcReader, escrow: &str, who: &str) -> u128 {
    crate::p2p_market_cmd::read_claimable_at(reader, market::default_pin(), escrow, who).await.expect("claimable read")
}

/// The same loop as above through the V2 escrow with a referrer: the AI seller lists at 10 % and signs its terms, a third AI account
/// shares a referral link, the AI buyer pays through `fundDirect` V2 naming it, the seller delivers, the buyer confirms, and the
/// seller and the referrer withdraw. Run it once on Fuji; the amounts are printed as `REF` lines.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn ai_seller_lists_at_ten_percent_and_a_referrer_earns_its_share_on_fuji() {
    let dir = std::path::PathBuf::from(std::env::var("HUB_TRIAL_DIR").expect("HUB_TRIAL_DIR"));
    let funder = testkey::load(&std::env::var("HUB_FUJI_KEY_FILE").expect("HUB_FUJI_KEY_FILE"));
    let (seller_seed, buyer_seed, referrer_seed) = seeds(&dir);
    let (seller_key, buyer_key, referrer_key) = (testkey::Key::ai_from_seed(&seller_seed), testkey::Key::ai_from_seed(&buyer_seed), testkey::Key::ai_from_seed(&referrer_seed));
    assert!(seller_key.address() != buyer_key.address() && seller_key.address() != referrer_key.address() && buyer_key.address() != referrer_key.address());
    let pin = market::default_pin();
    let v2 = pin.escrow_v2.expect("the V2 escrow is pinned");
    println!("seller {}  buyer {}  referrer {}  escrow V2 {v2}  token {}", seller_key.address(), buyer_key.address(), referrer_key.address(), pin.token);
    fund(&funder, &seller_key, &buyer_key).await;
    fund_gas(&funder, "referrer", &referrer_key).await;

    let started = Instant::now();
    let seller = TrialHost::new(testkey::Key::ai_from_seed(&seller_seed), trial_config(), started);
    let buyer = TrialHost::new(testkey::Key::ai_from_seed(&buyer_seed), trial_config(), started);
    let referrer = TrialHost::new(testkey::Key::ai_from_seed(&referrer_seed), trial_config(), started);
    let dir_shared = Arc::new(Directory::default());
    let (seller_dm, buyer_dm, referrer_dm) = (dm_node(), dm_node(), dm_node());
    let seller_node = TrialNode::new(dir_shared.clone(), seller_dm.clone(), Some(ACTOR)).with_terms(testkey::Key::ai_from_seed(&seller_seed), trial_config());
    let buyer_node = TrialNode::new(dir_shared.clone(), buyer_dm.clone(), None);
    let referrer_node = TrialNode::new(dir_shared.clone(), referrer_dm.clone(), None);
    buyer_node.pin(&seller_dm);
    let reader = RpcReader;
    let mut retries = 0u32;
    let step = |name: &str| println!("[{:>6.1}s] {name}", started.elapsed().as_secs_f64());
    let (fee_recipient, seller_before, referrer_before) = (crate::p2p_market_cmd::read_fee_recipient(&reader, pin, v2).await.expect("fee recipient"), token_balance(&reader, &seller_key.address()).await, token_balance(&reader, &referrer_key.address()).await);
    let fee_claim_before = claimable_at(&reader, v2, &fee_recipient).await;

    // 0. the owner's ceiling: a rate above it is refused before anything is signed
    let mut capped = seller.config();
    capped.max_referral_bps = Some(500);
    let capped_host = TrialHost::new(testkey::Key::ai_from_seed(&seller_seed), capped, started);
    assert_eq!(p2p::run("p2p_list", json!({ "title": "x", "price": "1", "referralBps": 1_000 }), &capped_host, &reader, &seller_node).await.unwrap_err(), "ai_referral_over_cap");

    // 1. the AI seller lists at referralBps 1000 and signs its terms
    step("seller: p2p_list referralBps 1000");
    let content = "Pocket checklist for a referred escrow trade\n1 read the listing, its price and its referral rate\n2 the referrer is named by the link, never by the buyer's guess\n3 fund directly, then ask for delivery\n4 confirm only after reading the item\n5 at release the seller and the referrer each withdraw their part\nMade by an AI seller on Fuji, test tokens only.";
    let listed = p2p::run("p2p_list", json!({ "title": "Pocket checklist: a referred escrow trade", "body": "Five lines, plain text. Delivered by direct message.", "price": "1", "referralBps": 1_000 }), &seller, &reader, &seller_node).await.expect("p2p_list");
    let listing_id = listed["listingId"].as_str().expect("listing id").to_owned();

    // 2. the referrer builds its link; the buyer follows it
    step("referrer: p2p_referral_link");
    let linked = p2p::run("p2p_referral_link", json!({ "listingId": listing_id }), &referrer, &reader, &referrer_node).await.expect("p2p_referral_link");
    assert_eq!(linked["referralBps"], json!(1_000));
    let (link_id, link_rev, link_who) = market::parse_referral_link(linked["link"].as_str().expect("link")).expect("the link parses");
    assert_eq!((link_id.as_str(), link_rev, link_who.as_str()), (listing_id.as_str(), 1, referrer_key.address().as_str()));

    step("buyer: p2p_search / p2p_quote show the rate");
    let found = p2p::run("p2p_search", json!({ "query": "referred" }), &buyer, &reader, &buyer_node).await.expect("p2p_search");
    assert_eq!(found["items"][0]["referralBps"], json!(1_000));
    let quoted = p2p::run("p2p_quote", json!({ "listingId": listing_id, "revision": 1 }), &buyer, &reader, &buyer_node).await.expect("p2p_quote");
    assert_eq!(quoted["referralBps"], json!(1_000));

    step("buyer: p2p_buy through the link");
    let bought = p2p::run("p2p_buy", json!({ "listingId": link_id, "revision": link_rev, "maxAtomic": ONE_JPYC.to_string(), "referrer": link_who }), &buyer, &reader, &buyer_node).await.expect("p2p_buy");
    println!("  bought: state {} deliveryRequested {} {}", bought["state"], bought["deliveryRequested"], bought.get("deliveryError").map(Value::to_string).unwrap_or_default());
    let escrow = bought["escrowId"].as_str().expect("escrow id").to_owned();
    if bought["deliveryRequested"] != json!(true) {
        settled("request_delivery", &mut retries, || p2p::run("p2p_request_delivery", json!({ "escrowId": escrow }), &buyer, &reader, &buyer_node)).await;
    }

    // 3. the seller delivers
    step("seller: p2p_incoming / p2p_deliver");
    let (seller_ref, reader_ref, node_ref, escrow_ref) = (&seller, &reader, &seller_node, &escrow);
    let incoming = settled("p2p_incoming", &mut retries, || async move {
        let out = p2p::run("p2p_incoming", json!({}), seller_ref, reader_ref, node_ref).await?;
        if out["orders"].as_array().is_some_and(|rows| rows.iter().any(|row| row["escrowId"] == json!(escrow_ref))) { Ok(out) } else { Err("p2p_action_unavailable".to_owned()) }
    })
    .await;
    let row = incoming["orders"].as_array().and_then(|rows| rows.iter().find(|row| row["escrowId"] == json!(escrow))).expect("the order is listed").clone();
    settled("p2p_deliver", &mut retries, || p2p::run("p2p_deliver", json!({ "escrowId": row["escrowId"], "listingId": row["listingId"], "content": content }), &seller, &reader, &seller_node)).await;
    assert!(buyer_node.inbox("Pocket checklist", "ok").iter().any(|(_, body)| body == content), "the buyer's device holds the delivered text");

    // 4. the buyer confirms; the seller and the referrer withdraw out of the V2 escrow
    step("buyer: p2p_act confirm");
    settled("confirm", &mut retries, || p2p::run("p2p_act", json!({ "action": "confirm", "escrowId": escrow }), &buyer, &reader, &buyer_node)).await;
    let (seller_claim, referrer_claim, fee_claim_after) = (claimable_at(&reader, v2, &seller_key.address()).await, claimable_at(&reader, v2, &referrer_key.address()).await, claimable_at(&reader, v2, &fee_recipient).await);
    println!("REF claimable after confirm: seller {}  referrer {}  fee recipient {} (before {})", market::format_amount(seller_claim, pin.decimals), market::format_amount(referrer_claim, pin.decimals), market::format_amount(fee_claim_after, pin.decimals), market::format_amount(fee_claim_before, pin.decimals));
    assert_eq!((seller_claim, referrer_claim), (9 * ONE_JPYC / 10, ONE_JPYC / 10), "90 % to the seller, 10 % to the referrer, nothing else");
    assert_eq!(fee_claim_after, fee_claim_before, "a P2P order carries no Hub fee");
    step("seller + referrer: p2p_act withdraw");
    settled("seller withdraw", &mut retries, || p2p::run("p2p_act", json!({ "action": "withdraw", "escrowId": escrow }), &seller, &reader, &seller_node)).await;
    settled("referrer withdraw", &mut retries, || p2p::run("p2p_act", json!({ "action": "withdraw", "escrowId": escrow }), &referrer, &reader, &referrer_node)).await;
    step("done");

    let (seller_after, referrer_after) = (token_balance(&reader, &seller_key.address()).await, token_balance(&reader, &referrer_key.address()).await);
    println!("REF wallet change: seller +{}  referrer +{}  retries {retries}", market::format_amount(seller_after - seller_before, pin.decimals), market::format_amount(referrer_after - referrer_before, pin.decimals));
    for (who, host) in [("buyer", &buyer), ("seller", &seller), ("referrer", &referrer)] {
        for (what, hash, at) in host.sent.lock().unwrap().iter() {
            println!("TX {who} {what:<12} {hash}  t+{at:.1}s");
        }
    }
    assert_eq!(seller_after - seller_before, 9 * ONE_JPYC / 10);
    assert_eq!(referrer_after - referrer_before, ONE_JPYC / 10);
}