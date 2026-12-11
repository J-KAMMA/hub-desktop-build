use super::*;
use std::collections::HashMap;

#[derive(Default)]
struct MemStore(Mutex<HashMap<String, String>>);
impl Store for MemStore {
    fn get(&self, slot: &str) -> Result<Option<String>, String> { Ok(self.0.lock().unwrap().get(slot).cloned()) }
    fn set(&self, slot: &str, value: &str) -> Result<(), String> { self.0.lock().unwrap().insert(slot.into(), value.into()); Ok(()) }
    fn delete(&self, slot: &str) -> Result<(), String> { self.0.lock().unwrap().remove(slot); Ok(()) }
}

const A: &str = "https://a.example";
const B: &str = "https://b.example";
const PINS: Option<(&str, &str)> = Some(("0x6f53dec7941fbae5b6a50947394cb5c421ffed1e", "0xf53dfd33d9c63500c91428c84421827b668edf96"));
const FUJI_USDC: &str = "0x5425890298aed601595a70ab815c96711a31bc65";
const FUJI_JPYC: &str = "0xd0a8511c75715e633f5f2cebf2556bd305322bd4";
const WALLET: &str = "0x1111111111111111111111111111111111111111";
const SELLER: &str = "0x2222222222222222222222222222222222222222";
const ORDER: &str = "6f1c2e3a-4b5d-4c6e-8f70-112233445566";

fn device(origin: &str, id: Option<&str>) -> RemoteDevice {
    RemoteDevice { origin: origin.into(), private_key_pkcs8: "k".into(), device_id: id.map(str::to_owned), pending: None, flow: Flow::Account, ships: false }
}

#[test]
fn per_origin_records_are_isolated_and_never_use_the_main_entry() {
    assert_ne!(slot_for(A), "device-key-v1");
    assert_ne!(slot_for(A), slot_for(B));
    assert!(slot_for(A).starts_with(SLOT_PREFIX));
    // The OS-store wrapper refuses any entry outside the remote prefix, so it cannot open the main device key.
    assert!(KeyringStore::entry("device-key-v1").is_err());
    let store = MemStore::default();
    save(&store, &device(A, Some("dev-a"))).unwrap();
    assert_eq!(load(&store, A).unwrap().unwrap().device_id.as_deref(), Some("dev-a"));
    assert_eq!(load(&store, B).unwrap(), None);
    // A record that names another origin (copied or swapped entry) is refused, not used.
    let text = store.get(&slot_for(A)).unwrap().unwrap();
    store.set(&slot_for(B), &text).unwrap();
    assert_eq!(load(&store, B).unwrap_err(), "remote_account_state_invalid");
    forget(&store, B).unwrap();
    assert!(load(&store, A).unwrap().is_some());
}

#[test]
fn main_hub_origins_are_refused_and_remote_origins_are_plain_origins() {
    let mains = vec!["https://hub.jkamma.com".to_owned(), "http://127.0.0.1:3020".to_owned()];
    assert_eq!(remote_origin("https://hub.jkamma.com", &mains).unwrap_err(), "remote_hub_is_main");
    assert_eq!(remote_origin("https://hub.jkamma.com/", &mains).unwrap_err(), "remote_hub_is_main");
    assert_eq!(remote_origin("http://127.0.0.1:3020", &mains).unwrap_err(), "remote_hub_is_main");
    assert_eq!(remote_origin("https://a.example/", &mains).unwrap(), A);
    for bad in ["http://a.example", "https://u:p@a.example", "https://a.example/x", "https://a.example/?q=1", "javascript:x"] {
        assert!(remote_origin(bad, &mains).is_err(), "{bad}");
    }
    assert!(main_origins().contains(&"https://hub.jkamma.com".to_owned()));
}

