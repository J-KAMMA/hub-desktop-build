//! "マイ API": what this wallet bought and what it earned, in one place (API market, desktop).
//!
//! * `mine`: for the listings the UI already has, what the wallet holds (monthly plan, prepaid balance, this month's
//!   spend from the local usage counter) and, for listings sold by this very wallet, the splitter's USDC balance and
//!   whether the splitter contract exists. Read only; chain errors show per entry and never raise a balance.
//! * `collect`: one wallet confirmation that (when needed) deploys the seller's splitter through the factory and then
//!   calls `distribute(USDC)`. Nothing here holds funds; anyone may call `distribute`, the contract pays the seller
//!   and the 1% Hub fee address. Fails closed on every mismatch.

use std::collections::HashSet;

use serde_json::{json, Value};

use super::market::{address_ok, amount_text, listing_net, split, usage_label, Asset, AssetId, Listing, Method, Network, Signer};
use super::market_channel::{channel_of, channel_status, keccak, listing_key, Chain, InfoCache, Store, Txs};

const MAX_LISTINGS: usize = 60;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn addr_word(address: &str) -> Result<String, String> {
    if !address_ok(address) {
        return Err("market_listing_invalid".into());
    }
    Ok(format!("{:0>64}", address[2..].to_lowercase()))
}

fn calldata(signature: &str, words: &[String]) -> String {
    format!("0x{}{}", hex(&keccak(signature.as_bytes())[..4]), words.concat())
}

/// One 32-byte word of an `eth_call` result as an integer that must fit in u128.
fn word_u128(result: &str) -> Result<u128, String> {
    let body = result.strip_prefix("0x").unwrap_or(result);
    if body.len() < 64 || !body.is_char_boundary(64) || !body[..64].bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("market_chain_bad_response".into());
    }
    if body[..32].bytes().any(|b| b != b'0') {
        return Err("market_chain_bad_response".into());
    }
    u128::from_str_radix(&body[32..64], 16).map_err(|_| "market_chain_bad_response".to_owned())
}

async fn usdc_balance<C: Chain>(chain: &C, net: &Network, holder: &str) -> Result<u128, String> {
    let data = calldata("balanceOf(address)", &[addr_word(holder)?]);
    word_u128(&chain.call(net.chain_id, &net.usdc, &data).await?)
}

/// True when the splitter exists and belongs to `seller`. A node answers "0x" for an address without code, so an empty
/// answer means "not deployed yet"; a different seller or a malformed answer is an error, never "deployed".
async fn splitter_deployed<C: Chain>(chain: &C, net: &Network, splitter: &str, seller: &str) -> Result<bool, String> {
    let answer = chain.call(net.chain_id, splitter, &calldata("seller()", &[])).await?;
    let body = answer.strip_prefix("0x").unwrap_or(&answer);
    if body.is_empty() {
        return Ok(false);
    }
    if body.len() != 64 || !body.bytes().all(|b| b.is_ascii_hexdigit()) || body[..24].bytes().any(|b| b != b'0') {
        return Err("market_chain_bad_response".into());
    }
    if format!("0x{}", body[24..].to_lowercase()) != seller.to_lowercase() {
        return Err("market_splitter_mismatch".into());
    }
    Ok(true)
}

/// This month's paid amount for a listing from the local usage counter (`byok_usage_month` shape).
pub fn spent_this_month(usage: &Value, listing: &Listing) -> u128 {
    let label = usage_label(listing, "");
    usage
        .get("rows")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter(|r| {
                    r.get("source").and_then(Value::as_str) == Some("market")
                        && r.get("model").and_then(Value::as_str) == Some(label.as_str())
                        && r.get("network").and_then(Value::as_str) == Some(listing.network.as_str())
                })
                .filter_map(|r| r.get("paidAtomic").and_then(Value::as_str).and_then(|v| v.parse::<u128>().ok()))
                .fold(0u128, u128::saturating_add)
        })
        .unwrap_or(0)
}

