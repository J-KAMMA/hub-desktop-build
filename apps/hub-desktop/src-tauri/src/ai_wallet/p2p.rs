//! `verify_p2p_escrow` and the P2P tools of the AI wallet (docs/hub-ai-economy/DESIGN.md, "Signing path (verify_p2p_escrow)").
//!
//! The AI account signs a P2P call only as a [`Verified`], and a `Verified` is built only by [`verify_p2p_escrow`], like
//! `agent_shop::verify_purchase` builds a `VerifiedPurchase`. The checks, in the order they run:
//! * the switch is on and the chain is one the AI may use (Fuji), and the chain's escrow and token are the build's pins
//!   (`p2p_market::PINS`, never a value from a listing, a window or a message);
//! * a purchase: the listing document is verified again (root-key signature, closed shape, pins, expiry), it is a digital item, it is
//!   not the AI's own, the price is exactly the listing's and at most what the caller allowed, the AI holds the price, no AI
//!   allowance to the escrow is outstanding, and the caps cover it;
//! * `confirm`, `markShipped`, `refundBySeller`, `withdraw`: the order belongs to the AI account in the right role and the contract
//!   would accept the call now; both facts come from reads that two public RPC hosts agreed on;
//! * `release` and `reclaim` are not offered to the AI at all.
//! The `approve` and its `fundDirect` count once against the caps. If `fundDirect` does not follow its `approve`, the allowance is
//! reset to 0 before anything else; a new purchase never starts while a non-zero AI allowance to the escrow is outstanding.
//!
//! Nothing here logs. Results are text for the model and carry no address, key or signature.

use serde_json::{json, Map, Value};

use super::{chain_allowed, Config, Host, Order};
use crate::agent_chain_check::ChainReader;
use crate::p2p_market::{self as market, Action, EscrowState, Listing, Pin};
use crate::p2p_market_cmd::{read_claimable, read_escrow, read_two};

type Check<T> = Result<T, &'static str>;

// ------------------------------------------------------------------ small chain helpers

fn call_data(signature: &str, words: &[[u8; 32]]) -> String {
    let mut out = market::keccak(signature.as_bytes())[..4].to_vec();
    for word in words {
        out.extend_from_slice(word);
    }
    market::hex(&out)
}

fn address_word(address: &str) -> Option<[u8; 32]> {
    let bytes = market::address_bytes(address)?;
    let mut word = [0u8; 32];
    word[12..].copy_from_slice(&bytes);
    Some(word)
}

fn bytes_of(data: &str) -> Option<Vec<u8>> {
    let body = data.strip_prefix("0x")?;
    if body.len() % 2 != 0 || !body.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..body.len() / 2).map(|i| u8::from_str_radix(&body[2 * i..2 * i + 2], 16).ok()).collect()
}

fn allowance_read(owner: &str, spender: &str) -> Option<String> {
    Some(call_data("allowance(address,address)", &[address_word(owner)?, address_word(spender)?]))
}

fn balance_read(owner: &str) -> Option<String> {
    Some(call_data("balanceOf(address)", &[address_word(owner)?]))
}

fn pin_of(chain_id: u64) -> Check<&'static Pin> {
    pin_of_in(market::all_pins(), chain_id)
}

/// The same, over a given pin table (tests pass one with a fake V2 address; the device always passes the build's table).
fn pin_of_in(pins: &'static [Pin], chain_id: u64) -> Check<&'static Pin> {
    if !chain_allowed(chain_id) {
        return Err("ai_chain_not_allowed");
    }
    market::pin_in(pins, chain_id).ok_or("listing_chain")
}

// ------------------------------------------------------------------ the facts a verification rests on

/// What the chain and the clock said, gathered before verification. Every chain fact comes from [`read_two`] (two public RPC hosts
/// that agree on the chain id and the answer); a fact that could not be read is `None` and refuses.
#[derive(Debug, Default, Clone)]
pub struct Facts {
    today: String,
    now_secs: u64,
    now_ms: i64,
    allowance: Option<u128>,
    balance: Option<u128>,
    escrow: Option<EscrowState>,
    claimable: Option<u128>,
    /// The pin table to verify against (`None`: the build's `PINS`). Tests set one with a fake V2 address.
    pub pins: Option<&'static [Pin]>,
    /// The pinned escrow (V1 or V2) an order was located at, for `Act`.
    pub escrow_at: Option<String>,
    /// A purchase through a referrer: the V2 escrow's `feeRecipient()` (the referrer may not be it), read on two hosts.
    pub fee_recipient: Option<String>,
}

async fn read_token_uint<R: ChainReader>(reader: &R, pin: &Pin, data: Option<String>) -> Check<u128> {
    market::parse_uint(&read_two(reader, pin, pin.token, &data.ok_or("p2p_bad_address")?).await?)
}

/// The AI account's allowance to the pinned (V1) escrow, on two agreeing hosts.
pub async fn read_allowance<R: ChainReader>(reader: &R, pin: &Pin, ai: &str) -> Check<u128> {
    read_allowance_to(reader, pin, ai, pin.escrow).await
}

/// The AI account's allowance to `spender` (a pinned V1 or V2 escrow), on two agreeing hosts.
pub async fn read_allowance_to<R: ChainReader>(reader: &R, pin: &Pin, ai: &str, spender: &str) -> Check<u128> {
    read_token_uint(reader, pin, allowance_read(ai, spender)).await
}

fn facts_base<H: Host>(host: &H) -> Facts {
    let now_secs = host.now_secs();
    Facts { today: host.today(), now_secs, now_ms: i64::try_from(now_secs).unwrap_or(0).saturating_mul(1000), pins: Some(host.pins()), ..Facts::default() }
}

/// The escrow (V1 or V2) a listing's purchase goes to: its version decides, from the pin table.
fn escrow_of_listing(pin: &Pin, listing: &Listing) -> Check<&'static str> {
    if listing.version == 2 { pin.escrow_v2.ok_or("listing_escrow_unpinned") } else { Ok(pin.escrow) }
}

async fn gather_purchase<H: Host, R: ChainReader>(host: &H, reader: &R, pin: &Pin, ai: &str, listing: &Listing, referrer: Option<&str>) -> Check<Facts> {
    let mut facts = facts_base(host);
    let escrow = escrow_of_listing(pin, listing)?;
    facts.allowance = Some(read_allowance_to(reader, pin, ai, escrow).await?);
    facts.balance = Some(read_token_uint(reader, pin, balance_read(ai)).await?);
    if referrer.is_some() && listing.version == 2 && listing.referral_bps > 0 {
        facts.fee_recipient = Some(crate::p2p_market_cmd::read_fee_recipient(reader, pin, escrow).await?);
    }
    Ok(facts)
}

async fn gather_act<H: Host, R: ChainReader>(host: &H, reader: &R, pin: &Pin, ai: &str, action: Action, escrow_id: &[u8; 32]) -> Check<Facts> {
    let mut facts = facts_base(host);
    // A withdraw names the escrow the order was in (V1 or V2) when it has an id; otherwise it pays out of the V1 escrow.
    let (at, state) = if action != Action::Withdraw || *escrow_id != [0u8; 32] {
        let (at, state) = crate::p2p_market_cmd::locate_escrow(reader, pin, escrow_id).await?;
        (at, Some(state))
    } else {
        (pin.escrow, None)
    };
    facts.escrow = if action == Action::Withdraw { None } else { state };
    facts.escrow_at = Some(at.to_owned());
    facts.claimable = Some(crate::p2p_market_cmd::read_claimable_at(reader, pin, at, ai).await?);
    Ok(facts)
}