#[test]
fn only_the_fixed_account_and_checkout_paths_on_that_origin() {
    assert_eq!(account_url(A, AccountVerb::Begin).unwrap(), "https://a.example/account/api/v1/desktop/device-requests");
    assert_eq!(account_url(A, AccountVerb::Poll("r1")).unwrap(), "https://a.example/account/api/v1/desktop/device-requests/r1");
    assert_eq!(account_url(A, AccountVerb::Challenge("d1")).unwrap(), "https://a.example/account/api/v1/desktop/devices/d1/challenges");
    assert_eq!(account_url(A, AccountVerb::Assertion).unwrap(), "https://a.example/account/api/v1/desktop/assertions");
    assert_eq!(commerce_url(A, CommerceVerb::Product("p-1")).unwrap(), "https://a.example/shopping/api/commerce/api/v1/products/p-1");
    assert_eq!(commerce_url(A, CommerceVerb::Order).unwrap(), "https://a.example/shopping/api/commerce/api/v1/orders");
    assert_eq!(commerce_url(A, CommerceVerb::Submit(ORDER)).unwrap(), format!("https://a.example/shopping/api/commerce/api/v1/orders/{ORDER}/submit"));
    for id in ["", "../x", "a/b", "a?b", "a#b", "%2e%2e", &"a".repeat(129)] {
        assert!(account_url(A, AccountVerb::Poll(id)).is_err(), "{id}");
        assert!(account_url(A, AccountVerb::Challenge(id)).is_err(), "{id}");
        assert!(commerce_url(A, CommerceVerb::Product(id)).is_err(), "{id}");
    }
    assert!(commerce_url(A, CommerceVerb::Submit("not-a-uuid")).is_err());
    assert_eq!(approval_url(A, Flow::Account, "r1").unwrap(), "https://a.example/account/desktop?request=r1");
    assert_eq!(approval_url(A, Flow::HubLocal, "r1").unwrap(), "https://a.example/settings/desktop-link?request=r1");
    assert!(approval_url(A, Flow::Account, "r1&next=https://evil").is_err());
    assert!(approval_url(A, Flow::HubLocal, "r1&next=https://evil").is_err());
}

#[test]
fn only_allowlisted_chain_and_token_pairs_and_only_while_main_checkout_allows_the_chain() {
    assert_eq!(payment_asset(None, 43_113, FUJI_USDC), Some(("USDC", 6)));
    assert_eq!(payment_asset(PINS, 43_114, "0xe7c3d8c9a439fede00d2600032d5db0be71c3c29"), Some(("JPYC", 18)));
    assert_eq!(payment_asset(None, 43_114, "0xe7c3d8c9a439fede00d2600032d5db0be71c3c29"), None);
    assert_eq!(payment_asset(PINS, 43_113, "0x9999999999999999999999999999999999999999"), None);
    assert_eq!(payment_asset(PINS, 1, "0xe7c3d8c9a439fede00d2600032d5db0be71c3c29"), None);
    let product = json!({"fulfillmentType":"digital","tokenPrices":[
        {"chainId":43113,"tokenAddress":"0x9999999999999999999999999999999999999999","amountAtomic":"1"},
        {"chainId":43113,"tokenAddress":"0x5425890298AED601595a70AB815c96711a31Bc65","amountAtomic":"2500000"}]});
    assert_eq!(pick_price(None, &product), Some((43_113, FUJI_USDC, 2_500_000)));
    // Shipped goods never take a token price: they pay in JPYC by the JPY price, through the escrow.
    assert_eq!(pick_price(None, &json!({"fulfillmentType":"seller_shipping","tokenPrices":product["tokenPrices"]})), None);
    assert_eq!(pick_physical(None, &json!({"fulfillmentType":"seller_shipping","priceJpyc":1200})), Some((43_113, FUJI_JPYC, "JPYC", 1_200_000_000_000_000_000_000)));
    assert_eq!(pick_physical(PINS, &json!({"fulfillmentType":"platform_3pl","priceJpyc":5})), Some((43_114, "0xe7c3d8c9a439fede00d2600032d5db0be71c3c29", "JPYC", 5_000_000_000_000_000_000)));
    assert_eq!(pick_physical(None, &json!({"fulfillmentType":"digital","priceJpyc":5})), None);
    assert_eq!(pick_physical(None, &json!({"fulfillmentType":"seller_shipping","priceJpyc":0})), None);
    assert_eq!(pick_price(None, &json!({"fulfillmentType":"pickup","tokenPrices":product["tokenPrices"]})), None);
    assert_eq!(pick_price(None, &json!({"fulfillmentType":"digital","tokenPrices":[{"chainId":43113,"tokenAddress":FUJI_USDC,"amountAtomic":"0"}]})), None);
}

fn good_order() -> Value {
    json!({"id":ORDER,"accessToken":"tok","expiresAt":"2099-01-01T00:00:00Z","status":"awaiting_payment","productId":"p-1","quantity":1,
        "chainId":43113,"assetKind":"erc20","tokenContract":FUJI_USDC,"valueAtomic":"0","buyerWallet":WALLET,"amountAtomic":"2500000",
        "payoutWallet":SELLER,"paymentDestination":SELLER,"transferData":transfer_data(SELLER, 2_500_000).unwrap()})
}
fn expect() -> Expect<'static> { Expect { product_id: "p-1", chain_id: 43_113, token: FUJI_USDC, wallet: WALLET, amount: 2_500_000, fulfillment: None } }