/// `{ address, using: [...], selling: [...] }`. See the module doc. Listings on a closed or invalid network are skipped.
pub async fn mine<C: Chain, S: Signer>(
    chain: &C,
    signer: &S,
    store: &Store,
    cache: &InfoCache,
    listings: &[Listing],
    usage: &Value,
    now: i64,
) -> Result<Value, String> {
    if listings.len() > MAX_LISTINGS {
        return Err("market_request_invalid".into());
    }
    let wallet = signer.from_address().await?.to_lowercase();
    let mut using: Vec<Value> = vec![];
    let mut selling: Vec<Value> = vec![];
    let mut seen: HashSet<String> = HashSet::new();
    for listing in listings {
        let Ok(net) = listing_net(listing) else { continue };
        let monthly = store.plan(&listing_key(listing)).ok().flatten().filter(|p| p.expires_at > now).map(|p| {
            json!({ "active": true, "expiresAt": p.expires_at, "quota": p.quota })
        });
        let (channel, channel_error) = if channel_of(&net).is_some() {
            match channel_status(chain, signer, store, cache, &net, listing).await {
                Ok(v) if matches!(v["status"].as_str(), Some("open" | "closing")) => (
                    Some(json!({ "status": v["status"], "usable": v["usable"], "remainingAtomic": v["remainingAtomic"], "depositAtomic": v["depositAtomic"] })),
                    Value::Null,
                ),
                Ok(_) => (None, Value::Null),
                Err(e) => (None, json!(e)),
            }
        } else {
            (None, Value::Null)
        };
        let spent = spent_this_month(usage, listing);
        if monthly.is_some() || channel.is_some() || spent > 0 {
            using.push(json!({
                "listingId": listing.id, "providerName": listing.provider_name, "network": listing.network,
                "monthly": monthly, "channel": channel, "channelError": channel_error,
                "spentThisMonthAtomic": spent.to_string(),
            }));
        }
        if listing.seller_address.to_lowercase() == wallet {
            let splitter = match net.payee_of(&wallet) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let dedupe = format!("{}|{splitter}", net.id);
            if !seen.insert(dedupe.clone()) {
                if let Some(entry) = selling.iter_mut().find(|e| e["key"] == json!(dedupe)) {
                    if let (Some(ids), Some(id)) = (entry["listingIds"].as_array_mut(), listing.id.as_ref()) {
                        ids.push(json!(id));
                    }
                }
                continue;
            }
            let deployed = splitter_deployed(chain, &net, &splitter, &wallet).await;
            let balance = usdc_balance(chain, &net, &splitter).await;
            let (deployed_v, balance_v, error) = match (&deployed, &balance) {
                (Ok(d), Ok(b)) => (json!(d), json!(b.to_string()), Value::Null),
                (Err(e), _) | (_, Err(e)) => (Value::Null, Value::Null, json!(e)),
            };
            // JPYC and AVAX held by a V2 splitter, each in its own unit (never summed with USDC).
            let mut others: Vec<Value> = vec![];
            if net.v2_on() {
                for asset in net.assets().into_iter().filter(|a| a.id != AssetId::Usdc && listing.max_for(a.id).is_some()) {
                    let held = match asset.method {
                        Method::Eip3009 => match chain.call(net.chain_id, &asset.address, &calldata("balanceOf(address)", &[addr_word(&splitter).unwrap_or_default()])).await {
                            Ok(a) => word_u128(&a),
                            Err(e) => Err(e),
                        },
                        Method::NativePay => native_collectable(chain, &net, &splitter).await,
                    };
                    others.push(match held {
                        Ok(v) => json!({ "asset": asset.id.as_str(), "atomic": v.to_string() }),
                        Err(e) => json!({ "asset": asset.id.as_str(), "atomic": Value::Null, "error": e }),
                    });
                }
            }
            selling.push(json!({
                "balances": others,
                "key": dedupe, "listingIds": listing.id.iter().collect::<Vec<_>>(), "providerName": listing.provider_name,
                "network": listing.network, "splitter": splitter, "deployed": deployed_v, "balanceAtomic": balance_v, "error": error,
            }));
        }
    }
    Ok(json!({ "address": wallet, "using": using, "selling": selling }))
}

/// The AVAX a splitter can still split: its balance minus the fee it already owes (`feeOwed(address(0))`).
async fn native_collectable<C: Chain>(chain: &C, net: &Network, splitter: &str) -> Result<u128, String> {
    let balance = chain.native_balance(net.chain_id, splitter).await?;
    // A splitter that is not deployed yet answers "0x": it owes nothing.
    let answer = chain.call(net.chain_id, splitter, &calldata("feeOwed(address)", &[addr_word(super::market::ZERO_ADDRESS)?])).await?;
    let owed = if answer.trim_start_matches("0x").is_empty() { 0 } else { word_u128(&answer)? };
    // The seller's share that an earlier refusal left waiting is paid by `paySellerNative`, not split again.
    Ok(balance.saturating_sub(owed).saturating_sub(native_seller_owed(chain, net, splitter).await))
}

/// The share of AVAX a seller that refused AVAX has waiting (`sellerOwed(address(0))`, split but not yet delivered). A splitter
/// that has no such view (or answers badly) counts as 0: nothing is retried then.
async fn native_seller_owed<C: Chain>(chain: &C, net: &Network, splitter: &str) -> u128 {
    match chain.call(net.chain_id, splitter, &calldata("sellerOwed(address)", &[addr_word(super::market::ZERO_ADDRESS).unwrap_or_default()])).await {
        Ok(answer) => word_u128(&answer).unwrap_or(0),
        Err(_) => 0,
    }
}

