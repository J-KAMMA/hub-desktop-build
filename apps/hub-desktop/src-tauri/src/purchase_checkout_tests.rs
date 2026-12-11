//! デジタル購入と自動の提示の試験。鍵・秘密は共有の試験値（purchase-commitment-vectors.json）から作る。

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{json, Value};

use super::*;
use crate::wallet_confirm::Answer;
use crate::wallet_net::fake::Fake;
use crate::wallet_seed::MemStore;

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
}

fn vectors() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../smart-wallet-contracts/docs/purchase-commitment-vectors.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn s(value: &Value) -> &str { value.as_str().unwrap() }
fn seeds(v: &Value) -> MemStore { MemStore::with(s(&v["mnemonic"])) }

const NOW: u64 = 4_102_444_800 - 60;
const PRODUCT: &str = "6f1f1c2e-3d4b-4c5a-8e7f-0123456789ab";

struct MemLedger(Mutex<Data>);
impl MemLedger { fn new() -> Self { MemLedger(Mutex::new(Data::default())) } }
impl Ledger for MemLedger {
    fn load(&self) -> Result<Data, String> { Ok(self.0.lock().unwrap().clone()) }
    fn save(&self, data: &Data) -> Result<(), String> { *self.0.lock().unwrap() = data.clone(); Ok(()) }
}

struct MemOrigins(Mutex<Vec<String>>);
impl MemOrigins { fn new() -> Self { MemOrigins(Mutex::new(Vec::new())) } }
impl OriginStore for MemOrigins {
    fn approved(&self, origin: &str) -> Result<bool, String> { Ok(self.0.lock().unwrap().iter().any(|o| o == origin)) }
    fn approve(&self, origin: &str) -> Result<(), String> { self.0.lock().unwrap().push(origin.to_owned()); Ok(()) }
}

type HubScript = Box<dyn Fn(&str, &Value) -> (u16, Value) + Send + Sync>;
struct FakeHub { script: HubScript, calls: Mutex<Vec<(String, Value)>> }
impl FakeHub {
    fn new(script: HubScript) -> Self { FakeHub { script, calls: Mutex::new(Vec::new()) } }
    fn paths(&self) -> Vec<String> { self.calls.lock().unwrap().iter().map(|(p, _)| p.clone()).collect() }
}
impl HubApi for FakeHub {
    async fn post(&self, path: &str, body: &Value) -> Result<(u16, Value), String> {
        self.calls.lock().unwrap().push((path.to_owned(), body.clone()));
        Ok((self.script)(path, body))
    }
}

// ---------------------------------------------------------------- 控え

#[test]
fn begin_reserves_distinct_indexes_and_reuses_an_unordered_record() {
    let v = vectors();
    let ledger = MemLedger::new();
    let seeds = seeds(&v);
    let origin = "https://hub.jkamma.com";
    let a = begin(&ledger, &seeds, &FUJI_MARKET, PRODUCT, "商品A", origin, 0, 1).unwrap();
    assert_eq!(a.index, 0);
    // 注文の前に失敗して戻ってきても、添字は増えない。
    let again = begin(&ledger, &seeds, &FUJI_MARKET, PRODUCT, "商品A", origin, 0, 2).unwrap();
    assert_eq!((again.index, again.operation_id.clone()), (0, a.operation_id.clone()));
    attach_order(&ledger, 0, "11111111-2222-4333-8444-555555555555").unwrap();
    // 注文を作った後の同じ商品は新しい添字（別の使い捨てアドレス）。
    let b = begin(&ledger, &seeds, &FUJI_MARKET, PRODUCT, "商品A", origin, 0, 3).unwrap();
    assert_eq!(b.index, 1);
    assert_ne!(a.holder, b.holder);
    // 使われていた添字を飛ばす（復元した24語）。
    let c = begin(&ledger, &seeds, &FUJI_MARKET, "7f1f1c2e-3d4b-4c5a-8e7f-0123456789ab", "商品B", origin, 5, 4).unwrap();
    assert_eq!(c.index, 5);
    assert_eq!(ledger.load().unwrap().next_index, 6);
    // 商品鍵は origin と商品IDから作る（purchase_sbt の関数そのもの）。
    assert_eq!(a.product_key, format!("0x{}", purchase_sbt::product_key_of(origin, PRODUCT).iter().map(|b| format!("{b:02x}")).collect::<String>()));
}

#[test]
fn begin_refuses_bad_input() {
    let v = vectors();
    let ledger = MemLedger::new();
    let seeds = seeds(&v);
    assert!(begin(&ledger, &seeds, &FUJI_MARKET, "not-a-uuid", "x", "https://hub.jkamma.com", 0, 1).is_err());
    assert!(begin(&ledger, &seeds, &FUJI_MARKET, PRODUCT, "  ", "https://hub.jkamma.com", 0, 1).is_err());
    assert!(begin(&ledger, &seeds, &FUJI_MARKET, PRODUCT, "x", "http://evil.example", 0, 1).is_err());
    assert!(ledger.load().unwrap().records.is_empty());
}

#[test]
fn ledger_never_holds_a_secret_a_key_or_a_holder() {
    let v = vectors();
    let ledger = MemLedger::new();
    let seeds = seeds(&v);
    let origin = "https://hub.jkamma.com";
    let begun = begin(&ledger, &seeds, &FUJI_MARKET, PRODUCT, "商品A", origin, 0, 1).unwrap();
    attach_order(&ledger, 0, "11111111-2222-4333-8444-555555555555").unwrap();
    mark_paid(&ledger, 0, "11111111-2222-4333-8444-555555555555").unwrap();
    let text = serde_json::to_string(&ledger.load().unwrap()).unwrap().to_lowercase();
    let holder0 = &v["holders"][0];
    for secret in [s(&holder0["secret"]), s(&holder0["signingPrivateKey"]), s(&holder0["secretIkm"]), s(&v["mnemonic"]), &begun.holder, &begun.inner] {
        assert!(!text.contains(&secret.trim_start_matches("0x").to_lowercase()), "控えに載ってはいけない値がある");
    }
    assert!(text.contains("\"state\":\"paid\""));
    assert!(mark_paid(&ledger, 0, "99999999-2222-4333-8444-555555555555").is_err(), "別の注文では支払い済みにしない");
}

// ---------------------------------------------------------------- 配備の表