// ------------------------------------------------------------------ verify_p2p_escrow

pub enum Request<'a> {
    /// `approve` for exactly the price, then `fundDirect`, for the signed listing document.
    /// `referrer` is a referral address the caller (the user or a link they gave) named; the listing's own rate applies to it.
    Purchase { listing: &'a Value, max_atomic: u128, nonce: [u8; 16], referrer: Option<&'a str> },
    /// A step of an order the AI is a party to (`confirm`, `markShipped`, `refundBySeller`, `withdraw`).
    Act { chain_id: u64, action: Action, escrow_id: [u8; 32] },
    /// `approve(escrow, 0)`: takes back an allowance a purchase left behind (`v2`: the V2 escrow's).
    ResetAllowance { chain_id: u64, v2: bool },
}

/// A checked call sequence. It can only be built by [`verify_p2p_escrow`]; the signing paths accept nothing else.
#[derive(Debug, Clone)]
pub struct Verified {
    chain_id: u64,
    /// (to, calldata), every `to` a pinned address, every value 0.
    calls: Vec<(String, String)>,
    /// A purchase: the token and the amount that count once against the caps.
    count: Option<(String, u128)>,
    /// A purchase: the escrow id that the funding must produce, the seller and the amount it must show.
    expect: Option<(String, String, u128)>,
    listing: Option<Listing>,
    /// A purchase: what was built (the referrer and amount the funding must read back as, the escrow it goes to).
    purchase: Option<market::Purchase>,
}

impl Verified {
    pub fn chain_id(&self) -> u64 {
        self.chain_id
    }
    pub fn calls(&self) -> &[(String, String)] {
        &self.calls
    }
    pub fn count(&self) -> Option<(&str, u128)> {
        self.count.as_ref().map(|(token, amount)| (token.as_str(), *amount))
    }
    pub fn listing(&self) -> Option<&Listing> {
        self.listing.as_ref()
    }
    pub fn purchase(&self) -> Option<&market::Purchase> {
        self.purchase.as_ref()
    }
}

const APPROVE_SIGNATURE: &str = "approve(address,uint256)";
const FUND_SIGNATURE: &str = "fundDirect(bytes32,address,address,uint128)";
const FUND_V2_SIGNATURE: &str = market::FUND_DIRECT_V2_SIGNATURE;

fn word_at(data: &[u8], index: usize) -> Option<&[u8]> {
    data.get(4 + 32 * index..4 + 32 * (index + 1))
}

fn word_address(word: &[u8]) -> Option<String> {
    (word.len() == 32 && word[..12].iter().all(|b| *b == 0)).then(|| market::hex(&word[12..]))
}

fn word_amount(word: &[u8]) -> Option<u128> {
    (word.len() == 32 && word[..16].iter().all(|b| *b == 0)).then(|| u128::from_be_bytes(word[16..].try_into().expect("16 bytes")))
}

/// The approval must be `approve(escrow, amount)` on the pinned token and nothing else.
fn approval_is(to: &str, data: &str, pin: &Pin, spender: &str, amount: u128) -> bool {
    let Some(bytes) = bytes_of(data) else { return false };
    bytes.len() == 4 + 64
        && bytes[..4] == market::keccak(APPROVE_SIGNATURE.as_bytes())[..4]
        && to.eq_ignore_ascii_case(pin.token)
        && word_at(&bytes, 0).and_then(word_address).is_some_and(|who| who.eq_ignore_ascii_case(spender))
        && word_at(&bytes, 1).and_then(word_amount) == Some(amount)
}

/// The V2 funding, read back from its bytes: `fundDirect(contractId, seller, token, amount, referrer, referralBps, termsDeadline,
/// termsSig)` on the pinned V2 escrow, for exactly this listing, with `referrer` (zero for none), its rate and the seller's own `terms`.
#[allow(clippy::too_many_arguments)]
fn funding_v2_is(to: &str, data: &str, pin: &Pin, contract_id: &str, listing: &Listing, referrer: Option<&str>) -> bool {
    let (Some(bytes), Some(v2)) = (bytes_of(data), pin.escrow_v2) else { return false };
    let zero = "0x0000000000000000000000000000000000000000";
    let (want_who, want_bps, want_deadline, want_sig) = match referrer {
        Some(who) => (who, listing.referral_bps, market::terms_deadline(listing.expires_ms), bytes_of(&listing.terms).unwrap_or_default()),
        None => (zero, 0, 0, Vec::new()),
    };
    let padded = (want_sig.len() + 31) / 32 * 32;
    bytes.len() == 4 + 9 * 32 + padded
        && bytes[..4] == market::keccak(FUND_V2_SIGNATURE.as_bytes())[..4]
        && to.eq_ignore_ascii_case(v2)
        && word_at(&bytes, 0).is_some_and(|word| market::hex(word) == contract_id)
        && word_at(&bytes, 1).and_then(word_address).is_some_and(|who| who == listing.pay_to)
        && word_at(&bytes, 2).and_then(word_address).is_some_and(|token| token == pin.token)
        && word_at(&bytes, 3).and_then(word_amount) == Some(listing.price)
        && word_at(&bytes, 4).and_then(word_address).is_some_and(|who| who.eq_ignore_ascii_case(want_who))
        && word_at(&bytes, 5).and_then(word_amount) == Some(u128::from(want_bps))
        && word_at(&bytes, 6).and_then(word_amount) == Some(u128::from(want_deadline))
        && word_at(&bytes, 7).and_then(word_amount) == Some(8 * 32)
        && word_at(&bytes, 8).and_then(word_amount) == Some(want_sig.len() as u128)
        && bytes[4 + 9 * 32..4 + 9 * 32 + want_sig.len()] == want_sig[..]
        && bytes[4 + 9 * 32 + want_sig.len()..].iter().all(|b| *b == 0)
}

/// The funding must be `fundDirect(contractId, seller, token, amount)` on the pinned escrow, for exactly this listing.
fn funding_is(to: &str, data: &str, pin: &Pin, contract_id: &str, seller: &str, amount: u128) -> bool {
    let Some(bytes) = bytes_of(data) else { return false };
    bytes.len() == 4 + 128
        && bytes[..4] == market::keccak(FUND_SIGNATURE.as_bytes())[..4]
        && to.eq_ignore_ascii_case(pin.escrow)
        && word_at(&bytes, 0).is_some_and(|word| market::hex(word) == contract_id)
        && word_at(&bytes, 1).and_then(word_address).is_some_and(|who| who == seller)
        && word_at(&bytes, 2).and_then(word_address).is_some_and(|token| token == pin.token)
        && word_at(&bytes, 3).and_then(word_amount) == Some(amount)
}

/// The role the AI must hold for an action, or `None` for an action the AI is never offered.
fn role_for(action: Action) -> Option<Option<&'static str>> {
    match action {
        Action::Confirm => Some(Some("buyer")),
        Action::MarkShipped | Action::RefundBySeller => Some(Some("seller")),
        Action::Withdraw => Some(None),
        Action::Release | Action::Reclaim => None,
    }
}

