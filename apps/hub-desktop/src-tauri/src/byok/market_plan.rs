//! Monthly plan for the API market (docs/api-market-fuji/PREPAID-MONTHLY.md). TESTNET ONLY.
//!
//! The buyer pays the monthly price once through the normal x402 `exact` flow (wallet confirmation, 1% on chain via
//! the seller's splitter). The seller answers with a `hub-subscription` token; this device keeps it and sends it on
//! later calls, which then need no signature and no prompt. The device cannot verify the seller's HMAC, so it only
//! checks what it can: seller, buyer, network, API origin and expiry. The token is a bearer value and is never
//! logged or shown.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::http;
use super::market::{
    after_exact, build_url, check_listing, is_mainnet, open_pending, pay_header, payment_words, pending_key, quote_from, repeat_error, url_under, usage_label,
    ApiExchange, ApiReply, ApiTransport, Listing, Network, Signer,
};
use super::market_direct;
use super::market_channel::{
    channel_status, listing_key, Chain, InfoCache, PayPlans, PendingRec, PlanRec, Store, MAX_MONTHLY_ATOMIC,
};

const PERIOD_DAYS: u64 = 30;
const MAX_QUOTA: u64 = 10_000_000;
/// A token longer than a period plus slack is not one this plan would issue.
const MAX_TOKEN_SECONDS: i64 = 62 * 86_400;
/// Buying again is allowed only when the held plan is about to end.
const RENEW_WITHIN_SECONDS: i64 = 3 * 86_400;
const MAX_TOKEN_BYTES: usize = 2048;
/// A pass bought for a plan of `PERIOD_DAYS` must last at least that long, less a day of tolerance.
const MIN_PLAN_SECONDS: i64 = (PERIOD_DAYS as i64 - 1) * 86_400;

#[derive(Debug, Clone, PartialEq)]
pub struct TokenInfo {
    pub seller: String,
    pub buyer: String,
    pub resource: String,
    pub network: String,
    pub expires_at: i64,
    pub quota: Option<u64>,
    /// v2 (seller kit 0.3.0): what the token was issued for.
    pub bought: Option<Bought>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bought {
    pub path: String,
    pub price: String,
    pub payment: String,
}

/// Reads the payload of `base64url(json).base64url(hmac)`. The signature part must exist; it is not checkable here.
pub fn parse_token(token: &str) -> Result<TokenInfo, String> {
    let invalid = || "market_subscription_invalid".to_owned();
    if token.len() > MAX_TOKEN_BYTES || token.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid());
    }
    let (payload, signature) = token.split_once('.').ok_or_else(invalid)?;
    if payload.is_empty() || signature.is_empty() {
        return Err(invalid());
    }
    let value: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).map_err(|_| invalid())?).map_err(|_| invalid())?;
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned).ok_or_else(invalid);
    let quota = match value.get("quota") {
        None | Some(Value::Null) => None,
        Some(q) => Some(q.as_u64().filter(|q| *q >= 1 && *q <= MAX_QUOTA).ok_or_else(invalid)?),
    };
    let bought = match value.get("v").and_then(Value::as_u64) {
        Some(1) => None,
        Some(2) => Some(Bought { path: text("path")?, price: text("price")?, payment: text("payment")? }),
        _ => return Err(invalid()),
    };
    Ok(TokenInfo {
        bought,
        seller: text("seller")?.to_lowercase(),
        buyer: text("buyer")?.to_lowercase(),
        resource: text("resource")?,
        network: text("network")?,
        expires_at: value.get("expiresAt").and_then(Value::as_i64).ok_or_else(invalid)?,
        quota,
    })
}

fn origin_of(base: &str) -> Option<String> {
    reqwest::Url::parse(base).ok().map(|u| u.origin().ascii_serialization())
}

/// A pass with less than a day left is not stored: it would be spent as soon as it is bought.
const MIN_TOKEN_SECONDS: i64 = 86_400;

pub fn check_token(info: &TokenInfo, listing: &Listing, net: &Network, buyer: &str, now: i64) -> Result<(), String> {
    let invalid = || "market_subscription_invalid".to_owned();
    let origin = origin_of(&listing.base_url).ok_or_else(invalid)?;
    let same = info.seller == listing.seller_address.to_lowercase()
        && info.buyer == buyer.to_lowercase()
        && info.network == net.id
        && info.resource.trim_end_matches('/').to_lowercase() == origin.to_lowercase();
    if !same || info.expires_at <= now || info.expires_at > now + MAX_TOKEN_SECONDS {
        return Err(invalid());
    }
    if info.expires_at < now + MIN_TOKEN_SECONDS {
        return Err("market_subscription_too_short".into());
    }
    Ok(())
}

/// A v2 token must be for this very payment: its price, no fewer calls than offered, and a path that this listing's
/// base lies under or covers (a seller may gate the base or one address below it).
fn check_bought(info: &TokenInfo, rec: &PendingRec, listing: &Listing, net: &Network) -> Result<(), String> {
    let Some(bought) = &info.bought else { return Ok(()) };
    let invalid = || "market_subscription_invalid".to_owned();
    let base = reqwest::Url::parse(&listing.base_url).map_err(|_| invalid())?;
    let (a, b) = (format!("{}/", base.path().trim_end_matches('/')), format!("{}/", bought.path.trim_end_matches('/')));
    // As the kit names a payment: the first 32 hex digits of sha256("payment:network|asset|from|nonce").
    let name = format!("payment:{}|{}|{}|{}", net.id, net.usdc, rec.from, rec.nonce).to_lowercase();
    let digest: String = Sha256::digest(name.as_bytes())[..16].iter().map(|x| format!("{x:02x}")).collect();
    let sent: Value = base64::engine::general_purpose::STANDARD.decode(&rec.header).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    let offered = sent.pointer("/accepted/extra/quota").and_then(Value::as_u64).unwrap_or(u64::MAX);
    if bought.price != rec.amount || bought.payment != digest || !(a.starts_with(&b) || b.starts_with(&a)) || info.quota.is_some_and(|q| q < offered) {
        return Err(invalid());
    }
    Ok(())
}