/// 試験用の本番網の行（生成表とは別の、形だけ正しい値）。
const TEST_MAINNET: Option<(&str, &str)> = Some(("0x7777777777777777777777777777777777777777", "0x8888888888888888888888888888888888888888"));

fn test_market(chain_id: u64) -> Market { market_in(TEST_MAINNET, chain_id).unwrap() }

#[test]
fn markets_come_from_the_pin_rows_and_an_empty_or_broken_row_closes() {
    assert_eq!(market_in(None, 43113), Ok(FUJI_MARKET));
    assert_eq!(market_in(None, 43114), Err("purchase_chain_unsupported".to_owned()), "空の本番網の行は閉じる");
    assert_eq!(market_in(None, 1), Err("purchase_chain_unsupported".to_owned()));
    assert_eq!(market_in(TEST_MAINNET, 43114).unwrap().payment, "0x7777777777777777777777777777777777777777");
    for broken in [
        ("0x0000000000000000000000000000000000000000", "0x8888888888888888888888888888888888888888"),
        ("0x7777777777777777777777777777777777777777", "0x0000000000000000000000000000000000000000"),
        ("0x7777777777777777777777777777777777777777", "0x7777777777777777777777777777777777777777"),
        ("0x777777777777777777777777777777777777777", "0x8888888888888888888888888888888888888888"),
        ("0xABCDEFabcdefABCDEFabcdefABCDEFabcdefABCD", "0x8888888888888888888888888888888888888888"),
        ("", ""),
    ] {
        assert!(market_in(Some(broken), 43114).is_err(), "{broken:?}");
    }
}

/// 生成表（`p2p_market_pins::MAINNET_MARKET`）が配備の記録と一致すること。記録が無ければ表も空。
#[test]
fn the_generated_mainnet_row_matches_the_deployment_records() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../smart-wallet-contracts/deployments");
    let read = |path: &str| serde_json::from_str::<Value>(&std::fs::read_to_string(dir.join(path)).unwrap()).unwrap();
    let mainnet = read("avalanche/HubMarketplacePaymentV4.json");
    let (payment, sbt) = crate::p2p_market_pins::MAINNET_MARKET.expect("本番網の行が埋まっている");
    assert_eq!(payment, s(&mainnet["address"]).to_lowercase());
    assert_eq!(sbt, s(&mainnet["sbt"]).to_lowercase());
    assert_eq!(mainnet["chainId"], 43114);
    let fuji = read("avalanche-fuji/HubMarketplacePaymentV4.json");
    assert_eq!(FUJI_MARKET.payment, s(&fuji["address"]).to_lowercase());
    assert_eq!(FUJI_MARKET.sbt, s(&fuji["sbt"]).to_lowercase());
    assert_eq!(market(43114).unwrap().payment, payment);
}

// ---------------------------------------------------------------- 注文の検査

const WALLET: &str = "0x1111111111111111111111111111111111111111";
const TOKEN: &str = "0x2222222222222222222222222222222222222222";
const SELLER: &str = "0x3333333333333333333333333333333333333333";
const REFERRER: &str = "0x9999999999999999999999999999999999999999";
const ZERO: &str = "0x0000000000000000000000000000000000000000";
const PRICE: u128 = 100_000_000_000_000_000_000;

fn word_of_address(address: &str) -> String { format!("{:0>64}", address.trim_start_matches("0x")) }

fn pay_calldata(payer: &str, asset: &str, gross: u128, commitment: &str, holder: &str) -> String {
    pay_calldata_with(payer, SELLER, asset, gross, gross / 100 * 99, commitment, holder, ZERO, 0)
}

#[allow(clippy::too_many_arguments)]
fn pay_calldata_with(payer: &str, seller: &str, asset: &str, gross: u128, fee_base: u128, commitment: &str, holder: &str, referrer: &str, bps: u128) -> String {
    let selector = keccak_selector("payErc20((bytes32,address,address,address,uint256,uint256,bytes32,address,address,uint16,uint256,uint48),bytes)");
    format!(
        "0x{selector}{}{}{}{}{:064x}{:064x}{}{}{}{:064x}{:064x}{:064x}{:064x}{:064x}{}",
        "ab".repeat(32), word_of_address(payer), word_of_address(seller), word_of_address(asset), gross, fee_base,
        commitment.trim_start_matches("0x"), word_of_address(holder), word_of_address(referrer), bps, 7, 1_800_000_000u64, 0x1a0, 65, "cd".repeat(96),
    )
}

fn order_on(market: &Market, holder: &str, commitment: &str) -> Value {
    json!({
        "id": "11111111-2222-4333-8444-555555555555", "accessToken": "token-value", "status": "awaiting_payment",
        "productId": PRODUCT, "quantity": 1, "chainId": market.chain_id, "assetKind": "erc20", "tokenContract": TOKEN, "valueAtomic": "0",
        "gasPayer": "buyer", "buyerWallet": WALLET, "payoutWallet": SELLER, "amountAtomic": PRICE.to_string(), "expiresAt": "2030-01-01T00:00:00.000Z",
        "marketplacePayment": { "contractAddress": market.payment, "approval": { "tokenContract": TOKEN, "data": approve_data(market.payment, PRICE) } },
        "transferData": pay_calldata(WALLET, TOKEN, PRICE, commitment, holder),
    })
}

fn expect<'a>(market: Market, holder: &'a str, commitment: &'a str) -> Expect<'a> {
    Expect { market, product_id: PRODUCT, token: TOKEN, wallet: WALLET, holder, commitment, price: PRICE }
}

