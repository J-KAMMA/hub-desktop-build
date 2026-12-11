//! Local end-to-end run of the cross-Hub checkout: this module's real code (`read_product`, `order_and_vet`, `recheck_kept`,
//! `submit`) against a real standard Commerce worker in self-hosted address-intake mode and the pinned Hub contracts on a
//! local anvil chain (id 43113). Nothing leaves the machine.
//!
//! Ignored by default: it needs the environment that `apps/hub-desktop/scripts/cross-hub-e2e.mjs` prepares (it starts anvil,
//! deploys the contracts, seeds and starts Commerce and the marketplace authorizer, runs this test, then stops everything):
//!
//!     node apps/hub-desktop/scripts/cross-hub-e2e.mjs
//!
//! Not covered here: the OS-store device link and the native wallet dialog (`pay` itself); the buyer's two transactions
//! (approval, then the vetted call) are sent from the anvil account that stands in for the Desktop wallet.

use super::*;
use sha3::{Digest, Keccak256};
use std::time::Duration;

fn env(key: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| panic!("{key} is not set; run apps/hub-desktop/scripts/cross-hub-e2e.mjs"))
}

fn leak(s: String) -> &'static str { Box::leak(s.into_boxed_str()) }

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

fn random_bytes(n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while out.len() < n { out.extend_from_slice(uuid::Uuid::new_v4().as_bytes()); }
    out.truncate(n);
    out
}

fn selector(signature: &str) -> String { hex(&Keccak256::digest(signature.as_bytes())[..4]) }

fn pad_address(address: &str) -> String { format!("{:0>64}", address.trim_start_matches("0x").to_ascii_lowercase()) }

/// The chain reader the module takes, over plain http (the wallet's own transport refuses http).
struct HttpReader(reqwest::Client);

impl crate::agent_chain_check::ChainReader for HttpReader {
    async fn call(&self, host: &str, method: &str, params: Value) -> Result<Value, String> {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let response = self.0.post(host).json(&body).send().await.map_err(|e| e.to_string())?;
        let answer: Value = response.json().await.map_err(|e| e.to_string())?;
        if let Some(error) = answer.get("error") { return Err(error.to_string()); }
        answer.get("result").cloned().ok_or_else(|| "no result".to_owned())
    }
}

struct Chain { reader: HttpReader, url: &'static str }

impl Chain {
    async fn rpc(&self, method: &str, params: Value) -> Value {
        use crate::agent_chain_check::ChainReader;
        self.reader.call(self.url, method, params).await.unwrap_or_else(|e| panic!("{method}: {e}"))
    }