pub struct MonthlyOffer {
    pub req: crate::ai_client::Accepted,
    pub amount: u128,
    pub quota: Option<u64>,
}

/// Judges the monthly `exact` entry (extra.plan == "monthly") like `market::judge` judges a per-call one.
pub fn judge_monthly(accepts: &Value, listing: &Listing, net: &Network) -> Result<MonthlyOffer, String> {
    let list = accepts.as_array().ok_or("market_quote_unsupported")?;
    for entry in list {
        if entry.get("scheme").and_then(Value::as_str) != Some("exact")
            || entry.get("network").and_then(Value::as_str) != Some(net.id.as_str())
            || entry.pointer("/extra/plan").and_then(Value::as_str) != Some("monthly")
        {
            continue;
        }
        // In production a plan is paid with hub-direct only (`market_direct`).
        if is_mainnet(net) {
            return Err("market_direct_required".into());
        }
        let req = crate::ai_client::accepted_requirements(entry).map_err(|_| "market_quote_invalid".to_owned())?;
        let amount: u128 = req.amount.parse().map_err(|_| "market_quote_invalid".to_owned())?;
        if amount == 0 || req.chain_id != net.chain_id {
            return Err("market_quote_invalid".into());
        }
        if req.asset != net.usdc {
            return Err("market_asset_mismatch".into());
        }
        if req.domain_name != net.domain_name || req.domain_version != net.domain_version {
            return Err("market_quote_invalid".into());
        }
        if let Some(seller) = entry.pointer("/extra/seller") {
            if !seller.as_str().is_some_and(|s| s.to_lowercase() == listing.seller_address.to_lowercase()) {
                return Err("market_seller_mismatch".into());
            }
        }
        if entry.pointer("/extra/periodDays").and_then(Value::as_u64) != Some(PERIOD_DAYS) {
            return Err("market_quote_invalid".into());
        }
        let quota = match entry.pointer("/extra/quota") {
            None | Some(Value::Null) => None,
            Some(q) => Some(q.as_u64().filter(|q| *q >= 1 && *q <= MAX_QUOTA).ok_or("market_quote_invalid")?),
        };
        let listed = listing.monthly.as_ref().and_then(|m| m.price_atomic).map(u128::from);
        if amount > MAX_MONTHLY_ATOMIC || listed.is_some_and(|p| amount > p) {
            return Err("market_over_listed_max".into());
        }
        if req.pay_to != net.payee_of(&listing.seller_address)? {
            return Err("market_payee_mismatch".into());
        }
        return Ok(MonthlyOffer { req, amount, quota });
    }
    Err("market_monthly_unavailable".into())
}

/// The path of the purchase call: given, else the API root.
fn path_for(path: Option<&str>) -> &str {
    path.filter(|p| !p.is_empty()).unwrap_or("/")
}

/// Pays the monthly price (one wallet confirmation) with a GET on `path` (default "/") under the listing's base
/// URL and stores the returned `hub-subscription` token. Returns what the UI shows; never the token.
pub async fn monthly_subscribe<T: ApiTransport, S: Signer, C: Chain>(
    nets: &[Network],
    transport: &T,
    signer: &S,
    plans: &PayPlans<'_, C>,
    listing: &Listing,
    path: Option<&str>,
    now: i64,
    pay_again: bool,
) -> Result<Value, String> {
    let store = plans.store;
    let (base, net) = check_listing(listing, nets)?;
    let path = path_for(path);
    let url = build_url(&base, path, None)?;
    let key = listing_key(listing);
    if let Some(plan) = store.plan(&key)? {
        if plan.expires_at - now > RENEW_WITHIN_SECONDS {
            return Err("market_monthly_already_active".into());
        }
    }
    let buyer = signer.from_address().await?;
    let pending = pending_key(listing, &buyer, "MONTHLY", "", ""); // one purchase at a time, wherever it was sent
    // hub-direct plan (`market_direct`): an unfinished one is followed up, to where it was sent, before anything else.
    let direct_key = pending_key(listing, &buyer, "MONTHLY DIRECT", "", "");
    if let Ok(Some(held)) = market_direct::recorded(store, &direct_key) {
        let sent_to = reqwest::Url::parse(&held.url).ok().filter(|u| url_under(&base, u)).ok_or("market_payment_unresolved")?;
        let x = ApiExchange { transport, method: "GET", url: sent_to.as_str(), body: None };
        if let Some(settled) = market_direct::resume(&x, signer, store, &direct_key, pay_again, true).await? {
            return complete_direct(plans, net, listing, &held, &direct_key, &settled.out, path, now);
        }
    }
    if let Some((rec, taken)) = open_pending(plans, net, &pending, now, pay_again).await? {
        let repeat = async {
            // Sent somewhere else only when the last reply said that nothing was taken there.
            let mut rec = rec;
            if rec.not_taken && !taken {
                let next = PendingRec { url: url.clone(), not_taken: false, ..rec.clone() };
                if store.swap_pending(&pending, &rec, next.clone()) != Ok(true) {
                    return Err("market_payment_unresolved".to_owned());
                }
                rec = next;
            }
            let sent_to = reqwest::Url::parse(&rec.url).ok().filter(|u| url_under(&base, u)).ok_or("market_payment_unresolved")?;
            let again = transport.send("GET", sent_to.as_str(), None, Some(("payment-signature", &rec.header, Some(&rec.key)))).await.map_err(|_| "market_payment_unresolved")?;
            finish(plans, net, listing, &pending, &rec, &again, path, now).await
        };
        return repeat.await.map_err(|e: String| repeat_error(taken, e));
    }
    let first = transport.send("GET", &url, None, None).await?;
    if (300..400).contains(&first.status) {
        return Err("market_redirect_refused".into());
    }
    if (200..300).contains(&first.status) {
        return Err("market_monthly_unavailable".into());
    }
    if first.status != 402 {
        return Err(http::classify(first.status, "").to_owned());
    }
    let body = serde_json::from_slice::<Value>(&first.body).unwrap_or(Value::Null);
    let quote = quote_from(first.payment_required.as_deref(), body).ok_or("market_quote_invalid")?;
    if let Some(direct) = market_direct::judge_direct_monthly(quote.get("accepts").unwrap_or(&Value::Null), listing, net)? {
        let quota = direct.quota.map_or("無制限".to_owned(), |q| format!("月{q}回まで"));
        let label = format!("月額プラン（{PERIOD_DAYS}日・{quota}）GET {}", super::market::clean_text(path, 200));
        let x = ApiExchange { transport, method: "GET", url: &url, body: None };
        let settled = market_direct::pay(&x, signer, store, listing, net, &direct, &direct_key, &label, &buyer, true, None).await?;
        let paid = market_direct::recorded(store, &direct_key)?.ok_or("market_payment_unresolved")?;
        return complete_direct(plans, net, listing, &paid, &direct_key, &settled.out, path, now);
    }
    let offer = judge_monthly(quote.get("accepts").unwrap_or(&Value::Null), listing, net)?;
    let quota = offer.quota.map_or("無制限".to_owned(), |q| format!("月{q}回まで"));
    let label = format!("月額プラン（{PERIOD_DAYS}日・{quota}）GET {}", super::market::clean_text(path, 200));
    store.can_pay()?;
    let rec = PendingRec { url: url.clone(), ..pay_header(signer, listing, &offer.req, offer.amount, &label, &buyer).await? };
    store.add_pending(&pending, rec.clone())?; // stored before it is sent
    let second = transport.send("GET", &url, None, Some(("payment-signature", &rec.header, Some(&rec.key)))).await.map_err(|_| "market_payment_unresolved".to_owned())?;
    finish(plans, net, listing, &pending, &rec, &second, path, now).await
}