fn genuine_order_passes_and_every_tampering_fails_on(market: Market) {
    let pay_to = market.payment;
    let holder = "0x4444444444444444444444444444444444444444";
    let commitment = format!("0x{}", "5e".repeat(32));
    let good = order_on(&market, holder, &commitment);
    let vetted = vet_order(&good, &expect(market, holder, &commitment)).unwrap();
    assert_eq!(vetted.approval_data, approve_data(pay_to, PRICE));
    assert_eq!(vetted.order_id, "11111111-2222-4333-8444-555555555555");

    let other = "0x6666666666666666666666666666666666666666";
    let other_chain = if market.chain_id == 43113 { 43114 } else { 43113 };
    let mut cases: Vec<(&str, Value)> = Vec::new();
    let mut with = |name: &'static str, change: &dyn Fn(&mut Value)| { let mut o = good.clone(); change(&mut o); cases.push((name, o)); };
    with("別の商品", &|o| o["productId"] = json!("7f1f1c2e-3d4b-4c5a-8e7f-0123456789ab"));
    with("2点", &|o| o["quantity"] = json!(2));
    with("別のチェーン", &|o| o["chainId"] = json!(other_chain));
    with("別のトークン", &|o| o["tokenContract"] = json!(other));
    with("値つき", &|o| o["valueAtomic"] = json!("1"));
    with("運営の肩代わり", &|o| o["gasPayer"] = json!("merchant"));
    with("別の買い手", &|o| o["buyerWallet"] = json!(other));
    with("額が違う", &|o| o["amountAtomic"] = json!((PRICE + 1).to_string()));
    with("支払い済みの状態", &|o| o["status"] = json!("paid"));
    with("別の支払い先", &|o| o["marketplacePayment"]["contractAddress"] = json!(other));
    with("旧い V3 の契約", &|o| o["marketplacePayment"]["contractAddress"] = json!("0xcda8c98c757b28da8f41e5ea8d4060ead0eaa59c"));
    with("無制限の承認", &|o| o["marketplacePayment"]["approval"]["data"] = json!(approve_data(pay_to, u128::MAX)));
    with("別の相手への承認", &|o| o["marketplacePayment"]["approval"]["data"] = json!(approve_data(other, PRICE)));
    with("別のコミットメント", &|o| o["transferData"] = json!(pay_calldata(WALLET, TOKEN, PRICE, &format!("0x{}", "aa".repeat(32)), holder)));
    with("別の使い捨てアドレス", &|o| o["transferData"] = json!(pay_calldata(WALLET, TOKEN, PRICE, &commitment, other)));
    with("別の支払う人", &|o| o["transferData"] = json!(pay_calldata(other, TOKEN, PRICE, &commitment, holder)));
    with("別の通貨", &|o| o["transferData"] = json!(pay_calldata(WALLET, other, PRICE, &commitment, holder)));
    with("calldata の額が違う", &|o| o["transferData"] = json!(pay_calldata(WALLET, TOKEN, PRICE + 100, &commitment, holder)));
    with("切れた calldata", &|o| { let t = o["transferData"].as_str().unwrap().to_owned(); o["transferData"] = json!(&t[..t.len() - 2]); });
    with("別の関数", &|o| { let t = o["transferData"].as_str().unwrap().to_owned(); o["transferData"] = json!(format!("0x095ea7b3{}", &t[10..])); });
    with("V3 の組の calldata", &|o| {
        let v3 = keccak_selector("payErc20((bytes32,address,address,address,uint256,uint256,bytes32,address,uint256,uint48),bytes)");
        let t = o["transferData"].as_str().unwrap().to_owned();
        o["transferData"] = json!(format!("0x{v3}{}", &t[10..]));
    });
    with("署名の位置が違う", &|o| { let t = o["transferData"].as_str().unwrap().replace(&format!("{:064x}", 0x1a0), &format!("{:064x}", 0x160)); o["transferData"] = json!(t); });
    with("売り手が違う", &|o| o["payoutWallet"] = json!(other));
    with("calldata の売り手が0", &|o| o["transferData"] = json!(pay_calldata_with(WALLET, ZERO, TOKEN, PRICE, PRICE / 100 * 99, &commitment, holder, ZERO, 0)));
    with("手数料の基準額が0", &|o| o["transferData"] = json!(pay_calldata_with(WALLET, SELLER, TOKEN, PRICE, 0, &commitment, holder, ZERO, 0)));
    with("紹介者なしで紹介料", &|o| o["transferData"] = json!(pay_calldata_with(WALLET, SELLER, TOKEN, PRICE, PRICE, &commitment, holder, ZERO, 500)));
    with("買い手が紹介者", &|o| o["transferData"] = json!(pay_calldata_with(WALLET, SELLER, TOKEN, PRICE, PRICE, &commitment, holder, WALLET, 500)));
    with("売り手が紹介者", &|o| o["transferData"] = json!(pay_calldata_with(WALLET, SELLER, TOKEN, PRICE, PRICE, &commitment, holder, SELLER, 500)));
    with("手数料と紹介料が基準額を超える", &|o| o["transferData"] = json!(pay_calldata_with(WALLET, SELLER, TOKEN, PRICE, PRICE, &commitment, holder, REFERRER, 9_901)));
    with("注文IDが無い", &|o| { o.as_object_mut().unwrap().remove("id"); });
    with("トークンが無い", &|o| { o.as_object_mut().unwrap().remove("accessToken"); });
    for (name, tampered) in cases {
        assert_eq!(vet_order(&tampered, &expect(market, holder, &commitment)).err().as_deref(), Some("purchase_order_mismatch"), "{} {name}", market.chain_id);
    }
    // 端末の約束のほうが違っても通らない。
    assert!(vet_order(&good, &expect(market, other, &commitment)).is_err());
    assert!(vet_order(&good, &expect(market, holder, &format!("0x{}", "01".repeat(32)))).is_err());
    // 別の鎖の行で見れば、同じ注文でも通らない。
    assert!(vet_order(&good, &expect(test_market(other_chain), holder, &commitment)).is_err());
}

#[test]
fn a_genuine_order_passes_and_every_tampering_fails() {
    genuine_order_passes_and_every_tampering_fails_on(FUJI_MARKET);
    genuine_order_passes_and_every_tampering_fails_on(test_market(43114));
}

#[test]
fn a_referral_that_the_contract_accepts_passes() {
    let holder = "0x4444444444444444444444444444444444444444";
    let commitment = format!("0x{}", "5e".repeat(32));
    for market in [FUJI_MARKET, test_market(43114)] {
        let mut o = order_on(&market, holder, &commitment);
        o["transferData"] = json!(pay_calldata_with(WALLET, SELLER, TOKEN, PRICE, PRICE, &commitment, holder, REFERRER, 9_900));
        assert!(vet_order(&o, &expect(market, holder, &commitment)).is_ok());
        o["transferData"] = json!(pay_calldata_with(WALLET, SELLER, TOKEN, PRICE, PRICE, &commitment, holder, REFERRER, 0));
        assert!(vet_order(&o, &expect(market, holder, &commitment)).is_ok(), "紹介者がいて率が0でも契約は受ける");
    }
}