#[test]
fn payment_is_only_a_plain_transfer_of_the_exact_amount_to_the_seller() {
    let ok = vet_order(&good_order(), &expect()).unwrap();
    assert_eq!(ok.recipient, SELLER);
    assert_eq!(transfer_data(SELLER, 2_500_000).unwrap(), format!("0xa9059cbb{:0>64}{:064x}", &SELLER[2..], 2_500_000u128));
    let other = "0x3333333333333333333333333333333333333333";
    let cases: Vec<(&str, Value)> = vec![
        ("marketplacePayment", json!({"contractAddress":other})), ("escrow", json!({})), ("approval", json!({"data":"0x095ea7b3"})),
        ("transferData", json!(transfer_data(other, 2_500_000).unwrap())), ("transferData", json!(transfer_data(SELLER, 2_500_001).unwrap())),
        ("transferData", json!("0x095ea7b3")), ("paymentDestination", json!(other)), ("amountAtomic", json!("2500001")),
        ("buyerWallet", json!(other)), ("valueAtomic", json!("1")), ("chainId", json!(43114)), ("tokenContract", json!(other)),
        ("assetKind", json!("native")), ("quantity", json!(2)), ("productId", json!("p-2")), ("status", json!("paid")),
        ("gasPayer", json!("merchant")), ("id", json!("x")), ("accessToken", json!("")),
    ];
    for (key, value) in cases {
        let mut order = good_order();
        order[key] = value;
        assert_eq!(vet_order(&order, &expect()).unwrap_err(), "remote_purchase_mismatch", "{key}");
    }
    // The seller cannot be the buyer, the token or zero.
    for payee in [WALLET, FUJI_USDC, ZERO] {
        let mut order = good_order();
        order["payoutWallet"] = json!(payee); order["paymentDestination"] = json!(payee); order["transferData"] = json!(transfer_data(payee, 2_500_000).unwrap());
        assert!(vet_order(&order, &expect()).is_err(), "{payee}");
    }
}

#[test]
fn confirmation_names_the_seller_hub_recipient_and_amount() {
    assert_eq!(format_amount(2_500_000, 6), "2.5");
    assert_eq!(format_amount(1_000_000_000_000_000_000, 18), "1");
    assert_eq!(format_amount(1, 6), "0.000001");
    let text = confirm_summary(A, "本", SELLER, 2_500_000, "USDC", 6);
    assert!(text.starts_with("出品Hub https://a.example\n"));
    assert!(text.contains(SELLER) && text.contains("2.5 USDC"));
}

#[test]
fn status_reports_signed_out_pending_registered_and_expired() {
    let now = chrono::Utc::now();
    assert_eq!(status_of(None, A, now).state, "signed_out");
    assert_eq!(status_of(Some(&device(A, Some("d"))), A, now).state, "registered");
    let mut pending = device(A, None);
    pending.pending = Some(Pending { request_id: "r".into(), poll_secret: "s".into(), user_code: "1234".into(), expires_at: "2099-01-01T00:00:00Z".into() });
    let s = status_of(Some(&pending), A, now);
    assert_eq!((s.state, s.user_code.as_deref()), ("pending", Some("1234")));
    pending.pending.as_mut().unwrap().expires_at = "2000-01-01T00:00:00Z".into();
    assert_eq!(status_of(Some(&pending), A, now).state, "expired");
}

// ---- link flow selection (2026-12-12 「つなげるようにする」)

#[test]
fn the_flow_comes_only_from_a_capability_doc_that_names_this_origin() {
    let doc = |link: &str| json!({"version":1,"origin":A,"deviceLink":link,"commerce":{"deviceShippingAddress":true}});
    assert_eq!(parse_capability(A, &doc("account-v1")).unwrap(), Capability { flow: Flow::Account, device_shipping_address: true });
    assert_eq!(parse_capability(A, &doc("hub-local-v1")).unwrap().flow, Flow::HubLocal);
    // Neither flow, another origin, another version or no doc at all: fail closed.
    for bad in [doc("oauth"), doc(""), json!({"version":1,"origin":B,"deviceLink":"hub-local-v1"}), json!({"version":2,"origin":A,"deviceLink":"hub-local-v1"}),
        json!({"origin":A,"deviceLink":"hub-local-v1"}), Value::Null, json!("hub-local-v1")] {
        assert_eq!(parse_capability(A, &bad).unwrap_err(), "remote_hub_link_unsupported", "{bad}");
    }
    // The shipping-address capability is only an explicit true.
    for v in [json!(null), json!("true"), json!(1)] {
        assert!(!parse_capability(A, &json!({"version":1,"origin":A,"deviceLink":"hub-local-v1","commerce":{"deviceShippingAddress":v}})).unwrap().device_shipping_address);
    }
}

