//! Tests of `verify_p2p_escrow` and the P2P flows. Every refusal of DESIGN.md "Signing path" has a case here: wrong contract, plain
//! transfer (no call but the pinned ones can be built), over a cap, switch off, wrong role, RPC disagreement, outstanding allowance,
//! and the approve plus fundDirect counting once, with the allowance reset when the funding does not follow.

use super::*;
use std::sync::Mutex;

use crate::ai_wallet::tests::{config_on, sel, word, Chain, Fake, AI, TODAY};
use crate::node_identity::NodeKey;
use crate::portable_identity::{did_key_from_jwk, sign_document};

const SELLER: &str = "0x2222222222222222222222222222222222222222";
const BUYER: &str = "0x3333333333333333333333333333333333333333";
const LISTING_ID: &str = "0123456789abcdef0123456789abcdef";
const ESCROW_ID: [u8; 32] = [0xab; 32];
const PRICE: u128 = 1_000;

fn pin() -> &'static Pin {
    market::default_pin()
}

fn iso(offset_ms: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::milliseconds(offset_ms)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn now() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp()).unwrap()
}

/// A listing document signed by a fresh root key. `edit` may change the statement before it is signed.
fn signed(kind: &str, price: u128, pay_to: &str, edit: impl FnOnce(&mut Value)) -> Value {
    let key = NodeKey::create();
    let did = did_key_from_jwk(&key.public_jwk()).expect("did");
    let mut doc = market::listing_statement(
        &market::NewListing { author: &did, actor: "https://hub.example/users/maki", listing_id: LISTING_ID, title: "データ", body: "本文", kind, price, pay_to, revision: 1 },
        pin(),
        &iso(-60_000),
        &iso(7 * 24 * 3_600_000),
    );
    edit(&mut doc);
    sign_document(&|data| Some(key.sign_bytes(data)), &did, doc, "2026-12-08T00:00:00.000Z").expect("signed")
}

fn listing_of(doc: &Value) -> Listing {
    market::verify_listing(doc, chrono::Utc::now().timestamp_millis()).expect("a valid listing")
}

fn facts(allowance: u128, balance: u128) -> Facts {
    let secs = now();
    Facts { today: TODAY.into(), now_secs: secs, now_ms: i64::try_from(secs).unwrap() * 1000, allowance: Some(allowance), balance: Some(balance), ..Facts::default() }
}

fn state(buyer: &str, seller: &str, amount: u128, code: u8) -> EscrowState {
    EscrowState { buyer: buyer.into(), seller: seller.into(), amount, fee_base: 0, referral_amount: 0, referrer: None, ship_by: now() + 1_000, release_at: now() + 2_000, state: code }
}

fn act_facts(escrow: EscrowState, claimable: u128) -> Facts {
    Facts { escrow: Some(escrow), claimable: Some(claimable), ..facts(0, 0) }
}

fn purchase(doc: &Value, max: u128, facts: &Facts, config: &Config) -> Check<Verified> {
    verify_p2p_escrow(&Request::Purchase { listing: doc, max_atomic: max, nonce: [7u8; 16], referrer: None }, facts, config, AI)
}

fn act_request(action: Action) -> Request<'static> {
    Request::Act { chain_id: 43_113, action, escrow_id: ESCROW_ID }
}

// ------------------------------------------------------------------ the purchase

#[test]
fn a_checked_purchase_is_exactly_the_pinned_approval_then_the_pinned_funding_and_counts_once() {
    let doc = signed("digital", PRICE, SELLER, |_| {});
    let verified = purchase(&doc, PRICE, &facts(0, PRICE), &config_on(PRICE, PRICE)).unwrap();
    assert_eq!(verified.chain_id(), 43_113);
    let calls = verified.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], (pin().token.to_owned(), market::approve_calldata(pin().escrow, PRICE).unwrap()), "approve to the pinned escrow for exactly the price");
    assert_eq!(calls[1].0, pin().escrow, "funding goes to the pinned escrow");
    assert!(calls[1].1.starts_with(&market::hex(&market::keccak(b"fundDirect(bytes32,address,address,uint128)")[..4])));
    assert_eq!(verified.count(), Some((pin().token, PRICE)), "the pair is one count of the price");
    assert_eq!(verified.listing().map(|l| l.price), Some(PRICE));
}

#[test]
fn a_listing_that_does_not_name_the_pinned_escrow_token_or_chain_is_refused_even_when_signed() {
    let config = config_on(PRICE, PRICE);
    let wrong_escrow = signed("digital", PRICE, SELLER, |d| d["escrow"] = json!("0x00000000000000000000000000000000000dead0"));
    assert_eq!(purchase(&wrong_escrow, PRICE, &facts(0, PRICE), &config).unwrap_err(), "listing_escrow_unpinned");
    let wrong_token = signed("digital", PRICE, SELLER, |d| d["token"] = json!("0x00000000000000000000000000000000000dead1"));
    assert_eq!(purchase(&wrong_token, PRICE, &facts(0, PRICE), &config).unwrap_err(), "listing_token_unpinned");
    let other_chain = signed("digital", PRICE, SELLER, |d| d["chainId"] = json!(1));
    assert_eq!(purchase(&other_chain, PRICE, &facts(0, PRICE), &config).unwrap_err(), "listing_chain");
}

#[test]
fn a_tampered_expired_or_malformed_listing_is_refused_before_anything_is_priced() {
    let config = config_on(PRICE, PRICE);
    let mut tampered = signed("digital", PRICE, SELLER, |_| {});
    tampered["payTo"] = json!(BUYER);
    assert_eq!(purchase(&tampered, PRICE, &facts(0, PRICE), &config).unwrap_err(), "listing_bad_signature", "the pay-to is the signed one");
    let mut cheaper = signed("digital", PRICE, SELLER, |_| {});
    cheaper["price"] = json!("1");
    assert_eq!(purchase(&cheaper, PRICE, &facts(0, PRICE), &config).unwrap_err(), "listing_bad_signature", "the price is the signed one");
    let expired = signed("digital", PRICE, SELLER, |d| {
        d["issuedAt"] = json!(iso(-7_200_000));
        d["expiresAt"] = json!(iso(-3_600_000));
    });
    assert_eq!(purchase(&expired, PRICE, &facts(0, PRICE), &config).unwrap_err(), "listing_expired");
    assert_eq!(purchase(&json!({ "type": "x" }), PRICE, &facts(0, PRICE), &config).unwrap_err(), "listing_malformed");
}

#[test]
fn physical_goods_the_own_listing_and_an_over_max_price_are_refused() {
    let config = config_on(PRICE, PRICE);
    let physical = signed("physical", PRICE, SELLER, |_| {});
    assert_eq!(purchase(&physical, PRICE, &facts(0, PRICE), &config).unwrap_err(), "ai_physical_refused");
    let own = signed("digital", PRICE, AI, |_| {});
    assert_eq!(purchase(&own, PRICE, &facts(0, PRICE), &config).unwrap_err(), "p2p_own_listing");
    let digital = signed("digital", PRICE, SELLER, |_| {});
    assert_eq!(purchase(&digital, PRICE - 1, &facts(0, PRICE), &config).unwrap_err(), "ai_over_max", "the exact price must fit the caller's maximum");
    assert!(purchase(&digital, PRICE, &facts(0, PRICE), &config).is_ok());
}

#[test]
fn the_caps_the_switch_and_the_balance_gate_a_purchase() {
    let doc = signed("digital", PRICE, SELLER, |_| {});
    assert_eq!(purchase(&doc, PRICE, &facts(0, PRICE), &config_on(PRICE - 1, 10 * PRICE)).unwrap_err(), "ai_over_payment_cap");
    let mut used = config_on(PRICE, PRICE);
    used.record(TODAY, &crate::ai_wallet::tests::pinned_key(), 1);
    assert_eq!(purchase(&doc, PRICE, &facts(0, PRICE), &used).unwrap_err(), "ai_over_day_cap");
    let mut off = config_on(PRICE, PRICE);
    off.on = false;
    assert_eq!(purchase(&doc, PRICE, &facts(0, PRICE), &off).unwrap_err(), "ai_wallet_off");
    assert_eq!(purchase(&doc, PRICE, &facts(0, PRICE), &Config { on: true, ..Config::default() }).unwrap_err(), "ai_no_cap");
    assert_eq!(purchase(&doc, PRICE, &facts(0, PRICE - 1), &config_on(PRICE, PRICE)).unwrap_err(), "ai_balance_insufficient");
}

#[test]
fn a_purchase_never_starts_while_an_ai_allowance_to_the_escrow_is_outstanding() {
    let doc = signed("digital", PRICE, SELLER, |_| {});
    let config = config_on(PRICE, PRICE);
    assert_eq!(purchase(&doc, PRICE, &facts(1, PRICE), &config).unwrap_err(), "ai_allowance_outstanding");
    assert_eq!(purchase(&doc, PRICE, &facts(PRICE, PRICE), &config).unwrap_err(), "ai_allowance_outstanding");
    let mut unread = facts(0, PRICE);
    unread.allowance = None;
    assert_eq!(purchase(&doc, PRICE, &unread, &config).unwrap_err(), "p2p_chain_unavailable", "an allowance that could not be read refuses");
}

// ------------------------------------------------------------------ order steps

#[test]
fn the_buyer_may_confirm_and_the_seller_may_ship_or_refund_each_only_on_its_own_order_in_the_right_state() {
    let config = config_on(PRICE, PRICE);
    let id = ESCROW_ID;
    // buyer: confirm a shipped order
    let confirm = verify_p2p_escrow(&act_request(Action::Confirm), &act_facts(state(AI, SELLER, PRICE, 2), 0), &config, AI).unwrap();
    assert_eq!(confirm.calls(), [(pin().escrow.to_owned(), market::action_calldata(Action::Confirm, &id))]);
    assert_eq!(confirm.count(), None, "a step is not a payment");
    // seller: ship and refund a funded order
    let funded = act_facts(state(BUYER, AI, PRICE, 1), 0);
    for action in [Action::MarkShipped, Action::RefundBySeller] {
        let verified = verify_p2p_escrow(&act_request(action), &funded, &config, AI).unwrap();
        assert_eq!(verified.calls(), [(pin().escrow.to_owned(), market::action_calldata(action, &id))]);
    }
    // withdraw: the AI's own claimable balance
    let withdraw = verify_p2p_escrow(&act_request(Action::Withdraw), &act_facts(state(BUYER, AI, PRICE, 3), 5), &config, AI).unwrap();
    assert_eq!(withdraw.calls()[0].0, pin().escrow);
}

#[test]
fn an_order_of_another_account_or_in_the_wrong_role_is_never_signed() {
    let config = config_on(PRICE, PRICE);
    // the AI is the seller and asks to confirm; the AI is the buyer and asks to ship or refund as a seller
    assert_eq!(verify_p2p_escrow(&act_request(Action::Confirm), &act_facts(state(BUYER, AI, PRICE, 2), 0), &config, AI).unwrap_err(), "p2p_not_your_order");
    assert_eq!(verify_p2p_escrow(&act_request(Action::MarkShipped), &act_facts(state(AI, SELLER, PRICE, 1), 0), &config, AI).unwrap_err(), "p2p_not_your_order");
    assert_eq!(verify_p2p_escrow(&act_request(Action::RefundBySeller), &act_facts(state(AI, SELLER, PRICE, 1), 0), &config, AI).unwrap_err(), "p2p_not_your_order");
    // an order that belongs to two other accounts, and an order that does not exist
    assert_eq!(verify_p2p_escrow(&act_request(Action::Confirm), &act_facts(state(BUYER, SELLER, PRICE, 2), 0), &config, AI).unwrap_err(), "p2p_not_your_order");
    assert_eq!(verify_p2p_escrow(&act_request(Action::Confirm), &act_facts(state(AI, SELLER, PRICE, 0), 0), &config, AI).unwrap_err(), "p2p_not_your_order");
}