#[test]
fn price_comes_from_the_sellers_figure_for_the_token_on_the_chosen_chain() {
    let product = json!({ "fulfillmentType": "digital", "tokenPrices": [
        { "chainId": 43114, "tokenAddress": TOKEN, "amountAtomic": "5" },
        { "chainId": 43113, "tokenAddress": TOKEN.to_uppercase().replace("0X", "0x"), "amountAtomic": "700" },
    ] });
    assert_eq!(price_in(&product, 43113, TOKEN), Some(700));
    assert_eq!(price_in(&product, 43114, TOKEN), Some(5));
    assert_eq!(price_in(&product, 1, TOKEN), None);
    assert_eq!(price_in(&product, 43113, "0x7777777777777777777777777777777777777777"), None);
    assert_eq!(price_in(&json!({ "fulfillmentType": "seller_shipping", "tokenPrices": product["tokenPrices"] }), 43113, TOKEN), None);
    assert_eq!(price_in(&json!({ "fulfillmentType": "digital", "tokenPrices": [{ "chainId": 43113, "tokenAddress": TOKEN, "amountAtomic": "0" }] }), 43113, TOKEN), None);
}

#[test]
fn the_chain_is_chosen_only_where_a_pinned_row_and_a_price_both_exist() {
    let both = json!({ "fulfillmentType": "digital", "tokenPrices": [
        { "chainId": 43114, "tokenAddress": TOKEN, "amountAtomic": "5" },
        { "chainId": 43113, "tokenAddress": TOKEN, "amountAtomic": "700" },
    ] });
    let only_main = json!({ "fulfillmentType": "digital", "tokenPrices": [{ "chainId": 43114, "tokenAddress": TOKEN, "amountAtomic": "5" }] });
    let only_fuji = json!({ "fulfillmentType": "digital", "tokenPrices": [{ "chainId": 43113, "tokenAddress": TOKEN, "amountAtomic": "700" }] });
    // 名指しが無く両方に値があれば曖昧（止める）。名指しがあればそれ。
    assert_eq!(pick_market(TEST_MAINNET, &both, TOKEN, None).err().as_deref(), Some("purchase_params_invalid"));
    assert_eq!(pick_market(TEST_MAINNET, &both, TOKEN, Some(43113)).unwrap(), (FUJI_MARKET, 700));
    assert_eq!(pick_market(TEST_MAINNET, &both, TOKEN, Some(43114)).unwrap(), (test_market(43114), 5));
    assert_eq!(pick_market(TEST_MAINNET, &only_main, TOKEN, None).unwrap(), (test_market(43114), 5));
    assert_eq!(pick_market(TEST_MAINNET, &only_fuji, TOKEN, None).unwrap(), (FUJI_MARKET, 700));
    // 本番網の行が空なら、本番網の値があっても使わない（Fuji だけの値なら Fuji）。
    assert_eq!(pick_market(None, &only_main, TOKEN, None).err().as_deref(), Some("purchase_no_price"));
    assert_eq!(pick_market(None, &only_main, TOKEN, Some(43114)).err().as_deref(), Some("purchase_chain_unsupported"));
    assert_eq!(pick_market(None, &both, TOKEN, None).unwrap(), (FUJI_MARKET, 700));
    assert_eq!(pick_market(TEST_MAINNET, &only_fuji, TOKEN, Some(43114)).err().as_deref(), Some("purchase_no_price"));
    assert_eq!(pick_market(TEST_MAINNET, &only_fuji, TOKEN, Some(1)).err().as_deref(), Some("purchase_chain_unsupported"));
}

#[test]
fn a_ledger_record_is_reused_only_on_the_same_chain_and_sbt() {
    let v = vectors();
    let ledger = MemLedger::new();
    let seeds = seeds(&v);
    let origin = "https://hub.jkamma.com";
    let first = begin(&ledger, &seeds, &FUJI_MARKET, PRODUCT, "商品A", origin, 0, 1).unwrap();
    let data = ledger.load().unwrap();
    assert_eq!((data.records[0].chain_id, data.records[0].sbt.as_str()), (43113, FUJI_MARKET.sbt));
    // 旧い V3 の SBT の控え（注文なし）は、V4 の購入では使い回さない。
    let mut legacy = data.clone();
    legacy.records[0].sbt = "0xf70b52c529a90116d038f2490e2840286e1b0af8".to_owned();
    ledger.save(&legacy).unwrap();
    let second = begin(&ledger, &seeds, &FUJI_MARKET, PRODUCT, "商品A", origin, 0, 2).unwrap();
    assert_ne!(second.operation_id, first.operation_id);
    // 鎖が違う控えも同じ。
    let third = begin(&ledger, &seeds, &test_market(43114), PRODUCT, "商品A", origin, 0, 3).unwrap();
    assert_ne!(third.operation_id, second.operation_id);
    let after = ledger.load().unwrap();
    assert_eq!(after.records.len(), 1, "注文のない控えは商品ごとに1つだけ残る");
    assert_eq!((after.records[0].chain_id, after.records[0].sbt.as_str()), (43114, "0x8888888888888888888888888888888888888888"));
    // 商品の約束は鎖と SBT で変わる（別の鎖の控えと取り違えない）。
    assert_ne!(commitment_for(&first, &FUJI_MARKET).unwrap(), commitment_for(&first, &test_market(43114)).unwrap());
}

// ---------------------------------------------------------------- 売り手の返金

fn refund_calldata(seller: &str, asset: &str, gross: u128, refunder: &str, amount: u128) -> String {
    let selector = keccak_selector("refundErc20((address,address,address,uint256,bytes32),(bytes32,bytes32,address,uint256,uint48),bytes)");
    format!(
        "0x{selector}{}{}{}{:064x}{}{}{}{}{:064x}{:064x}{:064x}{:064x}{}",
        word_of_address(WALLET), word_of_address(seller), word_of_address(asset), gross, "ee".repeat(32),
        "ab".repeat(32), "cd".repeat(32), word_of_address(refunder), amount, 1_800_000_000u64, 0x160, 65, "ff".repeat(96),
    )
}