#[test]
fn hub_local_paths_are_fixed_and_on_that_origin() {
    assert_eq!(link_url(A, Flow::HubLocal, AccountVerb::Begin).unwrap(), "https://a.example/api/desktop-link/v1/device-requests");
    assert_eq!(link_url(A, Flow::HubLocal, AccountVerb::Poll("r1")).unwrap(), "https://a.example/api/desktop-link/v1/device-requests/r1");
    assert_eq!(link_url(A, Flow::HubLocal, AccountVerb::Challenge("d1")).unwrap(), "https://a.example/api/desktop-link/v1/devices/d1/challenges");
    assert_eq!(link_url(A, Flow::HubLocal, AccountVerb::Assertion).unwrap(), "https://a.example/api/desktop-link/v1/assertions");
    assert_eq!(link_url(A, Flow::Account, AccountVerb::Begin).unwrap(), account_url(A, AccountVerb::Begin).unwrap());
    for id in ["", "../x", "a/b", "a?b"] { assert!(link_url(A, Flow::HubLocal, AccountVerb::Poll(id)).is_err(), "{id}"); }
}

#[test]
fn old_records_keep_the_account_flow_and_hub_local_records_round_trip() {
    let store = MemStore::default();
    store.set(&slot_for(A), &json!({"origin":A,"privateKeyPkcs8":"k","deviceId":"d","pending":null}).to_string()).unwrap();
    assert_eq!(load(&store, A).unwrap().unwrap().flow, Flow::Account);
    let mut local = device(B, Some("d"));
    local.flow = Flow::HubLocal;
    save(&store, &local).unwrap();
    assert_eq!(load(&store, B).unwrap().unwrap().flow, Flow::HubLocal);
}

#[test]
fn hub_local_proof_binds_the_origin_and_the_account_proof_is_unchanged() {
    let a = proof_message(Flow::HubLocal, A, "d", "c", "n");
    assert_eq!(a, "hub-local-desktop-proof-v1\nhttps://a.example\nd\nc\nn");
    assert_ne!(a, proof_message(Flow::HubLocal, B, "d", "c", "n"));
    assert_eq!(proof_message(Flow::Account, A, "d", "c", "n"), crate::desktop_account::proof_message("d", "c", "n"));
}

fn hs(claims: Value) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    format!("{}.{}.sig", URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#), URL_SAFE_NO_PAD.encode(claims.to_string()))
}

#[test]
fn a_hub_local_assertion_must_be_for_that_origin_and_device_and_short_lived() {
    let now = 1_000_000i64;
    let good = json!({"iss":A,"aud":A,"purpose":"hub_local_desktop","sub":"d","iat":now,"exp":now + 120,"jti":"j"});
    assert!(hub_local_assertion_ok(&hs(good.clone()), A, "d", now));
    assert!(!hub_local_assertion_ok(&hs(good.clone()), B, "d", now));
    assert!(!hub_local_assertion_ok(&hs(good.clone()), A, "other", now));
    for (k, v) in [("aud", json!(B)), ("iss", json!(B)), ("purpose", json!("desktop_hub_session")), ("exp", json!(now)), ("exp", json!(now + 600))] {
        let mut c = good.clone(); c[k] = v;
        assert!(!hub_local_assertion_ok(&hs(c), A, "d", now), "{k}");
    }
    assert!(!hub_local_assertion_ok("a.b", A, "d", now));
}

// ---- physical goods and the shipping address (2026-12-12 「買えるようにする」)

fn address() -> ShippingAddress {
    ShippingAddress { name: "山田 太郎".into(), postal_code: "100-0001".into(), country: "JP".into(), region: "東京都".into(), locality: "千代田区".into(),
        line1: "千代田1-1".into(), line2: None, phone: None }
}
const CAP_ADDR: Capability = Capability { flow: Flow::HubLocal, device_shipping_address: true };
const CAP_NO_ADDR: Capability = Capability { flow: Flow::HubLocal, device_shipping_address: false };

#[test]
fn the_address_goes_only_into_a_shipped_order_to_a_hub_that_accepts_it() {
    let a = address();
    let body = order_body("p-1", WALLET, "JP", 43_113, PayWith::Currency("JPYC"), true, &CAP_ADDR, Some(&a), Some("yamato")).unwrap();
    assert_eq!(body["shippingAddress"]["postalCode"], "100-0001");
    assert_eq!(body["shippingCarrierId"], "yamato");
    // A digital order never carries an address, even if the window sends one.
    assert_eq!(order_body("p-1", WALLET, "JP", 43_113, PayWith::Token(FUJI_USDC, None), false, &CAP_ADDR, Some(&a), None).unwrap_err(), "remote_purchase_params_invalid");
    let digital = order_body("p-1", WALLET, "JP", 43_113, PayWith::Token(FUJI_USDC, None), false, &CAP_ADDR, None, None).unwrap();
    assert!(digital.get("shippingAddress").is_none());
    // A Hub that did not advertise address intake gets nothing; a shipped order without an address is refused before sending.
    assert_eq!(order_body("p-1", WALLET, "JP", 43_113, PayWith::Currency("JPYC"), true, &CAP_NO_ADDR, Some(&a), None).unwrap_err(), "remote_purchase_physical_unsupported");
    assert_eq!(order_body("p-1", WALLET, "JP", 43_113, PayWith::Currency("JPYC"), true, &CAP_ADDR, None, None).unwrap_err(), "remote_purchase_address_required");
    assert!(order_body("p-1", WALLET, "JP", 43_113, PayWith::Currency("JPYC"), true, &CAP_ADDR, Some(&a), Some("../x")).is_err());
}