/// Checks one request against the facts and the owner's settings. `ai` is the AI account's address.
pub fn verify_p2p_escrow(request: &Request<'_>, facts: &Facts, config: &Config, ai: &str) -> Check<Verified> {
    // Taking an allowance back only lowers risk, so it passes while the switch is off; everything else is refused.
    if !config.on && !matches!(request, Request::ResetAllowance { .. }) {
        return Err("ai_wallet_off");
    }
    let ai = ai.to_ascii_lowercase();
    if market::address_bytes(&ai).is_none() {
        return Err("p2p_bad_address");
    }
    let pins = facts.pins.unwrap_or_else(market::all_pins);
    match request {
        Request::Purchase { listing: document, max_atomic, nonce, referrer } => {
            // The root-key signature, the closed shape, the pins and the expiry, again, right before paying.
            let listing = market::verify_listing_in(pins, document, facts.now_ms)?;
            let pin = pin_of_in(pins, listing.chain_id)?;
            let escrow = escrow_of_listing(pin, &listing)?;
            if !listing.escrow.eq_ignore_ascii_case(escrow) || !listing.token.eq_ignore_ascii_case(pin.token) {
                return Err("listing_escrow_unpinned");
            }
            if listing.kind != "digital" {
                return Err("ai_physical_refused");
            }
            if listing.pay_to == ai {
                return Err("p2p_own_listing");
            }
            if listing.price == 0 || listing.price > pin.hard_cap {
                return Err("listing_price");
            }
            if listing.price > *max_atomic {
                return Err("ai_over_max");
            }
            // A new purchase never starts while an AI allowance to the escrow is outstanding.
            if facts.allowance.ok_or("p2p_chain_unavailable")? != 0 {
                return Err("ai_allowance_outstanding");
            }
            if facts.balance.ok_or("p2p_chain_unavailable")? < listing.price {
                return Err("ai_balance_insufficient");
            }
            let key = crate::run_budget::token_key(pin.chain_id, pin.token).ok_or("ai_token_invalid")?;
            config.check(&facts.today, &key, listing.price)?;
            if referrer.is_some() && listing.version == 2 && listing.referral_bps > 0 && facts.fee_recipient.is_none() {
                return Err("p2p_chain_unavailable");
            }
            // A referrer (named by the user or a link they gave) is used only if it is not the AI, the seller or the escrow's
            // fee recipient (read on two hosts); otherwise it is dropped and the purchase goes ahead without one.
            let purchase = market::build_purchase_in(pins, &listing, &ai, nonce, referrer.filter(|_| listing.version == 2), facts.fee_recipient.as_deref())?;
            // The calldata is read back: the approval is for this price to the pinned escrow, the funding is this listing's
            // (on V2, with the referrer, the listing's rate and its `terms` signature).
            let [(approve_to, approve), (fund_to, fund)] = purchase.calls.as_slice() else { return Err("listing_malformed") };
            let funding_ok = if listing.version == 2 {
                funding_v2_is(fund_to, fund, pin, &purchase.contract_id, &listing, purchase.referrer.as_deref())
            } else {
                funding_is(fund_to, fund, pin, &purchase.contract_id, &listing.pay_to, listing.price)
            };
            if !approval_is(approve_to, approve, pin, escrow, listing.price) || !funding_ok {
                return Err("listing_malformed");
            }
            Ok(Verified {
                chain_id: pin.chain_id,
                calls: purchase.calls.clone(),
                count: Some((pin.token.to_owned(), listing.price)),
                expect: Some((purchase.escrow_id.clone(), listing.pay_to.clone(), listing.price)),
                listing: Some(listing),
                purchase: Some(purchase),
            })
        }
        Request::Act { chain_id, action, escrow_id } => {
            let pin = pin_of_in(pins, *chain_id)?;
            let required = role_for(*action).ok_or("ai_action_refused")?;
            let claimable = facts.claimable.ok_or("p2p_chain_unavailable")?;
            match required {
                // `withdraw` pays out the AI account's own claimable balance: it belongs to the AI by construction.
                None => {
                    if claimable == 0 {
                        return Err("p2p_action_unavailable");
                    }
                }
                Some(role) => {
                    let state = facts.escrow.as_ref().ok_or("p2p_chain_unavailable")?;
                    if market::role_of(&ai, state) != Some(role) {
                        return Err("p2p_not_your_order");
                    }
                    if !market::available_actions(role, state, claimable, facts.now_secs).contains(action) {
                        return Err("p2p_action_unavailable");
                    }
                }
            }
            // The call goes to the pinned escrow the order was located at (V1 or V2), never to a value from elsewhere.
            let at = facts.escrow_at.as_deref().filter(|at| *at == pin.escrow || pin.escrow_v2.is_some_and(|v2| *at == v2)).unwrap_or(pin.escrow);
            Ok(Verified { chain_id: pin.chain_id, calls: vec![(at.to_owned(), market::action_calldata(*action, escrow_id))], count: None, expect: None, listing: None, purchase: None })
        }
        Request::ResetAllowance { chain_id, v2 } => {
            let pin = pin_of_in(pins, *chain_id)?;
            let spender = if *v2 { pin.escrow_v2.ok_or("listing_escrow_unpinned")? } else { pin.escrow };
            let data = market::approve_calldata(spender, 0).ok_or("listing_malformed")?;
            Ok(Verified { chain_id: pin.chain_id, calls: vec![(pin.token.to_owned(), data)], count: None, expect: None, listing: None, purchase: None })
        }
    }
}

/// Sends a verified sequence, one call at a time (each is mined before the next is prepared).
async fn send_all<H: Host>(host: &H, verified: &Verified) -> Result<(), String> {
    for (to, data) in verified.calls() {
        host.send(verified.chain_id(), to, data).await?;
    }
    Ok(())
}

/// Takes back an allowance a purchase left behind. Best effort for the caller; its own error is returned.
async fn reset_allowance<H: Host>(host: &H, chain_id: u64, v2: bool) -> Result<(), String> {
    let ai = host.address()?;
    let verified = verify_p2p_escrow(&Request::ResetAllowance { chain_id, v2 }, &facts_base(host), &host.config(), &ai)?;
    send_all(host, &verified).await
}

// ------------------------------------------------------------------ buying

/// One purchase at a time: admit, approve, fund and the read-back run under this lock, so two purchases cannot both see an
/// allowance of 0 and leave an exact-price allowance behind.
static PURCHASE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// With the switch on, takes back any non-zero AI allowance to the escrow (an approve whose wait timed out may be mined later).
/// Errors are ignored. `wait` false skips the sweep while a purchase is running (its own approval is not a stray one).
pub async fn clear_stray_allowance<H: Host, R: ChainReader>(host: &H, reader: &R, wait: bool) {
    if !host.config().on {
        return;
    }
    let _purchase = if wait {
        PURCHASE_LOCK.lock().await
    } else {
        match PURCHASE_LOCK.try_lock() {
            Ok(guard) => guard,
            Err(_) => return,
        }
    };
    let pins = host.pins();
    let (Ok(ai), Ok(pin)) = (host.address(), pin_of_in(pins, market::default_pin().chain_id)) else { return };
    if read_allowance(reader, pin, &ai).await.is_ok_and(|n| n > 0) {
        let _ = reset_allowance(host, pin.chain_id, false).await;
    }
    if let Some(v2) = pin.escrow_v2 {
        if read_allowance_to(reader, pin, &ai, v2).await.is_ok_and(|n| n > 0) {
            let _ = reset_allowance(host, pin.chain_id, true).await;
        }
    }
}