fn refund_value(contract: &str, sender: &str) -> Value {
    json!({
        "orderId": "11111111-2222-4333-8444-555555555555", "refundId": format!("0x{}", "12".repeat(32)), "contractAddress": contract,
        "amountAtomic": PRICE.to_string(), "expiresAt": "2030-01-01T00:00:00.000Z", "sender": sender,
        "approval": { "tokenContract": TOKEN, "data": approve_data(contract, PRICE) },
        "data": refund_calldata(sender, TOKEN, PRICE, sender, PRICE),
    })
}

fn refund_passes_only_when_both_calls_are_exact_on(market: Market) {
    let seller = "0x8888888888888888888888888888888888888888";
    let order_id = "11111111-2222-4333-8444-555555555555";
    let chain = market.chain_id;
    let vet = |refund: &Value, chain: u64, wallet: &str| vet_refund(TEST_MAINNET, refund, order_id, chain, wallet);
    let good = refund_value(market.payment, seller);
    let prepared = vet(&good, chain, seller).unwrap();
    assert_eq!(prepared["approval"]["to"], TOKEN);
    assert_eq!(prepared["refund"]["to"], market.payment);

    let other = "0x6666666666666666666666666666666666666666";
    let other_chain = if chain == 43113 { 43114 } else { 43113 };
    let mut cases: Vec<(&str, Value, u64)> = Vec::new();
    let mut with = |name: &'static str, chain: u64, change: &dyn Fn(&mut Value)| { let mut r = good.clone(); change(&mut r); cases.push((name, r, chain)); };
    with("別のチェーン", other_chain, &|_| {});
    with("未対応のチェーン", 1, &|_| {});
    with("別の注文", chain, &|r| r["orderId"] = json!("99999999-2222-4333-8444-555555555555"));
    with("別の契約", chain, &|r| r["contractAddress"] = json!(other));
    with("別の送り主", chain, &|r| r["sender"] = json!(other));
    with("額が0", chain, &|r| r["amountAtomic"] = json!("0"));
    with("額が違う承認", chain, &|r| r["approval"]["data"] = json!(approve_data(market.payment, PRICE + 1)));
    with("別の相手への承認", chain, &|r| r["approval"]["data"] = json!(approve_data(other, PRICE)));
    with("返金する人が違う", chain, &|r| r["data"] = json!(refund_calldata(seller, TOKEN, PRICE, other, PRICE)));
    with("返金額が違う", chain, &|r| r["data"] = json!(refund_calldata(seller, TOKEN, PRICE, seller, PRICE - 1)));
    with("別の通貨", chain, &|r| r["data"] = json!(refund_calldata(seller, other, PRICE, seller, PRICE)));
    with("別の関数", chain, &|r| { let t = r["data"].as_str().unwrap().to_owned(); r["data"] = json!(format!("0xa9059cbb{}", &t[10..])); });
    with("切れた呼び出し", chain, &|r| { let t = r["data"].as_str().unwrap().to_owned(); r["data"] = json!(&t[..t.len() - 2]); });
    for (name, tampered, chain) in cases {
        assert_eq!(vet(&tampered, chain, seller).err().as_deref(), Some("purchase_refund_mismatch"), "{} {name}", market.chain_id);
    }
    assert!(vet(&good, chain, other).is_err(), "この財布は売り手ではない");
    // 本番網の行が空なら返金も閉じる。
    assert!(vet_refund(None, &refund_value(test_market(43114).payment, seller), order_id, 43114, seller).is_err());
}

#[test]
fn a_refund_passes_only_when_both_calls_are_exact() {
    refund_passes_only_when_both_calls_are_exact_on(FUJI_MARKET);
    refund_passes_only_when_both_calls_are_exact_on(test_market(43114));
}

#[test]
fn only_fuji_still_refunds_an_order_paid_to_the_old_v3_contract() {
    let seller = "0x8888888888888888888888888888888888888888";
    let order_id = "11111111-2222-4333-8444-555555555555";
    let v3 = "0xcda8c98c757b28da8f41e5ea8d4060ead0eaa59c";
    assert!(vet_refund(TEST_MAINNET, &refund_value(v3, seller), order_id, 43113, seller).is_ok());
    assert!(vet_refund(TEST_MAINNET, &refund_value(v3, seller), order_id, 43114, seller).is_err(), "本番網に V3 は無い");
    // V3 の契約への返金の承認は、V4 へは通らない。
    let mut mixed = refund_value(FUJI_MARKET.payment, seller);
    mixed["approval"]["data"] = json!(approve_data(v3, PRICE));
    assert!(vet_refund(TEST_MAINNET, &mixed, order_id, 43113, seller).is_err());
}

fn revoke_calldata(payer: &str, seller: &str, asset: &str, gross: u128, commitment: &str, order_key: &str) -> String {
    let selector = keccak_selector("revokeIfFullyRefunded((address,address,address,uint256,bytes32),bytes32)");
    format!("0x{selector}{}{}{}{:064x}{}{}", word_of_address(payer), word_of_address(seller), word_of_address(asset), gross, commitment.trim_start_matches("0x"), order_key.trim_start_matches("0x"))
}

#[test]
fn a_revoke_call_passes_only_for_the_exact_order_on_the_pinned_contract() {
    let commitment = format!("0x{}", "5e".repeat(32));
    let key = format!("0x{}", "ab".repeat(32));
    let other = "0x6666666666666666666666666666666666666666";
    for market in [FUJI_MARKET, test_market(43114)] {
        let good = revoke_calldata(WALLET, SELLER, TOKEN, PRICE, &commitment, &key);
        let call = vet_revoke(&market, &good, WALLET, SELLER, TOKEN, PRICE, &commitment, &key).unwrap();
        assert_eq!((call.to.as_str(), call.data.as_str()), (market.payment, good.as_str()));
        let bad = |data: String| vet_revoke(&market, &data, WALLET, SELLER, TOKEN, PRICE, &commitment, &key).err().as_deref() == Some("purchase_revoke_mismatch");
        assert!(bad(revoke_calldata(other, SELLER, TOKEN, PRICE, &commitment, &key)), "別の買い手");
        assert!(bad(revoke_calldata(WALLET, other, TOKEN, PRICE, &commitment, &key)), "別の売り手");
        assert!(bad(revoke_calldata(WALLET, SELLER, other, PRICE, &commitment, &key)), "別の通貨");
        assert!(bad(revoke_calldata(WALLET, SELLER, TOKEN, PRICE + 1, &commitment, &key)), "別の額");
        assert!(bad(revoke_calldata(WALLET, SELLER, TOKEN, PRICE, &format!("0x{}", "aa".repeat(32)), &key)), "別の商品の約束");
        assert!(bad(revoke_calldata(WALLET, SELLER, TOKEN, PRICE, &commitment, &format!("0x{}", "cd".repeat(32)))), "別の注文");
        assert!(bad(good[..good.len() - 2].to_owned()), "切れた呼び出し");
        assert!(bad(format!("0xa9059cbb{}", &good[10..])), "別の関数");
        assert!(bad(format!("{good}00")), "余分な末尾");
    }
}
// ---------------------------------------------------------------- 売り手の返金（HubAuthorizedRefundV1・一部も全額も）