/// Takes the token out of the reply to a monthly payment. The payment stays pending until the token is stored.
#[allow(clippy::too_many_arguments)]
async fn finish<C: Chain>(
    plans: &PayPlans<'_, C>,
    net: &Network,
    listing: &Listing,
    pending: &str,
    rec: &PendingRec,
    reply: &ApiReply,
    path: &str,
    now: i64,
) -> Result<Value, String> {
    let body = serde_json::from_slice::<Value>(&reply.body).unwrap_or(Value::Null);
    if !(200..300).contains(&reply.status) && reply.subscription.is_none() {
        let verdict = after_exact(Some((plans, net, pending, rec)), reply.status, payment_words(reply.payment_status.as_deref(), &body), true).await;
        if verdict.as_ref().is_err_and(|e| e == "market_not_charged") {
            let _ = plans.store.swap_pending(pending, rec, PendingRec { not_taken: true, ..rec.clone() });
        }
        verdict?;
        return Err("market_payment_unresolved".into());
    }
    complete(plans, net, listing, pending, rec, reply, path, now)
}

/// The token of a paid monthly plan: checked against what was bought, stored, and the payment's record cleared.
#[allow(clippy::too_many_arguments)]
fn complete<C: Chain>(
    plans: &PayPlans<'_, C>,
    net: &Network,
    listing: &Listing,
    pending: &str,
    rec: &PendingRec,
    reply: &ApiReply,
    path: &str,
    now: i64,
) -> Result<Value, String> {
    let token = reply.subscription.clone().ok_or("market_subscription_missing")?;
    let info = parse_token(&token)?;
    check_token(&info, listing, net, &rec.from, now)?;
    if info.expires_at < now + MIN_PLAN_SECONDS {
        return Err("market_subscription_too_short".into()); // paid for a period it does not cover: kept pending, never stored
    }
    check_bought(&info, rec, listing, net)?;
    let plan = PlanRec { token, expires_at: info.expires_at, quota: info.quota, price_atomic: rec.amount.clone(), purchased_at: now };
    plans.store.set_plan(&listing_key(listing), plan).map_err(|_| "market_payment_unresolved")?; // paid: asked for again
    let _ = plans.store.clear_pending(pending, rec);
    super::usage::record_market(&usage_label(listing, path), &rec.amount, &listing.network);
    Ok(json!({
        "status": "ok", "paidAtomic": rec.amount, "expiresAt": info.expires_at, "quota": info.quota,
        "network": net.id, "txHash": super::market::tx_hash_of(reply.payment_response.as_deref())
    }))
}

/// The end of a hub-direct plan: the reply carries the token (the seller hands it out once). The record of the payment
/// stays until the token is stored.
#[allow(clippy::too_many_arguments)]
fn complete_direct<C: Chain>(
    plans: &PayPlans<'_, C>,
    net: &Network,
    listing: &Listing,
    rec: &market_direct::DirectRec,
    direct_key: &str,
    reply: &ApiReply,
    path: &str,
    now: i64,
) -> Result<Value, String> {
    // check_bought reads what was offered and what was paid from this shape.
    let shadow = PendingRec {
        header: base64::engine::general_purpose::STANDARD.encode(json!({ "accepted": { "extra": { "quota": rec.quota } } }).to_string()),
        amount: rec.amount.clone(),
        from: rec.from.clone(),
        nonce: rec.nonce.clone(),
        valid_before: rec.valid_before,
        url: rec.url.clone(),
        ..Default::default()
    };
    let done = complete(plans, net, listing, "", &shadow, reply, path, now)?;
    let _ = market_direct::clear(plans.store, direct_key, &rec.id);
    Ok(done)
}

