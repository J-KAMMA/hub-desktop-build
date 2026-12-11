//! Avalanche Fuji end to end with the real Rust code, a test key and the sample sellers. Never run by default:
//! `HUB_FUJI_KEY_FILE=<test key file> cargo test --lib byok::market_live -- --ignored --nocapture --test-threads=1`
//! Testnet only: every signature and transaction is refused on any other chain. The user's wallet is not used.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;

use super::market::*;
use super::market_channel::*;
use super::market_direct::{self, TxState};
use super::market_plan::monthly_subscribe;
use crate::desktop_wallet::testkey;

const FUJI: u64 = 43113;
const PREPAID_BASE: &str = "https://jkamma-api-prepaid-testnet.jkamma-hub.workers.dev";
const PREPAID_SELLER: &str = "0xa72075593186175090c635ac9cb5a8b5bb91ca35";
const ECHO_BASE: &str = "https://jkamma-api-echo-testnet.jkamma-hub.workers.dev";
const ECHO_SELLER: &str = "0x21808288b85747bf1fb726b6564c54766d53b067";

struct TestWallet(testkey::Key, Mutex<u32>);

impl TestWallet {
    fn load() -> Self {
        TestWallet(testkey::load(&std::env::var("HUB_FUJI_KEY_FILE").expect("HUB_FUJI_KEY_FILE")), Mutex::new(0))
    }
    fn signed(&self) -> u32 {
        *self.1.lock().unwrap()
    }
}

impl Signer for TestWallet {
    async fn from_address(&self) -> Result<String, String> {
        Ok(self.0.address())
    }
    async fn sign(&self, _: &str, typed: &Value) -> Result<String, String> {
        *self.1.lock().unwrap() += 1;
        self.0.sign_typed(typed, FUJI)
    }
    fn sign_silent(&self, typed: &Value, chain_id: u64, contract: &str) -> Result<String, String> {
        validate_voucher(typed, chain_id, contract)?;
        self.0.sign_typed(typed, FUJI)
    }
}

impl Txs for TestWallet {
    async fn send_sequence(&self, chain_id: u64, calls: &[(String, String)], _: &str, sent: &(dyn Fn(&str) + Send + Sync)) -> Result<Vec<String>, String> {
        let mut hashes = vec![];
        for (to, data) in calls {
            let hash = self.0.send(chain_id, FUJI, to, data).await?;
            println!("tx {hash}");
            sent(&hash);
            wait_mined(&RpcChain, chain_id, &hash, 45, Duration::from_secs(2)).await?;
            hashes.push(hash);
        }
        Ok(hashes)
    }
    async fn send_one(&self, chain_id: u64, to: &str, data: &str, summary: &str) -> Result<String, String> {
        Ok(self.send_sequence(chain_id, &[(to.to_owned(), data.to_owned())], summary, &|_| {}).await?.remove(0))
    }
}

const PASS: u8 = 0;
/// The seller answers, the answer is lost.
const LOSE_REPLY: u8 = 1;
/// The paid request never leaves.
const LOSE_REQUEST: u8 = 2;

struct Lossy(HttpApiTransport, AtomicU8);

impl ApiTransport for Lossy {
    async fn send(&self, method: &str, url: &str, body: Option<&str>, pay: Pay<'_>) -> Result<ApiReply, String> {
        let how = if pay.is_some() { self.1.swap(PASS, Ordering::SeqCst) } else { PASS };
        if how == LOSE_REQUEST {
            return Err("byok_unreachable".into());
        }
        let reply = self.0.send(method, url, body, pay).await?;
        if let Some((name, _, _)) = pay {
            println!("{name} -> {} {:?} {}", reply.status, reply.payment_status, String::from_utf8_lossy(&reply.body).chars().take(120).collect::<String>());
        }
        if how == LOSE_REPLY { Err("byok_connection_lost".into()) } else { Ok(reply) }
    }
}

fn net() -> Network {
    builtin_networks().into_iter().find(|n| n.chain_id == FUJI).unwrap()
}