/// A purchase of a listing the device holds, signed by the AI account: `approve` for the price, `fundDirect`, then the order is read
/// back from two hosts. At most `max_atomic` is paid, inside the AI caps; the two calls count once.
pub async fn buy<H: Host, R: ChainReader>(host: &H, reader: &R, listing: &Listing, max_atomic: u128, referrer: Option<&str>) -> Result<Value, String> {
    let config = host.config();
    if !config.on {
        return Err("ai_wallet_off".into());
    }
    let _purchase = PURCHASE_LOCK.lock().await;
    let ai = host.address()?;
    let pin = pin_of_in(host.pins(), listing.chain_id)?;
    let v2 = listing.version == 2;
    crate::p2p_market_cmd::check_escrow_token(reader, pin, escrow_of_listing(pin, listing)?).await?;
    let facts = gather_purchase(host, reader, pin, &ai, listing, referrer).await?;
    if facts.allowance.is_some_and(|allowance| allowance > 0) {
        // A leftover allowance is taken back first; this purchase does not start.
        let _ = reset_allowance(host, pin.chain_id, v2).await;
        return Err("ai_allowance_outstanding".into());
    }
    let mut nonce = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
    let verified = verify_p2p_escrow(&Request::Purchase { listing: &listing.doc, max_atomic, nonce, referrer }, &facts, &config, &ai)?;
    let (token, price) = verified.count().ok_or("listing_malformed")?;
    let (escrow_id, seller, amount) = verified.expect.clone().ok_or("listing_malformed")?;
    // One purchase, one count: the approval and its funding are admitted together, before anything is signed.
    host.admit(verified.chain_id(), token, price)?;
    let [approve, fund] = verified.calls() else { return Err("listing_malformed".into()) };
    if let Err(error) = host.send(verified.chain_id(), &approve.0, &approve.1).await {
        if read_allowance_to(reader, pin, &ai, escrow_of_listing(pin, listing)?).await.is_ok_and(|n| n > 0) {
            let _ = reset_allowance(host, verified.chain_id(), v2).await;
        }
        return Err(error);
    }
    if let Err(error) = host.send(verified.chain_id(), &fund.0, &fund.1).await {
        // The funding did not follow its approval: the allowance goes back to 0 before anything else.
        let _ = reset_allowance(host, verified.chain_id(), v2).await;
        return Err(error);
    }
    let id = market::hex32(&escrow_id).ok_or("p2p_bad_id")?;
    // Read back from two hosts: funded, this buyer, this seller, this amount and, with a referrer, that referrer and its amount.
    let built = verified.purchase().ok_or("listing_malformed")?;
    let funded = match read_escrow(reader, pin, &id).await {
        Ok(state) => state.amount == amount && state.seller.eq_ignore_ascii_case(&seller) && market::funded_matches(&state, &ai, listing, built),
        _ => false,
    };
    if !funded {
        let _ = reset_allowance(host, verified.chain_id(), v2).await;
        return Err("p2p_fund_not_confirmed".into());
    }
    host.note_payment(pin.symbol, price, &json!({ "domain": { "chainId": pin.chain_id, "verifyingContract": built.escrow } }));
    let order = Order { chain_id: pin.chain_id, escrow_id: escrow_id.clone(), role: "buyer".into(), listing_id: listing.listing_id.clone(), revision: listing.revision, delivered: false };
    let _ = host.save_order(order);
    Ok(json!({ "escrowId": escrow_id, "chainId": pin.chain_id, "state": "funded", "paidAtomic": price.to_string(), "symbol": pin.symbol, "referrer": built.referrer }))
}

// ------------------------------------------------------------------ order steps

/// One verified step of an order. The facts are read now, on two hosts.
pub async fn act<H: Host, R: ChainReader>(host: &H, reader: &R, chain_id: u64, action: Action, escrow_id: &[u8; 32]) -> Result<(), String> {
    let ai = host.address()?;
    let pin = pin_of_in(host.pins(), chain_id)?;
    let facts = gather_act(host, reader, pin, &ai, action, escrow_id).await?;
    let verified = verify_p2p_escrow(&Request::Act { chain_id, action, escrow_id: *escrow_id }, &facts, &host.config(), &ai)?;
    send_all(host, &verified).await
}

// ------------------------------------------------------------------ the delivery proof

/// The text a buyer signs (EIP-191 `personal_sign`) with the wallet that funded the order, to bind that wallet to the direct-message
/// contact the item is to be sent to. The seller verifies it against the buyer recorded in the escrow.
pub fn delivery_text(chain_id: u64, escrow_hex: &str, peer_key: &str) -> String {
    format!("hub-p2p-delivery-v1\nchain {chain_id}\nescrow {escrow_hex}\nto {peer_key}")
}

fn personal_digest(text: &str) -> [u8; 32] {
    let mut data = format!("\x19Ethereum Signed Message:\n{}", text.len()).into_bytes();
    data.extend_from_slice(text.as_bytes());
    market::keccak(&data)
}

/// The address that signed `text` as a personal message, if the 65-byte signature is well formed.
pub fn recover_signer(text: &str, signature_hex: &str) -> Option<String> {
    use k256::ecdsa::{RecoveryId, Signature, VerifyingKey};
    let bytes = bytes_of(signature_hex).filter(|b| b.len() == 65)?;
    let signature = Signature::from_slice(&bytes[..64]).ok()?;
    let v = if bytes[64] >= 27 { bytes[64] - 27 } else { bytes[64] };
    let recovery = RecoveryId::from_byte(v)?;
    let key = VerifyingKey::recover_from_prehash(&personal_digest(text), &signature, recovery).ok()?;
    let point = key.to_encoded_point(false);
    Some(market::hex(&market::keccak(&point.as_bytes()[1..])[12..]))
}

/// The signature in a message line `proof 0x<130 hex>`.
pub fn proof_in(body: &str) -> Option<String> {
    body.lines().find_map(|line| {
        let signature = line.trim().strip_prefix("proof ")?.trim();
        (signature.len() == 132 && signature.starts_with("0x")).then(|| signature.to_owned())
    })
}

/// The direct message that carries a delivery proof: the escrow id the seller searches its inbox for, and the `proof 0x…` line.
pub fn proof_message(escrow_hex: &str, signature_hex: &str) -> String {
    format!("P2P注文\n注文ID {escrow_hex}\nproof {signature_hex}")
}

/// A delivery proof text that passed [`verify_delivery_request`]. Only that function builds one, and it holds the one text
/// [`delivery_text`] produced; the signing paths (the AI account, the confirmed main-wallet dialog) take nothing else.
#[derive(Debug, Clone)]
pub struct VerifiedDelivery {
    text: String,
    seller: String,
}

impl VerifiedDelivery {
    pub fn text(&self) -> &str {
        &self.text
    }
    /// The seller recorded in the escrow (to match against the listing the order came from).
    pub fn seller(&self) -> &str {
        &self.seller
    }
}