#[test]
fn the_address_is_shape_checked_and_the_confirmation_names_the_destination_hub_first() {
    assert!(address().validate().is_ok());
    let bad: Vec<fn(&mut ShippingAddress)> = vec![
        |a| a.name = String::new(), |a| a.name = " 山田".into(), |a| a.name = "a\nb".into(), |a| a.name = "a\u{202e}b".into(),
        |a| a.country = "jp".into(), |a| a.country = "JPN".into(), |a| a.postal_code = "100/0001".into(), |a| a.line1 = "x".repeat(121),
        |a| a.phone = Some("call me".into()), |a| a.line2 = Some(String::new()),
    ];
    for (i, f) in bad.into_iter().enumerate() { let mut a = address(); f(&mut a); assert!(a.validate().is_err(), "case {i}"); }
    // Unknown fields from the window are refused at deserialization.
    assert!(serde_json::from_value::<ShippingAddress>(json!({"name":"a","postalCode":"1","country":"JP","region":"r","locality":"l","line1":"x","email":"e"})).is_err());
    let text = address_confirm_text(A, "本", &address());
    assert!(text.starts_with("送り先のHub https://a.example\n"));
    assert!(text.contains("100-0001") && !text.contains(B));
}

#[test]
fn a_shipped_order_pays_at_least_the_price_and_names_the_product_kind() {
    let e = Expect { product_id: "p-1", chain_id: 43_113, token: FUJI_USDC, wallet: WALLET, amount: 2_500_000, fulfillment: Some("seller_shipping") };
    let with = |amount: u128, kind: &str| { let mut o = good_order(); o["amountAtomic"] = json!(amount.to_string()); o["fulfillmentType"] = json!(kind); o["transferData"] = json!(transfer_data(SELLER, amount).unwrap()); o };
    assert_eq!(vet_order(&with(3_000_000, "seller_shipping"), &e).unwrap().amount, 3_000_000);
    assert!(vet_order(&with(2_499_999, "seller_shipping"), &e).is_err());
    assert!(vet_order(&with(3_000_000, "digital"), &e).is_err());
    // Escrow and approvals stay refused for shipped goods too.
    let mut escrow = with(3_000_000, "seller_shipping"); escrow["escrow"] = json!({"contractAddress":SELLER});
    assert!(vet_order(&escrow, &e).is_err());
    // A digital order still pays exactly the price.
    assert!(vet_order(&with(3_000_000, "digital"), &expect()).is_err());
}

// ---- orders kept across restarts (encrypted, per origin)

fn kept(origin: &str, id: &str, expires_ms: i64) -> PendingPay {
    PendingPay { origin: origin.into(), order_id: id.into(), product_id: "p-1".into(), chain_id: 43_113, token: FUJI_USDC.into(), recipient: SELLER.into(), amount: 2_500_000,
        access_token: "secret-access-token".into(), title: "本".into(), expires_ms, created_ms: 1, state: "awaiting_payment".into(), transaction_hash: None, contract: None }
}

fn encrypted() -> (EncryptedOrders, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("remote-orders-{}", uuid::Uuid::new_v4()));
    (EncryptedOrders(crate::checkpoint::CheckpointStore::test(dir.clone(), [7u8; 32])), dir)
}