const TEST_REFUND_CONTRACT: &str = "0x9999999999999999999999999999999999999999";
const DEADLINE: u64 = 1_800_000_000;
const COMMITMENT: &str = "5e";
const ORDER_KEY: &str = "ab";

fn authorized_calldata(payer: &str, refunder: &str, asset: &str, amount: u128, settlement: &str, gross: u128, cumulative: u128) -> String {
    let selector = keccak_selector("refundErc20((bytes32,bytes32,address,address,address,uint256,address,uint256,uint256,uint48),bytes)");
    format!(
        "0x{selector}{}{}{}{}{}{:064x}{}{:064x}{:064x}{:064x}{:064x}{:064x}{}",
        ORDER_KEY.repeat(32), "cd".repeat(32), word_of_address(payer), word_of_address(refunder), word_of_address(asset), amount,
        word_of_address(settlement), gross, cumulative, DEADLINE, 0x160, 65, "ff".repeat(96),
    )
}

fn authorized_value(refund_contract: &str, payment: &str, seller: &str, amount: u128, cumulative: u128) -> Value {
    let revoke = if cumulative == PRICE {
        json!({ "to": payment, "data": revoke_calldata(WALLET, seller, TOKEN, PRICE, &format!("0x{}", COMMITMENT.repeat(32)), &format!("0x{}", ORDER_KEY.repeat(32))) })
    } else { Value::Null };
    json!({
        "orderId": "11111111-2222-4333-8444-555555555555", "refundId": format!("0x{}", "cd".repeat(32)), "contractAddress": refund_contract,
        "amountAtomic": amount.to_string(), "cumulativeRefundedAfterAtomic": cumulative.to_string(),
        "expiresAt": chrono::DateTime::from_timestamp(DEADLINE as i64, 0).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "sender": seller, "approval": { "tokenContract": TOKEN, "data": approve_data(refund_contract, amount) },
        "data": authorized_calldata(WALLET, seller, TOKEN, amount, payment, PRICE, cumulative), "revokeAfter": revoke,
    })
}

fn authorized_vet(market: Market, refund: &Value, chain: u64, wallet: &str, buyer: Option<&str>) -> Result<Value, String> {
    let _ = market;
    vet_authorized_refund(TEST_MAINNET, Some(TEST_REFUND_CONTRACT), refund, "11111111-2222-4333-8444-555555555555", chain, wallet, buyer)
}

#[test]
fn a_partial_refund_passes_with_no_revoke_and_a_completing_one_carries_exactly_one() {
    for (market, refund_contract) in [(FUJI_MARKET, FUJI_AUTHORIZED_REFUND), (test_market(43114), TEST_REFUND_CONTRACT)] {
        let chain = market.chain_id;
        let partial = authorized_value(refund_contract, market.payment, SELLER, PRICE / 4, PRICE / 4);
        let plan = authorized_vet(market, &partial, chain, SELLER, Some(WALLET)).unwrap();
        assert!(plan["revoke"].is_null());
        assert_eq!(plan["refund"]["to"], refund_contract);
        // 2回目で全額に届くなら取り消しがつく。
        let second = authorized_value(refund_contract, market.payment, SELLER, PRICE - PRICE / 4, PRICE);
        let plan = authorized_vet(market, &second, chain, SELLER, None).unwrap();
        assert_eq!(plan["revoke"]["to"], market.payment);
        // 全額に届かないのに取り消しが付く／届くのに付かない、は通さない。
        let mut early = partial.clone();
        early["revokeAfter"] = authorized_value(refund_contract, market.payment, SELLER, PRICE, PRICE)["revokeAfter"].clone();
        assert!(authorized_vet(market, &early, chain, SELLER, None).is_err());
        let mut missing = second.clone();
        missing["revokeAfter"] = Value::Null;
        assert!(authorized_vet(market, &missing, chain, SELLER, None).is_err());
    }
}