/// The buyer side of the delivery proof: `me` must be the buyer of an escrow whose state (read on two hosts) is funded, on a pinned
/// chain, and `own_dm_key` is the contact this device writes from. Refuses everything else.
pub fn verify_delivery_request(me: &str, chain_id: u64, escrow_hex: &str, state: &EscrowState, own_dm_key: &str) -> Check<VerifiedDelivery> {
    market::pin_for(chain_id).ok_or("listing_chain")?;
    let id = market::hex32(escrow_hex).ok_or("p2p_bad_id")?;
    if escrow_hex != market::hex(&id) {
        return Err("p2p_bad_id");
    }
    if market::role_of(me, state) != Some("buyer") {
        return Err("p2p_not_your_order");
    }
    if state.state != 1 {
        return Err("p2p_action_unavailable");
    }
    if own_dm_key.is_empty() || own_dm_key.len() > 128 || !own_dm_key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("p2p_dm_unresolved");
    }
    Ok(VerifiedDelivery { text: delivery_text(chain_id, escrow_hex, own_dm_key), seller: state.seller.clone() })
}

// ------------------------------------------------------------------ what the tools need from the node

/// The market and the direct messages of this device. The real one is [`DeviceNode`].
#[allow(async_fn_in_trait)]
pub trait Market {
    /// `p2p_market_cmd::list`'s answer (verified, live listings; no network unless the device's own settings sync).
    async fn live(&self) -> Value;
    async fn find(&self, listing_id: &str, revision: u64) -> Option<Listing>;
    /// The live listings signed by this device's own root key.
    async fn own_live(&self) -> Vec<Listing>;
    async fn publish(&self, wallet: &str, input: crate::p2p_market_cmd::PublishInput) -> Result<Value, String>;
    async fn withdraw(&self, listing_id: &str) -> Result<Value, String>;
    /// Messages this device received that contain `needle`: (the sender's DM key, the text).
    async fn received(&self, needle: &str) -> Result<Vec<(String, String)>, String>;
    /// The same, for messages from contacts the user has not accepted (held as requests). Read-only: nothing here accepts the contact,
    /// changes its state or shows it as accepted. The delivery path uses it only after a delivery proof checks out.
    async fn received_requests(&self, needle: &str) -> Result<Vec<(String, String)>, String>;
    /// Sends the item to a contact. Called only with a contact whose delivery proof for the order was verified, which may still be a request.
    async fn send_dm(&self, peer_key: &str, body: &str) -> Result<(), String>;
    /// This device's own DM key: the contact a seller sees a message come from.
    async fn own_dm_key(&self) -> Result<String, String>;
    /// A direct message to the profile at a listing's actor URL (resolved to a pinned contact first).
    async fn send_to_actor(&self, actor: &str, body: &str) -> Result<(), String>;
}

/// The AI account signs the seller terms of its own listing (the one typed-data signature it makes besides market payments);
/// the account itself re-checks the exact type, domain, chain, escrow and token against the pins.
struct AiTerms;

impl crate::p2p_market_cmd::TermsSigner for AiTerms {
    async fn sign(&self, typed: &Value) -> Result<String, String> {
        let pin = market::default_pin();
        let v2 = pin.escrow_v2.ok_or("referral_unavailable")?;
        super::DeviceHost.sign_terms(typed, pin.chain_id, v2, pin.token)
    }
}

pub struct DeviceNode<'a> {
    pub state: &'a std::sync::Arc<crate::RunnerState>,
    pub storage: &'a str,
    pub own: Option<&'a str>,
}

impl DeviceNode<'_> {
    async fn authors(&self) -> (crate::object_post::Store, std::collections::BTreeSet<String>) {
        let allowed = crate::p2p_market_cmd::allowed_for(self.storage, self.own.map(str::to_owned)).await;
        (crate::object_post::Store::load(self.storage), allowed)
    }
}

impl Market for DeviceNode<'_> {
    async fn live(&self) -> Value {
        crate::p2p_market_cmd::list(self.storage, self.own.map(str::to_owned), false).await
    }
    async fn find(&self, listing_id: &str, revision: u64) -> Option<Listing> {
        let (store, allowed) = self.authors().await;
        market::find_live(&store, &allowed, listing_id, revision)
    }
    async fn own_live(&self) -> Vec<Listing> {
        let (store, allowed) = self.authors().await;
        market::live(&store, &allowed).into_iter().filter(|l| Some(l.author.as_str()) == self.own).collect()
    }
    async fn publish(&self, wallet: &str, input: crate::p2p_market_cmd::PublishInput) -> Result<Value, String> {
        let node = self.state.node.as_ref().ok_or("no_root_key")?;
        crate::p2p_market_cmd::publish(node, self.storage, wallet, input, &AiTerms).await
    }
    async fn withdraw(&self, listing_id: &str) -> Result<Value, String> {
        let node = self.state.node.as_ref().ok_or("no_root_key")?;
        crate::p2p_market_cmd::withdraw(node, self.storage, listing_id).await
    }
    async fn received(&self, needle: &str) -> Result<Vec<(String, String)>, String> {
        crate::dm_p2p::received_containing(needle, 100)
    }
    async fn received_requests(&self, needle: &str) -> Result<Vec<(String, String)>, String> {
        crate::dm_p2p::received_requests_containing(needle, 100)
    }
    async fn send_dm(&self, peer_key: &str, body: &str) -> Result<(), String> {
        crate::dm_p2p::send_to_order_peer(peer_key.to_owned(), body.to_owned()).await.map(|_| ())
    }
    async fn own_dm_key(&self) -> Result<String, String> {
        crate::dm_p2p::own_dm_key().await
    }
    async fn send_to_actor(&self, actor: &str, body: &str) -> Result<(), String> {
        crate::p2p_market_cmd::send_to_seller_actor(actor, body).await
    }
}

// ------------------------------------------------------------------ arguments

fn invalid() -> String {
    "market_request_invalid".to_owned()
}

fn object<'a>(args: &'a Value, allowed: &[&str]) -> Result<&'a Map<String, Value>, String> {
    let map = args.as_object().ok_or_else(invalid)?;
    if map.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid());
    }
    Ok(map)
}

fn text<'a>(map: &'a Map<String, Value>, key: &str, max_chars: usize, newlines: bool) -> Result<Option<&'a str>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.chars().count() <= max_chars && !s.chars().any(|c| c.is_control() && !(newlines && c == '\n')) => Ok(Some(s.trim())),
        _ => Err(invalid()),
    }
}

fn listing_id_arg(map: &Map<String, Value>) -> Result<String, String> {
    let id = text(map, "listingId", 32, false)?.ok_or_else(invalid)?.to_ascii_lowercase();
    if market::listing_id_ok(&id) { Ok(id) } else { Err(invalid()) }
}

fn escrow_arg(map: &Map<String, Value>) -> Result<Option<String>, String> {
    match text(map, "escrowId", 66, false)? {
        None => Ok(None),
        Some(id) if market::hex32(&id.to_ascii_lowercase()).is_some() => Ok(Some(id.to_ascii_lowercase())),
        Some(_) => Err(invalid()),
    }
}

fn atomic_arg(map: &Map<String, Value>, key: &str) -> Result<u128, String> {
    match map.get(key) {
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 39 && s.bytes().all(|b| b.is_ascii_digit()) => s.parse().map_err(|_| invalid()),
        _ => Err(invalid()),
    }
}