#[test]
fn kept_orders_are_encrypted_per_origin_and_found_only_from_their_origin() {
    let (store, dir) = encrypted();
    hold(&store, kept(A, ORDER, i64::MAX)).unwrap();
    assert_eq!(find(&store, A, ORDER).unwrap().access_token, "secret-access-token");
    assert_eq!(find(&store, B, ORDER).unwrap_err(), "remote_purchase_unknown");
    // On disk: no token, no origin, no title in plain text.
    for entry in std::fs::read_dir(&dir).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        let raw = String::from_utf8_lossy(&bytes);
        assert!(!raw.contains("secret-access-token") && !raw.contains("a.example") && !raw.contains(SELLER), "plain text on disk");
    }
    assert!(!std::fs::read_dir(&dir).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().contains("example")));
    // The window's view never carries the token.
    let view = list_view(&store, A).unwrap();
    assert_eq!(view.len(), 1);
    assert!(!view[0].to_string().contains("secret-access-token"));
    assert_eq!(view[0]["amount"], "2.5");
    // A record copied under another origin's id is refused.
    let book = store.read(A).unwrap().unwrap();
    store.0.save(&book_id(B), &book).unwrap();
    assert_eq!(find(&store, B, ORDER).unwrap_err(), "remote_purchase_state_invalid");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn kept_order_states_only_move_forward_and_expired_unpaid_orders_drop() {
    let (store, dir) = encrypted();
    hold(&store, kept(A, ORDER, i64::MAX)).unwrap();
    hold(&store, kept(A, "6f1c2e3a-4b5d-4c6e-8f70-000000000000", 1)).unwrap();
    // The older expired unpaid order is dropped on the next hold; the list marks expired ones.
    assert_eq!(list_view(&store, A).unwrap().iter().filter(|v| v["state"] == "expired").count(), 1);
    hold(&store, kept(A, "6f1c2e3a-4b5d-4c6e-8f70-111111111111", i64::MAX)).unwrap();
    assert_eq!(list_view(&store, A).unwrap().len(), 2);
    advance(&store, A, ORDER, "paid", Some("0xabc")).unwrap();
    assert_eq!(advance(&store, A, ORDER, "paid", None).unwrap_err(), "remote_purchase_state_invalid");
    assert_eq!(advance(&store, A, ORDER, "awaiting_payment", None).unwrap_err(), "remote_purchase_state_invalid");
    advance(&store, A, ORDER, "submitted", None).unwrap();
    let o = find(&store, A, ORDER).unwrap();
    assert_eq!((o.state.as_str(), o.transaction_hash.as_deref()), ("submitted", Some("0xabc")));
    assert_eq!(advance(&store, B, ORDER, "paid", None).unwrap_err(), "remote_purchase_unknown");
    let _ = std::fs::remove_dir_all(dir);
}
#[test]
fn status_reports_whether_that_hub_takes_a_typed_address() {
    let now = chrono::Utc::now();
    let mut d = device(A, Some("d"));
    assert!(!status_of(Some(&d), A, now).shipping_address);
    d.ships = true;
    assert!(status_of(Some(&d), A, now).shipping_address);
    assert!(!status_of(None, A, now).shipping_address);
    assert!(serde_json::to_value(status_of(Some(&d), A, now)).unwrap().get("shippingAddress").is_some());
}
// ---- that Hub's own verified contracts (2026-12-12 「中身の一致で確かめる」)

const CONTRACT: &str = "0x4444444444444444444444444444444444444444";
const SBT_AT: &str = "0x5555555555555555555555555555555555555555";
const FEE_TO: &str = "0x6666666666666666666666666666666666666666";
const PRODUCT_UUID: &str = "6f1f1c2e-3d4b-4c5a-8e7f-0123456789ab";
const HOLDER: &str = "0x7777777777777777777777777777777777777777";
const INNER: &str = "0x1212121212121212121212121212121212121212121212121212121212121212";

fn selector(signature: &str) -> String {
    use sha3::{Digest, Keccak256};
    Keccak256::digest(signature.as_bytes())[..4].iter().map(|b| format!("{b:02x}")).collect()
}
fn w(a: &str) -> String { format!("{:0>64}", a.trim_start_matches("0x")) }

fn market_facts() -> crate::hub_contract_match::MarketplaceFacts {
    crate::hub_contract_match::MarketplaceFacts { address: CONTRACT.into(), chain_id: 43_113, sbt: SBT_AT.into(), fee_recipient: FEE_TO.into(), authorizer: B.into(), fee_bps: 100 }
}
fn escrow_facts() -> crate::hub_contract_match::EscrowFacts {
    crate::hub_contract_match::EscrowFacts { address: CONTRACT.into(), chain_id: 43_113, token: FUJI_JPYC.into(), fee_recipient: FEE_TO.into(), authorizer: B.into(), fee_bps: 100 }
}

#[allow(clippy::too_many_arguments)]
fn v4_pay(seller: &str, gross: u128, fee_base: u128, commitment: &str, referrer: &str, bps: u128) -> String {
    format!("0x{}{}{}{}{}{:064x}{:064x}{}{}{}{:064x}{:064x}{:064x}{:064x}{:064x}{}",
        selector("payErc20((bytes32,address,address,address,uint256,uint256,bytes32,address,address,uint16,uint256,uint48),bytes)"),
        "ab".repeat(32), w(WALLET), w(seller), w(FUJI_JPYC), gross, fee_base, commitment.trim_start_matches("0x"), w(HOLDER), w(referrer), bps, 7, 1_800_000_000u64, 0x1a0, 65, "cd".repeat(96))
}

fn market() -> crate::purchase_checkout::Market { crate::purchase_checkout::Market { chain_id: 43_113, payment: CONTRACT, sbt: SBT_AT } }