#[test]
fn steps_the_contract_would_refuse_and_steps_the_ai_is_never_offered_are_refused() {
    let config = config_on(PRICE, PRICE);
    // confirm needs a shipped order; markShipped needs a funded one before its deadline; withdraw needs a claimable balance
    assert_eq!(verify_p2p_escrow(&act_request(Action::Confirm), &act_facts(state(AI, SELLER, PRICE, 1), 0), &config, AI).unwrap_err(), "p2p_action_unavailable");
    let mut late = state(BUYER, AI, PRICE, 1);
    late.ship_by = now().saturating_sub(10);
    assert_eq!(verify_p2p_escrow(&act_request(Action::MarkShipped), &act_facts(late, 0), &config, AI).unwrap_err(), "p2p_action_unavailable");
    assert_eq!(verify_p2p_escrow(&act_request(Action::Withdraw), &act_facts(state(BUYER, AI, PRICE, 3), 0), &config, AI).unwrap_err(), "p2p_action_unavailable");
    // release and reclaim are not the AI's, even when the contract would allow them
    let mut due = state(BUYER, AI, PRICE, 2);
    due.release_at = now().saturating_sub(10);
    assert_eq!(verify_p2p_escrow(&act_request(Action::Release), &act_facts(due, 0), &config, AI).unwrap_err(), "ai_action_refused");
    let mut missed = state(AI, SELLER, PRICE, 1);
    missed.ship_by = now().saturating_sub(10);
    assert_eq!(verify_p2p_escrow(&act_request(Action::Reclaim), &act_facts(missed, 0), &config, AI).unwrap_err(), "ai_action_refused");
    // facts that were not read refuse; the switch off refuses
    assert_eq!(verify_p2p_escrow(&act_request(Action::Confirm), &facts(0, 0), &config, AI).unwrap_err(), "p2p_chain_unavailable");
    let mut off = config_on(PRICE, PRICE);
    off.on = false;
    assert_eq!(verify_p2p_escrow(&act_request(Action::Confirm), &act_facts(state(AI, SELLER, PRICE, 2), 0), &off, AI).unwrap_err(), "ai_wallet_off");
    // another chain is not allowed
    let elsewhere = Request::Act { chain_id: 1, action: Action::Confirm, escrow_id: ESCROW_ID };
    assert_eq!(verify_p2p_escrow(&elsewhere, &act_facts(state(AI, SELLER, PRICE, 2), 0), &config, AI).unwrap_err(), "ai_chain_not_allowed");
}

#[test]
fn the_only_calls_a_verification_can_produce_are_the_pinned_ones() {
    // Plain transfers, other approvals and other contracts are not a request kind: every Verified targets the pinned token (an
    // approve of the pinned escrow for the price, or 0) or the pinned escrow (fundDirect and the four order steps).
    let reset = verify_p2p_escrow(&Request::ResetAllowance { chain_id: 43_113, v2: false }, &facts(0, 0), &config_on(1, 1), AI).unwrap();
    assert_eq!(reset.calls(), [(pin().token.to_owned(), market::approve_calldata(pin().escrow, 0).unwrap())]);
    assert_eq!(reset.count(), None, "taking an allowance back is not a payment");
    let mut off = config_on(1, 1);
    off.on = false;
    // taking an allowance back only lowers risk: it passes with the switch off (see the A test below for everything else staying refused)
    assert_eq!(verify_p2p_escrow(&Request::ResetAllowance { chain_id: 43_113, v2: false }, &facts(0, 0), &off, AI).unwrap().calls(), reset.calls());
    assert_eq!(verify_p2p_escrow(&Request::ResetAllowance { chain_id: 1, v2: false }, &facts(0, 0), &config_on(1, 1), AI).unwrap_err(), "ai_chain_not_allowed");
    // the approval check reads the calldata back: another spender, another amount or an unlimited approval do not pass
    let other_spender = market::approve_calldata(SELLER, PRICE).unwrap();
    assert!(!approval_is(pin().token, &other_spender, pin(), pin().escrow, PRICE));
    assert!(!approval_is(pin().token, &market::approve_calldata(pin().escrow, u128::MAX).unwrap(), pin(), pin().escrow, PRICE));
    assert!(!approval_is(SELLER, &market::approve_calldata(pin().escrow, PRICE).unwrap(), pin(), pin().escrow, PRICE), "another token contract");
    assert!(approval_is(pin().token, &market::approve_calldata(pin().escrow, PRICE).unwrap(), pin(), pin().escrow, PRICE));
}

// ------------------------------------------------------------------ the chain reads

fn buyer_chain(allowance: u128, state_code: u128) -> Chain {
    let chain = Chain::new();
    chain.answer(sel(allowance_read(AI, pin().escrow).unwrap()), &format!("0x{}", word(allowance)));
    chain.answer(sel(balance_read(AI).unwrap()), &format!("0x{}", word(1_000_000)));
    chain.answer(sel(market::token_read_data()), &format!("0x{:0>64}", pin().token.trim_start_matches("0x")));
    chain.answer(sel(market::escrow_read_data(&[0u8; 32])), &escrow_answer(AI, SELLER, PRICE, state_code));
    chain.answer(sel(market::claimable_read_data(AI).unwrap()), &format!("0x{}", word(0)));
    chain
}

fn escrow_answer(buyer: &str, seller: &str, amount: u128, state_code: u128) -> String {
    format!("0x{:0>64}{:0>64}{}{}{}{}{}", buyer.trim_start_matches("0x"), seller.trim_start_matches("0x"), word(amount), word(0), word(u128::from(now()) + 1_000), word(u128::from(now()) + 2_000), word(state_code))
}