/// An optional referrer address. Its shape only; whether it may be used (not the AI, the seller or the fee recipient) is decided
/// in `verify_p2p_escrow`, and a value that may not be used is dropped there. It comes only from the tool arguments, never from a listing or a message.
fn referrer_arg(map: &Map<String, Value>) -> Result<Option<String>, String> {
    match text(map, "referrer", 42, false)? {
        None | Some("") => Ok(None),
        Some(a) if market::address_bytes(a).is_some() => Ok(Some(a.to_ascii_lowercase())),
        Some(_) => Err(invalid()),
    }
}

fn revision_arg(map: &Map<String, Value>) -> Result<u64, String> {
    map.get("revision").and_then(Value::as_u64).filter(|r| (1..=2_147_483_647).contains(r)).ok_or_else(invalid)
}

fn clip(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

fn listing_view(listing: &Listing) -> Value {
    let pin = market::pin_for(listing.chain_id);
    json!({
        "listingId": listing.listing_id, "revision": listing.revision, "title": clip(&listing.title, 120), "body": clip(&listing.body, 300), "kind": listing.kind,
        "priceAtomic": listing.price.to_string(), "priceText": market::format_amount(listing.price, pin.map_or(18, |p| p.decimals)), "symbol": pin.map(|p| p.symbol), "chainId": listing.chain_id,
        "referralBps": if listing.version == 2 { listing.referral_bps } else { 0 },
    })
}

// ------------------------------------------------------------------ the tools

/// Runs one P2P tool. `args` are the model's; everything that moves value passes `verify_p2p_escrow` first.
pub async fn run<H: Host, R: ChainReader, M: Market>(name: &str, args: Value, host: &H, reader: &R, node: &M) -> Result<Value, String> {
    match name {
        "p2p_search" => search(&args, host, node).await,
        "p2p_quote" => quote(&args, host, node).await,
        "p2p_buy" => {
            let map = object(&args, &["listingId", "revision", "maxAtomic", "referrer"])?;
            let (id, revision, max) = (listing_id_arg(map)?, revision_arg(map)?, atomic_arg(map, "maxAtomic")?);
            let referrer = referrer_arg(map)?;
            let listing = node.find(&id, revision).await.ok_or("p2p_listing_unavailable")?;
            let mut bought = buy(host, reader, &listing, max, referrer.as_deref()).await?;
            // The purchase stands whatever follows; the delivery request is asked for right away and can be repeated by its own tool.
            if let Some(escrow) = bought.get("escrowId").and_then(Value::as_str).map(str::to_owned) {
                match request_delivery(host, reader, node, listing.chain_id, &escrow).await {
                    Ok(_) => bought["deliveryRequested"] = json!(true),
                    Err(error) => {
                        bought["deliveryRequested"] = json!(false);
                        bought["deliveryError"] = json!(super::stable_error(&error));
                    }
                }
            }
            Ok(bought)
        }
        "p2p_request_delivery" => {
            let escrow = escrow_arg(object(&args, &["escrowId"])?)?.ok_or("p2p_bad_id")?;
            request_delivery(host, reader, node, market::default_pin().chain_id, &escrow).await
        }
        "p2p_list" => list(&args, host, node).await,
        "p2p_referral_link" => referral_link(&args, host, node).await,
        "p2p_withdraw" => {
            let id = listing_id_arg(object(&args, &["listingId"])?)?;
            let ai = host.address()?;
            if !host.config().on {
                return Err("ai_wallet_off".into());
            }
            if !node.own_live().await.iter().any(|l| l.listing_id == id && l.pay_to == ai) {
                return Err("ai_not_your_listing".into());
            }
            node.withdraw(&id).await
        }
        "p2p_orders" => orders(&args, host, reader).await,
        "p2p_incoming" => incoming(&args, host, reader, node).await,
        "p2p_act" => {
            let map = object(&args, &["action", "escrowId"])?;
            let action = match text(map, "action", 16, false)? {
                Some("confirm") => Action::Confirm,
                Some("refundBySeller") => Action::RefundBySeller,
                Some("withdraw") => Action::Withdraw,
                _ => return Err(invalid()),
            };
            let id = match (action, escrow_arg(map)?) {
                // A withdraw may name the order whose escrow (V1 or V2) pays out; without one it pays out of V1.
                (Action::Withdraw, Some(hex)) => market::hex32(&hex).ok_or("p2p_bad_id")?,
                (Action::Withdraw, None) => [0u8; 32],
                (_, Some(hex)) => market::hex32(&hex).ok_or("p2p_bad_id")?,
                _ => return Err("p2p_bad_id".into()),
            };
            let chain_id = market::default_pin().chain_id;
            act(host, reader, chain_id, action, &id).await?;
            Ok(json!({ "action": action.name(), "done": true }))
        }
        "p2p_deliver" => {
            let map = object(&args, &["escrowId", "listingId", "content"])?;
            let escrow = escrow_arg(map)?.ok_or("p2p_bad_id")?;
            let listing_id = listing_id_arg(map)?;
            let content = text(map, "content", crate::dm_p2p_proto::MAX_BODY_CHARS, true)?.filter(|c| !c.is_empty()).ok_or_else(invalid)?;
            deliver(host, reader, node, market::default_pin().chain_id, &escrow, &listing_id, content).await
        }
        _ => Err("market_unavailable".into()),
    }
}

async fn search<H: Host, M: Market>(args: &Value, host: &H, node: &M) -> Result<Value, String> {
    let map = object(args, &["query", "limit"])?;
    let query = text(map, "query", 200, false)?.unwrap_or("").to_lowercase();
    let limit = match map.get("limit") {
        None | Some(Value::Null) => 10,
        Some(Value::Number(n)) => n.as_u64().filter(|v| (1..=20).contains(v)).ok_or_else(invalid)? as usize,
        _ => return Err(invalid()),
    };
    let words: Vec<&str> = query.split_whitespace().collect();
    let ai = host.address().ok();
    let live = node.live().await;
    let mut items = Vec::new();
    for item in live.get("items").and_then(Value::as_array).into_iter().flatten() {
        let field = |name: &str| item.get(name).and_then(Value::as_str).unwrap_or("");
        let chain = item.get("chainId").and_then(Value::as_u64).unwrap_or(0);
        if field("kind") != "digital" || item.get("own").and_then(Value::as_bool) == Some(true) || !chain_allowed(chain) || ai.as_deref().is_some_and(|a| a == field("payTo")) {
            continue;
        }
        let haystack = format!("{} {}", field("title"), field("body")).to_lowercase();
        if !words.iter().all(|w| haystack.contains(w)) {
            continue;
        }
        items.push(json!({
            "listingId": field("listingId"), "revision": item.get("revision"), "title": clip(field("title"), 120), "body": clip(field("body"), 300), "kind": "digital",
            "priceAtomic": field("price"), "priceText": field("priceText"), "symbol": item.get("symbol"), "chainId": chain,
            "referralBps": item.get("referralBps").and_then(Value::as_u64).filter(|n| *n <= u64::from(market::MAX_BPS)).unwrap_or(0),
        }));
        if items.len() >= limit {
            break;
        }
    }
    Ok(json!({ "items": items, "untrusted": true }))
}

async fn quote<H: Host, M: Market>(args: &Value, host: &H, node: &M) -> Result<Value, String> {
    let map = object(args, &["listingId", "revision"])?;
    let (id, revision) = (listing_id_arg(map)?, revision_arg(map)?);
    let listing = node.find(&id, revision).await.ok_or("p2p_listing_unavailable")?;
    let config = host.config();
    let key = crate::run_budget::token_key(listing.chain_id, &listing.token);
    let covered = key.as_deref().is_some_and(|k| config.check(&host.today(), k, listing.price).is_ok());
    let mut view = listing_view(&listing);
    view["coveredByAiLimits"] = json!(covered && listing.kind == "digital" && chain_allowed(listing.chain_id));
    view["untrusted"] = json!(true);
    Ok(view)
}

/// The checks of a new AI listing, before anything is signed: the switch, an actor URL, a price inside the owner's cap, digital only
/// (the caller sets the kind), and at most the owner's count of live AI listings.
pub fn check_listing_request(config: &Config, price_human: &str, ai_live: &[Listing], updating: Option<&str>) -> Check<u128> {
    if !config.on {
        return Err("ai_wallet_off");
    }
    if config.actor.is_empty() || config.listing_price_cap == 0 {
        return Err("ai_listing_not_allowed");
    }
    let pin = market::default_pin();
    let price = market::parse_human_price(price_human, pin.decimals).filter(|p| *p > 0 && *p <= pin.hard_cap).ok_or("listing_price")?;
    if price > config.listing_price_cap {
        return Err("ai_over_listing_cap");
    }
    let is_update = updating.is_some_and(|id| ai_live.iter().any(|l| l.listing_id == id));
    if updating.is_some() && !is_update {
        return Err("ai_not_your_listing");
    }
    if !is_update && ai_live.len() >= config.listing_count_cap as usize {
        return Err("ai_listing_count_cap");
    }
    Ok(price)
}

/// A referral link to a listing that pays a referral, carrying the AI wallet's own address as the referrer. Nothing is signed. The
/// listing is read from this device's verified store; a listing without a rate, or no V2 escrow pinned, gives no link.
async fn referral_link<H: Host, M: Market>(args: &Value, host: &H, node: &M) -> Result<Value, String> {
    let map = object(args, &["listingId", "revision"])?;
    let id = listing_id_arg(map)?;
    let ai = host.address()?;
    if market::pin_in(host.pins(), market::default_pin().chain_id).is_none_or(|pin| pin.escrow_v2.is_none()) {
        return Err("referral_unavailable".into());
    }
    let revision = match map.get("revision") {
        None | Some(Value::Null) => {
            let live = node.live().await;
            live.get("items").and_then(Value::as_array).into_iter().flatten().find(|i| i.get("listingId").and_then(Value::as_str) == Some(id.as_str())).and_then(|i| i.get("revision").and_then(Value::as_u64)).ok_or("p2p_listing_unavailable")?
        }
        Some(_) => revision_arg(map)?,
    };
    let listing = node.find(&id, revision).await.ok_or("p2p_listing_unavailable")?;
    if listing.version != 2 || listing.referral_bps == 0 || listing.pay_to == ai {
        return Err("p2p_listing_no_referral".into());
    }
    let link = market::referral_link(&crate::p2p_market_cmd::hub_base(), &id, revision, &ai).ok_or("listing_malformed")?;
    Ok(json!({ "link": link, "referralBps": listing.referral_bps }))
}

async fn list<H: Host, M: Market>(args: &Value, host: &H, node: &M) -> Result<Value, String> {
    let map = object(args, &["title", "body", "price", "listingId", "referralBps"])?;
    let referral_bps = match map.get("referralBps") {
        None | Some(Value::Null) => 0u16,
        Some(Value::Number(n)) => n.as_u64().filter(|v| *v <= u64::from(market::MAX_BPS)).ok_or_else(invalid)? as u16,
        _ => return Err(invalid()),
    };
    let title = text(map, "title", market::MAX_TITLE_CHARS, false)?.filter(|t| !t.is_empty()).ok_or_else(invalid)?.to_owned();
    let body = text(map, "body", market::MAX_BODY_CHARS, true)?.unwrap_or("").to_owned();
    let price = text(map, "price", 50, false)?.ok_or_else(invalid)?.to_owned();
    let updating = match map.get("listingId") {
        None | Some(Value::Null) => None,
        Some(_) => Some(listing_id_arg(map)?),
    };
    let config = host.config();
    let ai = host.address()?;
    let ai_live: Vec<Listing> = node.own_live().await.into_iter().filter(|l| l.pay_to == ai).collect();
    check_listing_request(&config, &price, &ai_live, updating.as_deref())?;
    super::check_referral_cap(&config, referral_bps)?;
    if referral_bps > 0 && market::pin_in(host.pins(), market::default_pin().chain_id).is_none_or(|pin| pin.escrow_v2.is_none()) {
        return Err("referral_unavailable".into());
    }
    // Signed by the owner's root key on this device; `payTo` is the AI account; the kind is always digital. A rate also needs the
    // AI account's own signature of the seller terms (`AiTerms`, checked again inside the account).
    let input = crate::p2p_market_cmd::PublishInput { title, body, kind: "digital".into(), price, actor: config.actor.clone(), listing_id: updating, referral_bps };
    node.publish(&ai, input).await
}

async fn orders<H: Host, R: ChainReader>(args: &Value, host: &H, reader: &R) -> Result<Value, String> {
    let map = object(args, &["escrowId", "listingId"])?;
    let ai = host.address()?;
    let chain_id = market::default_pin().chain_id;
    let pin = pin_of(chain_id)?;
    clear_stray_allowance(host, reader, true).await;
    if let Some(hex) = escrow_arg(map)? {
        // A seller order the AI was told about. Whatever told it, the chain decides: the AI must be the seller of a live escrow.
        let id = market::hex32(&hex).ok_or("p2p_bad_id")?;
        let state = read_escrow(reader, pin, &id).await?;
        if market::role_of(&ai, &state) != Some("seller") {
            return Err("p2p_not_your_order".into());
        }
        let listing_id = if map.contains_key("listingId") { listing_id_arg(map)? } else { String::new() };
        host.save_order(Order { chain_id, escrow_id: hex, role: "seller".into(), listing_id, revision: 0, delivered: false })?;
    }
    let now = host.now_secs();
    let mut out = Vec::new();
    for order in host.orders().into_iter().take(20) {
        let view = match (market::hex32(&order.escrow_id), pin_of(order.chain_id)) {
            (Some(id), Ok(pin)) => match read_escrow(reader, pin, &id).await {
                Ok(state) => {
                    let role = market::role_of(&ai, &state);
                    let claimable = if role.is_some() { read_claimable(reader, pin, &ai).await.unwrap_or(0) } else { 0 };
                    let actions: Vec<&str> = role.map(|r| market::available_actions(r, &state, claimable, now)).unwrap_or_default().into_iter().map(Action::name).collect();
                    json!({ "state": market::state_name(state.state), "role": role, "amountText": market::format_amount(state.amount, pin.decimals), "symbol": pin.symbol, "actions": actions })
                }
                Err(code) => json!({ "state": "unknown", "error": code }),
            },
            _ => json!({ "state": "unknown", "error": "listing_chain" }),
        };
        let mut row = json!({ "escrowId": order.escrow_id, "chainId": order.chain_id, "listingId": order.listing_id, "delivered": order.delivered });
        row.as_object_mut().expect("object").extend(view.as_object().cloned().unwrap_or_default());
        out.push(row);
    }
    Ok(json!({ "orders": out }))
}

/// The contact among `messages` ((contact key, text)) whose text carries a delivery proof for exactly this escrow and chain that
/// recovers to `buyer`, the buyer the chain records.
fn proven_peer(chain_id: u64, escrow_hex: &str, buyer: &str, messages: &[(String, String)]) -> Option<String> {
    messages.iter().find_map(|(from, body)| {
        let signature = proof_in(body)?;
        recover_signer(&delivery_text(chain_id, escrow_hex, from), &signature).is_some_and(|who| who.eq_ignore_ascii_case(buyer)).then(|| from.clone())
    })
}

/// The escrow ids named by `注文ID 0x…` lines, in order, without repeats.
fn order_ids_in(messages: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, body) in messages {
        for id in body.lines().filter_map(|line| line.trim().strip_prefix("注文ID ")).map(str::trim) {
            if market::hex32(id).is_some_and(|raw| market::hex(&raw) == id) && !out.iter().any(|seen| seen == id) {
                out.push(id.to_owned());
            }
        }
    }
    out
}