/// Pays the seller (and the Hub fee address) what the splitter holds, in every asset the listing accepts: USDC, JPYC
/// (`distribute(token)`) and AVAX (`distributeNative()`, then `paySellerNative()` when a share is waiting because the seller
/// refused AVAX earlier). One confirmation for the whole sequence. JPYC and AVAX need a V2 splitter; on V1 only USDC is collected.
/// `{ splitter, deployedNow, collectedAtomic, feeAtomic, sellerAtomic, remainingAtomic, txHashes, assets: [...] }`; the top-level
/// amounts are USDC (as before) and `assets` lists each asset's amounts in its own units.
pub async fn collect<C: Chain, T: Txs, S: Signer>(chain: &C, txs: &T, signer: &S, listing: &Listing) -> Result<Value, String> {
    let net = listing_net(listing)?;
    collect_on(&net, chain, txs, signer, listing).await
}

async fn collect_on<C: Chain, T: Txs, S: Signer>(net: &Network, chain: &C, txs: &T, signer: &S, listing: &Listing) -> Result<Value, String> {
    let wallet = signer.from_address().await?.to_lowercase();
    if listing.seller_address.to_lowercase() != wallet {
        return Err("market_not_seller".into());
    }
    let splitter = net.payee_of(&wallet)?;
    if splitter != listing.payee_address.to_lowercase() {
        return Err("market_payee_mismatch".into());
    }
    let deployed = splitter_deployed(chain, net, &splitter, &wallet).await?;
    // Each asset the listing accepts (USDC always, as before). What a not-yet-deployed splitter holds is read from its address.
    let assets: Vec<Asset> = net.assets().into_iter().filter(|a| a.id == AssetId::Usdc || (net.v2_on() && listing.max_for(a.id).is_some())).collect();
    let mut held: Vec<(Asset, u128)> = vec![];
    for asset in &assets {
        let amount = match asset.method {
            Method::Eip3009 => {
                let data = calldata("balanceOf(address)", &[addr_word(&splitter)?]);
                word_u128(&chain.call(net.chain_id, &asset.address, &data).await?)?
            }
            Method::NativePay => native_collectable(chain, net, &splitter).await?,
        };
        held.push((asset.clone(), amount));
    }
    let owed_native = if net.v2_on() && assets.iter().any(|a| a.method == Method::NativePay) && deployed { native_seller_owed(chain, net, &splitter).await } else { 0 };
    if held.iter().all(|(_, amount)| *amount == 0) && owed_native == 0 {
        return Err("market_nothing_to_collect".into());
    }
    let mut calls: Vec<(String, String)> = vec![];
    if !deployed {
        let factory = if net.v2_on() { &net.factory_v2 } else { &net.factory };
        calls.push((factory.to_lowercase(), calldata("deploy(address)", &[addr_word(&wallet)?])));
    }
    let mut lines: Vec<String> = vec![];
    for (asset, amount) in &held {
        if *amount == 0 {
            continue;
        }
        let (fee, to_seller) = split(*amount);
        match asset.method {
            Method::Eip3009 => calls.push((splitter.clone(), calldata("distribute(address)", &[addr_word(&asset.address)?]))),
            Method::NativePay => calls.push((splitter.clone(), calldata("distributeNative()", &[]))),
        }
        let show = |v: u128| if asset.decimals == 6 { format!("{}.{:06}", v / 1_000_000, v % 1_000_000) } else { amount_text(v, asset.decimals) };
        lines.push(format!("受け取る額: {} {s}（Hub手数料 1% = {} {s} を引いて、あなたへ {} {s}）", show(*amount), show(fee), show(to_seller), s = asset.symbol));
    }
    if owed_native > 0 {
        calls.push((splitter.clone(), calldata("paySellerNative()", &[])));
        lines.push(format!("前に届かなかった AVAX の取り分 {} AVAX を、もう一度あなたへ送ります。", amount_text(owed_native, 18)));
    }
    let summary = format!(
        "API市場の売上の受け取り（{}）\n{}\nスプリッター: {splitter}\n{}分配はスプリッター契約が行い、Hub が資金を預かることはありません。ガス代はあなたの負担です。",
        super::market::network_label(net),
        lines.join("\n"),
        if deployed { "" } else { "手順1: あなたのスプリッターを作成（初回のみ）\n手順2以降: 分配\n" },
    );
    let hashes = txs.send_sequence(net.chain_id, &calls, &summary, &|_| {}).await?;
    if !splitter_deployed(chain, net, &splitter, &wallet).await? {
        return Err("market_collect_not_confirmed".into());
    }
    let usdc_held = held.iter().find(|(a, _)| a.id == AssetId::Usdc).map_or(0, |(_, v)| *v);
    let (usdc_fee, usdc_seller) = split(usdc_held);
    let remaining = usdc_balance(chain, net, &splitter).await?;
    let per_asset: Vec<Value> = held
        .iter()
        .map(|(a, v)| {
            let (fee, seller) = split(*v);
            json!({ "asset": a.id.as_str(), "collectedAtomic": v.to_string(), "feeAtomic": fee.to_string(), "sellerAtomic": seller.to_string() })
        })
        .collect();
    Ok(json!({
        "splitter": splitter, "deployedNow": !deployed, "collectedAtomic": usdc_held.to_string(), "feeAtomic": usdc_fee.to_string(),
        "sellerAtomic": usdc_seller.to_string(), "remainingAtomic": remaining.to_string(), "txHashes": hashes, "assets": per_asset,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::byok::market::{builtin_networks, splitter_for};
    use crate::byok::market_channel::{channel_id_for, ChannelRec, PlanRec};
    use std::collections::HashMap;
    use std::sync::Mutex;

    const SELLER: &str = "0x1234567890abcdef1234567890abcdef12345678";
    const OTHER: &str = "0x9999999999999999999999999999999999999999";
    const FACTORY: &str = "0xfec216a319e9938cc61e2cf7f0836f09cd98cdd9";
    const USDC: &str = "0x5425890298aed601595a70ab815c96711a31bc65";

    fn net() -> Network {
        builtin_networks().into_iter().find(|n| n.chain_id == 43113).unwrap()
    }
    fn listing(id: &str, seller: &str) -> Listing {
        Listing {
            id: Some(id.into()),
            provider_name: format!("P-{id}"),
            base_url: "https://api.example.com/v1".into(),
            network: "eip155:43113".into(),
            max_price_atomic: 10_000,
            prices: vec![],
            payee_address: splitter_for(FACTORY, seller).unwrap(),
            seller_address: seller.into(),
            prepaid: None,
            monthly: None,
        }
    }
    fn tmp() -> Store {
        Store::new(std::env::temp_dir().join(format!("hub-mine-{}", uuid::Uuid::new_v4())))
    }
    fn uint(v: u128) -> String {
        format!("0x{v:064x}")
    }
    fn word(a: &str) -> String {
        format!("{:0>64}", a.trim_start_matches("0x"))
    }

    struct MockChain {
        answers: Mutex<HashMap<String, String>>,
        native: Mutex<HashMap<String, u128>>,
    }
    impl MockChain {
        fn new() -> Self {
            MockChain { answers: Mutex::new(HashMap::new()), native: Mutex::new(HashMap::new()) }
        }
        fn set(&self, to: &str, data: String, result: String) {
            self.answers.lock().unwrap().insert(format!("{to}|{data}"), result);
        }
        fn balance(&self, holder: &str, v: u128) {
            self.set(USDC, calldata("balanceOf(address)", &[addr_word(holder).unwrap()]), uint(v));
        }
        fn splitter_seller(&self, splitter: &str, seller: Option<&str>) {
            self.set(splitter, calldata("seller()", &[]), seller.map(|s| format!("0x{}", word(s))).unwrap_or_else(|| "0x".into()));
        }
    }
    impl Chain for MockChain {
        async fn call(&self, _: u64, to: &str, data: &str) -> Result<String, String> {
            self.answers.lock().unwrap().get(&format!("{to}|{data}")).cloned().ok_or_else(|| "mock_no_answer".to_owned())
        }
        async fn receipt_ok(&self, _: u64, _: &str) -> Result<Option<bool>, String> {
            Ok(Some(true))
        }
        async fn native_balance(&self, _: u64, address: &str) -> Result<u128, String> {
            self.native.lock().unwrap().get(address).copied().ok_or_else(|| "mock_no_answer".to_owned())
        }
    }

    struct MockSigner(&'static str);
    impl Signer for MockSigner {
        async fn from_address(&self) -> Result<String, String> {
            Ok(self.0.into())
        }
        async fn sign(&self, _: &str, _: &Value) -> Result<String, String> {
            Err("not_used".into())
        }
    }

    struct MockTxs<'a> {
        chain: &'a MockChain,
        sent: Mutex<Vec<(Vec<(String, String)>, String)>>,
        after: Box<dyn Fn(&MockChain) + Send + Sync>,
    }
    impl Txs for MockTxs<'_> {
        async fn send_sequence(&self, _: u64, calls: &[(String, String)], summary: &str, _: &(dyn Fn(&str) + Send + Sync)) -> Result<Vec<String>, String> {
            self.sent.lock().unwrap().push((calls.to_vec(), summary.to_owned()));
            (self.after)(self.chain);
            Ok(calls.iter().enumerate().map(|(i, _)| format!("0x{:064x}", i + 1)).collect())
        }
        async fn send_one(&self, _: u64, _: &str, _: &str, _: &str) -> Result<String, String> {
            Err("not_used".into())
        }
    }

    fn block<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    #[test]
    fn selectors_match_the_contracts() {
        assert_eq!(&calldata("balanceOf(address)", &[])[..10], "0x70a08231");
        assert_eq!(&calldata("seller()", &[])[..10], "0x08551a53");
        assert_eq!(calldata("deploy(address)", &[addr_word(SELLER).unwrap()]).len(), 10 + 64);
        assert!(addr_word("0x12").is_err());
        assert!(word_u128("0x").is_err());
        assert!(word_u128(&format!("0x{}", "f".repeat(64))).is_err());
        assert_eq!(word_u128(&uint(7)).unwrap(), 7);
    }

    #[test]
    fn spent_sums_only_this_listings_market_rows() {
        let l = listing("a", OTHER);
        let usage = json!({"rows": [
            {"source": "market", "model": "P-a", "network": "eip155:43113", "paidAtomic": "2500"},
            {"source": "market", "model": "P-a", "network": "eip155:84532", "paidAtomic": "999"},
            {"source": "market", "model": "P-b", "network": "eip155:43113", "paidAtomic": "999"},
            {"source": "chat", "model": "P-a", "network": "eip155:43113", "paidAtomic": "999"},
            {"source": "market", "model": "P-a", "network": "eip155:43113", "paidAtomic": "500"},
        ]});
        assert_eq!(spent_this_month(&usage, &l), 3000);
        assert_eq!(spent_this_month(&json!({}), &l), 0);
    }

    #[test]
    fn mine_lists_what_is_held_and_skips_the_rest() {
        let chain = MockChain::new();
        let store = tmp();
        let cache = InfoCache::default();
        let (a, mut b, mut c) = (listing("a", SELLER), listing("b", SELLER), listing("c", SELLER));
        c.base_url = "https://third.example.com/v1".into();
        b.base_url = "https://other.example.com/v1".into(); // a plan token belongs to (network, seller, base url)
        // a: active monthly. b: expired monthly (not held). c: only usage this month.
        store.set_plan(&listing_key(&a), PlanRec { token: "t".into(), expires_at: 2_000, quota: Some(100), price_atomic: "5".into(), purchased_at: 1 }).unwrap();
        store.set_plan(&listing_key(&b), PlanRec { token: "t".into(), expires_at: 500, quota: None, price_atomic: "5".into(), purchased_at: 1 }).unwrap();
        let usage = json!({"rows": [{"source": "market", "model": "P-c", "network": "eip155:43113", "paidAtomic": "7000"}]});
        // Unrelated wallet, so the selling half stays empty; chain errors on the channel half show as channelError.
        let out = block(mine(&chain, &MockSigner(OTHER), &store, &cache, &[a, b, c], &usage, 1_000)).unwrap();
        let using = out["using"].as_array().unwrap();
        assert_eq!(using.len(), 2);
        assert_eq!(using[0]["listingId"], "a");
        assert_eq!(using[0]["monthly"], json!({"active": true, "expiresAt": 2000, "quota": 100}));
        assert_eq!(using[0]["spentThisMonthAtomic"], "0");
        assert!(using[0]["channel"].is_null());
        assert!(using[0]["channelError"].is_string());
        assert_eq!(using[1]["listingId"], "c");
        assert!(using[1]["monthly"].is_null());
        assert_eq!(using[1]["spentThisMonthAtomic"], "7000");
        assert_eq!(out["selling"], json!([]));
    }

    #[test]
    fn mine_reports_an_open_prepaid_balance() {
        let n = net();
        let contract = channel_of(&n).unwrap();
        let l = listing("a", SELLER);
        let id = channel_id_for(OTHER, SELLER, USDC, 0).unwrap();
        let chain = MockChain::new();
        chain.set(
            &contract,
            calldata("getChannel(bytes32)", &[id.trim_start_matches("0x").to_owned()]),
            format!("0x{}{}{}{:064x}{:064x}{:064x}", word(OTHER), word(SELLER), word(USDC), 1_000_000u128, 0u128, 1u128),
        );
        chain.set(&contract, calldata("challengePeriod()", &[]), uint(86_400));
        let store = tmp();
        store.set_channel(&crate::byok::market_channel::channel_key(&n, SELLER, OTHER), ChannelRec { channel_id: id, last_signed: "250000".into(), v: 1, ..Default::default() }).unwrap();
        let out = block(mine(&chain, &MockSigner(OTHER), &store, &InfoCache::default(), &[l], &json!({}), 1_000)).unwrap();
        let row = &out["using"][0];
        assert_eq!(row["channel"]["status"], "open");
        assert_eq!(row["channel"]["remainingAtomic"], "750000");
        assert_eq!(row["channel"]["depositAtomic"], "1000000");
        assert_eq!(row["channel"]["usable"], true);
        assert!(row["channelError"].is_null());
        // Another device's channel: the deposit, and that it cannot be used here.
        chain.set(&contract, calldata("nextNonce(bytes32)", &[hex(&keccak(format!("{}{}{}", word(OTHER), word(SELLER), word(USDC)).as_bytes().chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap()).collect::<Vec<_>>().as_slice()))]), uint(1));
        let out = block(mine(&chain, &MockSigner(OTHER), &tmp(), &InfoCache::default(), &[listing("a", SELLER)], &json!({}), 1_000)).unwrap();
        let row = &out["using"][0]["channel"];
        assert_eq!((row["usable"].as_bool(), row["remainingAtomic"].is_null(), row["depositAtomic"].as_str()), (Some(false), true, Some("1000000")), "{out}");
    }

    #[test]
    fn mine_reports_the_sellers_splitter_once_and_fails_closed_per_entry() {
        let splitter = splitter_for(FACTORY, SELLER).unwrap();
        let chain = MockChain::new();
        chain.splitter_seller(&splitter, Some(SELLER));
        chain.balance(&splitter, 12_340_000);
        let out = block(mine(
            &chain, &MockSigner(SELLER), &tmp(), &InfoCache::default(), &[listing("a", SELLER), listing("b", SELLER), listing("x", OTHER)], &json!({}), 1,
        ))
        .unwrap();
        let selling = out["selling"].as_array().unwrap();
        assert_eq!(selling.len(), 1);
        assert_eq!(selling[0]["listingIds"], json!(["a", "b"]));
        assert_eq!(selling[0]["deployed"], true);
        assert_eq!(selling[0]["balanceAtomic"], "12340000");
        assert_eq!(selling[0]["splitter"], json!(splitter));
        // Not deployed yet: funds can already sit at the CREATE2 address.
        let fresh = MockChain::new();
        fresh.splitter_seller(&splitter, None);
        fresh.balance(&splitter, 5);
        let out = block(mine(&fresh, &MockSigner(SELLER), &tmp(), &InfoCache::default(), &[listing("a", SELLER)], &json!({}), 1)).unwrap();
        assert_eq!(out["selling"][0]["deployed"], false);
        assert_eq!(out["selling"][0]["balanceAtomic"], "5");
        // A chain error never becomes a balance.
        let broken = MockChain::new();
        let out = block(mine(&broken, &MockSigner(SELLER), &tmp(), &InfoCache::default(), &[listing("a", SELLER)], &json!({}), 1)).unwrap();
        assert!(out["selling"][0]["balanceAtomic"].is_null());
        assert_eq!(out["selling"][0]["error"], "mock_no_answer");
        // A splitter owned by someone else is an error, not "deployed".
        let wrong = MockChain::new();
        wrong.splitter_seller(&splitter, Some(OTHER));
        wrong.balance(&splitter, 5);
        let out = block(mine(&wrong, &MockSigner(SELLER), &tmp(), &InfoCache::default(), &[listing("a", SELLER)], &json!({}), 1)).unwrap();
        assert_eq!(out["selling"][0]["error"], "market_splitter_mismatch");
    }

    #[test]
    fn mine_refuses_too_many_listings() {
        let many: Vec<Listing> = (0..61).map(|i| listing(&i.to_string(), SELLER)).collect();
        let err = block(mine(&MockChain::new(), &MockSigner(SELLER), &tmp(), &InfoCache::default(), &many, &json!({}), 1)).unwrap_err();
        assert_eq!(err, "market_request_invalid");
    }

    fn txs(chain: &MockChain, after: Box<dyn Fn(&MockChain) + Send + Sync>) -> MockTxs<'_> {
        MockTxs { chain, sent: Mutex::new(vec![]), after }
    }

    #[test]
    fn collect_deploys_then_distributes_in_one_confirmation() {
        let splitter = splitter_for(FACTORY, SELLER).unwrap();
        let chain = MockChain::new();
        chain.splitter_seller(&splitter, None);
        chain.balance(&splitter, 10_000_000);
        let s = splitter.clone();
        let t = txs(&chain, Box::new(move |c| {
            c.splitter_seller(&s, Some(SELLER));
            c.balance(&s, 0);
        }));
        let out = block(collect(&chain, &t, &MockSigner(SELLER), &listing("a", SELLER))).unwrap();
        let sent = t.sent.lock().unwrap();
        assert_eq!(sent.len(), 1, "one confirmation");
        assert_eq!(sent[0].0.len(), 2);
        assert_eq!(sent[0].0[0], (FACTORY.to_owned(), calldata("deploy(address)", &[addr_word(SELLER).unwrap()])));
        assert_eq!(sent[0].0[1], (splitter.clone(), calldata("distribute(address)", &[addr_word(USDC).unwrap()])));
        assert!(sent[0].1.contains("10.000000 USDC") && sent[0].1.contains("0.100000"));
        assert_eq!(out["deployedNow"], true);
        assert_eq!(out["feeAtomic"], "100000");
        assert_eq!(out["sellerAtomic"], "9900000");
        assert_eq!(out["remainingAtomic"], "0");
        assert_eq!(out["txHashes"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn collect_skips_the_deploy_when_the_splitter_exists() {
        let splitter = splitter_for(FACTORY, SELLER).unwrap();
        let chain = MockChain::new();
        chain.splitter_seller(&splitter, Some(SELLER));
        chain.balance(&splitter, 1_000_000);
        let t = txs(&chain, Box::new(|_| {}));
        let out = block(collect(&chain, &t, &MockSigner(SELLER), &listing("a", SELLER))).unwrap();
        assert_eq!(t.sent.lock().unwrap()[0].0.len(), 1);
        assert_eq!(out["deployedNow"], false);
    }

    #[test]
    fn collect_fails_closed() {
        let splitter = splitter_for(FACTORY, SELLER).unwrap();
        // Not the seller's wallet: nothing is sent.
        let chain = MockChain::new();
        chain.splitter_seller(&splitter, Some(SELLER));
        chain.balance(&splitter, 1_000_000);
        let t = txs(&chain, Box::new(|_| {}));
        assert_eq!(block(collect(&chain, &t, &MockSigner(OTHER), &listing("a", SELLER))).unwrap_err(), "market_not_seller");
        // Payee that is not the CREATE2 splitter.
        let mut bad = listing("a", SELLER);
        bad.payee_address = OTHER.into();
        assert_eq!(block(collect(&chain, &t, &MockSigner(SELLER), &bad)).unwrap_err(), "market_payee_mismatch");
        // Nothing to collect.
        chain.balance(&splitter, 0);
        assert_eq!(block(collect(&chain, &t, &MockSigner(SELLER), &listing("a", SELLER))).unwrap_err(), "market_nothing_to_collect");
        // Chain unreachable: no transaction.
        let silent = MockChain::new();
        let t2 = txs(&silent, Box::new(|_| {}));
        assert_eq!(block(collect(&silent, &t2, &MockSigner(SELLER), &listing("a", SELLER))).unwrap_err(), "mock_no_answer");
        // Closed mainnet.
        let mut main = listing("a", SELLER);
        main.network = "eip155:43114".into();
        assert!(block(collect(&chain, &t, &MockSigner(SELLER), &main)).is_err());
        assert!(t.sent.lock().unwrap().is_empty() && t2.sent.lock().unwrap().is_empty());
        // The deploy did not land: reported as not confirmed.
        let chain3 = MockChain::new();
        chain3.splitter_seller(&splitter, None);
        chain3.balance(&splitter, 1_000_000);
        let t3 = txs(&chain3, Box::new(|_| {}));
        assert_eq!(block(collect(&chain3, &t3, &MockSigner(SELLER), &listing("a", SELLER))).unwrap_err(), "market_collect_not_confirmed");
    }

    // ---- JPYC and AVAX (V2 splitter)

    const V2_FACTORY: &str = "0x00000000000000000000000000000000000f4c72";
    const V2_HASH: &str = "0x1111111111111111111111111111111111111111111111111111111111111111";
    const JPYC: &str = "0xe7c3d8c9a439fede00d2600032d5db0be71c3c29";

    fn v2_net() -> Network {
        Network { factory_v2: V2_FACTORY.into(), init_hash_v2: V2_HASH.into(), ..net() }
    }
    fn v2_listing(seller: &str) -> Listing {
        use crate::byok::market::ListedPrice;
        Listing {
            prices: vec![
                ListedPrice { asset: "usdc".into(), price_atomic: 10, max_price_atomic: 10_000 },
                ListedPrice { asset: "jpyc".into(), price_atomic: 1, max_price_atomic: 1_000 },
                ListedPrice { asset: "avax".into(), price_atomic: 1, max_price_atomic: 1_000 },
            ],
            payee_address: v2_net().payee_of(seller).unwrap(),
            ..listing("a", seller)
        }
    }

    #[test]
    fn collect_pays_out_every_listed_asset_in_one_confirmation() {
        let net = v2_net();
        let splitter = net.payee_of(SELLER).unwrap();
        let chain = MockChain::new();
        chain.splitter_seller(&splitter, Some(SELLER));
        chain.balance(&splitter, 0);
        chain.set(JPYC, calldata("balanceOf(address)", &[addr_word(&splitter).unwrap()]), uint(2_000_000_000_000_000_000));
        chain.native.lock().unwrap().insert(splitter.clone(), 5_000_000_000_000_000_000);
        chain.set(&splitter, calldata("feeOwed(address)", &[addr_word(crate::byok::market::ZERO_ADDRESS).unwrap()]), uint(1_000_000_000_000_000_000));
        chain.set(&splitter, calldata("sellerOwed(address)", &[addr_word(crate::byok::market::ZERO_ADDRESS).unwrap()]), uint(0));
        let t = txs(&chain, Box::new(|_| {}));
        let out = block(collect_on(&net, &chain, &t, &MockSigner(SELLER), &v2_listing(SELLER))).unwrap();
        let sent = t.sent.lock().unwrap();
        assert_eq!(sent.len(), 1, "one confirmation");
        // USDC is zero and skipped; JPYC by distribute(token); AVAX by distributeNative()
        assert_eq!(sent[0].0, vec![
            (splitter.clone(), calldata("distribute(address)", &[addr_word(JPYC).unwrap()])),
            (splitter.clone(), calldata("distributeNative()", &[])),
        ]);
        // each amount in its own unit; AVAX is the balance minus what the fee already owes (5 - 1 = 4)
        assert!(sent[0].1.contains("2 JPYC") && sent[0].1.contains("4 AVAX") && !sent[0].1.contains("≈"), "{}", sent[0].1);
        let assets = out["assets"].as_array().unwrap();
        let of = |id: &str| assets.iter().find(|a| a["asset"] == id).unwrap().clone();
        assert_eq!(of("jpyc")["collectedAtomic"], "2000000000000000000");
        assert_eq!(of("avax")["collectedAtomic"], "4000000000000000000");
        assert_eq!(of("avax")["feeAtomic"], "40000000000000000");
        assert_eq!(out["collectedAtomic"], "0", "the top-level amounts stay USDC");
    }

    #[test]
    fn collect_retries_a_share_that_an_earlier_refusal_left_waiting_and_deploys_the_v2_splitter_first() {
        let net = v2_net();
        let splitter = net.payee_of(SELLER).unwrap();
        let chain = MockChain::new();
        chain.splitter_seller(&splitter, Some(SELLER));
        chain.balance(&splitter, 0);
        chain.set(JPYC, calldata("balanceOf(address)", &[addr_word(&splitter).unwrap()]), uint(0));
        chain.native.lock().unwrap().insert(splitter.clone(), 0);
        let zero = addr_word(crate::byok::market::ZERO_ADDRESS).unwrap();
        chain.set(&splitter, calldata("feeOwed(address)", &[zero.clone()]), uint(0));
        chain.set(&splitter, calldata("sellerOwed(address)", &[zero]), uint(7));
        let t = txs(&chain, Box::new(|_| {}));
        let out = block(collect_on(&net, &chain, &t, &MockSigner(SELLER), &v2_listing(SELLER))).unwrap();
        assert_eq!(t.sent.lock().unwrap()[0].0, vec![(splitter.clone(), calldata("paySellerNative()", &[]))]);
        assert_eq!(out["deployedNow"], false);
        // not deployed yet: the V2 factory deploys it, not the V1 one
        let chain2 = MockChain::new();
        chain2.splitter_seller(&splitter, None);
        chain2.balance(&splitter, 1_000_000);
        chain2.set(JPYC, calldata("balanceOf(address)", &[addr_word(&splitter).unwrap()]), uint(0));
        chain2.native.lock().unwrap().insert(splitter.clone(), 0);
        chain2.set(&splitter, calldata("feeOwed(address)", &[addr_word(crate::byok::market::ZERO_ADDRESS).unwrap()]), "0x".into());
        let s = splitter.clone();
        let t2 = txs(&chain2, Box::new(move |c| c.splitter_seller(&s, Some(SELLER))));
        block(collect_on(&net, &chain2, &t2, &MockSigner(SELLER), &v2_listing(SELLER))).unwrap();
        let sent = t2.sent.lock().unwrap();
        assert_eq!(sent[0].0[0], (V2_FACTORY.to_owned(), calldata("deploy(address)", &[addr_word(SELLER).unwrap()])));
    }

    #[test]
    fn on_v1_only_usdc_is_collected_and_nothing_to_collect_stays_an_error() {
        let splitter = splitter_for(FACTORY, SELLER).unwrap();
        let chain = MockChain::new();
        chain.splitter_seller(&splitter, Some(SELLER));
        chain.balance(&splitter, 1_000_000);
        let mut l = v2_listing(SELLER);
        l.payee_address = splitter.clone();
        let t = txs(&chain, Box::new(|_| {}));
        block(collect_on(&net(), &chain, &t, &MockSigner(SELLER), &l)).unwrap();
        assert_eq!(t.sent.lock().unwrap()[0].0.len(), 1, "no JPYC or AVAX call without a V2 splitter");
        // nothing anywhere
        let net2 = v2_net();
        let sp2 = net2.payee_of(SELLER).unwrap();
        let empty = MockChain::new();
        empty.splitter_seller(&sp2, Some(SELLER));
        empty.balance(&sp2, 0);
        empty.set(JPYC, calldata("balanceOf(address)", &[addr_word(&sp2).unwrap()]), uint(0));
        empty.native.lock().unwrap().insert(sp2.clone(), 0);
        empty.set(&sp2, calldata("feeOwed(address)", &[addr_word(crate::byok::market::ZERO_ADDRESS).unwrap()]), uint(0));
        empty.set(&sp2, calldata("sellerOwed(address)", &[addr_word(crate::byok::market::ZERO_ADDRESS).unwrap()]), uint(0));
        let t2 = txs(&empty, Box::new(|_| {}));
        assert_eq!(block(collect_on(&net2, &empty, &t2, &MockSigner(SELLER), &v2_listing(SELLER))).unwrap_err(), "market_nothing_to_collect");
        assert!(t2.sent.lock().unwrap().is_empty());
    }
}