#[test]
fn a_tampered_authorized_refund_is_refused_before_anything_is_handed_over() {
    let other = "0x6666666666666666666666666666666666666666";
    for (market, refund_contract) in [(FUJI_MARKET, FUJI_AUTHORIZED_REFUND), (test_market(43114), TEST_REFUND_CONTRACT)] {
        let chain = market.chain_id;
        let good = authorized_value(refund_contract, market.payment, SELLER, PRICE, PRICE);
        assert!(authorized_vet(market, &good, chain, SELLER, Some(WALLET)).is_ok());
        let mut cases: Vec<(&str, Value)> = Vec::new();
        let mut with = |name: &'static str, change: &dyn Fn(&mut Value)| { let mut r = good.clone(); change(&mut r); cases.push((name, r)); };
        with("別の注文", &|r| r["orderId"] = json!("99999999-2222-4333-8444-555555555555"));
        with("固定していない返金契約", &|r| r["contractAddress"] = json!(other));
        with("別の送り主", &|r| r["sender"] = json!(other));
        with("額が0", &|r| r["amountAtomic"] = json!("0"));
        with("額が違う承認", &|r| r["approval"]["data"] = json!(approve_data(refund_contract, PRICE + 1)));
        with("別の相手への承認", &|r| r["approval"]["data"] = json!(approve_data(other, PRICE)));
        with("返金額が呼び出しと違う", &|r| r["data"] = json!(authorized_calldata(WALLET, SELLER, TOKEN, PRICE - 1, market.payment, PRICE, PRICE)));
        with("返金する人が違う", &|r| r["data"] = json!(authorized_calldata(WALLET, other, TOKEN, PRICE, market.payment, PRICE, PRICE)));
        with("別の通貨", &|r| r["data"] = json!(authorized_calldata(WALLET, SELLER, other, PRICE, market.payment, PRICE, PRICE)));
        with("別の決済契約", &|r| r["data"] = json!(authorized_calldata(WALLET, SELLER, TOKEN, PRICE, other, PRICE, PRICE)));
        with("累計が上限を超える", &|r| r["data"] = json!(authorized_calldata(WALLET, SELLER, TOKEN, PRICE, market.payment, PRICE, PRICE + 1)));
        with("累計の申告が呼び出しと違う", &|r| r["cumulativeRefundedAfterAtomic"] = json!((PRICE - 1).to_string()));
        with("期限が呼び出しと違う", &|r| r["expiresAt"] = json!("2031-01-01T00:00:00.000Z"));
        with("別の関数", &|r| { let t = r["data"].as_str().unwrap().to_owned(); r["data"] = json!(format!("0xa9059cbb{}", &t[10..])); });
        with("切れた呼び出し", &|r| { let t = r["data"].as_str().unwrap().to_owned(); r["data"] = json!(&t[..t.len() - 2]); });
        with("別の契約への取り消し", &|r| r["revokeAfter"]["to"] = json!(other));
        with("別の買い手への取り消し", &|r| r["revokeAfter"]["data"] = json!(revoke_calldata(other, SELLER, TOKEN, PRICE, &format!("0x{}", COMMITMENT.repeat(32)), &format!("0x{}", ORDER_KEY.repeat(32)))));
        with("別の注文への取り消し", &|r| r["revokeAfter"]["data"] = json!(revoke_calldata(WALLET, SELLER, TOKEN, PRICE, &format!("0x{}", COMMITMENT.repeat(32)), &format!("0x{}", "cd".repeat(32)))));
        for (name, tampered) in cases {
            assert_eq!(authorized_vet(market, &tampered, chain, SELLER, Some(WALLET)).err().as_deref(), Some("purchase_refund_mismatch"), "{chain} {name}");
        }
        assert!(authorized_vet(market, &good, chain, other, Some(WALLET)).is_err(), "この財布は売り手ではない");
        assert!(authorized_vet(market, &good, chain, SELLER, Some(other)).is_err(), "注文の買い手と呼び出しの買い手が違う");
    }
    // 本番網の返金契約の行が空なら閉じる。
    let good = authorized_value(TEST_REFUND_CONTRACT, test_market(43114).payment, SELLER, PRICE, PRICE);
    assert!(vet_authorized_refund(TEST_MAINNET, None, &good, "11111111-2222-4333-8444-555555555555", 43114, SELLER, None).is_err());
}
// ---------------------------------------------------------------- 自動の提示

fn keccak_hex(sig: &str) -> String { keccak_selector(sig) }

/// holderOf / commitmentOf / eth_chainId に答える台本。`owners`: commitment(0x小文字) -> holder(0x小文字)。
fn chain(owners: HashMap<String, String>) -> Fake {
    let fake = Fake::new();
    let holder_of = keccak_hex("holderOf(bytes32)");
    *fake.rpc.lock().unwrap() = Some(Box::new(move |_url, method, params| {
        if method == "eth_chainId" { return Ok(json!("0xa869")); }
        let data = params[0]["data"].as_str().unwrap().to_owned();
        assert_eq!(&data[2..10], holder_of);
        let key = format!("0x{}", &data[10..]);
        Ok(json!(format!("0x{}", word_of_address(owners.get(&key).map_or("0x0000000000000000000000000000000000000000", String::as_str)))))
    }));
    fake
}

struct Fixture { v: Value, seeds: MemStore, ledger: MemLedger, record: Record }

fn fixture() -> Fixture {
    let v = vectors();
    let seeds = seeds(&v);
    let ledger = MemLedger::new();
    let record = Record {
        index: 0, product_key: s(&v["product"]["productKey"]).to_owned(), product_id: PRODUCT.into(), title: "商品A".into(),
        commerce_origin: "https://hub.jkamma.com".into(), chain_id: v["chainId"].as_u64().unwrap(), sbt: s(&v["sbtAddress"]).to_lowercase(),
        operation_id: "11111111-2222-4333-8444-555555555555".into(), order_id: Some("11111111-2222-4333-8444-555555555555".into()), state: State::Paid, created_ms: 1,
    };
    Fixture { v, seeds, ledger, record }
}