/// Incoming orders for the listings the AI sells: the order requests (accepted contacts and requests alike) whose delivery proof
/// verifies for an escrow that the chain, read on two hosts, shows as this AI's to deliver. Only ids and states come back; no message
/// text and nothing about the buyer.
async fn incoming<H: Host, R: ChainReader, M: Market>(args: &Value, host: &H, reader: &R, node: &M) -> Result<Value, String> {
    object(args, &[])?;
    if !host.config().on {
        return Err("ai_wallet_off".into());
    }
    let ai = host.address()?;
    let chain_id = market::default_pin().chain_id;
    let pin = pin_of(chain_id)?;
    let own: Vec<Listing> = node.own_live().await.into_iter().filter(|l| l.pay_to == ai && l.chain_id == chain_id).collect();
    let mut messages = node.received("注文ID ").await?;
    messages.extend(node.received_requests("注文ID ").await?);
    let known = host.orders();
    let mut out = Vec::new();
    for escrow in order_ids_in(&messages).into_iter().take(20) {
        let Some(id) = market::hex32(&escrow) else { continue };
        let Ok(state) = read_escrow(reader, pin, &id).await else { continue };
        if market::role_of(&ai, &state) != Some("seller") || state.state == 0 {
            continue;
        }
        let Some(listing) = own.iter().find(|l| l.price == state.amount) else { continue };
        let mine: Vec<(String, String)> = messages.iter().filter(|(_, body)| body.contains(escrow.as_str())).cloned().collect();
        if proven_peer(chain_id, &escrow, &state.buyer, &mine).is_none() {
            continue;
        }
        let delivered = state.state >= 2 || known.iter().any(|o| o.chain_id == chain_id && o.escrow_id == escrow && o.delivered);
        out.push(json!({ "escrowId": escrow, "listingId": listing.listing_id, "state": market::state_name(state.state), "funded": state.state == 1, "delivered": delivered }));
    }
    Ok(json!({ "orders": out }))
}