fn v4_order(commitment: &str) -> Value {
    json!({"id":ORDER,"accessToken":"tok","expiresAt":"2099-01-01T00:00:00Z","status":"awaiting_payment","productId":PRODUCT_UUID,"quantity":1,
        "chainId":43113,"assetKind":"erc20","tokenContract":FUJI_JPYC,"valueAtomic":"0","gasPayer":"buyer","buyerWallet":WALLET,"amountAtomic":"1000",
        "payoutWallet":SELLER,"paymentDestination":CONTRACT,
        "marketplacePayment":{"contractAddress":CONTRACT,"feeBps":100,"approval":{"tokenContract":FUJI_JPYC,"data":crate::purchase_checkout::approve_data(CONTRACT, 1000)}},
        "transferData":v4_pay(SELLER, 1000, 900, commitment, ZERO, 0)})
}

#[test]
fn a_verified_marketplace_order_is_vetted_word_by_word_with_the_fee_bound() {
    let commitment = remote_commitment(A, PRODUCT_UUID, &market(), INNER).unwrap();
    let expect = || crate::purchase_checkout::Expect { market: market(), product_id: PRODUCT_UUID, token: FUJI_JPYC, wallet: WALLET, holder: HOLDER, commitment: &commitment, price: 1000 };
    let ok = vet_marketplace(&v4_order(&commitment), &expect(), &market_facts()).unwrap();
    assert_eq!((ok.contract.as_str(), ok.fee, ok.fee_recipient.as_str(), ok.vetted.recipient.as_str()), (CONTRACT, 9, FEE_TO, SELLER));
    assert_eq!(ok.approval_data, crate::purchase_checkout::approve_data(CONTRACT, 1000));
    // The commitment is bound to this origin: another origin's product key does not match.
    assert_ne!(remote_commitment(B, PRODUCT_UUID, &market(), INNER).unwrap(), commitment);
    let bad: Vec<Box<dyn Fn(&mut Value)>> = vec![
        Box::new(|o| o["marketplacePayment"]["feeBps"] = json!(200)),
        Box::new(|o| o["marketplacePayment"]["contractAddress"] = json!(B)),
        Box::new(|o| o["marketplacePayment"]["approval"]["data"] = json!(crate::purchase_checkout::approve_data(CONTRACT, u128::MAX))),
        Box::new(|o| o["paymentDestination"] = json!(SELLER)),
        Box::new(|o| o["escrow"] = json!({"contractAddress":CONTRACT})),
        Box::new(|o| o["amountAtomic"] = json!("1001")),
    ];
    for (i, f) in bad.iter().enumerate() { let mut o = v4_order(&commitment); f(&mut o); assert!(vet_marketplace(&o, &expect(), &market_facts()).is_err(), "case {i}"); }
    // The seller or the buyer cannot be the fee recipient; a referral may not push fee + referral past the fee base.
    let mut o = v4_order(&commitment); o["payoutWallet"] = json!(FEE_TO); o["transferData"] = json!(v4_pay(FEE_TO, 1000, 900, &commitment, ZERO, 0));
    assert!(vet_marketplace(&o, &expect(), &market_facts()).is_err());
    let mut o = v4_order(&commitment); o["transferData"] = json!(v4_pay(SELLER, 1000, 900, &commitment, "0x8888888888888888888888888888888888888888", 9_950));
    assert!(vet_marketplace(&o, &expect(), &market_facts()).is_err());
    // Facts that are not this market's contract are refused.
    let mut other = market_facts(); other.sbt = HOLDER.into();
    assert!(vet_marketplace(&v4_order(&commitment), &expect(), &other).is_err());
}

fn fund(seller: &str, amount: u128, fee_base: u128, referrer: &str, bps: u128) -> String {
    format!("0x{}{}{}{}{}{:064x}{:064x}{}{:064x}{:064x}{:064x}{:064x}{:064x}{}",
        selector("fund((bytes32,address,address,address,uint128,uint128,address,uint16,uint256,uint48),bytes)"),
        "ab".repeat(32), w(WALLET), w(seller), w(FUJI_JPYC), amount, fee_base, w(referrer), bps, 7, 1_800_000_000u64, 0x160, 65, "cd".repeat(96))
}

fn escrow_order(amount: u128) -> Value {
    json!({"id":ORDER,"accessToken":"tok","expiresAt":"2099-01-01T00:00:00Z","status":"awaiting_payment","productId":"p-1","quantity":1,
        "chainId":43113,"assetKind":"erc20","tokenContract":FUJI_JPYC,"valueAtomic":"0","buyerWallet":WALLET,"amountAtomic":amount.to_string(),
        "fulfillmentType":"seller_shipping","payoutWallet":SELLER,"paymentDestination":CONTRACT,
        "escrow":{"contractAddress":CONTRACT,"goods":true,"approval":{"tokenContract":FUJI_JPYC,"data":crate::purchase_checkout::approve_data(CONTRACT, amount)}},
        "transferData":fund(SELLER, amount, amount * 9 / 10, ZERO, 0)})
}