/// What the buyer holds for this listing. The channel half is best effort: a chain error shows as `channelError`.
pub async fn plans<C: Chain, S: Signer>(
    chain: &C,
    signer: &S,
    store: &Store,
    cache: &InfoCache,
    net: &Network,
    listing: &Listing,
    now: i64,
) -> Result<Value, String> {
    let monthly = store.plan(&listing_key(listing)).ok().flatten().map(|p| {
        json!({ "active": p.expires_at > now, "expiresAt": p.expires_at, "quota": p.quota, "priceAtomic": p.price_atomic, "purchasedAt": p.purchased_at })
    });
    let (channel, channel_error) = match channel_status(chain, signer, store, cache, net, listing).await {
        Ok(v) => (v, Value::Null),
        Err(e) => (Value::Null, json!(e)),
    };
    Ok(json!({ "monthly": monthly, "channel": channel, "channelError": channel_error }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::byok::market_channel::now_secs;
    use crate::byok::market::{builtin_networks, splitter_for, ListedMonthly};
    use crate::byok::market_channel::NoChain;
    use crate::byok::market::pending_key as key_of;
    use base64::engine::general_purpose::STANDARD as B64;
    use std::sync::Mutex;

    const SELLER: &str = "0x1234567890abcdef1234567890abcdef12345678";
    const FACTORY: &str = "0xfec216a319e9938cc61e2cf7f0836f09cd98cdd9";
    const USDC: &str = "0x5425890298aed601595a70ab815c96711a31bc65";
    const BUYER: &str = "0x9999999999999999999999999999999999999999";

    fn net() -> Network {
        builtin_networks().into_iter().find(|n| n.chain_id == 43113).unwrap()
    }
    fn listing() -> Listing {
        Listing {
            id: Some("lst_1".into()),
            provider_name: "Example".into(),
            base_url: "https://api.example.com/v1".into(),
            network: "eip155:43113".into(),
            max_price_atomic: 10_000,
            prices: vec![],
            payee_address: splitter_for(FACTORY, SELLER).unwrap(),
            seller_address: SELLER.into(),
            prepaid: None,
            monthly: Some(ListedMonthly { price_atomic: Some(5_000_000), quota: None, period_days: Some(30) }),
        }
    }
    fn tmp() -> Store {
        Store::new(std::env::temp_dir().join(format!("hub-plan-{}", uuid::Uuid::new_v4())))
    }
    fn token(over: Value) -> String {
        let mut payload = json!({ "v": 1, "seller": SELLER, "buyer": BUYER, "resource": "https://api.example.com", "network": "eip155:43113",
            "expiresAt": now_secs() + 30 * 86_400, "quota": null });
        for (k, v) in over.as_object().cloned().unwrap_or_default() {
            payload[k] = v;
        }
        format!("{}.{}", URL_SAFE_NO_PAD.encode(payload.to_string()), URL_SAFE_NO_PAD.encode("hmac"))
    }
    fn monthly_entry(over: Value) -> Value {
        let mut e = json!({ "scheme": "exact", "network": "eip155:43113", "asset": USDC, "payTo": splitter_for(FACTORY, SELLER).unwrap(),
            "amount": "5000000", "maxTimeoutSeconds": 300,
            "extra": { "name": "USD Coin", "version": "2", "seller": SELLER, "plan": "monthly", "periodDays": 30, "quota": 1000 } });
        for (k, v) in over.as_object().cloned().unwrap_or_default() {
            e[k] = v;
        }
        e
    }
    fn quote(entry: Value) -> ApiReply {
        let q = json!({ "x402Version": 2, "accepts": [entry] });
        ApiReply { status: 402, payment_required: Some(B64.encode(q.to_string())), payment_response: None, payment_status: None, content_type: None, body: vec![], truncated: false, subscription: None, retry_after: None }
    }
    fn paid(sub: Option<String>) -> ApiReply {
        ApiReply { status: 200, payment_required: None, payment_response: None, payment_status: None, content_type: None, body: b"{}".to_vec(), truncated: false, subscription: sub, retry_after: None }
    }

    struct Mock {
        replies: Mutex<Vec<ApiReply>>,
        seen: Mutex<Vec<Option<(String, String)>>>,
        urls: Mutex<Vec<String>>,
    }
    impl Mock {
        fn new(mut r: Vec<ApiReply>) -> Self {
            r.reverse();
            Mock { replies: Mutex::new(r), seen: Mutex::new(vec![]), urls: Mutex::new(vec![]) }
        }
    }
    impl ApiTransport for Mock {
        async fn send(&self, _: &str, url: &str, _: Option<&str>, pay: crate::byok::market::Pay<'_>) -> Result<ApiReply, String> {
            self.urls.lock().unwrap().push(url.to_owned());
            self.seen.lock().unwrap().push(pay.map(|(n, v, _)| (n.to_owned(), v.to_owned())));
            self.replies.lock().unwrap().pop().ok_or_else(|| "mock_exhausted".to_owned())
        }
    }
    struct Wallet {
        asked: Mutex<Vec<String>>,
        agree: bool,
    }
    impl Signer for Wallet {
        async fn from_address(&self) -> Result<String, String> {
            Ok(BUYER.into())
        }
        async fn sign(&self, detail: &str, _: &Value) -> Result<String, String> {
            self.asked.lock().unwrap().push(detail.to_owned());
            if self.agree { Ok("0xsig".into()) } else { Err("wallet_user_rejected".into()) }
        }
    }
    fn block<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }
    fn nets() -> Vec<Network> {
        builtin_networks()
    }

    #[test]
    fn tokens_are_checked_for_seller_buyer_network_origin_and_expiry() {
        let now = now_secs();
        let (l, n) = (listing(), net());
        let ok = parse_token(&token(json!({}))).unwrap();
        assert!(check_token(&ok, &l, &n, BUYER, now).is_ok());
        assert_eq!(ok.quota, None);
        for over in [
            json!({ "seller": "0x1111111111111111111111111111111111111111" }),
            json!({ "buyer": "0x1111111111111111111111111111111111111111" }),
            json!({ "network": "eip155:84532" }),
            json!({ "resource": "https://evil.example.com" }),
            json!({ "expiresAt": now - 1 }),
            json!({ "expiresAt": now + 100 * 86_400 }),
        ] {
            let info = parse_token(&token(over.clone())).unwrap();
            assert_eq!(check_token(&info, &l, &n, BUYER, now).unwrap_err(), "market_subscription_invalid", "{over}");
        }
        // Under a day left: refused with its own code (and so never stored); exactly a day is kept.
        for (left, ok) in [(60, false), (86_399, false), (86_400, true)] {
            let info = parse_token(&token(json!({ "expiresAt": now + left }))).unwrap();
            assert_eq!(check_token(&info, &l, &n, BUYER, now), if ok { Ok(()) } else { Err("market_subscription_too_short".to_owned()) }, "{left}");
        }
        assert_eq!(parse_token(&token(json!({ "quota": 50 }))).unwrap().quota, Some(50));
        for bad in ["", "abc", "a.", ".b", "!!.b", &token(json!({ "v": 2 })), &token(json!({ "v": 3 })), &token(json!({ "quota": 0 })), &token(json!({ "expiresAt": "x" })), &"a".repeat(3000)] {
            assert!(parse_token(bad).is_err(), "{bad:.20}");
        }
    }

    #[test]
    fn the_monthly_entry_is_judged_like_a_per_call_one() {
        let (l, n) = (listing(), net());
        let ok = |e: Value| judge_monthly(&json!([e]), &l, &n);
        let offer = ok(monthly_entry(json!({}))).unwrap();
        assert_eq!((offer.amount, offer.quota), (5_000_000, Some(1000)));
        let cases = [
            (monthly_entry(json!({ "amount": "5000001" })), "market_over_listed_max"),
            (monthly_entry(json!({ "amount": "100000001" })), "market_over_listed_max"),
            (monthly_entry(json!({ "payTo": SELLER })), "market_payee_mismatch"),
            (monthly_entry(json!({ "asset": "0x036cbd53842c5426634e7929541ec2318f3dcf7e" })), "market_asset_mismatch"),
            (monthly_entry(json!({ "extra": { "name": "USD Coin", "version": "2", "plan": "monthly", "periodDays": 7 } })), "market_quote_invalid"),
            (monthly_entry(json!({ "extra": { "name": "USD Coin", "version": "2", "plan": "monthly", "periodDays": 30, "seller": "0x1111111111111111111111111111111111111111" } })), "market_seller_mismatch"),
            (monthly_entry(json!({ "extra": { "name": "Evil", "version": "2", "plan": "monthly", "periodDays": 30 } })), "market_quote_invalid"),
            (monthly_entry(json!({ "extra": { "name": "USD Coin", "version": "2", "plan": "monthly", "periodDays": 30, "quota": 0 } })), "market_quote_invalid"),
            (monthly_entry(json!({ "amount": "0" })), "market_quote_invalid"),
        ];
        for (entry, code) in cases {
            assert_eq!(ok(entry).err().as_deref(), Some(code));
        }
        // A per-call exact entry is not a plan.
        let mut per_call = monthly_entry(json!({}));
        per_call["extra"] = json!({ "name": "USD Coin", "version": "2" });
        assert_eq!(ok(per_call).err().as_deref(), Some("market_monthly_unavailable"));
    }

    #[test]
    fn a_pass_shorter_than_the_plan_period_is_refused_and_not_stored() {
        for (days, ok) in [(1, false), (28, false), (29, true), (30, true)] {
            let store = tmp();
            let t = Mock::new(vec![quote(monthly_entry(json!({}))), paid(Some(token(json!({ "expiresAt": now_secs() + days * 86_400 + 60 }))))]);
            let w = Wallet { asked: Mutex::new(vec![]), agree: true };
            let r = block(monthly_subscribe(&nets(), &t, &w, &PayPlans { chain: &NoChain, store: &store, cache: &InfoCache::default() }, &listing(), None, now_secs(), false));
            assert_eq!(r.is_ok(), ok, "{days} days: {r:?}");
            assert_eq!(store.plan(&listing_key(&listing())).unwrap().is_some(), ok, "{days} days stored");
            if !ok {
                assert_eq!(r.err().as_deref(), Some("market_subscription_too_short"));
                assert!(store.pending(&monthly_key()).unwrap().is_some(), "still pending, not paid again");
            }
        }
    }

    #[test]
    fn subscribing_confirms_once_stores_the_token_and_never_returns_it() {
        let store = tmp();
        let tok = token(json!({}));
        let t = Mock::new(vec![quote(monthly_entry(json!({}))), paid(Some(tok.clone()))]);
        let w = Wallet { asked: Mutex::new(vec![]), agree: true };
        let out = block(monthly_subscribe(&nets(), &t, &w, &PayPlans { chain: &NoChain, store: &store, cache: &InfoCache::default() }, &listing(), None, now_secs(), false)).unwrap();
        assert_eq!((out["paidAtomic"].as_str().unwrap(), out["network"].as_str().unwrap()), ("5000000", "eip155:43113"));
        assert!(!out.to_string().contains(&tok));
        let asked = w.asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("月額プラン") && asked[0].contains("5000000"));
        let seen = t.seen.lock().unwrap();
        assert!(seen[0].is_none() && seen[1].as_ref().unwrap().0 == "payment-signature");
        let plan = store.plan(&listing_key(&listing())).unwrap().unwrap();
        assert_eq!((plan.token, plan.price_atomic.as_str(), plan.quota), (tok, "5000000", None));
        // The plan is now active: buying again is refused before any request.
        let t = Mock::new(vec![]);
        assert_eq!(block(monthly_subscribe(&nets(), &t, &w, &PayPlans { chain: &NoChain, store: &store, cache: &InfoCache::default() }, &listing(), None, now_secs(), false)).err().as_deref(), Some("market_monthly_already_active"));
        assert!(t.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn a_monthly_payment_is_bound_to_the_gate_and_a_bad_binding_is_never_signed() {
        let gate = "0xabababababababababababababababababababababababababababababababab";
        let bound = |binding: Value| {
            let mut e = monthly_entry(json!({}));
            e["extra"]["gateBinding"] = binding;
            e
        };
        let w = Wallet { asked: Mutex::new(vec![]), agree: true };
        let store = tmp();
        let plans = PayPlans { chain: &NoChain, store: &store, cache: &InfoCache::default() };
        let t = Mock::new(vec![quote(bound(json!({ "v": 1, "gateId": gate, "required": true }))), paid(Some(token(json!({}))))]);
        block(monthly_subscribe(&nets(), &t, &w, &plans, &listing(), None, now_secs(), false)).unwrap();
        let header = t.seen.lock().unwrap()[1].clone().unwrap().1;
        let sent: Value = serde_json::from_slice(&base64::engine::general_purpose::STANDARD.decode(header).unwrap()).unwrap();
        let r = sent["binding"]["r"].as_str().unwrap();
        let g: [u8; 32] = [0xab; 32];
        let mut rb = [0u8; 32];
        for (i, b) in rb.iter_mut().enumerate() {
            *b = u8::from_str_radix(&r[2 + 2 * i..4 + 2 * i], 16).unwrap();
        }
        let expected = crate::byok::market::bound_nonce(43113, USDC, &splitter_for(FACTORY, SELLER).unwrap(), &g, &rb).unwrap();
        assert_eq!((sent["binding"]["v"].as_u64(), sent["payload"]["authorization"]["nonce"].as_str()), (Some(1), Some(expected.as_str())));
        // A malformed binding: nothing is signed or stored, and no second request is made.
        let store = tmp();
        let plans = PayPlans { chain: &NoChain, store: &store, cache: &InfoCache::default() };
        let asked = w.asked.lock().unwrap().len();
        let t = Mock::new(vec![quote(bound(json!({ "v": 2, "gateId": gate })))]);
        assert_eq!(block(monthly_subscribe(&nets(), &t, &w, &plans, &listing(), None, now_secs(), false)).err().as_deref(), Some("market_gate_binding_invalid"));
        assert_eq!((w.asked.lock().unwrap().len(), t.seen.lock().unwrap().len()), (asked, 1));
        // The seller's refusal for another gate is a refusal.
        let refused = ApiReply { status: 402, payment_status: Some("refused".into()), body: br#"{"error":"payment_for_another_gate"}"#.to_vec(), ..paid(None) };
        let t = Mock::new(vec![quote(bound(json!({ "v": 1, "gateId": gate, "required": false }))), refused]);
        assert_eq!(block(monthly_subscribe(&nets(), &t, &w, &plans, &listing(), None, now_secs(), false)).err().as_deref(), Some("market_payment_rejected"));
    }

    #[test]
    fn an_unclear_monthly_payment_is_repeated_not_bought_again() {
        let store = tmp();
        let w = Wallet { asked: Mutex::new(vec![]), agree: true };
        let cache = InfoCache::default();
        let plans = PayPlans { chain: &NoChain, store: &store, cache: &cache };
        let buy = |t: &Mock| block(monthly_subscribe(&nets(), t, &w, &plans, &listing(), None, now_secs(), false));
        let first = Mock::new(vec![quote(monthly_entry(json!({})))]);
        assert_eq!(buy(&first).err().as_deref(), Some("market_payment_unresolved"));
        let sent = first.seen.lock().unwrap()[1].clone().unwrap();
        // A paid reply without a usable token keeps the payment too.
        assert_eq!(buy(&Mock::new(vec![paid(None)])).err().as_deref(), Some("market_subscription_missing"));
        // An API error after the payment still carries the token.
        let mut failed = paid(Some(token(json!({}))));
        failed.status = 502;
        let t = Mock::new(vec![failed]);
        assert_eq!(buy(&t).unwrap()["paidAtomic"], "5000000");
        assert_eq!(t.seen.lock().unwrap()[0].clone().unwrap(), sent);
        assert_eq!(w.asked.lock().unwrap().len(), 1);
        assert!(store.plan(&listing_key(&listing())).unwrap().is_some());
    }

    /// A v2 token for what `rec` paid.
    fn token_v2(rec: &PendingRec, over: Value) -> String {
        let name = format!("payment:eip155:43113|{USDC}|{BUYER}|{}", rec.nonce).to_lowercase();
        let digest: String = Sha256::digest(name.as_bytes()).iter().map(|x| format!("{x:02x}")).collect();
        let mut all = json!({ "v": 2, "path": "/v1", "price": "5000000", "quota": 1000, "payment": &digest[..32] });
        for (k, v) in over.as_object().cloned().unwrap_or_default() {
            all[k] = v;
        }
        token(all)
    }
    struct Chained(u8);
    impl Chain for Chained {
        async fn call(&self, _: u64, _: &str, _: &str) -> Result<String, String> {
            Ok(format!("0x{:064x}", self.0))
        }
        async fn call_at(&self, c: u64, to: &str, data: &str, _: u64) -> Result<String, String> {
            self.call(c, to, data).await
        }
        async fn receipt_ok(&self, _: u64, _: &str) -> Result<Option<bool>, String> {
            Ok(None)
        }
        async fn latest_block(&self, _: u64) -> Result<(u64, u64), String> {
            Ok((1, now_secs() as u64))
        }
    }
    fn monthly_key() -> String {
        key_of(&listing(), BUYER, "MONTHLY", "", "")
    }

    #[test]
    fn a_v2_token_must_be_for_what_was_bought() {
        let w = Wallet { asked: Mutex::new(vec![]), agree: true };
        let cache = InfoCache::default();
        let store = tmp();
        let plans = PayPlans { chain: &NoChain, store: &store, cache: &cache };
        let buy = |t: &Mock| block(monthly_subscribe(&nets(), t, &w, &plans, &listing(), None, now_secs(), false));
        assert!(buy(&Mock::new(vec![quote(monthly_entry(json!({})))])).is_err());
        let rec = store.pending(&monthly_key()).unwrap().unwrap();
        for over in [
            json!({ "path": "/v2" }),
            json!({ "path": "/v10" }),
            json!({ "price": "4999999" }),
            json!({ "quota": 999 }),
            json!({ "payment": "0".repeat(32) }),
            json!({ "path": null }),
            json!({ "price": 5000000 }),
            json!({ "payment": null }),
            json!({ "v": 3 }),
        ] {
            assert_eq!(buy(&Mock::new(vec![paid(Some(token_v2(&rec, over.clone())))])).err().as_deref(), Some("market_subscription_invalid"), "{over}");
            assert_eq!(store.pending(&monthly_key()).unwrap().as_ref(), Some(&rec), "still to be asked for");
        }
        for path in ["/", "/v1/", "/v1/echo"] {
            let info = parse_token(&token_v2(&rec, json!({ "path": path, "quota": null }))).unwrap();
            assert!(check_bought(&info, &rec, &listing(), &net()).is_ok(), "{path}");
        }
        let good = token_v2(&rec, json!({}));
        assert_eq!(buy(&Mock::new(vec![paid(Some(good.clone()))])).unwrap()["quota"], 1000);
        assert_eq!(plans.monthly_header(&listing()).unwrap(), Some(good));
        assert!(store.pending(&monthly_key()).unwrap().is_none());
    }

    #[test]
    fn a_monthly_payment_is_one_per_listing_and_goes_back_to_where_it_was_sent() {
        let w = Wallet { asked: Mutex::new(vec![]), agree: true };
        let cache = InfoCache::default();
        let store = tmp();
        let go = |chain: &Chained, t: &Mock, path: &str, pay_again: bool| {
            let store = Store::new(store.dir.clone()); // as after a restart
            let plans = PayPlans { chain, store: &store, cache: &cache };
            block(monthly_subscribe(&nets(), t, &w, &plans, &listing(), Some(path), now_secs(), pay_again))
        };
        let t = Mock::new(vec![quote(monthly_entry(json!({})))]);
        assert!(go(&Chained(0), &t, "/a", false).is_err());
        let t = Mock::new(vec![quote(monthly_entry(json!({})))]);
        assert_eq!(go(&Chained(0), &t, "/b", false).err().as_deref(), Some("market_payment_rejected"));
        assert_eq!(t.urls.lock().unwrap().clone(), vec!["https://api.example.com/v1/a"]);
        assert_eq!(w.asked.lock().unwrap().len(), 1);
        // An address outside the listing is not called.
        let rec = store.pending(&monthly_key()).unwrap().unwrap();
        let put = |next: PendingRec| {
            let old = store.pending(&monthly_key()).unwrap().unwrap();
            store.clear_pending(&monthly_key(), &old).unwrap();
            store.add_pending(&monthly_key(), next).unwrap();
        };
        for url in ["https://evil.example.com/v1/a", "https://api.example.com/v10/a", "http://api.example.com/v1/a", "https://u@api.example.com/v1/a", "https://api.example.com/v1/a?x=1", ""] {
            put(PendingRec { url: url.into(), ..rec.clone() });
            let t = Mock::new(vec![]);
            assert_eq!(go(&Chained(0), &t, "/a", false).err().as_deref(), Some("market_payment_unresolved"));
            assert!(t.urls.lock().unwrap().is_empty(), "{url}");
        }
        // Expired and taken: kept, until a new payment is asked for.
        put(PendingRec { valid_before: now_secs() - 90_000, ..rec.clone() });
        assert_eq!(go(&Chained(1), &Mock::new(vec![paid(None)]), "/a", false).err().as_deref(), Some("market_payment_taken"));
        assert_eq!(w.asked.lock().unwrap().len(), 1);
        let t = Mock::new(vec![quote(monthly_entry(json!({}))), paid(Some(token(json!({}))))]);
        assert!(go(&Chained(1), &t, "/b", true).is_ok());
        assert_eq!(w.asked.lock().unwrap().len(), 2);
        assert_eq!(t.urls.lock().unwrap().last().unwrap(), "https://api.example.com/v1/b");
    }

    #[test]
    fn an_unreadable_file_stops_a_monthly_purchase_before_the_wallet() {
        let w = Wallet { asked: Mutex::new(vec![]), agree: true };
        for name in ["market-pending.json", "market-plans.json"] {
            let store = tmp();
            std::fs::create_dir_all(&store.dir).unwrap();
            if name == "market-pending.json" { std::fs::write(store.dir.join(name), "{").unwrap() } else { std::fs::create_dir(store.dir.join(name)).unwrap() }
            let t = Mock::new(vec![quote(monthly_entry(json!({})))]);
            let plans = PayPlans { chain: &NoChain, store: &store, cache: &InfoCache::default() };
            assert_eq!(block(monthly_subscribe(&nets(), &t, &w, &plans, &listing(), None, now_secs(), false)).err().as_deref(), Some("market_store_unavailable"));
        }
        assert!(w.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn a_monthly_payment_ends_only_with_its_token() {
        let w = Wallet { asked: Mutex::new(vec![]), agree: true };
        let (store, cache) = (tmp(), InfoCache::default());
        let buy = |reply: ApiReply| {
            let plans = PayPlans { chain: &Chained(1), store: &store, cache: &cache };
            block(monthly_subscribe(&nets(), &Mock::new(vec![reply]), &w, &plans, &listing(), None, now_secs(), false))
        };
        assert!(buy(quote(monthly_entry(json!({})))).is_err());
        let served = |sub: Option<String>| ApiReply { status: 409, body: br#"{"error":"already_served","payment":"settled"}"#.to_vec(), ..paid(sub) };
        assert_eq!(buy(served(None)).err().as_deref(), Some("market_payment_unresolved"));
        assert!(store.pending(&monthly_key()).unwrap().is_some());
        assert!(buy(served(Some(token(json!({}))))).is_ok());
        assert!(store.pending(&monthly_key()).unwrap().is_none() && store.plan(&listing_key(&listing())).unwrap().is_some());
    }

    #[test]
    fn a_plan_that_cannot_be_stored_is_still_owed() {
        let w = Wallet { asked: Mutex::new(vec![]), agree: true };
        let (store, cache) = (tmp(), InfoCache::default());
        let plans = PayPlans { chain: &NoChain, store: &store, cache: &cache };
        // The plan file can be read (it is missing) but not written: its temporary name is taken by a folder.
        let taken = store.dir.join("market-plans.json.tmp");
        std::fs::create_dir_all(&taken).unwrap();
        let buy = |t: &Mock| block(monthly_subscribe(&nets(), t, &w, &plans, &listing(), None, now_secs(), false));
        let t = Mock::new(vec![quote(monthly_entry(json!({}))), paid(Some(token(json!({}))))]);
        assert_eq!(buy(&t).err().as_deref(), Some("market_payment_unresolved"));
        assert!(store.pending(&monthly_key()).unwrap().is_some());
        std::fs::remove_dir(taken).unwrap();
        assert!(buy(&Mock::new(vec![paid(Some(token(json!({}))))])).is_ok());
        assert_eq!(w.asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_monthly_payment_follows_a_new_path_only_after_not_taken() {
        let w = Wallet { asked: Mutex::new(vec![]), agree: true };
        let (store, cache) = (tmp(), InfoCache::default());
        let go = |chain: &Chained, reply: Option<ApiReply>, path: &str| {
            let store = Store::new(store.dir.clone()); // as after a restart
            let t = Mock::new(reply.into_iter().collect());
            let out = block(monthly_subscribe(&nets(), &t, &w, &PayPlans { chain, store: &store, cache: &cache }, &listing(), Some(path), now_secs(), false));
            let urls = t.urls.lock().unwrap().clone();
            let seen = t.seen.lock().unwrap().iter().flatten().map(|(_, h)| h.clone()).collect::<Vec<_>>();
            (out.err().unwrap_or_default(), urls, seen)
        };
        let not_taken = || Some(ApiReply { status: 502, payment_status: Some("not_taken".into()), ..paid(None) });
        let unclear = || Some(ApiReply { status: 409, payment_status: Some("unclear".into()), ..paid(None) });
        let at = |p: &str| vec![format!("https://api.example.com/v1/{p}")];
        assert!(go(&Chained(0), Some(quote(monthly_entry(json!({})))), "/a").0.contains("unresolved"));
        let rec = store.pending(&monthly_key()).unwrap().unwrap();
        let header = vec![rec.header.clone()];
        for (reply, path, sent_to, code) in [
            (unclear(), "/b", "a", "market_payment_unresolved"),
            (not_taken(), "/b", "a", "market_not_charged"),
            (not_taken(), "/b", "b", "market_not_charged"),
            (None, "/c", "c", "market_payment_unresolved"), // nothing is known any more
            (not_taken(), "/d", "c", "market_not_charged"),
            (unclear(), "/d", "d", "market_payment_unresolved"),
            (not_taken(), "/e", "d", "market_not_charged"),
        ] {
            assert_eq!(go(&Chained(0), reply, path), (code.to_owned(), at(sent_to), header.clone()), "{path}");
        }
        let now = store.pending(&monthly_key()).unwrap().unwrap();
        assert_eq!((now.url.as_str(), now.key == rec.key, now.not_taken), ("https://api.example.com/v1/d", true, true));
        // Not outside the listing; and not once the chain says it was taken after all.
        assert_eq!(go(&Chained(0), None, "/../x"), ("market_request_invalid".into(), vec![], vec![]));
        store.swap_pending(&monthly_key(), &now, PendingRec { valid_before: now_secs() - 90_000, ..now.clone() }).unwrap();
        assert_eq!(go(&Chained(1), None, "/e").1, at("d"));
        assert_eq!(w.asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_missing_wrong_or_declined_subscription_stores_nothing() {
        let w = Wallet { asked: Mutex::new(vec![]), agree: true };
        for (reply, code) in [
            (paid(None), "market_subscription_missing"),
            (paid(Some(token(json!({ "buyer": "0x1111111111111111111111111111111111111111" })))), "market_subscription_invalid"),
            (paid(Some("garbage".into())), "market_subscription_invalid"),
            (quote(monthly_entry(json!({}))), "market_payment_rejected"),
        ] {
            let store = tmp();
            let t = Mock::new(vec![quote(monthly_entry(json!({}))), reply]);
            assert_eq!(block(monthly_subscribe(&nets(), &t, &w, &PayPlans { chain: &NoChain, store: &store, cache: &InfoCache::default() }, &listing(), None, now_secs(), false)).err().as_deref(), Some(code));
            assert!(store.plan(&listing_key(&listing())).unwrap().is_none());
        }
        let store = tmp();
        let no = Wallet { asked: Mutex::new(vec![]), agree: false };
        let t = Mock::new(vec![quote(monthly_entry(json!({})))]);
        assert_eq!(block(monthly_subscribe(&nets(), &t, &no, &PayPlans { chain: &NoChain, store: &store, cache: &InfoCache::default() }, &listing(), None, now_secs(), false)).err().as_deref(), Some("wallet_user_rejected"));
        assert_eq!(t.seen.lock().unwrap().len(), 1);
        // A free endpoint offers no plan; a bad path never leaves.
        let t = Mock::new(vec![paid(None)]);
        assert_eq!(block(monthly_subscribe(&nets(), &t, &w, &PayPlans { chain: &NoChain, store: &store, cache: &InfoCache::default() }, &listing(), None, now_secs(), false)).err().as_deref(), Some("market_monthly_unavailable"));
        let t = Mock::new(vec![]);
        assert_eq!(block(monthly_subscribe(&nets(), &t, &w, &PayPlans { chain: &NoChain, store: &store, cache: &InfoCache::default() }, &listing(), Some("/../x"), now_secs(), false)).err().as_deref(), Some("market_request_invalid"));
    }
}