/// The buyer side of the delivery step: for an order the AI bought (in `host.orders()`, role buyer) whose escrow, read on two RPC hosts,
/// names the AI as buyer and is funded, the AI account signs the fixed delivery text for this device's own DM key and sends it to the
/// seller of the order's listing (whose payTo must be the escrow's seller). Nothing else is ever signed here.
pub async fn request_delivery<H: Host, R: ChainReader, M: Market>(host: &H, reader: &R, node: &M, chain_id: u64, escrow_hex: &str) -> Result<Value, String> {
    if !host.config().on {
        return Err("ai_wallet_off".into());
    }
    let ai = host.address()?;
    let pin = pin_of(chain_id)?;
    let id = market::hex32(escrow_hex).ok_or("p2p_bad_id")?;
    let order = host.orders().into_iter().find(|o| o.chain_id == chain_id && o.escrow_id == escrow_hex && o.role == "buyer").ok_or("p2p_not_your_order")?;
    let state = read_escrow(reader, pin, &id).await?;
    let own_key = node.own_dm_key().await?;
    let verified = verify_delivery_request(&ai, chain_id, escrow_hex, &state, &own_key)?;
    let listing = node.find(&order.listing_id, order.revision).await.ok_or("p2p_listing_unavailable")?;
    if !listing.pay_to.eq_ignore_ascii_case(verified.seller()) {
        return Err("p2p_listing_mismatch".into());
    }
    let signature = host.sign_delivery(verified.text())?;
    node.send_to_actor(&listing.actor, &proof_message(escrow_hex, &signature)).await?;
    Ok(json!({ "escrowId": escrow_hex, "deliveryRequested": true }))
}

/// The delivery step. The item is sent only to the buyer of an order the AI is the seller of, whose funding was read on two RPC hosts,
/// and whose buyer proved the funding wallet owns the contact the item goes to; then `markShipped` is verified and sent.
pub async fn deliver<H: Host, R: ChainReader, M: Market>(host: &H, reader: &R, node: &M, chain_id: u64, escrow_hex: &str, listing_id: &str, content: &str) -> Result<Value, String> {
    if !host.config().on {
        return Err("ai_wallet_off".into());
    }
    let ai = host.address()?;
    let pin = pin_of(chain_id)?;
    let id = market::hex32(escrow_hex).ok_or("p2p_bad_id")?;
    let state = read_escrow(reader, pin, &id).await?;
    if market::role_of(&ai, &state) != Some("seller") {
        return Err("p2p_not_your_order".into());
    }
    let order = host.orders().into_iter().find(|o| o.chain_id == chain_id && o.escrow_id == escrow_hex);
    let already = order.as_ref().is_some_and(|o| o.delivered);
    // Funded, and not yet shipped (a retry after a sent message finds the order still funded).
    if state.state != 1 {
        return Err("p2p_action_unavailable".into());
    }
    let listing = node.own_live().await.into_iter().find(|l| l.listing_id == listing_id && l.pay_to == ai).ok_or("ai_delivery_listing_unknown")?;
    if state.amount != listing.price {
        return Err("ai_delivery_amount_mismatch".into());
    }
    if !already {
        // Accepted contacts first; then messages held as requests (a buyer's first message to a seller who never accepted them).
        // A request counts only through the same proof, so the contact stays a request and is never shown as accepted.
        let mut peer = proven_peer(chain_id, escrow_hex, &state.buyer, &node.received(escrow_hex).await?);
        if peer.is_none() {
            peer = proven_peer(chain_id, escrow_hex, &state.buyer, &node.received_requests(escrow_hex).await?);
        }
        let peer = peer.ok_or("ai_delivery_unbound")?;
        node.send_dm(&peer, content).await?;
        let _ = host.save_order(Order { chain_id, escrow_id: escrow_hex.to_owned(), role: "seller".into(), listing_id: listing_id.to_owned(), revision: listing.revision, delivered: true });
    }
    act(host, reader, chain_id, Action::MarkShipped, &id).await?;
    Ok(json!({ "escrowId": escrow_hex, "delivered": true, "state": "shipped" }))
}

#[cfg(test)]
mod tests;