#[test]
fn a_verified_goods_escrow_order_funds_exactly_the_order_for_the_seller() {
    let e = Expect { product_id: "p-1", chain_id: 43_113, token: FUJI_JPYC, wallet: WALLET, amount: 1000, fulfillment: Some("seller_shipping") };
    let ok = vet_escrow(&escrow_order(1200), &e, &escrow_facts()).unwrap();
    assert_eq!((ok.vetted.amount, ok.fee, ok.vetted.recipient.as_str()), (1200, 10, SELLER));
    assert!(vet_escrow(&escrow_order(999), &e, &escrow_facts()).is_err(), "below the item price");
    let bad: Vec<Box<dyn Fn(&mut Value)>> = vec![
        Box::new(|o| o["escrow"]["goods"] = json!(false)),
        Box::new(|o| o["escrow"]["contractAddress"] = json!(SELLER)),
        Box::new(|o| o["escrow"]["approval"]["data"] = json!(crate::purchase_checkout::approve_data(CONTRACT, 1_000_000))),
        Box::new(|o| o["transferData"] = json!(fund("0x8888888888888888888888888888888888888888", 1200, 1080, ZERO, 0))),
        Box::new(|o| o["transferData"] = json!(fund(SELLER, 1201, 1080, ZERO, 0))),
        Box::new(|o| o["transferData"] = json!(fund(SELLER, 1200, 1201, ZERO, 0))),
        Box::new(|o| o["transferData"] = json!(fund(SELLER, 1200, 1080, ZERO, 5))),
        Box::new(|o| o["transferData"] = json!(fund(SELLER, 1200, 1080, FEE_TO, 100))),
        Box::new(|o| o["transferData"] = json!(fund(SELLER, 1200, 1080, "0x8888888888888888888888888888888888888888", 9_950))),
        Box::new(|o| o["marketplacePayment"] = json!({"contractAddress":CONTRACT})),
        Box::new(|o| o["tokenContract"] = json!(FUJI_USDC)),
        Box::new(|o| o["fulfillmentType"] = json!("digital")),
        Box::new(|o| o["payoutWallet"] = json!(FEE_TO)),
    ];
    for (i, f) in bad.iter().enumerate() { let mut o = escrow_order(1200); f(&mut o); assert!(vet_escrow(&o, &e, &escrow_facts()).is_err(), "case {i}"); }
    // A referral within the base passes.
    let mut o = escrow_order(1200); o["transferData"] = json!(fund(SELLER, 1200, 1080, "0x8888888888888888888888888888888888888888", 500));
    assert!(vet_escrow(&o, &e, &escrow_facts()).is_ok());
    // The confirmation names the seller Hub, the contract, the chain, the amount and the fee.
    let text = contract_summary(A, "本", "escrow", CONTRACT, 43_113, 1_200_000_000_000_000_000_000, 10_800_000_000_000_000_000, FEE_TO, "JPYC", 18);
    assert!(text.starts_with("出品Hub https://a.example\n") && text.contains(CONTRACT) && text.contains("43113") && text.contains("1200 JPYC") && text.contains("10.8 JPYC") && text.contains(FEE_TO));
}

#[test]
fn the_product_answer_says_whether_that_commerce_takes_a_typed_address() {
    let body = json!({"product":{"id":"p-1"},"checkout":{"deviceShippingAddress":true}});
    assert_eq!(parse_product(200, &body, "p-1").unwrap().1, true);
    assert_eq!(parse_product(200, &json!({"product":{"id":"p-1"}}), "p-1").unwrap().1, false);
    assert!(parse_product(200, &body, "p-2").is_err());
    assert!(parse_product(500, &body, "p-1").is_err());
}

#[test]
fn kept_contract_payments_round_trip_and_old_records_are_plain_transfers() {
    let mut pay = kept(A, ORDER, 4_102_444_800_000);
    pay.contract = Some(KeptContractPay { kind: "escrow".into(), address: CONTRACT.into(), approval_data: "0x095ea7b3".into(), pay_data: "0x".into(), fee: 10, fee_recipient: FEE_TO.into(), purchase_index: None });
    let back: PendingPay = serde_json::from_value(serde_json::to_value(&pay).unwrap()).unwrap();
    assert_eq!(back, pay);
    let mut old = serde_json::to_value(kept(A, ORDER, 1)).unwrap();
    old.as_object_mut().unwrap().remove("contract");
    assert_eq!(serde_json::from_value::<PendingPay>(old).unwrap().contract, None);
}