impl Fixture {
    fn with_record(self) -> Self {
        *self.ledger.0.lock().unwrap() = Data { version: 1, next_index: 1, records: vec![self.record.clone()] };
        self
    }
    fn owners(&self) -> HashMap<String, String> {
        HashMap::from([(s(&self.v["holders"][0]["commitment"]).to_lowercase(), s(&self.v["holders"][0]["holder"]).to_lowercase())])
    }
    fn gate(&self) -> String { s(&self.v["revealChallenge"]["message"]["gateId"]).to_owned() }
    fn origin(&self) -> String { s(&self.v["revealChallenge"]["message"]["hubOrigin"]).to_owned() }
    fn challenge(&self, origin: &str, keys: Vec<String>) -> Value {
        let m = &self.v["revealChallenge"]["message"];
        json!({ "challenge": {
            "gateId": s(&m["gateId"]), "gateVersion": s(&m["gateVersion"]).parse::<u64>().unwrap(), "ordinal": 0, "hubOrigin": origin,
            "nonce": s(&m["nonce"]), "expiresAt": s(&m["expiresAt"]).parse::<u64>().unwrap(), "chainId": self.v["chainId"],
            "sbt": s(&self.v["sbtAddress"]), "productKeys": keys,
        } })
    }
    fn hub(&self, origin: &str, keys: Vec<String>, outcome: (u16, &'static str)) -> FakeHub {
        let challenge = self.challenge(origin, keys);
        FakeHub::new(Box::new(move |path, _| {
            if path.ends_with("/purchase-challenge") { (200, challenge.clone()) } else { (outcome.0, json!({ "outcome": outcome.1 })) }
        }))
    }
}

fn run(f: &Fixture, net: &Fake, confirm: &Answer, origins: &MemOrigins, hub: &FakeHub, origin: &str) -> Result<Unlock, String> {
    block_on(unlock(net, confirm, &f.seeds, origins, &f.ledger, hub, origin, &f.gate(), &|| NOW))
}

#[test]
fn nothing_is_sent_to_the_hub_when_the_device_has_no_purchases() {
    let f = fixture();
    let hub = f.hub(&f.origin(), vec![f.record.product_key.clone()], (200, "allowed"));
    let answer = Answer::yes();
    assert_eq!(run(&f, &chain(HashMap::new()), &answer, &MemOrigins::new(), &hub, &f.origin()).unwrap(), Unlock::None);
    assert!(hub.paths().is_empty());
    assert_eq!(answer.asked(), 0);
}

#[test]
fn a_gate_that_is_not_a_purchase_gate_ends_quietly() {
    let f = fixture().with_record();
    let hub = FakeHub::new(Box::new(|_, _| (404, json!({ "error": "門が見つかりません。" }))));
    let answer = Answer::yes();
    assert_eq!(run(&f, &chain(f.owners()), &answer, &MemOrigins::new(), &hub, &f.origin()).unwrap(), Unlock::None);
    assert_eq!(hub.paths().len(), 1);
    assert_eq!(answer.asked(), 0);
}

#[test]
fn a_gate_for_another_product_reveals_and_asks_nothing() {
    let f = fixture().with_record();
    let hub = f.hub(&f.origin(), vec![format!("0x{}", "09".repeat(32))], (200, "allowed"));
    let answer = Answer::yes();
    assert_eq!(run(&f, &chain(f.owners()), &answer, &MemOrigins::new(), &hub, &f.origin()).unwrap(), Unlock::None);
    assert_eq!(hub.paths().len(), 1, "購入の証は送っていない");
    assert_eq!(answer.asked(), 0);
}

#[test]
fn a_matching_purchase_is_revealed_asked_once_per_origin_and_remembered() {
    let f = fixture().with_record();
    let origin = f.origin();
    let hub = f.hub(&origin, vec![f.record.product_key.clone()], (200, "allowed"));
    let answer = Answer::yes();
    let origins = MemOrigins::new();
    assert_eq!(run(&f, &chain(f.owners()), &answer, &origins, &hub, &origin).unwrap(), Unlock::Opened);
    assert_eq!(answer.asked(), 1);
    assert!(answer.1.lock().unwrap()[0].1.contains(&origin), "確認に origin が出る");
    let calls = hub.calls.lock().unwrap().clone();
    assert!(calls[0].0.ends_with("/purchase-challenge") && calls[1].0.ends_with("/purchase-reveal"));
    let body = &calls[1].1;
    assert_eq!(body["nonce"], f.v["revealChallenge"]["message"]["nonce"]);
    assert_eq!(body["secret"], f.v["holders"][0]["secret"]);
    assert_eq!(body["signature"], f.v["revealChallenge"]["signature"]);
    assert_eq!(body["productKey"], f.v["product"]["productKey"]);
    // 2回目は聞かない。
    assert_eq!(run(&f, &chain(f.owners()), &answer, &origins, &hub, &origin).unwrap(), Unlock::Opened);
    assert_eq!(answer.asked(), 1);
}

#[test]
fn the_hubs_answer_decides_the_outcome() {
    let f = fixture().with_record();
    let origin = f.origin();
    let keys = vec![f.record.product_key.clone()];
    let denied = f.hub(&origin, keys.clone(), (200, "denied"));
    assert_eq!(run(&f, &chain(f.owners()), &Answer::yes(), &MemOrigins::new(), &denied, &origin).unwrap(), Unlock::Denied);
    let unavailable = f.hub(&origin, keys, (503, "unavailable"));
    assert_eq!(run(&f, &chain(f.owners()), &Answer::yes(), &MemOrigins::new(), &unavailable, &origin).unwrap(), Unlock::Unavailable);
}

#[test]
fn a_declined_origin_is_not_asked_again_and_nothing_is_signed() {
    let f = fixture().with_record();
    let origin = "https://declined.example.org".to_owned();
    let hub = f.hub(&origin, vec![f.record.product_key.clone()], (200, "allowed"));
    let answer = Answer::no();
    let origins = MemOrigins::new();
    assert_eq!(run(&f, &chain(f.owners()), &answer, &origins, &hub, &origin).unwrap(), Unlock::None);
    assert_eq!(answer.asked(), 1);
    assert!(hub.paths().iter().all(|p| p.ends_with("/purchase-challenge")), "断ったら何も送らない");
    let before = hub.paths().len();
    assert_eq!(run(&f, &chain(f.owners()), &answer, &origins, &hub, &origin).unwrap(), Unlock::None);
    assert_eq!(answer.asked(), 1, "同じ起動の間は聞き直さない");
    assert_eq!(hub.paths().len(), before, "聞かないので、チャレンジも取らない");
}

#[test]
fn a_purchase_the_chain_does_not_show_is_skipped_without_asking() {
    let f = fixture().with_record();
    let origin = f.origin();
    let hub = f.hub(&origin, vec![f.record.product_key.clone()], (200, "allowed"));
    let answer = Answer::yes();
    assert_eq!(run(&f, &chain(HashMap::new()), &answer, &MemOrigins::new(), &hub, &origin).unwrap(), Unlock::None);
    assert_eq!(answer.asked(), 0);
    assert!(hub.paths().iter().all(|p| p.ends_with("/purchase-challenge")));
}

#[test]
fn a_challenge_for_another_hub_or_gate_is_refused() {
    let f = fixture().with_record();
    let hub = f.hub("https://other.example.org", vec![f.record.product_key.clone()], (200, "allowed"));
    assert_eq!(run(&f, &chain(f.owners()), &Answer::yes(), &MemOrigins::new(), &hub, &f.origin()).unwrap_err(), "purchase_challenge_invalid");
    assert!(block_on(unlock(&chain(f.owners()), &Answer::yes(), &f.seeds, &MemOrigins::new(), &f.ledger, &hub, &f.origin(), "bad gate/id", &|| NOW)).is_err());
}

#[test]
fn production_source_never_logs_or_prints_and_stays_off_the_budget_path() {
    let text = include_str!("purchase_checkout.rs");
    let production = text.split("#[cfg(test)]\n#[path").next().unwrap();
    for needle in ["println!", "eprintln!", "dbg!", "log::", "tracing::", "console_log"] {
        assert!(!production.contains(needle), "{needle} が本体にある");
    }
    for needle in ["auto_approve", "try_auto_approved", "agent_", "run_budget", "send_contract_confirmed"] {
        assert!(!production.contains(needle), "{needle} に触れている");
    }
}