    /// Sends from an unlocked anvil account and waits for a successful receipt.
    async fn send(&self, from: &str, to: &str, data: &str) -> String {
        let hash = self.rpc("eth_sendTransaction", json!([{ "from": from, "to": to, "data": data }])).await.as_str().expect("hash").to_owned();
        for _ in 0..60 {
            let receipt = self.rpc("eth_getTransactionReceipt", json!([hash])).await;
            if !receipt.is_null() {
                assert_eq!(receipt["status"], "0x1", "transaction {hash} reverted");
                return hash;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("no receipt for {hash}");
    }

    async fn words(&self, to: &str, data: &str) -> Vec<String> {
        let raw = self.rpc("eth_call", json!([{ "to": to, "data": data }, "latest"])).await;
        let body = raw.as_str().expect("eth_call result").trim_start_matches("0x").to_owned();
        (0..body.len() / 64).map(|i| body[i * 64..(i + 1) * 64].to_owned()).collect()
    }

    async fn u128_of(&self, to: &str, data: &str, word: usize) -> u128 {
        u128::from_str_radix(&self.words(to, data).await[word], 16).expect("uint word")
    }

    async fn balance(&self, token: &str, who: &str) -> u128 {
        self.u128_of(token, &format!("0x{}{}", selector("balanceOf(address)"), pad_address(who)), 0).await
    }
}

struct Run {
    http: reqwest::Client,
    origin: String,
    chain: Chain,
    hosts: [&'static str; 2],
    token: String,
    buyer: String,
    seller: String,
    fee_recipient: String,
}

impl Run {
    fn commerce(&self, tail: &str) -> String { format!("{}{COMMERCE_PREFIX}/{tail}", self.origin) }

    async fn get_order(&self, order_id: &str, access_token: &str) -> Value {
        let response = self.http.get(self.commerce(&format!("orders/{order_id}"))).bearer_auth(access_token).header("origin", &self.origin).send().await.expect("order read");
        assert!(response.status().is_success(), "order read failed: {}", response.status());
        response.json::<Value>().await.expect("order json")["order"].clone()
    }

    /// Commerce reconciles at submit time; if it is still waiting, trigger the scheduled handler the way cron would.
    async fn wait_paid(&self, order_id: &str, access_token: &str) -> Value {
        let mut triggered = false;
        for round in 0..14 {
            let order = self.get_order(order_id, access_token).await;
            if order["status"] == "paid" { return order; }
            println!("  order {order_id} is {} (round {round})", order["status"]);
            if round >= 3 && !triggered {
                triggered = true;
                for path in ["/cdn-cgi/handler/scheduled?cron=*%2F5+*+*+*+*", "/__scheduled?cron=*%2F5+*+*+*+*"] {
                    let status = self.http.get(format!("{}{path}", self.origin)).send().await.map(|r| r.status().as_u16());
                    println!("  scheduled trigger {path}: {status:?}");
                }
            }
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
        panic!("order {order_id} did not become paid; last: {}", self.get_order(order_id, access_token).await["status"]);
    }

    /// product -> order -> vet -> recheck -> approve + pay on chain -> report -> Commerce says paid.
    async fn purchase(&self, product_id: &str, capability: &Capability, address: Option<&ShippingAddress>, proof: Option<DigitalProof<'_>>) -> (Ordered, String, Value) {
        let (product, takes_address) = read_product(&self.origin, product_id).await.expect("read_product");
        println!("  product {} ({}) takes_address={takes_address}", plain_title(&product), text(&product, "fulfillmentType").unwrap_or("?"));
        let reader = HttpReader(reqwest::Client::new());
        let hosts = self.hosts;
        let hosts_for = move |chain: u64| (chain == 43_113).then_some(hosts);
        let ordered = order_and_vet(&reader, &hosts_for, None, &self.origin, product_id, &product, takes_address, &self.buyer, "JP", capability, address, None, proof)
            .await.expect("order_and_vet");
        let pay = &ordered.pay;
        let kept = pay.contract.as_ref().expect("a contract payment, not a plain transfer");
        println!("  ordered {} via {} {} amount {} fee {} (symbol {})", pay.order_id, kept.kind, kept.address, format_amount(pay.amount, ordered.decimals), format_amount(kept.fee, ordered.decimals), ordered.symbol);
        recheck_kept(&reader, self.hosts, pay, &self.buyer).await.expect("recheck_kept");

        // The buyer's two transactions, exactly the vetted calldata: approval for this amount, then the contract call.
        let approval = self.chain.send(&self.buyer, &pay.token, &kept.approval_data).await;
        let hash = self.chain.send(&self.buyer, &kept.address, &kept.pay_data).await;
        println!("  approval {approval}\n  payment  {hash}");
        assert!(submit(&self.origin, pay, &hash).await, "Commerce refused the transaction report");
        let order = self.wait_paid(&pay.order_id, &pay.access_token).await;
        (ordered, hash, order)
    }
}

#[tokio::test]
#[ignore = "needs a local anvil + Commerce; run apps/hub-desktop/scripts/cross-hub-e2e.mjs"]
async fn cross_hub_e2e_digital_and_shipped_purchases() {
    let run = Run {
        http: reqwest::Client::new(),
        origin: env("E2E_ORIGIN"),
        chain: Chain { reader: HttpReader(reqwest::Client::new()), url: leak(env("E2E_RPC_A")) },
        hosts: [leak(env("E2E_RPC_A")), leak(env("E2E_RPC_B"))],
        token: env("E2E_TOKEN"),
        buyer: env("E2E_BUYER"),
        seller: env("E2E_SELLER"),
        fee_recipient: env("E2E_FEE_RECIPIENT"),
    };
    assert_eq!(env("E2E_CHAIN_ID"), "43113");
    assert_eq!(remote_origin(&run.origin, &main_origins()).as_deref(), Ok(run.origin.as_str()), "the local origin is a plain remote Hub origin");
    let (v4, sbt, escrow) = (env("E2E_V4"), env("E2E_SBT"), env("E2E_ESCROW"));
    let capability = Capability { flow: Flow::HubLocal, device_shipping_address: true };
    let one = 10u128.pow(18);

    // ---------------------------------------------------------------- digital: HubMarketplacePaymentV4
    println!("digital purchase");
    let holder = format!("0x{}", hex(&random_bytes(20)));
    let inner = format!("0x{}", hex(&random_bytes(32)));
    let (seller_before, fee_before) = (run.chain.balance(&run.token, &run.seller).await, run.chain.balance(&run.token, &run.fee_recipient).await);
    let (digital, digital_hash, digital_order) = run.purchase(&env("E2E_DIGITAL_ID"), &capability, None, Some(DigitalProof { holder: &holder, inner: &inner })).await;
    let kept = digital.pay.contract.as_ref().unwrap();
    assert!(!digital.physical && kept.kind == "marketplace" && kept.address == v4, "paid through the deployed HubMarketplacePaymentV4");
    assert_eq!(digital.sbt.as_deref(), Some(sbt.as_str()), "the SBT the verified V4 created");
    assert_eq!(digital.pay.amount, 1200 * one);
    assert_eq!(kept.fee, 12 * one, "1% of the 1200 JPYC fee base");
    assert_eq!(digital_order["transactionHash"].as_str().map(str::to_ascii_lowercase), Some(digital_hash.to_ascii_lowercase()));
    // On chain: V4 paid the seller and the fee recipient in the same call, kept nothing, and minted the SBT to the one-time holder.
    assert_eq!(run.chain.balance(&run.token, &run.seller).await - seller_before, digital.pay.amount - kept.fee, "seller received the price less the fee");
    assert_eq!(run.chain.balance(&run.token, &run.fee_recipient).await - fee_before, kept.fee, "fee recipient received the fee");
    assert_eq!(run.chain.balance(&run.token, &v4).await, 0, "the payment contract holds nothing");
    assert_eq!(run.chain.u128_of(&sbt, &format!("0x{}{}", selector("balanceOf(address)"), pad_address(&holder)), 0).await, 1, "the purchase SBT is held by the one-time holder");
    println!("  digital: paid on chain and in Commerce");

    // ---------------------------------------------------------------- shipped: HubGoodsEscrowV2, typed address
    println!("shipped purchase");
    let marker = format!("E2E-MARKER-{}", hex(&random_bytes(8)));
    let address = ShippingAddress { name: "Test Taro".into(), postal_code: "100-0001".into(), country: "JP".into(), region: "Tokyo".into(),
        locality: "Chiyoda".into(), line1: format!("1-1 {marker}"), line2: None, phone: None };
    address.validate().expect("address shape");
    let escrow_before = run.chain.balance(&run.token, &escrow).await;
    let (shipped, shipped_hash, shipped_order) = run.purchase(&env("E2E_SHIPPED_ID"), &capability, Some(&address), None).await;
    let kept = shipped.pay.contract.as_ref().unwrap();
    assert!(shipped.physical && kept.kind == "escrow" && kept.address == escrow, "paid through the deployed HubGoodsEscrowV2");
    assert!(shipped.pay.amount >= 3000 * one, "at least the item price (shipping and tax on top)");
    assert_eq!(shipped_order["fulfillmentType"], "seller_shipping");
    // On chain: the escrow holds the whole amount and its record is Funded for this buyer and seller.
    assert_eq!(run.chain.balance(&run.token, &escrow).await - escrow_before, shipped.pay.amount, "the escrow holds the amount");
    let words = escrow_fund_words(&kept.pay_data).expect("fund words");
    let escrow_id = run.chain.words(&escrow, &format!("0x{}{}{}", selector("escrowIdFor(address,bytes32)"), pad_address(&run.buyer), words[0])).await.remove(0);
    let record = run.chain.words(&escrow, &format!("0x{}{escrow_id}", selector("escrows(bytes32)"))).await;
    assert_eq!(record[0][24..], run.buyer[2..], "escrow buyer");
    assert_eq!(record[1][24..], run.seller[2..], "escrow seller");
    assert_eq!(u128::from_str_radix(&record[2], 16).unwrap(), shipped.pay.amount, "escrow amount");
    assert_eq!(u128::from_str_radix(&record[8], 16).unwrap(), 1, "escrow state is Funded");
    assert_eq!(run.chain.balance(&run.token, &run.seller).await - seller_before, digital.pay.amount - digital.pay.contract.as_ref().unwrap().fee, "the shipped payment paid the seller nothing yet (funds wait in escrow)");

    // The seller's view of the order carries the typed address, read with a seller session; it is the only place it is shown.
    let seller_view = run.http.get(run.commerce(&format!("seller/orders/{}", shipped.pay.order_id)))
        .header("cookie", format!("jkamma_commerce_seller={}", env("E2E_SELLER_SESSION"))).send().await.expect("seller order view");
    assert!(seller_view.status().is_success(), "seller order view: {}", seller_view.status());
    let seller_view: Value = seller_view.json().await.expect("seller order json");
    assert_eq!(seller_view["order"]["status"], "paid");
    assert_eq!(seller_view["shippingAddress"]["line1"], address.line1, "the seller sees the typed address");
    assert_eq!(seller_view["shippingAddress"]["name"], address.name);
    assert!(seller_view.get("shippingAddressStatus").is_none(), "decryption succeeded");
    // The buyer-side order read (access token) never carries the address.
    assert!(!shipped_order.to_string().contains(&marker), "the buyer's own order read does not echo the address");
    println!("  shipped: escrow funded on chain, Commerce paid, seller sees the address");

    std::fs::write(env("E2E_RESULT"), serde_json::to_vec_pretty(&json!({
        "marker": marker,
        "digital": { "orderId": digital.pay.order_id, "transactionHash": digital_hash },
        "shipped": { "orderId": shipped.pay.order_id, "transactionHash": shipped_hash },
    })).unwrap()).expect("write result");
}