fn listing(base: &str, seller: &str) -> Listing {
    Listing {
        id: Some("live".into()),
        provider_name: "live".into(),
        base_url: base.into(),
        network: "eip155:43113".into(),
        max_price_atomic: 10_000,
        prices: vec![],
        payee_address: splitter_for(&net().factory, seller).unwrap(),
        seller_address: seller.into(),
        prepaid: None,
        monthly: None,
    }
}

fn lossy(base: &str) -> Lossy {
    Lossy(HttpApiTransport { base: base.into() }, AtomicU8::new(PASS))
}

fn tmp() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("hub-live-{}", uuid::Uuid::new_v4()))
}

async fn balance(address: &str) -> u128 {
    let data = format!("0x70a08231{:0>64}", &address[2..]);
    let answer = RpcChain.call(FUJI, &net().usdc, &data).await.unwrap();
    u128::from_str_radix(&answer[2..], 16).unwrap()
}

/// The public RPC answers from several nodes.
async fn balance_is(address: &str, want: u128) -> bool {
    for _ in 0..15 {
        if balance(address).await == want {
            return true;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    println!("balance {} want {want}", balance(address).await);
    false
}

fn get(text: &str) -> ApiRequest {
    let query = serde_json::Map::from_iter([("text".to_owned(), Value::from(text))]);
    ApiRequest { method: "GET".into(), path: "/echo".into(), query: Some(query), json_body: None, max_atomic: 10_000, prefs: None, pay_again: false }
}

#[tokio::test]
#[ignore]
async fn prepaid_open_calls_lost_reply_restart_and_close_request() {
    let (wallet, dir, cache, l, net) = (TestWallet::load(), tmp(), InfoCache::default(), listing(PREPAID_BASE, PREPAID_SELLER), net());
    let me = wallet.0.address();
    let before = balance(&me).await;
    let store = Store::new(dir.clone());
    let opened = channel_open(&RpcChain, &wallet, &wallet, &store, &cache, &net, &l, 100_000).await.unwrap();
    println!("opened {opened}");
    assert!(balance_is(&me, before - 100_000).await);
    let key = channel_key(&net, PREPAID_SELLER, &me);
    let t = lossy(PREPAID_BASE);
    let call = |text: &'static str| {
        let (t, wallet, l, net, dir, cache) = (&t, &wallet, &l, &net, &dir, &cache);
        async move {
            let store = Store::new(dir.clone()); // as after a restart
            let out = request_with(std::slice::from_ref(net), t, wallet, Some(&PayPlans { chain: &RpcChain, store: &store, cache }), l, &get(text)).await;
            let rec = store.channel(&channel_key(net, PREPAID_SELLER, &wallet.0.address())).unwrap().unwrap();
            (out, rec)
        }
    };
    for (text, signed) in [("one", "10000"), ("two", "20000")] {
        let (out, rec) = call(text).await;
        let out = out.unwrap();
        assert_eq!((out.status, out.payment_mode.as_str(), rec.last_signed.as_str(), rec.failures), (200, "channel", signed, 0));
        assert!(out.body.contains(text));
    }
    t.1.store(LOSE_REPLY, Ordering::SeqCst);
    let (out, rec) = call("lost").await;
    assert_eq!((out.err().as_deref(), rec.last_signed.as_str(), rec.failures), (Some("market_prepaid_unserved"), "30000", 1));
    let (out, rec) = call("after").await;
    assert_eq!((out.unwrap().status, rec.last_signed.as_str(), rec.failures), (200, "40000", 0));
    t.1.store(LOSE_REQUEST, Ordering::SeqCst);
    let (out, rec) = call("never").await;
    assert_eq!((out.err().as_deref(), rec.last_signed.as_str()), (Some("market_prepaid_unserved"), "50000"));
    let (out, rec) = call("last").await;
    assert_eq!((out.unwrap().status, rec.last_signed.as_str()), (200, "50000"), "the lost one is not paid for");
    assert_eq!(wallet.signed(), 0, "no prompt");
    let store = Store::new(dir.clone());
    let status = channel_status(&RpcChain, &wallet, &store, &cache, &net, &l).await.unwrap();
    println!("status {status}");
    assert_eq!((status["usable"].as_bool(), status["remainingAtomic"].as_str()), (Some(true), Some("50000")));
    // A device without the record may look at the channel, but not use it.
    let other = Store::new(tmp());
    let seen = channel_status(&RpcChain, &wallet, &other, &cache, &net, &l).await.unwrap();
    assert_eq!((seen["status"].as_str(), seen["usable"].as_bool()), (Some("open"), Some(false)));
    assert_eq!(channel_open(&RpcChain, &wallet, &wallet, &other, &cache, &net, &l, 10_000).await.err().as_deref(), Some("market_channel_record_missing"));
    let closing = channel_request_close(&RpcChain, &wallet, &wallet, &store, &cache, &net, &l).await.unwrap();
    println!("closing {closing}");
    let mut status = Value::Null;
    for _ in 0..15 {
        status = channel_status(&RpcChain, &wallet, &store, &cache, &net, &l).await.unwrap();
        if status["status"] == "closing" {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(status["status"], "closing");
    println!("key {}", store.channel(&key).unwrap().unwrap().channel_id);
}

#[tokio::test]
#[ignore]
async fn exact_lost_request_and_lost_reply_pay_once() {
    let (wallet, dir, cache, l, net) = (TestWallet::load(), tmp(), InfoCache::default(), listing(ECHO_BASE, ECHO_SELLER), net());
    let me = wallet.0.address();
    let t = lossy(ECHO_BASE);
    let call = |text: &'static str| {
        let (t, wallet, l, net, dir, cache) = (&t, &wallet, &l, &net, &dir, &cache);
        async move {
            let store = Store::new(dir.clone());
            request_with(std::slice::from_ref(net), t, wallet, Some(&PayPlans { chain: &RpcChain, store: &store, cache }), l, &get(text)).await
        }
    };
    let before = balance(&me).await;
    // The payment never reached the seller: the repeat pays with the same signature and is served.
    t.1.store(LOSE_REQUEST, Ordering::SeqCst);
    assert_eq!(call("a").await.err().as_deref(), Some("market_payment_unresolved"));
    assert_eq!(balance(&me).await, before);
    let out = call("a").await.unwrap();
    assert_eq!((out.status, out.payment_mode.as_str(), wallet.signed()), (200, "exact", 1));
    assert!(balance_is(&me, before - 10_000).await);
    // Paid and answered, the answer was lost: never paid again, and the user is told.
    t.1.store(LOSE_REPLY, Ordering::SeqCst);
    assert_eq!(call("b").await.err().as_deref(), Some("market_payment_unresolved"));
    assert!(balance_is(&me, before - 20_000).await);
    let again = call("b").await;
    println!("repeat of a lost reply: {:?}", again.as_ref().map(|o| o.status));
    assert_eq!(again.err().as_deref(), Some("market_payment_done_no_reply"));
    assert_eq!(wallet.signed(), 2);
    assert!(balance_is(&me, before - 20_000).await, "paid once");
}

#[tokio::test]
#[ignore]
async fn monthly_lost_reply_gives_the_token_without_paying_again() {
    let (wallet, dir, cache, l, net) = (TestWallet::load(), tmp(), InfoCache::default(), listing(ECHO_BASE, ECHO_SELLER), net());
    let me = wallet.0.address();
    let t = lossy(ECHO_BASE);
    let buy = || async {
        let store = Store::new(dir.clone());
        monthly_subscribe(std::slice::from_ref(&net), &t, &wallet, &PayPlans { chain: &RpcChain, store: &store, cache: &cache }, &l, Some("/echo"), now_secs(), false).await
    };
    let before = balance(&me).await;
    t.1.store(LOSE_REPLY, Ordering::SeqCst);
    assert_eq!(buy().await.err().as_deref(), Some("market_payment_unresolved"));
    assert!(balance_is(&me, before - 50_000).await);
    let out = buy().await.unwrap();
    assert_eq!((out["paidAtomic"].as_str(), out["quota"].as_u64(), wallet.signed()), (Some("50000"), Some(5), 1));
    let store = Store::new(dir.clone());
    let out = request_with(std::slice::from_ref(&net), &t, &wallet, Some(&PayPlans { chain: &RpcChain, store: &store, cache: &cache }), &l, &get("m")).await.unwrap();
    assert_eq!((out.status, out.payment_mode.as_str()), (200, "monthly"));
    assert!(balance_is(&me, before - 50_000).await, "paid once");
}

// ------------------------------------------------------------------ hub-direct (seller kit 0.5.1), real transport

use super::market_direct::{Auth, DirectRec};

#[derive(Default)]
struct DirectLog {
    /// Authorization nonces signed (one per payment).
    signed: Vec<String>,
    /// Hashes of the transactions this wallet broadcast.
    sent: Vec<String>,
    /// The record as it stood right after its hash was stored: replayed later to see how a finished payment is met.
    snapshots: Vec<(String, DirectRec)>,
    waits: Vec<u64>,
    mined_block: u64,
    /// head - block + 1 as the Desktop counted it each time it looked.
    confirmations: Vec<u64>,
}

struct DirectWallet {
    key: testkey::Key,
    dir: std::path::PathBuf,
    log: Mutex<DirectLog>,
}

impl DirectWallet {
    fn new(key: testkey::Key, dir: std::path::PathBuf) -> Self {
        DirectWallet { key, dir, log: Mutex::new(DirectLog::default()) }
    }
    fn funded(dir: std::path::PathBuf) -> Self {
        Self::new(testkey::load(&std::env::var("HUB_FUJI_KEY_FILE").expect("HUB_FUJI_KEY_FILE")), dir)
    }
}

impl Signer for DirectWallet {
    async fn from_address(&self) -> Result<String, String> {
        Ok(self.key.address())
    }
    async fn sign(&self, _: &str, _: &Value) -> Result<String, String> {
        Err("test_exact_signing_not_expected".into())
    }
    fn sign_direct(&self, typed: &Value, chain_id: u64, asset: &str, pay_to: &str) -> Result<String, String> {
        market_direct::validate_direct_typed(typed, chain_id, asset, pay_to, now_secs())?;
        let nonce = typed.pointer("/message/nonce").and_then(Value::as_str).unwrap_or("").to_owned();
        self.log.lock().unwrap().signed.push(nonce);
        self.key.sign_typed(typed, FUJI)
    }
    async fn send_direct(&self, chain_id: u64, to: &str, data: &str, _summary: &str, _symbol: &str, persist: &(dyn Fn(&str) -> Result<(), String> + Sync)) -> Result<String, String> {
        let wrapped = |hash: &str| {
            persist(hash)?;
            let held = market_direct::test_records(&Store::new(self.dir.clone()));
            self.log.lock().unwrap().snapshots.extend(held);
            Ok(())
        };
        let hash = self.key.send_prebroadcast(chain_id, FUJI, to, data, &wrapped).await?;
        println!("tx {hash}");
        self.log.lock().unwrap().sent.push(hash.clone());
        Ok(hash)
    }
    async fn direct_receipt(&self, chain_id: u64, tx: &str) -> Result<TxState, String> {
        let state = market_direct::chain_receipt(chain_id, tx).await?;
        if let TxState::Mined { block, .. } = state {
            self.log.lock().unwrap().mined_block = block;
        }
        Ok(state)
    }
    async fn direct_head(&self, chain_id: u64) -> Result<(u64, u64), String> {
        let (head, time) = market_direct::chain_head(chain_id).await?;
        let mut log = self.log.lock().unwrap();
        if log.mined_block != 0 {
            let count = (head + 1).saturating_sub(log.mined_block);
            println!("desktop confirmations head {head} block {} -> {count}", log.mined_block);
            log.confirmations.push(count);
        }
        Ok((head, time))
    }
    async fn direct_authorization(&self, chain_id: u64, asset: &str, from: &str, nonce: &str) -> Result<Auth, String> {
        market_direct::chain_authorization(chain_id, asset, from, nonce).await
    }
    async fn direct_wait(&self, seconds: u64) {
        println!("wait {seconds}s");
        self.log.lock().unwrap().waits.push(seconds);
        tokio::time::sleep(Duration::from_secs(seconds)).await;
    }
}

/// The real transport, watching the paid requests: (status, error word, retry-after). The header (it holds `r`) is never
/// printed.
struct Spy(HttpApiTransport, Mutex<Vec<(u16, String, Option<u64>)>>);

impl ApiTransport for Spy {
    async fn send(&self, method: &str, url: &str, body: Option<&str>, pay: Pay<'_>) -> Result<ApiReply, String> {
        let reply = self.0.send(method, url, body, pay).await?;
        if pay.is_some() {
            let error = serde_json::from_slice::<Value>(&reply.body).ok().and_then(|v| v["error"].as_str().map(str::to_owned)).unwrap_or_default();
            println!("paid request -> {} {error} status={:?} retry-after={:?}", reply.status, reply.payment_status, reply.retry_after);
            self.1.lock().unwrap().push((reply.status, error, reply.retry_after));
        }
        Ok(reply)
    }
}

fn spy(base: &str) -> Spy {
    Spy(HttpApiTransport { base: base.into() }, Mutex::new(vec![]))
}

/// What the seller asks for: `extra.minConfirmations` of its hub-direct entry (per call, or the monthly one).
async fn quoted_min_confirmations(base: &str, monthly: bool) -> u64 {
    let t = HttpApiTransport { base: base.into() };
    let reply = t.send("GET", &format!("{base}/echo?text=quote"), None, None).await.unwrap();
    assert_eq!(reply.status, 402);
    let body = serde_json::from_slice::<Value>(&reply.body).ok().unwrap_or(Value::Null);
    let quote = body.get("accepts").cloned().or_else(|| {
        let header = reply.payment_required.as_deref()?;
        use base64::{engine::general_purpose::STANDARD as B64, Engine};
        let raw = B64.decode(header).ok()?;
        serde_json::from_slice::<Value>(&raw).ok()?.get("accepts").cloned()
    });
    let accepts = quote.expect("accepts");
    let entry = accepts.as_array().unwrap().iter().find(|e| e["scheme"] == "hub-direct" && (e["extra"]["plan"] == "monthly") == monthly).expect("a hub-direct entry");
    println!("seller hub-direct entry (monthly={monthly}): minConfirmations={} maxAgeSeconds={} amount={}", entry["extra"]["minConfirmations"], entry["extra"]["maxAgeSeconds"], entry["amount"]);
    entry["extra"]["minConfirmations"].as_u64().unwrap()
}

async fn gas_report(hash: &str) {
    let receipt = market_direct::test_rpc(FUJI, "eth_getTransactionReceipt", serde_json::json!([hash])).await.unwrap();
    let hex = |v: &Value| u128::from_str_radix(v.as_str().unwrap_or("0x0").trim_start_matches("0x"), 16).unwrap_or(0);
    let (used, price) = (hex(&receipt["gasUsed"]), hex(&receipt["effectiveGasPrice"]));
    println!("gas {hash}: gasUsed={used} effectiveGasPrice={price} wei fee={} wei block={}", used * price, hex(&receipt["blockNumber"]));
}

fn plans_of<'a>(store: &'a Store, cache: &'a InfoCache) -> PayPlans<'a, RpcChain> {
    PayPlans { chain: &RpcChain, store, cache }
}

fn records(dir: &std::path::Path) -> Vec<(String, DirectRec)> {
    market_direct::test_records(&Store::new(dir.to_path_buf()))
}

fn snapshot_of(wallet: &DirectWallet) -> (String, DirectRec) {
    wallet.log.lock().unwrap().snapshots.last().cloned().expect("a snapshot")
}

/// The same header sent again by hand: what the seller says to a payment it has already served.
async fn raw_resend_of(rec: &DirectRec) -> u16 {
    let header = market_direct::header_of(rec).unwrap();
    let t = HttpApiTransport { base: rec.url.clone() };
    let reply = t.send(&rec.method, &rec.url, rec.body.as_deref(), Some((market_direct::HEADER, &header, None))).await.unwrap();
    let error = serde_json::from_slice::<Value>(&reply.body).ok().and_then(|v| v["error"].as_str().map(str::to_owned)).unwrap_or_default();
    println!("raw resend of the same header -> {} {error}", reply.status);
    reply.status
}

#[tokio::test]
#[ignore]
async fn direct_exact_pays_once_then_already_served() {
    let (dir, cache, l, net) = (tmp(), InfoCache::default(), listing(ECHO_BASE, ECHO_SELLER), net());
    let wallet = DirectWallet::funded(dir.clone());
    let me = wallet.key.address();
    let min = quoted_min_confirmations(ECHO_BASE, false).await;
    let t = spy(ECHO_BASE);
    let (usdc_before, avax_before) = (balance(&me).await, wallet.key.native_balance(FUJI, FUJI).await.unwrap());
    let store = Store::new(dir.clone());
    let out = request_with(std::slice::from_ref(&net), &t, &wallet, Some(&plans_of(&store, &cache)), &l, &get("direct-one")).await.unwrap();
    assert_eq!((out.status, out.payment_mode.as_str()), (200, "exact"));
    assert!(out.body.contains("direct-one"));
    {
        let log = wallet.log.lock().unwrap();
        assert_eq!((log.signed.len(), log.sent.len()), (1, 1), "one authorization, one transfer");
        println!("minConfirmations asked {min}; the Desktop's counts {:?}; waits {:?}", log.confirmations, log.waits);
        assert!(log.confirmations.last().is_some_and(|c| *c >= min));
    }
    println!("paid-request statuses {:?}", t.1.lock().unwrap().iter().map(|(s, e, _)| format!("{s} {e}")).collect::<Vec<_>>());
    assert!(records(&dir).is_empty(), "the record is cleared after a 200");
    let (hash, nonce) = {
        let log = wallet.log.lock().unwrap();
        (log.sent[0].clone(), log.signed[0].clone())
    };
    assert_eq!(market_direct::chain_authorization(FUJI, &net.usdc, &me, &nonce).await.unwrap(), Auth::UsedIn(Some(hash.clone())), "the authorization was used once, by this transaction");
    assert!(balance_is(&me, usdc_before - 10_000).await, "exactly one price left the wallet");
    gas_report(&hash).await;
    println!("avax {avax_before} -> {}", wallet.key.native_balance(FUJI, FUJI).await.unwrap());

    // The same request again with the finished payment's record: the seller says already_served, nothing is paid.
    let (key, rec) = snapshot_of(&wallet);
    assert_eq!(raw_resend_of(&rec).await, 409);
    let replay = tmp();
    market_direct::test_put(&Store::new(replay.clone()), &key, rec);
    let store2 = Store::new(replay.clone());
    let again = request_with(std::slice::from_ref(&net), &t, &wallet, Some(&plans_of(&store2, &cache)), &l, &get("direct-one")).await;
    println!("replay of the finished record: {:?}", again.as_ref().map(|o| o.status));
    assert_eq!(again.err().as_deref(), Some("market_payment_done_no_reply"));
    assert!(records(&replay).is_empty(), "already_served finishes the record");
    { let log = wallet.log.lock().unwrap(); assert_eq!((log.signed.len(), log.sent.len()), (1, 1), "never paid again"); }
    assert!(balance_is(&me, usdc_before - 10_000).await, "paid once");
}

#[tokio::test]
#[ignore]
async fn direct_monthly_pending_then_pass() {
    let (dir, cache, l, net) = (tmp(), InfoCache::default(), listing(ECHO_BASE, ECHO_SELLER), net());
    let wallet = DirectWallet::funded(dir.clone());
    let me = wallet.key.address();
    let min = quoted_min_confirmations(ECHO_BASE, true).await;
    let t = spy(ECHO_BASE);
    let usdc_before = balance(&me).await;
    let store = Store::new(dir.clone());
    let out = monthly_subscribe(std::slice::from_ref(&net), &t, &wallet, &plans_of(&store, &cache), &l, Some("/echo"), now_secs(), false).await.unwrap();
    println!("monthly result {out}");
    assert_eq!((out["paidAtomic"].as_str(), out["quota"].as_u64()), (Some("50000"), Some(5)));
    let statuses: Vec<(u16, String, Option<u64>)> = t.1.lock().unwrap().clone();
    println!("paid-request statuses {:?}", statuses.iter().map(|(s, e, r)| format!("{s} {e} retry-after={r:?}")).collect::<Vec<_>>());
    assert_eq!(statuses.last().map(|s| s.0), Some(200));
    {
        let log = wallet.log.lock().unwrap();
        assert_eq!((log.signed.len(), log.sent.len()), (1, 1), "exactly one on-chain transfer");
        println!("minConfirmations asked {min}; the Desktop's counts {:?}; waits {:?}", log.confirmations, log.waits);
    }
    assert!(records(&dir).is_empty(), "the record is cleared once the pass is stored");
    let (hash, nonce) = {
        let log = wallet.log.lock().unwrap();
        (log.sent[0].clone(), log.signed[0].clone())
    };
    assert_eq!(market_direct::chain_authorization(FUJI, &net.usdc, &me, &nonce).await.unwrap(), Auth::UsedIn(Some(hash.clone())));
    assert!(balance_is(&me, usdc_before - 50_000).await, "exactly the monthly price");
    gas_report(&hash).await;
    // The pass works without paying.
    let call = request_with(std::slice::from_ref(&net), &t, &wallet, Some(&plans_of(&store, &cache)), &l, &get("pass")).await.unwrap();
    assert_eq!((call.status, call.payment_mode.as_str()), (200, "monthly"));
    // The finished payment met again (a fresh device store holding its record): nothing is paid.
    let (key, rec) = snapshot_of(&wallet);
    let status = raw_resend_of(&rec).await;
    let replay = tmp();
    market_direct::test_put(&Store::new(replay.clone()), &key, rec);
    let store2 = Store::new(replay.clone());
    let again = monthly_subscribe(std::slice::from_ref(&net), &t, &wallet, &plans_of(&store2, &cache), &l, Some("/echo"), now_secs(), false).await;
    println!("replay of the finished monthly record: raw {status}, desktop {:?}", again.as_ref().map(|v| v.to_string()));
    assert_eq!(wallet.log.lock().unwrap().sent.len(), 1, "never paid again");
    assert!(balance_is(&me, usdc_before - 50_000).await, "paid once");
}

#[tokio::test]
#[ignore]
async fn direct_without_avax_stops_before_any_broadcast() {
    let (dir, cache, l, net) = (tmp(), InfoCache::default(), listing(ECHO_BASE, ECHO_SELLER), net());
    let wallet = DirectWallet::new(testkey::Key::random(), dir.clone());
    assert_eq!(wallet.key.native_balance(FUJI, FUJI).await.unwrap(), 0);
    let t = spy(ECHO_BASE);
    let store = Store::new(dir.clone());
    let first = request_with(std::slice::from_ref(&net), &t, &wallet, Some(&plans_of(&store, &cache)), &l, &get("nogas")).await;
    println!("zero-AVAX result: {:?}", first.as_ref().map(|o| o.status));
    assert_eq!(first.err().as_deref(), Some("market_gas_insufficient"));
    assert!(wallet.log.lock().unwrap().sent.is_empty(), "nothing broadcast");
    assert!(t.1.lock().unwrap().is_empty(), "the seller was never sent a payment header");
    assert!(records(&dir).is_empty(), "no record is left to block a later payment");
    // A later try is not blocked by the first one.
    let second = request_with(std::slice::from_ref(&net), &t, &wallet, Some(&plans_of(&store, &cache)), &l, &get("nogas")).await;
    assert_eq!(second.err().as_deref(), Some("market_gas_insufficient"));
    assert!(records(&dir).is_empty());
}