#[tokio::test]
async fn a_purchase_counts_once_against_the_caps_and_sends_exactly_the_two_pinned_calls() {
    let doc = signed("digital", PRICE, SELLER, |_| {});
    // the day's cap is the price itself: a purchase counted twice (approve and fund) would not fit
    let host = Fake::new(config_on(PRICE, PRICE));
    let out = buy(&host, &buyer_chain(0, 1), &listing_of(&doc), PRICE, None).await.unwrap();
    assert_eq!(host.admitted.lock().unwrap().as_slice(), [(43_113, pin().token.to_owned(), PRICE)], "one admission for the pair");
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!((sent[0].0, sent[0].1.as_str()), (43_113, pin().token));
    assert_eq!((sent[1].0, sent[1].1.as_str()), (43_113, pin().escrow));
    assert_eq!(host.notes.lock().unwrap().as_slice(), [(pin().symbol.to_owned(), PRICE)], "the wallet history gets the payment once");
    let orders = host.orders.lock().unwrap();
    assert_eq!((orders.len(), orders[0].role.as_str(), orders[0].listing_id.as_str()), (1, "buyer", LISTING_ID));
    // the result is text for the model: ids and amounts, no address
    let text = out.to_string().to_lowercase();
    for address in [AI, SELLER, pin().escrow, pin().token] {
        assert!(!text.contains(&address[2..].to_lowercase()), "{address}");
    }
    assert_eq!(out["state"], "funded");
    // a second purchase the same day does not fit the day's cap and sends nothing more
    drop(sent);
    drop(orders);
    assert_eq!(buy(&host, &buyer_chain(0, 1), &listing_of(&doc), PRICE, None).await.unwrap_err(), "ai_over_day_cap");
    assert_eq!(host.sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_funding_that_does_not_follow_its_approval_resets_the_allowance_to_zero_first() {
    let doc = signed("digital", PRICE, SELLER, |_| {});
    let host = Fake::new(config_on(PRICE, PRICE));
    *host.fail_send_at.lock().unwrap() = Some(1);
    assert_eq!(buy(&host, &buyer_chain(0, 1), &listing_of(&doc), PRICE, None).await.unwrap_err(), "rpc_unavailable");
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent.len(), 3, "approve, the failed funding, then the reset");
    assert_eq!(sent[2], (43_113, pin().token.to_owned(), market::approve_calldata(pin().escrow, 0).unwrap()));
    assert_eq!(host.admitted.lock().unwrap().len(), 1);
    assert!(host.orders.lock().unwrap().is_empty(), "no order is recorded for a purchase that did not fund");
}

#[tokio::test]
async fn a_funding_that_is_not_visible_on_two_hosts_is_not_a_purchase_and_resets_the_allowance() {
    let doc = signed("digital", PRICE, SELLER, |_| {});
    let host = Fake::new(config_on(PRICE, PRICE));
    // the funding was sent but the escrow shows nothing (state 0): not confirmed
    assert_eq!(buy(&host, &buyer_chain(0, 0), &listing_of(&doc), PRICE, None).await.unwrap_err(), "p2p_fund_not_confirmed");
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent.last().unwrap().2, market::approve_calldata(pin().escrow, 0).unwrap());
    assert!(host.orders.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_outstanding_allowance_is_taken_back_and_no_purchase_starts() {
    let doc = signed("digital", PRICE, SELLER, |_| {});
    let host = Fake::new(config_on(PRICE, PRICE));
    assert_eq!(buy(&host, &buyer_chain(5, 1), &listing_of(&doc), PRICE, None).await.unwrap_err(), "ai_allowance_outstanding");
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent.as_slice(), [(43_113, pin().token.to_owned(), market::approve_calldata(pin().escrow, 0).unwrap())], "only the reset was sent");
    assert!(host.admitted.lock().unwrap().is_empty(), "nothing was counted");
}

#[tokio::test]
async fn a_purchase_sends_nothing_when_the_hosts_disagree_the_switch_is_off_or_a_cap_is_exceeded() {
    let doc = signed("digital", PRICE, SELLER, |_| {});
    // two hosts that give different allowances
    let host = Fake::new(config_on(PRICE, PRICE));
    let split = buyer_chain(0, 1);
    split.set(sel(allowance_read(AI, pin().escrow).unwrap()), [&format!("0x{}", word(0)), &format!("0x{}", word(1))]);
    assert_eq!(buy(&host, &split, &listing_of(&doc), PRICE, None).await.unwrap_err(), "p2p_chain_disagree");
    // one host down
    let down = buyer_chain(0, 1);
    down.set(sel(balance_read(AI).unwrap()), [&format!("0x{}", word(5_000)), ""]);
    assert_eq!(buy(&host, &down, &listing_of(&doc), PRICE, None).await.unwrap_err(), "p2p_chain_unavailable");
    // the wrong chain id on a host
    let mut wrong = buyer_chain(0, 1);
    wrong.chain = ["0xa869", "0x1"];
    assert_eq!(buy(&host, &wrong, &listing_of(&doc), PRICE, None).await.unwrap_err(), "p2p_chain_mismatch");
    // a pinned escrow that reports another token
    let swapped = buyer_chain(0, 1);
    swapped.answer(sel(market::token_read_data()), &format!("0x{:0>64}", "3333333333333333333333333333333333333333"));
    assert_eq!(buy(&host, &swapped, &listing_of(&doc), PRICE, None).await.unwrap_err(), "p2p_chain_pin_mismatch");
    // over a cap; switch off
    let capped = Fake::new(config_on(PRICE - 1, PRICE));
    assert_eq!(buy(&capped, &buyer_chain(0, 1), &listing_of(&doc), PRICE, None).await.unwrap_err(), "ai_over_payment_cap");
    let mut off = config_on(PRICE, PRICE);
    off.on = false;
    let stopped = Fake::new(off);
    assert_eq!(buy(&stopped, &buyer_chain(0, 1), &listing_of(&doc), PRICE, None).await.unwrap_err(), "ai_wallet_off");
    for fake in [&host, &capped, &stopped] {
        assert!(fake.sent.lock().unwrap().is_empty() && fake.admitted.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn an_order_step_reads_the_order_on_two_hosts_and_sends_one_pinned_call() {
    let host = Fake::new(config_on(PRICE, PRICE));
    let chain = buyer_chain(0, 2);
    act(&host, &chain, 43_113, Action::Confirm, &[0u8; 32]).await.unwrap();
    assert_eq!(host.sent.lock().unwrap().as_slice(), [(43_113, pin().escrow.to_owned(), market::action_calldata(Action::Confirm, &[0u8; 32]))]);
    // the two hosts disagree about the order: nothing is sent
    let host = Fake::new(config_on(PRICE, PRICE));
    let split = buyer_chain(0, 2);
    split.set(sel(market::escrow_read_data(&[0u8; 32])), [&escrow_answer(AI, SELLER, PRICE, 2), &escrow_answer(AI, SELLER, PRICE, 1)]);
    assert_eq!(act(&host, &split, 43_113, Action::Confirm, &[0u8; 32]).await.unwrap_err(), "p2p_chain_disagree");
    // an order the AI is not a party to
    let stranger = buyer_chain(0, 2);
    stranger.answer(sel(market::escrow_read_data(&[0u8; 32])), &escrow_answer(BUYER, SELLER, PRICE, 2));
    assert_eq!(act(&host, &stranger, 43_113, Action::Confirm, &[0u8; 32]).await.unwrap_err(), "p2p_not_your_order");
    assert!(host.sent.lock().unwrap().is_empty());
}

// ------------------------------------------------------------------ allowance reset and purchase serialization

fn off_config() -> Config {
    let mut off = config_on(PRICE, PRICE);
    off.on = false;
    off
}

#[tokio::test]
async fn a_reset_allowance_passes_while_the_switch_is_off_and_every_other_request_is_still_refused() {
    let host = Fake::new(off_config());
    reset_allowance(&host, 43_113, false).await.unwrap();
    assert_eq!(host.sent.lock().unwrap().as_slice(), [(43_113, pin().token.to_owned(), market::approve_calldata(pin().escrow, 0).unwrap())]);
    let off = off_config();
    let doc = signed("digital", PRICE, SELLER, |_| {});
    assert_eq!(purchase(&doc, PRICE, &facts(0, PRICE), &off).unwrap_err(), "ai_wallet_off");
    assert_eq!(verify_p2p_escrow(&act_request(Action::Confirm), &act_facts(state(AI, SELLER, PRICE, 2), 0), &off, AI).unwrap_err(), "ai_wallet_off");
    assert_eq!(verify_p2p_escrow(&act_request(Action::Withdraw), &act_facts(state(BUYER, AI, PRICE, 3), 5), &off, AI).unwrap_err(), "ai_wallet_off");
}

/// A host that delegates to [`Fake`], and after a failing `send` makes the chain show an allowance (the approve was mined late).
struct LateMined<'a> {
    inner: Fake,
    chain: &'a Chain,
}

impl Host for LateMined<'_> {
    fn address(&self) -> Result<String, String> {
        self.inner.address()
    }
    fn config(&self) -> Config {
        self.inner.config()
    }
    fn admit(&self, chain_id: u64, token: &str, atomic: u128) -> Result<(), String> {
        self.inner.admit(chain_id, token, atomic)
    }
    async fn send(&self, chain_id: u64, to: &str, data: &str) -> Result<String, String> {
        let result = self.inner.send(chain_id, to, data).await;
        if result.is_err() {
            self.chain.answer(sel(allowance_read(AI, pin().escrow).unwrap()), &format!("0x{}", word(PRICE)));
        }
        result
    }
    fn sign_typed(&self, typed: &Value) -> Result<String, String> {
        self.inner.sign_typed(typed)
    }
    fn note_payment(&self, symbol: &str, atomic: u128, typed_like: &Value) {
        self.inner.note_payment(symbol, atomic, typed_like)
    }
    fn orders(&self) -> Vec<Order> {
        self.inner.orders()
    }
    fn save_order(&self, order: Order) -> Result<(), String> {
        self.inner.save_order(order)
    }
    fn now_secs(&self) -> u64 {
        self.inner.now_secs()
    }
    fn today(&self) -> String {
        self.inner.today()
    }
}

#[tokio::test]
async fn an_approve_that_errored_but_was_mined_later_is_taken_back_by_buy_and_by_the_orders_sweep() {
    let doc = signed("digital", PRICE, SELLER, |_| {});
    // buy: the approve reports an error (wait timeout), the chain then shows the allowance: buy resets it
    let chain = buyer_chain(0, 1);
    let host = LateMined { inner: Fake::new(config_on(PRICE, PRICE)), chain: &chain };
    *host.inner.fail_send_at.lock().unwrap() = Some(0);
    assert_eq!(buy(&host, &chain, &listing_of(&doc), PRICE, None).await.unwrap_err(), "rpc_unavailable");
    let sent = host.inner.sent.lock().unwrap();
    assert_eq!(sent.len(), 2, "the failed approve, then the reset");
    assert_eq!(sent[1], (43_113, pin().token.to_owned(), market::approve_calldata(pin().escrow, 0).unwrap()));
    drop(sent);
    // p2p_orders (switch on) takes back an allowance that is outstanding
    let stray = Fake::new(config_on(PRICE, PRICE));
    run("p2p_orders", json!({}), &stray, &buyer_chain(5, 1), &Node::new()).await.unwrap();
    // The build now pins the Fuji V2 escrow too: a stray allowance to either escrow is taken back, V1 first.
    assert_eq!(
        stray.sent.lock().unwrap().as_slice(),
        [(43_113, pin().token.to_owned(), market::approve_calldata(pin().escrow, 0).unwrap()), (43_113, pin().token.to_owned(), market::approve_calldata(pin().escrow_v2.unwrap(), 0).unwrap())]
    );
    // nothing outstanding: nothing is sent; switch off: no sweep
    let clean = Fake::new(config_on(PRICE, PRICE));
    run("p2p_orders", json!({}), &clean, &buyer_chain(0, 1), &Node::new()).await.unwrap();
    assert!(clean.sent.lock().unwrap().is_empty());
    let stopped = Fake::new(off_config());
    clear_stray_allowance(&stopped, &buyer_chain(5, 1), true).await;
    assert!(stopped.sent.lock().unwrap().is_empty());
}

/// A host that delegates to [`Fake`], yields inside `send`, and logs the order of admissions and sends.
struct Yielding {
    inner: Fake,
    events: std::sync::Arc<Mutex<Vec<&'static str>>>,
}

impl Host for Yielding {
    fn address(&self) -> Result<String, String> {
        self.inner.address()
    }
    fn config(&self) -> Config {
        self.inner.config()
    }
    fn admit(&self, chain_id: u64, token: &str, atomic: u128) -> Result<(), String> {
        self.events.lock().unwrap().push("admit");
        self.inner.admit(chain_id, token, atomic)
    }
    async fn send(&self, chain_id: u64, to: &str, data: &str) -> Result<String, String> {
        tokio::task::yield_now().await;
        self.events.lock().unwrap().push("send");
        self.inner.send(chain_id, to, data).await
    }
    fn sign_typed(&self, typed: &Value) -> Result<String, String> {
        self.inner.sign_typed(typed)
    }
    fn note_payment(&self, symbol: &str, atomic: u128, typed_like: &Value) {
        self.inner.note_payment(symbol, atomic, typed_like)
    }
    fn orders(&self) -> Vec<Order> {
        self.inner.orders()
    }
    fn save_order(&self, order: Order) -> Result<(), String> {
        self.inner.save_order(order)
    }
    fn now_secs(&self) -> u64 {
        self.inner.now_secs()
    }
    fn today(&self) -> String {
        self.inner.today()
    }
}

#[tokio::test]
async fn two_concurrent_purchases_run_one_after_the_other() {
    let doc = signed("digital", PRICE, SELLER, |_| {});
    let events = std::sync::Arc::new(Mutex::new(Vec::new()));
    let host = Yielding { inner: Fake::new(config_on(PRICE, 2 * PRICE)), events: events.clone() };
    let chain = buyer_chain(0, 1);
    let listing = listing_of(&doc);
    let (a, b) = tokio::join!(buy(&host, &chain, &listing, PRICE, None), buy(&host, &chain, &listing, PRICE, None));
    assert!(a.is_ok() && b.is_ok(), "{a:?} {b:?}");
    assert_eq!(events.lock().unwrap().as_slice(), ["admit", "send", "send", "admit", "send", "send"], "the second purchase starts only after the first has funded and been read back");
}

// ------------------------------------------------------------------ delivery

struct Node {
    own: Vec<Listing>,
    received: Vec<(String, String)>,
    /// Messages from contacts the user has not accepted (held as requests).
    requests: Vec<(String, String)>,
    dms: Mutex<Vec<(String, String)>>,
    published: Mutex<Vec<(String, String, String, String, String)>>,
    withdrawn: Mutex<Vec<String>>,
    live: Value,
    /// This device's own DM key (`None`: DM is off). Messages to an actor URL are recorded in `actor_dms`.
    own_key: Option<String>,
    actor_dms: Mutex<Vec<(String, String)>>,
}

impl Node {
    fn new() -> Node {
        Node { own: Vec::new(), received: Vec::new(), requests: Vec::new(), dms: Mutex::default(), published: Mutex::default(), withdrawn: Mutex::default(), live: json!({ "items": [] }), own_key: None, actor_dms: Mutex::default() }
    }
}

impl Market for Node {
    async fn live(&self) -> Value {
        self.live.clone()
    }
    async fn find(&self, listing_id: &str, revision: u64) -> Option<Listing> {
        self.own.iter().find(|l| l.listing_id == listing_id && l.revision == revision).cloned()
    }
    async fn own_live(&self) -> Vec<Listing> {
        self.own.clone()
    }
    async fn publish(&self, wallet: &str, input: crate::p2p_market_cmd::PublishInput) -> Result<Value, String> {
        self.published.lock().unwrap().push((wallet.to_owned(), input.kind, input.price, input.actor, input.title));
        Ok(json!({ "listingId": LISTING_ID }))
    }
    async fn withdraw(&self, listing_id: &str) -> Result<Value, String> {
        self.withdrawn.lock().unwrap().push(listing_id.to_owned());
        Ok(json!({ "withdrawn": true }))
    }
    async fn received(&self, needle: &str) -> Result<Vec<(String, String)>, String> {
        Ok(self.received.iter().filter(|(_, body)| body.contains(needle)).cloned().collect())
    }
    async fn received_requests(&self, needle: &str) -> Result<Vec<(String, String)>, String> {
        Ok(self.requests.iter().filter(|(_, body)| body.contains(needle)).cloned().collect())
    }
    async fn send_dm(&self, peer_key: &str, body: &str) -> Result<(), String> {
        self.dms.lock().unwrap().push((peer_key.to_owned(), body.to_owned()));
        Ok(())
    }
    async fn own_dm_key(&self) -> Result<String, String> {
        self.own_key.clone().ok_or_else(|| "dm_disabled".to_owned())
    }
    async fn send_to_actor(&self, actor: &str, body: &str) -> Result<(), String> {
        self.actor_dms.lock().unwrap().push((actor.to_owned(), body.to_owned()));
        Ok(())
    }
}

fn escrow_hex() -> String {
    market::hex(&ESCROW_ID)
}

fn wallet() -> k256::ecdsa::SigningKey {
    loop {
        let bytes: [u8; 32] = rand::random();
        if let Ok(key) = k256::ecdsa::SigningKey::from_slice(&bytes) {
            return key;
        }
    }
}

fn address_of(key: &k256::ecdsa::SigningKey) -> String {
    let point = key.verifying_key().to_encoded_point(false);
    market::hex(&market::keccak(&point.as_bytes()[1..])[12..])
}

fn prove(key: &k256::ecdsa::SigningKey, text: &str) -> String {
    let (signature, recovery) = key.sign_prehash_recoverable(&personal_digest(text)).unwrap();
    let mut bytes = signature.to_bytes().to_vec();
    bytes.push(27 + u8::from(recovery.is_y_odd()));
    market::hex(&bytes)
}

fn dm(escrow: &str, signature: &str) -> String {
    format!("P2P注文\n注文ID {escrow}\nproof {signature}")
}

fn seller_chain(buyer: &str, state_code: u128) -> Chain {
    let chain = Chain::new();
    chain.answer(sel(market::escrow_read_data(&[0u8; 32])), &escrow_answer(buyer, AI, PRICE, state_code));
    chain.answer(sel(market::claimable_read_data(AI).unwrap()), &format!("0x{}", word(0)));
    chain
}

fn own_listing(price: u128) -> Listing {
    listing_of(&signed("digital", price, AI, |_| {}))
}

#[test]
fn a_delivery_proof_names_the_wallet_that_signed_it_and_only_for_that_exact_text() {
    let key = wallet();
    let text = delivery_text(43_113, &escrow_hex(), "peerA");
    let proof = prove(&key, &text);
    assert_eq!(recover_signer(&text, &proof).unwrap(), address_of(&key));
    assert_ne!(recover_signer(&delivery_text(43_113, &escrow_hex(), "peerB"), &proof).unwrap(), address_of(&key), "another contact, another signer");
    assert_ne!(recover_signer(&delivery_text(1, &escrow_hex(), "peerA"), &proof).unwrap_or_default(), address_of(&key));
    assert_eq!(proof_in(&dm(&escrow_hex(), &proof)), Some(proof.clone()));
    assert_eq!(proof_in("proof 0x12"), None);
    assert_eq!(recover_signer(&text, "0x00"), None);
}

#[tokio::test]
async fn the_item_goes_only_to_the_contact_whose_proof_names_the_buyer_of_a_funded_order_and_then_it_is_marked_shipped() {
    let buyer = wallet();
    let escrow = escrow_hex();
    let mut node = Node::new();
    node.own = vec![own_listing(PRICE)];
    // a stranger who quotes the public escrow id (no proof), a replay of the buyer's proof from another contact, then the buyer
    let proof_for_a = prove(&buyer, &delivery_text(43_113, &escrow, "peerA"));
    node.received = vec![
        ("peerX".into(), format!("P2P注文 {escrow}")),
        ("peerB".into(), dm(&escrow, &proof_for_a)),
        ("peerC".into(), dm(&escrow, &prove(&wallet(), &delivery_text(43_113, &escrow, "peerC")))),
        ("peerA".into(), dm(&escrow, &proof_for_a)),
    ];
    let host = Fake::new(config_on(PRICE, PRICE));
    let out = deliver(&host, &seller_chain(&address_of(&buyer), 1), &node, 43_113, &escrow, LISTING_ID, "ITEM").await.unwrap();
    assert_eq!(node.dms.lock().unwrap().as_slice(), [("peerA".to_owned(), "ITEM".to_owned())], "sent once, to the contact the buyer proved");
    assert_eq!(host.sent.lock().unwrap().as_slice(), [(43_113, pin().escrow.to_owned(), market::action_calldata(Action::MarkShipped, &ESCROW_ID))]);
    assert_eq!(out["state"], "shipped");
    assert!(host.orders.lock().unwrap()[0].delivered);
}

#[tokio::test]
async fn nothing_is_sent_without_a_proof_from_the_buyers_wallet() {
    let buyer = wallet();
    let escrow = escrow_hex();
    let host = Fake::new(config_on(PRICE, PRICE));
    let mut node = Node::new();
    node.own = vec![own_listing(PRICE)];
    // no message at all; only a message that quotes the id; only a proof by another wallet
    for received in [vec![], vec![("p".to_owned(), format!("P2P注文 {escrow}"))], vec![("p".to_owned(), dm(&escrow, &prove(&wallet(), &delivery_text(43_113, &escrow, "p"))))]] {
        node.received = received;
        assert_eq!(deliver(&host, &seller_chain(&address_of(&buyer), 1), &node, 43_113, &escrow, LISTING_ID, "ITEM").await.unwrap_err(), "ai_delivery_unbound");
    }
    assert!(node.dms.lock().unwrap().is_empty() && host.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_proof_held_as_a_request_is_accepted_for_delivery_and_the_item_goes_back_to_that_contact() {
    let buyer = wallet();
    let escrow = escrow_hex();
    let mut node = Node::new();
    node.own = vec![own_listing(PRICE)];
    // the buyer was never accepted: nothing in the accepted list, the proof is held as a request
    node.requests = vec![("peerA".into(), dm(&escrow, &prove(&buyer, &delivery_text(43_113, &escrow, "peerA"))))];
    let host = Fake::new(config_on(PRICE, PRICE));
    let out = deliver(&host, &seller_chain(&address_of(&buyer), 1), &node, 43_113, &escrow, LISTING_ID, "ITEM").await.unwrap();
    assert_eq!(out["state"], "shipped");
    assert_eq!(node.dms.lock().unwrap().as_slice(), [("peerA".to_owned(), "ITEM".to_owned())]);
    assert_eq!(host.sent.lock().unwrap().as_slice(), [(43_113, pin().escrow.to_owned(), market::action_calldata(Action::MarkShipped, &ESCROW_ID))]);
}

#[tokio::test]
async fn a_request_is_refused_for_the_wrong_escrow_the_wrong_signer_or_an_unfunded_order() {
    let buyer = wallet();
    let escrow = escrow_hex();
    let other_escrow = format!("0x{}", "cd".repeat(32));
    let host = Fake::new(config_on(PRICE, PRICE));
    let mut node = Node::new();
    node.own = vec![own_listing(PRICE)];
    // a proof signed for another escrow, a proof by another wallet, a plain mention, and a proof for another contact key
    for requests in [
        vec![("peerA".to_owned(), dm(&escrow, &prove(&buyer, &delivery_text(43_113, &other_escrow, "peerA"))))],
        vec![("peerA".to_owned(), dm(&escrow, &prove(&wallet(), &delivery_text(43_113, &escrow, "peerA"))))],
        vec![("peerA".to_owned(), format!("P2P注文 {escrow}"))],
        vec![("peerB".to_owned(), dm(&escrow, &prove(&buyer, &delivery_text(43_113, &escrow, "peerA"))))],
    ] {
        node.requests = requests;
        assert_eq!(deliver(&host, &seller_chain(&address_of(&buyer), 1), &node, 43_113, &escrow, LISTING_ID, "ITEM").await.unwrap_err(), "ai_delivery_unbound");
    }
    // a good proof for an order that is not funded
    node.requests = vec![("peerA".into(), dm(&escrow, &prove(&buyer, &delivery_text(43_113, &escrow, "peerA"))))];
    assert_eq!(deliver(&host, &seller_chain(&address_of(&buyer), 0), &node, 43_113, &escrow, LISTING_ID, "ITEM").await.unwrap_err(), "p2p_not_your_order");
    assert_eq!(deliver(&host, &seller_chain(&address_of(&buyer), 2), &node, 43_113, &escrow, LISTING_ID, "ITEM").await.unwrap_err(), "p2p_action_unavailable");
    assert!(node.dms.lock().unwrap().is_empty() && host.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn incoming_lists_only_orders_whose_proof_verifies_and_returns_no_text() {
    let buyer = wallet();
    let escrow = escrow_hex();
    let (forged, mismatched) = (format!("0x{}", "ab".repeat(32)), format!("0x{}", "cd".repeat(32)));
    let mut node = Node::new();
    node.own = vec![own_listing(PRICE)];
    node.requests = vec![
        ("peerA".into(), dm(&escrow, &prove(&buyer, &delivery_text(43_113, &escrow, "peerA")))),
        ("peerX".into(), dm(&forged, &prove(&wallet(), &delivery_text(43_113, &forged, "peerX")))),
        ("peerY".into(), dm(&mismatched, &prove(&buyer, &delivery_text(43_113, &escrow, "peerY")))),
        ("peerZ".into(), format!("P2P注文\n注文ID {}\nsecret buyer note", "0x".to_owned() + &"ef".repeat(32))),
    ];
    let host = Fake::new(config_on(PRICE, PRICE));
    let out = run("p2p_incoming", json!({}), &host, &seller_chain(&address_of(&buyer), 1), &node).await.unwrap();
    let rows = out["orders"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{out}");
    assert_eq!(rows[0], json!({ "escrowId": escrow, "listingId": LISTING_ID, "state": "funded", "funded": true, "delivered": false }));
    assert!(!out.to_string().contains("peer") && !out.to_string().contains("secret"), "no contact and no message text");
    // an unfunded order and an order for another price are not listed; arguments are not accepted
    assert_eq!(run("p2p_incoming", json!({}), &host, &seller_chain(&address_of(&buyer), 0), &node).await.unwrap()["orders"], json!([]));
    node.own = vec![own_listing(PRICE + 1)];
    assert_eq!(run("p2p_incoming", json!({}), &host, &seller_chain(&address_of(&buyer), 1), &node).await.unwrap()["orders"], json!([]));
    assert_eq!(run("p2p_incoming", json!({ "escrowId": escrow }), &host, &seller_chain(&address_of(&buyer), 1), &node).await.unwrap_err(), "market_request_invalid");
    // the AI is not the seller of the escrow: nothing is listed
    node.own = vec![own_listing(PRICE)];
    let not_seller = Chain::new();
    not_seller.answer(sel(market::escrow_read_data(&[0u8; 32])), &escrow_answer(&address_of(&buyer), SELLER, PRICE, 1));
    assert_eq!(run("p2p_incoming", json!({}), &host, &not_seller, &node).await.unwrap()["orders"], json!([]));
    // already shipped orders show as delivered
    let shipped = run("p2p_incoming", json!({}), &host, &seller_chain(&address_of(&buyer), 2), &node).await.unwrap();
    assert_eq!(shipped["orders"][0]["delivered"], true);
    assert!(host.sent.lock().unwrap().is_empty(), "listing orders sends nothing");
}

#[tokio::test]
async fn delivery_needs_an_order_the_ai_sells_that_is_funded_for_the_listings_price() {
    let buyer = wallet();
    let escrow = escrow_hex();
    let host = Fake::new(config_on(PRICE, PRICE));
    let mut node = Node::new();
    node.own = vec![own_listing(PRICE)];
    node.received = vec![("peerA".into(), dm(&escrow, &prove(&buyer, &delivery_text(43_113, &escrow, "peerA"))))];
    let deliver_with = |chain: Chain, listing: &'static str| {
        let (host, node, escrow) = (&host, &node, escrow.clone());
        async move { deliver(host, &chain, node, 43_113, &escrow, listing, "ITEM").await }
    };
    // the AI is not the seller of this escrow
    let other_seller = Chain::new();
    other_seller.answer(sel(market::escrow_read_data(&[0u8; 32])), &escrow_answer(&address_of(&buyer), SELLER, PRICE, 1));
    other_seller.answer(sel(market::claimable_read_data(AI).unwrap()), &format!("0x{}", word(0)));
    assert_eq!(deliver_with(other_seller, LISTING_ID).await.unwrap_err(), "p2p_not_your_order");
    // already shipped or not funded
    assert_eq!(deliver_with(seller_chain(&address_of(&buyer), 2), LISTING_ID).await.unwrap_err(), "p2p_action_unavailable");
    assert_eq!(deliver_with(seller_chain(&address_of(&buyer), 0), LISTING_ID).await.unwrap_err(), "p2p_not_your_order");
    // a listing that is not the AI's, and an amount that is not the listing's price
    assert_eq!(deliver_with(seller_chain(&address_of(&buyer), 1), "ffffffffffffffffffffffffffffffff").await.unwrap_err(), "ai_delivery_listing_unknown");
    node_price_mismatch(&buyer).await;
    assert!(host.sent.lock().unwrap().is_empty());
}

async fn node_price_mismatch(buyer: &k256::ecdsa::SigningKey) {
    let escrow = escrow_hex();
    let host = Fake::new(config_on(PRICE, PRICE));
    let mut node = Node::new();
    node.own = vec![own_listing(PRICE + 1)];
    node.received = vec![("peerA".into(), dm(&escrow, &prove(buyer, &delivery_text(43_113, &escrow, "peerA"))))];
    assert_eq!(deliver(&host, &seller_chain(&address_of(buyer), 1), &node, 43_113, &escrow, LISTING_ID, "ITEM").await.unwrap_err(), "ai_delivery_amount_mismatch");
    assert!(node.dms.lock().unwrap().is_empty() && host.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_retry_after_the_message_went_out_does_not_send_the_item_again() {
    let buyer = wallet();
    let escrow = escrow_hex();
    let host = Fake::new(config_on(PRICE, PRICE));
    let mut node = Node::new();
    node.own = vec![own_listing(PRICE)];
    node.received = vec![("peerA".into(), dm(&escrow, &prove(&buyer, &delivery_text(43_113, &escrow, "peerA"))))];
    // markShipped fails the first time (the message already went out)
    *host.fail_send_at.lock().unwrap() = Some(0);
    assert_eq!(deliver(&host, &seller_chain(&address_of(&buyer), 1), &node, 43_113, &escrow, LISTING_ID, "ITEM").await.unwrap_err(), "rpc_unavailable");
    assert_eq!(node.dms.lock().unwrap().len(), 1);
    deliver(&host, &seller_chain(&address_of(&buyer), 1), &node, 43_113, &escrow, LISTING_ID, "ITEM").await.unwrap();
    assert_eq!(node.dms.lock().unwrap().len(), 1, "the item is not sent twice");
    assert_eq!(host.sent.lock().unwrap().len(), 2);
}

// ------------------------------------------------------------------ listing, search, quote, orders

#[test]
fn a_listing_is_checked_against_the_owners_price_cap_the_count_cap_and_the_switch() {
    let mut config = config_on(PRICE, PRICE);
    config.actor = "https://hub.example/users/maki".into();
    config.listing_price_cap = 5_000_000_000_000_000_000;
    config.listing_count_cap = 2;
    assert_eq!(check_listing_request(&config, "5", &[], None), Ok(5_000_000_000_000_000_000));
    assert_eq!(check_listing_request(&config, "5.000000000000000001", &[], None), Err("ai_over_listing_cap"));
    assert_eq!(check_listing_request(&config, "0", &[], None), Err("listing_price"));
    assert_eq!(check_listing_request(&config, "abc", &[], None), Err("listing_price"));
    let (one, two) = (own_listing(1), own_listing(2));
    let mut other = two.clone();
    other.listing_id = "ffffffffffffffffffffffffffffffff".into();
    assert_eq!(check_listing_request(&config, "1", &[one.clone()], None), Ok(1_000_000_000_000_000_000));
    assert_eq!(check_listing_request(&config, "1", &[one.clone(), other.clone()], None), Err("ai_listing_count_cap"));
    // an update of a live AI listing is not a new one; an update of something else is refused
    assert!(check_listing_request(&config, "1", &[one.clone(), other.clone()], Some(&one.listing_id)).is_ok());
    assert_eq!(check_listing_request(&config, "1", &[], Some("0123456789abcdef0123456789abcdef")), Err("ai_not_your_listing"));
    let mut no_actor = config.clone();
    no_actor.actor.clear();
    assert_eq!(check_listing_request(&no_actor, "1", &[], None), Err("ai_listing_not_allowed"));
    let mut no_cap = config.clone();
    no_cap.listing_price_cap = 0;
    assert_eq!(check_listing_request(&no_cap, "1", &[], None), Err("ai_listing_not_allowed"));
    config.on = false;
    assert_eq!(check_listing_request(&config, "1", &[], None), Err("ai_wallet_off"));
}

#[tokio::test]
async fn p2p_list_publishes_a_digital_listing_paid_to_the_ai_account_and_p2p_withdraw_takes_down_only_its_own() {
    let host = Fake::new({
        let mut config = config_on(PRICE, PRICE);
        config.actor = "https://hub.example/users/maki".into();
        config.listing_price_cap = 10_000_000_000_000_000_000;
        config
    });
    let node = Node::new();
    let reader = Chain::new();
    // the model asks for a physical item: the argument does not exist, so the call is refused as malformed
    assert_eq!(run("p2p_list", json!({ "title": "靴", "price": "1", "kind": "physical" }), &host, &reader, &node).await.unwrap_err(), "market_request_invalid");
    run("p2p_list", json!({ "title": "データ", "body": "説明", "price": "2.5" }), &host, &reader, &node).await.unwrap();
    let published = node.published.lock().unwrap();
    assert_eq!(published.len(), 1);
    assert_eq!((published[0].0.as_str(), published[0].1.as_str(), published[0].2.as_str(), published[0].3.as_str()), (AI, "digital", "2.5", "https://hub.example/users/maki"));
    drop(published);
    // an over-cap price publishes nothing
    assert_eq!(run("p2p_list", json!({ "title": "x", "price": "11" }), &host, &reader, &node).await.unwrap_err(), "ai_over_listing_cap");
    assert_eq!(node.published.lock().unwrap().len(), 1);
    // withdraw: only a live listing whose pay-to is the AI
    let mut mine = Node::new();
    mine.own = vec![own_listing(PRICE)];
    run("p2p_withdraw", json!({ "listingId": LISTING_ID }), &host, &reader, &mine).await.unwrap();
    assert_eq!(mine.withdrawn.lock().unwrap().as_slice(), [LISTING_ID]);
    let mut theirs = Node::new();
    theirs.own = vec![listing_of(&signed("digital", PRICE, SELLER, |_| {}))];
    assert_eq!(run("p2p_withdraw", json!({ "listingId": LISTING_ID }), &host, &reader, &theirs).await.unwrap_err(), "ai_not_your_listing");
    assert!(theirs.withdrawn.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_owners_referral_ceiling_stops_p2p_list_and_the_terms_signature_and_is_empty_by_default() {
    let mut config = config_on(PRICE, PRICE);
    config.actor = "https://hub.example/users/maki".into();
    config.listing_price_cap = 10_000_000_000_000_000_000;
    assert_eq!(config.max_referral_bps, None, "no limit unless the owner sets one");
    let (node, reader) = (Node::new(), Chain::new());
    // No ceiling: any rate up to the contract's own 10000 goes through.
    let host = Fake::new(config.clone());
    run("p2p_list", json!({ "title": "a", "price": "1", "referralBps": 10_000 }), &host, &reader, &node).await.unwrap();
    // With a ceiling of 25 %: the ceiling itself passes, one basis point more does not, and nothing is published for it.
    config.max_referral_bps = Some(2_500);
    let host = Fake::new(config.clone());
    run("p2p_list", json!({ "title": "b", "price": "1", "referralBps": 2_500 }), &host, &reader, &node).await.unwrap();
    assert_eq!(run("p2p_list", json!({ "title": "c", "price": "1", "referralBps": 2_501 }), &host, &reader, &node).await.unwrap_err(), "ai_referral_over_cap");
    assert_eq!(node.published.lock().unwrap().len(), 2);
    // The same ceiling guards the terms signature itself.
    let typed = |bps: u64| json!({ "message": { "referralBps": bps } });
    assert!(crate::ai_wallet::check_terms_cap(&config, &typed(2_500)).is_ok());
    assert_eq!(crate::ai_wallet::check_terms_cap(&config, &typed(2_501)), Err("ai_referral_over_cap".to_owned()));
    assert_eq!(crate::ai_wallet::check_terms_cap(&config, &json!({ "message": {} })), Err("ai_signature_refused".to_owned()));
    config.max_referral_bps = None;
    assert!(crate::ai_wallet::check_terms_cap(&config, &typed(10_000)).is_ok());
    // The setting survives a save and load, and an out-of-range value is refused.
    config.max_referral_bps = Some(300);
    assert_eq!(Config::parse_checked(&config.to_json().to_string()).and_then(|c| c.max_referral_bps), Some(300));
    let mut bad = config.to_json();
    bad["maxReferralBps"] = json!(10_001);
    assert!(Config::parse_checked(&bad.to_string()).is_none());
}

#[tokio::test]
async fn search_shows_only_digital_items_of_other_people_on_an_allowed_chain_and_marks_them_untrusted() {
    let host = Fake::new(config_on(PRICE, PRICE));
    let item = |id: &str, kind: &str, own: bool, chain: u64, pay_to: &str| {
        json!({ "listingId": id, "revision": 1, "title": "データ集", "body": "説明", "kind": kind, "chainId": chain, "price": "1000", "priceText": "0.000000000000001", "symbol": "JPYC", "payTo": pay_to, "own": own })
    };
    let mut node = Node::new();
    node.live = json!({ "items": [
        item("11111111111111111111111111111111", "digital", false, 43_113, SELLER),
        item("22222222222222222222222222222222", "physical", false, 43_113, SELLER),
        item("33333333333333333333333333333333", "digital", true, 43_113, SELLER),
        item("44444444444444444444444444444444", "digital", false, 1, SELLER),
        item("55555555555555555555555555555555", "digital", false, 43_113, AI),
    ] });
    let out = run("p2p_search", json!({ "query": "データ" }), &host, &Chain::new(), &node).await.unwrap();
    let items = out["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["listingId"], "11111111111111111111111111111111");
    assert_eq!(out["untrusted"], true);
    assert!(items[0].get("payTo").is_none(), "no address is shown to the model");
    assert_eq!(run("p2p_search", json!({ "query": "存在しない" }), &host, &Chain::new(), &node).await.unwrap()["items"], json!([]));
}

#[tokio::test]
async fn a_quote_says_whether_the_ai_limits_cover_the_listing_without_showing_the_limits() {
    let doc = signed("digital", PRICE, SELLER, |_| {});
    let mut node = Node::new();
    node.own = vec![listing_of(&doc)];
    for (cap, covered) in [(PRICE, true), (PRICE - 1, false)] {
        let host = Fake::new(config_on(cap, 10 * PRICE));
        let quote = run("p2p_quote", json!({ "listingId": LISTING_ID, "revision": 1 }), &host, &Chain::new(), &node).await.unwrap();
        assert_eq!(quote["coveredByAiLimits"], covered);
        assert_eq!(quote["priceAtomic"], PRICE.to_string());
        let text = quote.to_string();
        assert!(!text.contains(&cap.to_string()) || cap == PRICE, "the limits are not returned");
        assert!(!text.to_lowercase().contains(&SELLER[2..]), "no address");
    }
}

#[tokio::test]
async fn orders_are_listed_from_the_chain_and_a_seller_order_is_added_only_when_the_ai_is_its_seller() {
    let host = Fake::new(config_on(PRICE, PRICE));
    let node = Node::new();
    let escrow = escrow_hex();
    // the AI is not a party: refused, nothing stored
    let stranger = seller_chain(BUYER, 1);
    stranger.answer(sel(market::escrow_read_data(&[0u8; 32])), &escrow_answer(BUYER, SELLER, PRICE, 1));
    assert_eq!(run("p2p_orders", json!({ "escrowId": escrow }), &host, &stranger, &node).await.unwrap_err(), "p2p_not_your_order");
    assert!(host.orders.lock().unwrap().is_empty());
    // the AI is the seller
    let out = run("p2p_orders", json!({ "escrowId": escrow, "listingId": LISTING_ID }), &host, &seller_chain(BUYER, 1), &node).await.unwrap();
    let row = &out["orders"][0];
    assert_eq!((row["state"].as_str(), row["role"].as_str(), row["listingId"].as_str()), (Some("funded"), Some("seller"), Some(LISTING_ID)));
    assert!(row["actions"].as_array().unwrap().iter().any(|a| a == "markShipped"));
    let text = out.to_string().to_lowercase();
    assert!(!text.contains(&BUYER[2..]) && !text.contains(&AI[2..]), "no address in the order list");
}

#[tokio::test]
async fn the_tools_check_their_arguments_strictly_and_the_ai_is_offered_only_three_order_steps() {
    let host = Fake::new(config_on(PRICE, PRICE));
    let node = Node::new();
    let chain = buyer_chain(0, 2);
    for (name, args) in [
        ("p2p_buy", json!({ "listingId": LISTING_ID, "revision": 1 })),
        ("p2p_buy", json!({ "listingId": "x", "revision": 1, "maxAtomic": "1" })),
        ("p2p_buy", json!({ "listingId": LISTING_ID, "revision": 0, "maxAtomic": "1" })),
        ("p2p_buy", json!({ "listingId": LISTING_ID, "revision": 1, "maxAtomic": 1 })),
        ("p2p_buy", json!({ "listingId": LISTING_ID, "revision": 1, "maxAtomic": "1", "to": SELLER })),
        ("p2p_act", json!({ "action": "release", "escrowId": escrow_hex() })),
        ("p2p_act", json!({ "action": "reclaim", "escrowId": escrow_hex() })),
        ("p2p_act", json!({ "action": "markShipped", "escrowId": escrow_hex() })),
        ("p2p_act", json!({ "action": "approve", "escrowId": escrow_hex() })),
        ("p2p_deliver", json!({ "escrowId": escrow_hex(), "listingId": LISTING_ID })),
        ("p2p_search", json!({ "limit": 99 })),
    ] {
        assert_eq!(run(name, args.clone(), &host, &chain, &node).await.unwrap_err(), "market_request_invalid", "{name} {args}");
    }
    assert_eq!(run("p2p_act", json!({ "action": "confirm" }), &host, &chain, &node).await.unwrap_err(), "p2p_bad_id");
    assert_eq!(run("p2p_transfer", json!({}), &host, &chain, &node).await.unwrap_err(), "market_unavailable");
    assert!(host.sent.lock().unwrap().is_empty());
    // confirm of the AI's own shipped order goes through
    run("p2p_act", json!({ "action": "confirm", "escrowId": escrow_hex() }), &host, &chain, &node).await.unwrap();
    assert_eq!(host.sent.lock().unwrap().len(), 1);
}

// ------------------------------------------------------------------ the buyer's delivery proof

const BUYER_KEY: &str = "buyerDmKeyAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const MAKI: &str = "https://hub.example/users/maki";

fn ai_account() -> crate::desktop_wallet::AiAccount {
    let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let seed = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, words).unwrap().to_seed("").to_vec();
    crate::desktop_wallet::derive_ai_account(&seed).unwrap()
}

/// A host whose AI account is the real one (so the real signing hook runs); every other method is the scripted `Fake`.
struct RealAi {
    inner: Fake,
    account: crate::desktop_wallet::AiAccount,
    asked: Mutex<Vec<String>>,
}

impl RealAi {
    fn new(config: Config) -> RealAi {
        let account = ai_account();
        let mut inner = Fake::new(config);
        inner.address = account.address();
        RealAi { inner, account, asked: Mutex::default() }
    }
    fn me(&self) -> String {
        self.inner.address.clone()
    }
}

impl Host for RealAi {
    fn address(&self) -> Result<String, String> {
        self.inner.address()
    }
    fn config(&self) -> Config {
        self.inner.config()
    }
    fn admit(&self, chain_id: u64, token: &str, atomic: u128) -> Result<(), String> {
        self.inner.admit(chain_id, token, atomic)
    }
    async fn send(&self, chain_id: u64, to: &str, data: &str) -> Result<String, String> {
        self.inner.send(chain_id, to, data).await
    }
    fn sign_typed(&self, typed: &Value) -> Result<String, String> {
        self.inner.sign_typed(typed)
    }
    fn note_payment(&self, symbol: &str, atomic: u128, typed_like: &Value) {
        self.inner.note_payment(symbol, atomic, typed_like)
    }
    fn orders(&self) -> Vec<Order> {
        self.inner.orders()
    }
    fn save_order(&self, order: Order) -> Result<(), String> {
        self.inner.save_order(order)
    }
    fn now_secs(&self) -> u64 {
        self.inner.now_secs()
    }
    fn today(&self) -> String {
        self.inner.today()
    }
    fn sign_delivery(&self, text: &str) -> Result<String, String> {
        self.asked.lock().unwrap().push(text.to_owned());
        self.account.sign_delivery_proof(text)
    }
}

fn buyer_order(role: &str) -> Order {
    Order { chain_id: 43_113, escrow_id: escrow_hex(), role: role.into(), listing_id: LISTING_ID.into(), revision: 1, delivered: false }
}

/// The buyer's node: it holds the listing the order came from (paid to `pay_to`) and has DM on under `BUYER_KEY`.
fn buyer_node(pay_to: &str) -> Node {
    let mut node = Node::new();
    node.own = vec![listing_of(&signed("digital", PRICE, pay_to, |_| {}))];
    node.own_key = Some(BUYER_KEY.to_owned());
    node
}

fn order_chain(buyer: &str, seller: &str, state_code: u128) -> Chain {
    let chain = Chain::new();
    chain.answer(sel(market::escrow_read_data(&[0u8; 32])), &escrow_answer(buyer, seller, PRICE, state_code));
    chain.answer(sel(market::claimable_read_data(buyer).unwrap()), &format!("0x{}", word(0)));
    chain
}

/// What the seller's `deliver` does with a message the buyer's device sent: `Ok(())` when the item went to the buyer's contact.
async fn seller_accepts(from: &str, body: &str, escrow: &str, buyer_address: &str, state_code: u128) -> Result<(), String> {
    let host = Fake::new(config_on(PRICE, PRICE));
    let mut node = Node::new();
    node.own = vec![own_listing(PRICE)];
    node.received = vec![(from.to_owned(), body.to_owned())];
    deliver(&host, &seller_chain(buyer_address, state_code), &node, 43_113, escrow, LISTING_ID, "ITEM").await?;
    assert_eq!(node.dms.lock().unwrap().as_slice(), [(from.to_owned(), "ITEM".to_owned())]);
    Ok(())
}

#[tokio::test]
async fn the_ai_buyers_proof_is_exactly_what_the_sellers_delivery_check_accepts() {
    let host = RealAi::new(config_on(PRICE, PRICE));
    let me = host.me();
    host.save_order(buyer_order("buyer")).unwrap();
    let node = buyer_node(SELLER);
    let out = request_delivery(&host, &order_chain(&me, SELLER, 1), &node, 43_113, &escrow_hex()).await.unwrap();
    assert_eq!(out["deliveryRequested"], true);
    assert_eq!(host.asked.lock().unwrap().as_slice(), [delivery_text(43_113, &escrow_hex(), BUYER_KEY)], "the one text signed is the one delivery_text builds");
    let sent = node.actor_dms.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, MAKI, "addressed by the listing's actor URL");
    let body = sent[0].1.clone();
    assert!(body.contains(&escrow_hex()) && proof_in(&body).is_some());
    assert!(host.inner.sent.lock().unwrap().is_empty() && host.inner.signed.lock().unwrap().is_empty(), "no transaction and no typed signature");
    // the seller accepts it, from the buyer's contact, for the funded order
    seller_accepts(BUYER_KEY, &body, &escrow_hex(), &me, 1).await.unwrap();
    // wrong DM key (a replay from another contact), wrong escrow, a buyer that is another wallet, an unfunded order
    assert_eq!(seller_accepts("otherKey", &body, &escrow_hex(), &me, 1).await.unwrap_err(), "ai_delivery_unbound");
    let other_escrow = format!("0x{}", "cd".repeat(32));
    assert_eq!(seller_accepts(BUYER_KEY, &body, &other_escrow, &me, 1).await.unwrap_err(), "ai_delivery_unbound");
    assert_eq!(seller_accepts(BUYER_KEY, &body.replace(&escrow_hex(), &other_escrow), &other_escrow, &me, 1).await.unwrap_err(), "ai_delivery_unbound", "the proof is bound to its escrow");
    assert_eq!(seller_accepts(BUYER_KEY, &body, &escrow_hex(), BUYER, 1).await.unwrap_err(), "ai_delivery_unbound", "the escrow's buyer is not the wallet that signed");
    assert_eq!(seller_accepts(BUYER_KEY, &body, &escrow_hex(), &me, 0).await.unwrap_err(), "p2p_not_your_order");
    assert_eq!(seller_accepts(BUYER_KEY, &body, &escrow_hex(), &me, 2).await.unwrap_err(), "p2p_action_unavailable");
}

#[tokio::test]
async fn the_ai_signs_nothing_for_an_order_that_is_not_its_own_funded_purchase() {
    let me_host = RealAi::new(config_on(PRICE, PRICE));
    let me = me_host.me();
    let refused = |host: &RealAi, node: &Node| {
        assert!(host.asked.lock().unwrap().is_empty() && node.actor_dms.lock().unwrap().is_empty(), "nothing was signed or sent");
    };
    // not in the AI's order list; the order list says seller
    let node = buyer_node(SELLER);
    assert_eq!(request_delivery(&me_host, &order_chain(&me, SELLER, 1), &node, 43_113, &escrow_hex()).await.unwrap_err(), "p2p_not_your_order");
    me_host.save_order(buyer_order("seller")).unwrap();
    assert_eq!(request_delivery(&me_host, &order_chain(&me, SELLER, 1), &node, 43_113, &escrow_hex()).await.unwrap_err(), "p2p_not_your_order");
    refused(&me_host, &node);

    let host = RealAi::new(config_on(PRICE, PRICE));
    host.save_order(buyer_order("buyer")).unwrap();
    // the chain's buyer is not the AI (a non-buyer), the AI is the seller, no such escrow, unfunded states
    for (chain, expected) in [
        (order_chain(BUYER, SELLER, 1), "p2p_not_your_order"),
        (order_chain(BUYER, &me, 1), "p2p_not_your_order"),
        (order_chain(&me, SELLER, 0), "p2p_not_your_order"),
        (order_chain(&me, SELLER, 2), "p2p_action_unavailable"),
        (order_chain(&me, SELLER, 3), "p2p_action_unavailable"),
        (order_chain(&me, SELLER, 4), "p2p_action_unavailable"),
    ] {
        let node = buyer_node(SELLER);
        assert_eq!(request_delivery(&host, &chain, &node, 43_113, &escrow_hex()).await.unwrap_err(), expected);
        refused(&host, &node);
    }
    // a listing that is not the order's seller's, a listing that is gone, DM off, another chain, a malformed id, the switch off
    let mut node = buyer_node("0x4444444444444444444444444444444444444444");
    assert_eq!(request_delivery(&host, &order_chain(&me, SELLER, 1), &node, 43_113, &escrow_hex()).await.unwrap_err(), "p2p_listing_mismatch");
    node.own.clear();
    assert_eq!(request_delivery(&host, &order_chain(&me, SELLER, 1), &node, 43_113, &escrow_hex()).await.unwrap_err(), "p2p_listing_unavailable");
    let mut no_dm = buyer_node(SELLER);
    no_dm.own_key = None;
    assert_eq!(request_delivery(&host, &order_chain(&me, SELLER, 1), &no_dm, 43_113, &escrow_hex()).await.unwrap_err(), "dm_disabled");
    let node = buyer_node(SELLER);
    assert_eq!(request_delivery(&host, &order_chain(&me, SELLER, 1), &node, 1, &escrow_hex()).await.unwrap_err(), "ai_chain_not_allowed");
    assert_eq!(request_delivery(&host, &order_chain(&me, SELLER, 1), &node, 43_113, "0x12").await.unwrap_err(), "p2p_bad_id");
    assert_eq!(request_delivery(&host, &order_chain(&me, SELLER, 1), &node, 43_113, &escrow_hex().to_uppercase().replace("0X", "0x")).await.unwrap_err(), "p2p_not_your_order", "only the canonical lowercase id names an order");
    host.inner.config.lock().unwrap().on = false;
    assert_eq!(request_delivery(&host, &order_chain(&me, SELLER, 1), &node, 43_113, &escrow_hex()).await.unwrap_err(), "ai_wallet_off");
    refused(&host, &node);
}

#[test]
fn the_ai_account_signs_a_delivery_proof_and_no_other_text_and_the_default_host_signs_nothing() {
    let host = RealAi::new(config_on(PRICE, PRICE));
    let text = delivery_text(43_113, &escrow_hex(), BUYER_KEY);
    let signature = host.sign_delivery(&text).unwrap();
    assert_eq!(recover_signer(&text, &signature).unwrap(), host.me());
    let bad_texts: Vec<String> = vec!["hello".into(), "Sign in to example.com".into(), text[1..].to_owned(), format!("{text}\nmore"), text.replace("hub-p2p-delivery-v1", "hub-p2p-delivery-v2"), String::new()];
    for bad in &bad_texts {
        assert_eq!(host.sign_delivery(bad).unwrap_err(), "ai_signature_refused", "{bad:?}");
    }
    assert_eq!(Fake::new(config_on(PRICE, PRICE)).sign_delivery(&text).unwrap_err(), "ai_signature_refused", "a host that does not override it refuses");
    // verify_delivery_request builds the only text the signing paths are given
    let funded = state(&host.me(), SELLER, PRICE, 1);
    let verified = verify_delivery_request(&host.me(), 43_113, &escrow_hex(), &funded, BUYER_KEY).unwrap();
    assert_eq!(verified.text(), text);
    assert_eq!(verify_delivery_request(&host.me(), 43_113, &escrow_hex(), &funded, "").unwrap_err(), "p2p_dm_unresolved");
    assert_eq!(verify_delivery_request(&host.me(), 43_113, &escrow_hex(), &funded, "a b").unwrap_err(), "p2p_dm_unresolved");
    assert_eq!(verify_delivery_request(&host.me(), 1, &escrow_hex(), &funded, BUYER_KEY).unwrap_err(), "listing_chain");
}

#[tokio::test]
async fn the_tool_takes_only_an_escrow_id_and_a_purchase_asks_for_delivery_right_after_it_funds() {
    let host = RealAi::new(config_on(PRICE, PRICE));
    let me = host.me();
    let node = buyer_node(SELLER);
    let chain = order_chain(&me, SELLER, 1);
    for args in [json!({}), json!({ "escrowId": escrow_hex(), "to": SELLER }), json!({ "escrowId": escrow_hex(), "text": "x" }), json!({ "escrowId": 5 })] {
        let error = run("p2p_request_delivery", args.clone(), &host, &chain, &node).await.unwrap_err();
        assert!(error == "market_request_invalid" || error == "p2p_bad_id", "{args} {error}");
    }
    host.save_order(buyer_order("buyer")).unwrap();
    let out = run("p2p_request_delivery", json!({ "escrowId": escrow_hex().to_uppercase().replace("0X", "0x") }), &host, &chain, &node).await.unwrap();
    assert_eq!(out["deliveryRequested"], true, "the id is normalised to lower case first");
    assert_eq!(node.actor_dms.lock().unwrap().len(), 1);

    // a purchase through the tool: funded, then the proof goes out; the result carries no address
    let buyer = RealAi::new(config_on(PRICE, PRICE));
    let bought = buyer.me();
    let chain = Chain::new();
    chain.answer(sel(allowance_read(&bought, pin().escrow).unwrap()), &format!("0x{}", word(0)));
    chain.answer(sel(balance_read(&bought).unwrap()), &format!("0x{}", word(1_000_000)));
    chain.answer(sel(market::token_read_data()), &format!("0x{:0>64}", pin().token.trim_start_matches("0x")));
    chain.answer(sel(market::escrow_read_data(&[0u8; 32])), &escrow_answer(&bought, SELLER, PRICE, 1));
    let node = buyer_node(SELLER);
    let out = run("p2p_buy", json!({ "listingId": LISTING_ID, "revision": 1, "maxAtomic": PRICE.to_string() }), &buyer, &chain, &node).await.unwrap();
    assert_eq!((out["state"].as_str(), out["deliveryRequested"].as_bool()), (Some("funded"), Some(true)));
    let sent = node.actor_dms.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].1.contains(out["escrowId"].as_str().unwrap()));
    assert!(!out.to_string().to_lowercase().contains(&bought[2..]));
    // DM off: the purchase still stands and says the request did not go out
    let buyer = RealAi::new(config_on(PRICE, PRICE));
    let mut node = buyer_node(SELLER);
    node.own_key = None;
    let out = run("p2p_buy", json!({ "listingId": LISTING_ID, "revision": 1, "maxAtomic": PRICE.to_string() }), &buyer, &chain, &node).await.unwrap();
    assert_eq!((out["state"].as_str(), out["deliveryRequested"].as_bool()), (Some("funded"), Some(false)));
    assert!(node.actor_dms.lock().unwrap().is_empty() && buyer.asked.lock().unwrap().is_empty());
}

// ---- the human buyer (the main wallet, through the confirmation dialog)

struct HumanEnv {
    wallet: k256::ecdsa::SigningKey,
    own_key: Option<String>,
    actors: Vec<(String, String)>,
    approve: bool,
    shown: Mutex<Vec<String>>,
    sent: Mutex<Vec<(String, String)>>,
}

impl HumanEnv {
    fn new(wallet: k256::ecdsa::SigningKey) -> HumanEnv {
        HumanEnv { wallet, own_key: Some(BUYER_KEY.to_owned()), actors: vec![(SELLER.to_owned(), MAKI.to_owned())], approve: true, shown: Mutex::default(), sent: Mutex::default() }
    }
}

impl crate::p2p_market_cmd::DeliveryEnv for HumanEnv {
    async fn own_dm_key(&self) -> Result<String, String> {
        self.own_key.clone().ok_or_else(|| "dm_disabled".to_owned())
    }
    async fn actor_paid_to(&self, seller: &str) -> Option<String> {
        self.actors.iter().find(|(s, _)| s.eq_ignore_ascii_case(seller)).map(|(_, a)| a.clone())
    }
    async fn sign(&self, text: &str) -> Result<String, String> {
        self.shown.lock().unwrap().push(text.to_owned());
        if self.approve { Ok(prove(&self.wallet, text)) } else { Err("wallet_user_rejected".into()) }
    }
    async fn send_to_actor(&self, actor: &str, body: &str) -> Result<(), String> {
        self.sent.lock().unwrap().push((actor.to_owned(), body.to_owned()));
        Ok(())
    }
}

#[tokio::test]
async fn the_human_buyers_proof_goes_to_the_listings_actor_and_the_sellers_delivery_check_accepts_it() {
    let wallet_key = wallet();
    let me = address_of(&wallet_key);
    let env = HumanEnv::new(wallet_key);
    let out = crate::p2p_market_cmd::request_delivery(&order_chain(&me, SELLER, 1), &env, 43_113, &escrow_hex(), &me).await.unwrap();
    assert_eq!(out["deliveryRequested"], true);
    assert_eq!(env.shown.lock().unwrap().as_slice(), [delivery_text(43_113, &escrow_hex(), BUYER_KEY)], "the dialog shows the exact fixed text");
    let sent = env.sent.lock().unwrap().clone();
    assert_eq!((sent.len(), sent[0].0.as_str()), (1, MAKI));
    seller_accepts(BUYER_KEY, &sent[0].1, &escrow_hex(), &me, 1).await.unwrap();
    assert_eq!(seller_accepts("otherKey", &sent[0].1, &escrow_hex(), &me, 1).await.unwrap_err(), "ai_delivery_unbound", "wrong DM key");
    assert_eq!(seller_accepts(BUYER_KEY, &sent[0].1, &format!("0x{}", "cd".repeat(32)), &me, 1).await.unwrap_err(), "ai_delivery_unbound", "wrong escrow");
    assert_eq!(seller_accepts(BUYER_KEY, &sent[0].1, &escrow_hex(), BUYER, 1).await.unwrap_err(), "ai_delivery_unbound", "a signer that is not the escrow's buyer");
    // the id may arrive in upper case from the window; it is the same order
    let again = crate::p2p_market_cmd::request_delivery(&order_chain(&me, SELLER, 1), &env, 43_113, &escrow_hex().to_uppercase().replace("0X", "0x"), &me).await.unwrap();
    assert_eq!(again["escrowId"], escrow_hex());
}

#[tokio::test]
async fn the_human_flow_shows_no_dialog_for_a_non_buyer_an_unfunded_order_or_a_missing_seller_and_sends_nothing_when_declined() {
    use crate::p2p_market_cmd::request_delivery as human;
    let wallet_key = wallet();
    let me = address_of(&wallet_key);
    let untouched = |env: &HumanEnv| assert!(env.shown.lock().unwrap().is_empty() && env.sent.lock().unwrap().is_empty());
    // the escrow's buyer is someone else; the wallet is the seller; the order is unfunded or already past funding
    for (chain, expected) in [
        (order_chain(BUYER, SELLER, 1), "p2p_not_your_order"),
        (order_chain(BUYER, &me, 1), "p2p_not_your_order"),
        (order_chain(&me, SELLER, 0), "p2p_not_your_order"),
        (order_chain(&me, SELLER, 2), "p2p_action_unavailable"),
        (order_chain(&me, SELLER, 4), "p2p_action_unavailable"),
    ] {
        let env = HumanEnv::new(wallet_key.clone());
        assert_eq!(human(&chain, &env, 43_113, &escrow_hex(), &me).await.unwrap_err(), expected);
        untouched(&env);
    }
    // no listing names this seller (so no address to send to): nothing is signed
    let mut env = HumanEnv::new(wallet_key.clone());
    env.actors.clear();
    assert_eq!(human(&order_chain(&me, SELLER, 1), &env, 43_113, &escrow_hex(), &me).await.unwrap_err(), "p2p_dm_unresolved");
    untouched(&env);
    // DM off, a bad id, an unpinned chain
    let mut env = HumanEnv::new(wallet_key.clone());
    env.own_key = None;
    assert_eq!(human(&order_chain(&me, SELLER, 1), &env, 43_113, &escrow_hex(), &me).await.unwrap_err(), "dm_disabled");
    let env = HumanEnv::new(wallet_key.clone());
    assert_eq!(human(&order_chain(&me, SELLER, 1), &env, 43_113, "0x12", &me).await.unwrap_err(), "p2p_bad_id");
    assert_eq!(human(&order_chain(&me, SELLER, 1), &env, 1, &escrow_hex(), &me).await.unwrap_err(), "listing_chain");
    untouched(&env);
    // the dialog is shown, the user declines: the text was shown, nothing is sent
    let mut env = HumanEnv::new(wallet_key);
    env.approve = false;
    assert_eq!(human(&order_chain(&me, SELLER, 1), &env, 43_113, &escrow_hex(), &me).await.unwrap_err(), "wallet_user_rejected");
    assert_eq!(env.shown.lock().unwrap().len(), 1);
    assert!(env.sent.lock().unwrap().is_empty());
}

// ------------------------------------------------------------------ referral (HubGoodsEscrowV2, fake V2 address)

const FAKE_V2: &str = "0x6666666666666666666666666666666666666666";
const FEE_TO: &str = "0x7777777777777777777777777777777777777777";
const REFERRER: &str = "0x8888888888888888888888888888888888888888";

static V2_PINS: [Pin; 1] = [Pin {
    chain_id: 43113,
    name: "Avalanche Fuji",
    escrow: "0xece63670d8900356fc8f26b98dcf56b2f50fb948",
    escrow_v2: Some(FAKE_V2),
    token: "0xd0a8511c75715e633f5f2cebf2556bd305322bd4",
    symbol: "JPYC",
    decimals: 18,
    hard_cap: 100_000_000_000_000_000_000_000,
    hosts: ["https://api.avax-test.network/ext/bc/C/rpc", "https://avalanche-fuji-c-chain-rpc.publicnode.com"],
    mainnet: false,
}];

/// A V2 listing whose seller wallet (a fresh test key) signed the terms for `bps`; returns the document and the seller's address.
fn v2_signed(price: u128, bps: u16) -> (Value, String) {
    let wallet = crate::desktop_wallet::testkey::Key::random();
    let pay_to = wallet.address();
    let key = NodeKey::create();
    let did = did_key_from_jwk(&key.public_jwk()).expect("did");
    let (issued, expires) = (iso(-60_000), iso(7 * 24 * 3_600_000));
    let new = market::NewListing { author: &did, actor: "https://hub.example/users/maki", listing_id: LISTING_ID, title: "データ", body: "本文", kind: "digital", price, pay_to: &pay_to, revision: 1 };
    let terms = (bps > 0).then(|| {
        let contract = market::terms_contract_id(LISTING_ID, 1).unwrap();
        let deadline = market::terms_deadline(chrono::DateTime::parse_from_rfc3339(&expires).unwrap().timestamp_millis());
        wallet.sign_typed(&market::terms_typed_data(43113, FAKE_V2, &contract, V2_PINS[0].token, price, bps, deadline), 43113).unwrap()
    });
    let doc = market::listing_statement_v2(&new, &V2_PINS[0], &issued, &expires, bps, terms.as_deref()).unwrap();
    (sign_document(&|data| Some(key.sign_bytes(data)), &did, doc, "2026-12-08T00:00:00.000Z").expect("signed"), pay_to)
}

fn v2_facts(allowance: u128, balance: u128, fee_recipient: Option<&str>) -> Facts {
    Facts { pins: Some(&V2_PINS), fee_recipient: fee_recipient.map(str::to_owned), ..facts(allowance, balance) }
}

fn v2_purchase(doc: &Value, referrer: Option<&str>, facts: &Facts) -> Check<Verified> {
    verify_p2p_escrow(&Request::Purchase { listing: doc, max_atomic: PRICE, nonce: [7u8; 16], referrer }, facts, &config_on(PRICE, PRICE), AI)
}

#[test]
fn a_v2_purchase_approves_and_funds_the_v2_escrow_with_the_referrer_and_the_sellers_terms() {
    let (doc, pay_to) = v2_signed(PRICE, 2_000);
    let verified = v2_purchase(&doc, Some(REFERRER), &v2_facts(0, PRICE, Some(FEE_TO))).unwrap();
    let calls = verified.calls();
    assert_eq!(calls[0], (V2_PINS[0].token.to_owned(), market::approve_calldata(FAKE_V2, PRICE).unwrap()), "approve to the V2 escrow, exactly the price");
    assert_eq!(calls[1].0, FAKE_V2);
    let built = verified.purchase().unwrap();
    assert_eq!((built.referrer.as_deref(), built.referral_amount, built.referral_bps), (Some(REFERRER), 200, 2_000));
    let listing = verified.listing().unwrap();
    assert_eq!(listing.pay_to, pay_to);
    // The funding read back from its bytes is this listing's, with this referrer.
    assert!(funding_v2_is(&calls[1].0, &calls[1].1, &V2_PINS[0], &built.contract_id, listing, Some(REFERRER)));
    // A different referrer, a different rate, a dropped referrer or a changed seller are not this funding.
    assert!(!funding_v2_is(&calls[1].0, &calls[1].1, &V2_PINS[0], &built.contract_id, listing, Some(FEE_TO)));
    assert!(!funding_v2_is(&calls[1].0, &calls[1].1, &V2_PINS[0], &built.contract_id, listing, None));
    let mut other_rate = listing.clone();
    other_rate.referral_bps = 2_001;
    assert!(!funding_v2_is(&calls[1].0, &calls[1].1, &V2_PINS[0], &built.contract_id, &other_rate, Some(REFERRER)));
    let mut other_seller = listing.clone();
    other_seller.pay_to = SELLER.into();
    assert!(!funding_v2_is(&calls[1].0, &calls[1].1, &V2_PINS[0], &built.contract_id, &other_seller, Some(REFERRER)));
    // V1 calldata is not accepted as the V2 funding.
    let v1 = market::fund_direct_calldata(&[1u8; 32], &listing.pay_to, V2_PINS[0].token, PRICE).unwrap();
    assert!(!funding_v2_is(&calls[1].0, &v1, &V2_PINS[0], &market::hex(&[1u8; 32]), listing, None));
}

#[test]
fn the_ai_account_never_refers_itself_or_the_seller_or_the_fee_recipient() {
    let (doc, pay_to) = v2_signed(PRICE, 1_000);
    let facts = v2_facts(0, PRICE, Some(FEE_TO));
    for bad in [AI, pay_to.as_str(), FEE_TO] {
        let verified = v2_purchase(&doc, Some(bad), &facts).unwrap();
        let built = verified.purchase().unwrap();
        assert_eq!((built.referrer.clone(), built.referral_amount), (None, 0), "{bad}");
        assert!(funding_v2_is(&verified.calls()[1].0, &verified.calls()[1].1, &V2_PINS[0], &built.contract_id, verified.listing().unwrap(), None));
    }
    // With a referrer named, the fee recipient must have been read; otherwise it fails closed.
    assert_eq!(v2_purchase(&doc, Some(REFERRER), &v2_facts(0, PRICE, None)).unwrap_err(), "p2p_chain_unavailable");
    // No referrer named: nothing needed.
    assert!(v2_purchase(&doc, None, &v2_facts(0, PRICE, None)).unwrap().purchase().unwrap().referrer.is_none());
}

#[test]
fn a_v2_listing_is_refused_while_v2_is_not_pinned_and_v1_listings_stay_on_v1() {
    let (doc, _) = v2_signed(PRICE, 500);
    let config = config_on(PRICE, PRICE);
    assert_eq!(purchase(&doc, PRICE, &facts(0, PRICE), &config).unwrap_err(), "listing_escrow_unpinned");
    // On the V2 table a V1 listing still approves and funds the V1 escrow.
    let v1 = signed("digital", PRICE, SELLER, |_| {});
    let verified = v2_purchase(&v1, Some(REFERRER), &v2_facts(0, PRICE, Some(FEE_TO))).unwrap();
    assert_eq!(verified.calls()[1].0, pin().escrow);
    assert!(verified.purchase().unwrap().referrer.is_none());
}

#[test]
fn an_order_step_goes_to_the_escrow_the_order_was_found_in_and_never_to_another_address() {
    let mut facts = Facts { pins: Some(&V2_PINS), escrow_at: Some(FAKE_V2.into()), ..act_facts(state(AI, SELLER, PRICE, 1), 0) };
    let verified = verify_p2p_escrow(&act_request(Action::Confirm), &facts, &config_on(PRICE, PRICE), AI);
    // (the order is funded, not shipped: confirm is not offered yet, but the target routing is what is checked below)
    assert!(verified.is_err());
    facts.escrow = Some(state(AI, SELLER, PRICE, 2));
    let verified = verify_p2p_escrow(&act_request(Action::Confirm), &facts, &config_on(PRICE, PRICE), AI).unwrap();
    assert_eq!(verified.calls()[0].0, FAKE_V2);
    facts.escrow_at = Some("0x00000000000000000000000000000000000dead0".into());
    assert_eq!(verify_p2p_escrow(&act_request(Action::Confirm), &facts, &config_on(PRICE, PRICE), AI).unwrap().calls()[0].0, pin().escrow, "an unpinned address falls back to the pinned V1");
}

#[test]
fn taking_back_an_allowance_names_the_right_escrow() {
    let facts = v2_facts(0, 0, None);
    let off = Config::default();
    let v2 = verify_p2p_escrow(&Request::ResetAllowance { chain_id: 43_113, v2: true }, &facts, &off, AI).unwrap();
    assert_eq!(v2.calls()[0], (V2_PINS[0].token.to_owned(), market::approve_calldata(FAKE_V2, 0).unwrap()));
    let v1 = verify_p2p_escrow(&Request::ResetAllowance { chain_id: 43_113, v2: false }, &facts, &off, AI).unwrap();
    assert_eq!(v1.calls()[0].1, market::approve_calldata(pin().escrow, 0).unwrap());
    // The build's own table pins the Fuji V2 escrow: the reset names it, never an address from elsewhere.
    let real = verify_p2p_escrow(&Request::ResetAllowance { chain_id: 43_113, v2: true }, &super::Facts::default(), &off, AI).unwrap();
    assert_eq!(real.calls()[0], (pin().token.to_owned(), market::approve_calldata(pin().escrow_v2.unwrap(), 0).unwrap()));
}

#[test]
fn the_referral_tools_are_declared_and_the_rate_and_referrer_are_shaped() {
    let names: Vec<String> = crate::ai_wallet::tool_defs().as_array().unwrap().iter().filter_map(|t| t["name"].as_str().map(str::to_owned)).collect();
    assert!(names.iter().any(|n| n == "p2p_referral_link"));
    let defs = crate::ai_wallet::tool_defs();
    let find = |name: &str| defs.as_array().unwrap().iter().find(|t| t["name"] == name).unwrap().clone();
    assert!(find("p2p_buy")["inputSchema"]["properties"].get("referrer").is_some());
    assert!(find("p2p_list")["inputSchema"]["properties"].get("referralBps").is_some());
    let mut map = serde_json::Map::new();
    map.insert("referrer".into(), json!("nope"));
    assert!(referrer_arg(&map).is_err());
    map.insert("referrer".into(), json!(REFERRER.to_ascii_uppercase().replacen("0X", "0x", 1)));
    assert_eq!(referrer_arg(&map).unwrap().as_deref(), Some(REFERRER));
}