use super::*;
use crate::node_identity::NodeKey;
use crate::portable_identity::{did_key_from_jwk, sign_document};

const SELLER_WALLET: &str = "0x2222222222222222222222222222222222222222";
const BUYER_WALLET: &str = "0x1111111111111111111111111111111111111111";
const LISTING_ID: &str = "0123456789abcdef0123456789abcdef";
const ACTOR: &str = "https://hub.example/users/maki";

fn author() -> (NodeKey, String) {
    let key = NodeKey::create();
    let did = did_key_from_jwk(&key.public_jwk()).expect("did");
    (key, did)
}

fn sign(key: &NodeKey, did: &str, doc: Value) -> Value {
    sign_document(&|data| Some(key.sign_bytes(data)), did, doc, "2026-12-08T00:00:00.000Z").expect("signed")
}

fn iso(offset_ms: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::milliseconds(offset_ms)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn statement(did: &str, revision: u64, price: u128) -> Value {
    listing_statement(
        &NewListing { author: did, actor: ACTOR, listing_id: LISTING_ID, title: "手作りの木のスプーン", body: "カエデ材。送料込み。", kind: "physical", price, pay_to: SELLER_WALLET, revision },
        default_pin(),
        &iso(-60_000),
        &iso(7 * 24 * 3_600_000),
    )
}

fn listing_doc(key: &NodeKey, did: &str, revision: u64) -> Value {
    sign(key, did, statement(did, revision, 1_500_000_000_000_000_000_000))
}

fn with(did: &str, key: &NodeKey, edit: impl FnOnce(&mut Value)) -> Value {
    let mut doc = statement(did, 1, 1_000_000_000_000_000_000);
    edit(&mut doc);
    sign(key, did, doc)
}

fn tombstone_doc(key: &NodeKey, did: &str, revision: u64) -> Value {
    sign(key, did, tombstone_statement(did, LISTING_ID, revision, &iso(-1000)))
}

fn allow(dids: &[&str]) -> BTreeSet<String> {
    dids.iter().map(|d| (*d).to_owned()).collect()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// 固定した値
// ---------------------------------------------------------------------------

#[test]
fn only_fuji_is_pinned_and_no_mainnet_chain_is_enabled() {
    assert_eq!(PINS.len(), 1);
    assert!(PINS.iter().all(|pin| !pin.mainnet && pin.chain_id == 43113));
    for mainnet in [1u64, 10, 56, 137, 8453, 42161] {
        assert!(pin_for(mainnet).is_none(), "{mainnet}");
    }
    // 43114 は、生成された表（p2p_market_pins）が埋まっているときだけ開く。
    assert_eq!(pin_for(43114).is_some(), crate::p2p_market_pins::MAINNET_PINS.iter().any(Pin::is_filled));
    let pin = default_pin();
    assert_eq!((pin.chain_id, pin.hosts.len()), (43113, 2));
    assert_ne!(pin.hosts[0], pin.hosts[1]);
    assert!(pin.hosts.iter().all(|h| h.starts_with("https://")));
    // 固定値は小文字の完全なアドレス
    for address in [pin.escrow, pin.token] {
        assert!(address_bytes(address).is_some() && address == address.to_ascii_lowercase() && !is_zero_address(address));
    }
}

static FILLED_MAINNET: &[Pin] = &[Pin {
    chain_id: 43114,
    name: "Avalanche C-Chain",
    escrow: "0x3333333333333333333333333333333333333333",
    escrow_v2: Some("0x4444444444444444444444444444444444444444"),
    token: "0xe7c3d8c9a439fede00d2600032d5dB0be71c3c29",
    symbol: "JPYC",
    decimals: 18,
    hard_cap: 100_000_000_000_000_000_000_000,
    hosts: ["https://api.avax.network/ext/bc/C/rpc", "https://avalanche-c-chain-rpc.publicnode.com"],
    mainnet: true,
}];
static EMPTY_MAINNET: &[Pin] = &[Pin { escrow: "", ..FILLED_MAINNET[0] }];

#[test]
fn a_filled_mainnet_row_is_used_and_an_unfilled_one_is_ignored() {
    assert!(FILLED_MAINNET[0].is_filled());
    assert_eq!(pin_in(FILLED_MAINNET, 43114).map(|p| p.chain_id), Some(43114));
    assert!(pin_in(FILLED_MAINNET, 43113).is_none());
    // 空・零・同じホスト2本・http は閉じる
    assert!(!EMPTY_MAINNET[0].is_filled() && pin_in(EMPTY_MAINNET, 43114).is_none());
    for broken in [
        Pin { escrow: "0x0000000000000000000000000000000000000000", ..FILLED_MAINNET[0] },
        Pin { token: "0x12", ..FILLED_MAINNET[0] },
        Pin { escrow_v2: Some("nope"), ..FILLED_MAINNET[0] },
        Pin { hosts: ["https://a.example/rpc", "https://a.example/rpc"], ..FILLED_MAINNET[0] },
        Pin { hosts: ["http://a.example/rpc", "https://b.example/rpc"], ..FILLED_MAINNET[0] },
        Pin { hard_cap: 0, ..FILLED_MAINNET[0] },
    ] {
        assert!(!broken.is_filled(), "{broken:?}");
    }
    // 本番網の行が無いあいだ、新しい出品は Fuji
    if crate::p2p_market_pins::MAINNET_PINS.is_empty() {
        assert_eq!(listing_pin().chain_id, 43113);
        assert_eq!(all_pins().len(), 1);
    }
}

// ---------------------------------------------------------------------------
// 出品の検査
// ---------------------------------------------------------------------------

#[test]
fn a_valid_signed_listing_verifies_and_carries_the_pinned_values() {
    let (key, did) = author();
    let listing = verify_listing(&listing_doc(&key, &did, 1), now()).expect("valid");
    assert_eq!((listing.author.as_str(), listing.actor.as_str(), listing.chain_id, listing.revision), (did.as_str(), ACTOR, 43113, 1));
    assert_eq!((listing.escrow.as_str(), listing.token.as_str()), (default_pin().escrow, default_pin().token));
    assert_eq!((listing.price, listing.pay_to.as_str(), listing.kind.as_str()), (1_500_000_000_000_000_000_000, SELLER_WALLET, "physical"));
    assert!(crate::object_post::is_cid(&listing.cid));
    // 手数料の項目は出品に無い（0 は表示側の決まり）
    assert!(listing.doc.get("fee").is_none());
}

#[test]
fn a_tampered_or_forged_listing_is_dropped() {
    let (key, did) = author();
    let doc = listing_doc(&key, &did, 1);
    // 署名後に価格・受取人・題を書き換える
    for (field, value) in [("price", json!("1")), ("payTo", json!(BUYER_WALLET)), ("title", json!("別の物")), ("revision", json!(2))] {
        let mut changed = doc.clone();
        changed[field] = value;
        assert_eq!(verify_listing(&changed, now()), Err("listing_bad_signature"), "{field}");
    }
    // 別人の鍵で署名した物（author は偽装）
    let (other_key, _) = author();
    let forged = sign(&other_key, &did, statement(&did, 1, 1));
    assert_eq!(verify_listing(&forged, now()), Err("listing_bad_signature"));
    // 署名が無い
    let mut unsigned = doc.clone();
    unsigned.as_object_mut().unwrap().remove("proof");
    assert!(verify_listing(&unsigned, now()).is_err());
}

#[test]
fn escrow_token_and_chain_must_match_the_pins_even_when_the_signature_is_valid() {
    let (key, did) = author();
    let other = "0x3333333333333333333333333333333333333333";
    assert_eq!(verify_listing(&with(&did, &key, |d| d["escrow"] = json!(other)), now()), Err("listing_escrow_unpinned"));
    assert_eq!(verify_listing(&with(&did, &key, |d| d["token"] = json!(other)), now()), Err("listing_token_unpinned"));
    for chain in [1u64, 8453, 0] {
        assert_eq!(verify_listing(&with(&did, &key, |d| d["chainId"] = json!(chain)), now()), Err("listing_chain"), "{chain}");
    }
    // 大文字小文字だけの違いは同じアドレス（検査済みの小文字へ直る）
    let upper = default_pin().escrow.to_ascii_uppercase().replacen("0X", "0x", 1);
    assert!(verify_listing(&with(&did, &key, |d| d["escrow"] = json!(upper)), now()).is_ok());
}

#[test]
fn price_must_be_a_positive_exact_atomic_amount_within_the_cap() {
    let (key, did) = author();
    let cap = default_pin().hard_cap;
    for bad in [json!("0"), json!(""), json!("-5"), json!("1.5"), json!("01"), json!(" 7"), json!("1e18"), json!(5), json!((cap + 1).to_string()), json!("1".repeat(40))] {
        let result = verify_listing(&with(&did, &key, |d| d["price"] = bad.clone()), now());
        assert!(result.is_err(), "{bad}");
    }
    assert_eq!(verify_listing(&with(&did, &key, |d| d["price"] = json!(cap.to_string())), now()).map(|l| l.price), Ok(cap));
    assert_eq!(verify_listing(&with(&did, &key, |d| d["price"] = json!("1")), now()).map(|l| l.price), Ok(1));
}

#[test]
fn expiry_lifetime_and_clock_rules() {
    let (key, did) = author();
    let expired = with(&did, &key, |d| {
        d["issuedAt"] = json!(iso(-2 * 3_600_000));
        d["expiresAt"] = json!(iso(-3_600_000));
    });
    assert_eq!(verify_listing(&expired, now()), Err("listing_expired"));
    // 発行から30日を超える期限は受け付けない
    let long = with(&did, &key, |d| {
        d["issuedAt"] = json!(iso(-1000));
        d["expiresAt"] = json!(iso(31 * 24 * 3_600_000));
    });
    assert_eq!(verify_listing(&long, now()), Err("listing_malformed"));
    let backwards = with(&did, &key, |d| {
        d["issuedAt"] = json!(iso(60_000));
        d["expiresAt"] = json!(iso(1000));
    });
    assert_eq!(verify_listing(&backwards, now()), Err("listing_malformed"));
    // 未来に発行された物（時計のずれの許容は10分）
    let future = with(&did, &key, |d| {
        d["issuedAt"] = json!(iso(3_600_000));
        d["expiresAt"] = json!(iso(2 * 3_600_000));
    });
    assert_eq!(verify_listing(&future, now()), Err("listing_malformed"));
    // 期限を過ぎたら、同じ出品でも後から落ちる
    let (k2, d2) = author();
    let doc = listing_doc(&k2, &d2, 1);
    assert!(verify_listing(&doc, now()).is_ok());
    assert_eq!(verify_listing(&doc, now() + 8 * 24 * 3_600_000), Err("listing_expired"));
}

#[test]
fn shape_is_closed_and_text_is_bounded() {
    let (key, did) = author();
    assert!(verify_listing(&with(&did, &key, |d| d["extra"] = json!("x")), now()).is_err());
    assert!(verify_listing(&with(&did, &key, |d| d["kind"] = json!("service")), now()).is_err());
    assert!(verify_listing(&with(&did, &key, |d| d["kind"] = json!("digital")), now()).is_ok());
    assert!(verify_listing(&with(&did, &key, |d| d["title"] = json!("")), now()).is_err());
    assert!(verify_listing(&with(&did, &key, |d| d["title"] = json!("   ")), now()).is_err());
    assert!(verify_listing(&with(&did, &key, |d| d["title"] = json!("あ".repeat(121))), now()).is_err());
    assert!(verify_listing(&with(&did, &key, |d| d["title"] = json!("あ".repeat(120))), now()).is_ok());
    assert!(verify_listing(&with(&did, &key, |d| d["title"] = json!("a\nb")), now()).is_err());
    assert!(verify_listing(&with(&did, &key, |d| d["body"] = json!("あ".repeat(2001))), now()).is_err());
    assert!(verify_listing(&with(&did, &key, |d| d["body"] = json!("行1\n行2\t字")), now()).is_ok());
    assert!(verify_listing(&with(&did, &key, |d| d["body"] = json!("x\u{7}y")), now()).is_err());
    assert!(verify_listing(&with(&did, &key, |d| d["listingId"] = json!("ABCDEF0123456789ABCDEF0123456789")), now()).is_err());
    assert!(verify_listing(&with(&did, &key, |d| d["listingId"] = json!("abc")), now()).is_err());
    assert!(verify_listing(&with(&did, &key, |d| d["revision"] = json!(0)), now()).is_err());
    assert!(verify_listing(&with(&did, &key, |d| d["v"] = json!(2)), now()).is_err());
    assert!(verify_listing(&with(&did, &key, |d| d["type"] = json!("hub.post.signed")), now()).is_err());
    for actor in ["http://hub.example/users/x", "https://user:pw@hub.example/users/x", "https://hub.example/users/x?a=1", "https://hub.example/users/x#f", "javascript:alert(1)", "not a url"] {
        assert!(verify_listing(&with(&did, &key, |d| d["actor"] = json!(actor)), now()).is_err(), "{actor}");
    }
    for pay_to in ["0x0000000000000000000000000000000000000000", "0x12", "2222222222222222222222222222222222222222", "0xZZ22222222222222222222222222222222222222"] {
        assert!(verify_listing(&with(&did, &key, |d| d["payTo"] = json!(pay_to)), now()).is_err(), "{pay_to}");
    }
    assert!(verify_listing(&with(&did, &key, |d| d["author"] = json!("did:web:evil.example")), now()).is_err());
    assert!(verify_listing(&json!("string"), now()).is_err());
    assert!(verify_listing(&json!({}), now()).is_err());
}

#[test]
fn the_statement_builder_takes_escrow_and_token_only_from_the_pin() {
    let doc = statement("did:key:zabc", 3, 77);
    assert_eq!((doc["escrow"].as_str(), doc["token"].as_str(), doc["chainId"].as_u64()), (Some(default_pin().escrow), Some(default_pin().token), Some(43113)));
    assert_eq!((doc["price"].as_str(), doc["revision"].as_u64()), (Some("77"), Some(3)));
    let keys: BTreeSet<&str> = doc.as_object().unwrap().keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = LISTING_KEYS.iter().copied().filter(|k| *k != "proof").collect();
    assert_eq!(keys, expected);
}

#[test]
fn a_listing_tombstone_verifies_only_when_signed_by_its_author() {
    let (key, did) = author();
    let stone = verify_listing_tombstone(&tombstone_doc(&key, &did, 2)).expect("valid");
    assert_eq!((stone.author.as_str(), stone.listing_id.as_str(), stone.revision), (did.as_str(), LISTING_ID, 2));
    let (other, _) = author();
    assert_eq!(verify_listing_tombstone(&sign(&other, &did, tombstone_statement(&did, LISTING_ID, 1, &iso(0)))), Err("listing_bad_signature"));
    let mut changed = tombstone_doc(&key, &did, 2);
    changed["revision"] = json!(9);
    assert_eq!(verify_listing_tombstone(&changed), Err("listing_bad_signature"));
    let mut extra = tombstone_statement(&did, LISTING_ID, 1, &iso(0));
    extra["note"] = json!("x");
    assert!(verify_listing_tombstone(&sign(&key, &did, extra)).is_err());
    assert!(is_tombstone_doc(&tombstone_doc(&key, &did, 1)) && !is_listing_doc(&tombstone_doc(&key, &did, 1)));
    assert!(is_listing_doc(&listing_doc(&key, &did, 1)) && !is_tombstone_doc(&listing_doc(&key, &did, 1)));
}

// ---------------------------------------------------------------------------
// 保管（投稿と同じ入れ物・同じ決まり）
// ---------------------------------------------------------------------------

#[test]
fn only_followed_authors_listings_are_stored_and_replaced_by_newer_revisions() {
    let (key, did) = author();
    let mut store = Store::default();
    let first = listing_doc(&key, &did, 1);
    // フォローしていない作者の物は入らない
    let refused = store.absorb(std::slice::from_ref(&first), &[], &allow(&[]), None);
    assert_eq!((refused.posts, refused.refused.get("not_followed").copied()), (0, Some(1)));
    assert!(store.listings.is_empty());
    let accepted = store.absorb(std::slice::from_ref(&first), &[], &allow(&[&did]), None);
    assert_eq!((accepted.posts, store.listings.len()), (1, 1));
    // 同じ物は重複、古い版は上書き不可
    assert_eq!(store.absorb(std::slice::from_ref(&first), &[], &allow(&[&did]), None).refused.get("duplicate"), Some(&1));
    let second = listing_doc(&key, &did, 2);
    assert_eq!(store.absorb(std::slice::from_ref(&second), &[], &allow(&[&did]), None).posts, 1);
    assert_eq!(store.listings.len(), 1, "新しい版が古い版を置き換える");
    let again = store.absorb(std::slice::from_ref(&first), &[], &allow(&[&did]), None);
    assert_eq!((again.posts, again.refused.get("superseded").copied()), (0, Some(1)));
    let shown = live(&store, &allow(&[&did]));
    assert_eq!((shown.len(), shown[0].revision), (1, 2));
    assert_eq!(find_live(&store, &allow(&[&did]), LISTING_ID, 2).map(|l| l.revision), Some(2));
    assert!(find_live(&store, &allow(&[&did]), LISTING_ID, 1).is_none());
    // フォロー解除で見えなくなり、整理で消える
    assert!(live(&store, &allow(&[])).is_empty());
    assert_eq!(store.prune(&allow(&[])), 1);
    assert!(store.listings.is_empty());
}

#[test]
fn a_swarm_for_one_author_does_not_carry_another_authors_listing() {
    let ((k1, d1), (k2, d2)) = (author(), author());
    let mut store = Store::default();
    let both = allow(&[&d1, &d2]);
    let outcome = store.absorb(&[listing_doc(&k2, &d2, 1)], &[], &both, Some(d1.as_str()));
    assert_eq!((outcome.posts, outcome.refused.get("not_followed").copied()), (0, Some(1)));
    assert_eq!(store.absorb(&[listing_doc(&k1, &d1, 1)], &[], &both, Some(d1.as_str())).posts, 1);
}

#[test]
fn invalid_listings_are_counted_and_never_stored() {
    let (key, did) = author();
    let mut store = Store::default();
    let allowed = allow(&[&did]);
    let bad_pin = with(&did, &key, |d| d["escrow"] = json!("0x3333333333333333333333333333333333333333"));
    let mut tampered = listing_doc(&key, &did, 1);
    tampered["price"] = json!("1");
    let expired = with(&did, &key, |d| {
        d["issuedAt"] = json!(iso(-2 * 3_600_000));
        d["expiresAt"] = json!(iso(-3_600_000));
    });
    let out = store.absorb(&[bad_pin, tampered, expired], &[], &allowed, None);
    assert_eq!(out.posts, 0);
    assert_eq!((out.refused.get("invalid").copied(), out.refused.get("bad_signature").copied(), out.refused.get("expired").copied()), (Some(1), Some(1), Some(1)));
    assert!(store.listings.is_empty());
}

#[test]
fn a_signed_tombstone_withdraws_the_listing_and_keeps_it_from_coming_back() {
    let (key, did) = author();
    let allowed = allow(&[&did]);
    let mut store = Store::default();
    store.absorb(&[listing_doc(&key, &did, 1)], &[], &allowed, None);
    assert_eq!(live(&store, &allowed).len(), 1);
    // 他人の鍵で署名した取り消しは通らない
    let (other_key, _) = author();
    let forged = sign(&other_key, &did, tombstone_statement(&did, LISTING_ID, 1, &iso(0)));
    assert_eq!(store.absorb(&[], &[forged], &allowed, None).tombstones, 0);
    assert_eq!(live(&store, &allowed).len(), 1);
    let out = store.absorb(&[], &[tombstone_doc(&key, &did, 1)], &allowed, None);
    assert_eq!(out.tombstones, 1);
    assert!(live(&store, &allowed).is_empty() && store.listings.is_empty());
    // 取り消し済みの版は再び入らない。より新しい版は入る
    assert_eq!(store.absorb(&[listing_doc(&key, &did, 1)], &[], &allowed, None).refused.get("tombstoned"), Some(&1));
    assert_eq!(store.absorb(&[listing_doc(&key, &did, 2)], &[], &allowed, None).posts, 1);
    // 取り消しだけを配る側にも出る
    let (_, stones) = bundle(&store, &did, &allowed);
    assert_eq!(stones.len(), 1);
}

#[test]
fn a_blocked_author_or_cid_is_neither_stored_shown_nor_distributed() {
    let (key, did) = author();
    let allowed = allow(&[&did]);
    let doc = listing_doc(&key, &did, 1);
    let cid = cid_of(&doc);
    let mut by_author = Store::default();
    by_author.blocklist.authors.insert(did.clone());
    assert_eq!(by_author.absorb(std::slice::from_ref(&doc), &[], &allowed, None).refused.get("blocked"), Some(&1));
    let mut by_cid = Store::default();
    by_cid.blocklist.cids.insert(cid);
    assert_eq!(by_cid.absorb(std::slice::from_ref(&doc), &[], &allowed, None).refused.get("blocked"), Some(&1));
    // 保管後にブロックされたら、表示も配布も止まり、整理で消える
    let mut store = Store::default();
    store.absorb(std::slice::from_ref(&doc), &[], &allowed, None);
    assert_eq!(live(&store, &allowed).len(), 1);
    store.blocklist.authors.insert(did.clone());
    assert!(live(&store, &allowed).is_empty());
    assert_eq!(bundle(&store, &did, &allowed), (Vec::new(), Vec::new()));
    assert!(store.bundle_for(&did, &allowed).is_none());
    assert_eq!(prune(&mut store, &allowed), 1);
}

#[test]
fn listings_travel_in_the_same_bundle_as_posts_and_reabsorb_on_a_peer() {
    let (key, did) = author();
    let allowed = allow(&[&did]);
    let mut source = Store::default();
    source.absorb(&[listing_doc(&key, &did, 1)], &[], &allowed, None);
    let (posts, tombs) = source.bundle_for(&did, &allowed).expect("announced");
    assert_eq!((posts.len(), tombs.len()), (1, 0));
    let mut peer = Store::default();
    assert_eq!(peer.absorb(&posts, &tombs, &allowed, Some(did.as_str())).posts, 1);
    assert_eq!(live(&peer, &allowed).len(), 1);
    // 取り消しも同じ入れ物で渡る
    source.absorb(&[], &[tombstone_doc(&key, &did, 1)], &allowed, None);
    let (posts, tombs) = source.bundle_for(&did, &allowed).expect("tombstone is announced");
    assert_eq!((posts.len(), tombs.len()), (0, 1));
    assert_eq!(peer.absorb(&posts, &tombs, &allowed, Some(did.as_str())).tombstones, 1);
    assert!(live(&peer, &allowed).is_empty());
}

#[test]
fn the_store_survives_a_save_and_load() {
    let (key, did) = author();
    let allowed = allow(&[&did]);
    let dir = std::env::temp_dir().join(format!("p2p-market-store-{}", crate::media_swarm_net::random_hex(8)));
    let storage = dir.to_string_lossy().into_owned();
    let mut store = Store::default();
    store.absorb(&[listing_doc(&key, &did, 1)], &[], &allowed, None);
    store.save(&storage).expect("saved");
    let loaded = Store::load(&storage);
    assert_eq!(live(&loaded, &allowed).len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// calldata
// ---------------------------------------------------------------------------

fn words(data: &str) -> (String, Vec<String>) {
    let body = data.strip_prefix("0x").expect("0x");
    (body[..8].to_owned(), body[8..].as_bytes().chunks(64).map(|c| String::from_utf8(c.to_vec()).unwrap()).collect())
}

fn pad_address(address: &str) -> String {
    format!("{:0>64}", address.trim_start_matches("0x"))
}

fn pad_amount(amount: u128) -> String {
    format!("{amount:064x}")
}

#[test]
fn keccak_and_the_approve_selector_match_known_values() {
    assert_eq!(hex(&keccak(b"")), "0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470");
    assert_eq!(hex(&selector("approve(address,uint256)")), "0x095ea7b3");
    assert_eq!(hex(&selector("transfer(address,uint256)")), "0xa9059cbb");
}

#[test]
fn approve_calldata_is_the_exact_price_never_unlimited() {
    let pin = default_pin();
    let price = 1_500_000_000_000_000_000_000u128;
    let data = approve_calldata(pin.escrow, price).unwrap();
    let (selector, args) = words(&data);
    assert_eq!(selector, "095ea7b3");
    assert_eq!(args, vec![pad_address(pin.escrow), pad_amount(price)]);
    assert_eq!(data.len(), 2 + 8 + 128);
    assert!(!data.contains(&"f".repeat(32)), "上限なしの承認を含まない");
    assert!(approve_calldata("0x12", 1).is_none());
}

#[test]
fn fund_direct_calldata_has_the_exact_layout() {
    let pin = default_pin();
    let contract = [0xabu8; 32];
    let data = fund_direct_calldata(&contract, SELLER_WALLET, pin.token, 42).unwrap();
    let (selector_hex, args) = words(&data);
    assert_eq!(selector_hex, hex(&selector("fundDirect(bytes32,address,address,uint128)"))[2..]);
    assert_eq!(args, vec!["ab".repeat(32), pad_address(SELLER_WALLET), pad_address(pin.token), pad_amount(42)]);
    assert!(fund_direct_calldata(&contract, "0x12", pin.token, 1).is_none());
    assert!(fund_direct_calldata(&contract, SELLER_WALLET, "nope", 1).is_none());
}

#[test]
fn the_purchase_pays_the_verified_listing_through_the_pinned_escrow_and_token_only() {
    let (key, did) = author();
    let listing = verify_listing(&listing_doc(&key, &did, 1), now()).unwrap();
    let pin = default_pin();
    let nonce = [9u8; 16];
    let purchase = build_purchase(&listing, BUYER_WALLET, &nonce).expect("built");
    assert_eq!(purchase.chain_id, 43113);
    assert_eq!(purchase.calls.len(), 2);
    // 1つ目：トークンへの approve(escrow, 価格ちょうど)。宛先は固定したトークン。
    assert_eq!(purchase.calls[0].0, pin.token);
    assert_eq!(purchase.calls[0].1, approve_calldata(pin.escrow, listing.price).unwrap());
    // 2つ目：固定したエスクローへの fundDirect。受取人は検査済みの出品の payTo、トークンは固定値、金額は価格ちょうど。
    let contract = contract_id(&listing.listing_id, 1, BUYER_WALLET, &nonce).unwrap();
    assert_eq!(purchase.calls[1].0, pin.escrow);
    assert_eq!(purchase.calls[1].1, fund_direct_calldata(&contract, SELLER_WALLET, pin.token, listing.price).unwrap());
    let (_, args) = words(&purchase.calls[1].1);
    assert_eq!((args[1].clone(), args[2].clone(), args[3].clone()), (pad_address(SELLER_WALLET), pad_address(pin.token), pad_amount(listing.price)));
    assert_eq!(purchase.contract_id, hex(&contract));
    assert_eq!(purchase.escrow_id, hex(&escrow_id_for(BUYER_WALLET, &contract).unwrap()));
    // 確認の文に、金額・支払先・ネットワーク・手数料0が出る
    for needle in ["手数料0", "Avalanche Fuji", SELLER_WALLET, "1500", "JPYC"] {
        assert!(purchase.summary.contains(needle), "{needle}: {}", purchase.summary);
    }
}

#[test]
fn a_listing_with_a_wrong_pin_or_an_own_listing_cannot_be_turned_into_a_payment() {
    let (key, did) = author();
    let listing = verify_listing(&listing_doc(&key, &did, 1), now()).unwrap();
    let nonce = [1u8; 16];
    let mut wrong_escrow = listing.clone();
    wrong_escrow.escrow = "0x3333333333333333333333333333333333333333".into();
    assert_eq!(build_purchase(&wrong_escrow, BUYER_WALLET, &nonce), Err("listing_escrow_unpinned"));
    let mut wrong_token = listing.clone();
    wrong_token.token = "0x3333333333333333333333333333333333333333".into();
    assert_eq!(build_purchase(&wrong_token, BUYER_WALLET, &nonce), Err("listing_escrow_unpinned"));
    let mut mainnet = listing.clone();
    mainnet.chain_id = 8453;
    assert_eq!(build_purchase(&mainnet, BUYER_WALLET, &nonce), Err("listing_chain"));
    let mut over = listing.clone();
    over.price = default_pin().hard_cap + 1;
    assert_eq!(build_purchase(&over, BUYER_WALLET, &nonce), Err("listing_price"));
    let mut free = listing.clone();
    free.price = 0;
    assert_eq!(build_purchase(&free, BUYER_WALLET, &nonce), Err("listing_price"));
    // 売り手自身は買えない（大文字小文字は無視）
    assert_eq!(build_purchase(&listing, &SELLER_WALLET.to_ascii_uppercase().replacen("0X", "0x", 1), &nonce), Err("p2p_own_listing"));
    assert!(build_purchase(&listing, "0x12", &nonce).is_err());
}

#[test]
fn every_order_gets_a_fresh_contract_id() {
    let a = contract_id(LISTING_ID, 1, BUYER_WALLET, &[1u8; 16]).unwrap();
    let b = contract_id(LISTING_ID, 1, BUYER_WALLET, &[2u8; 16]).unwrap();
    assert_ne!(a, b, "乱数が違えば別の注文");
    assert_ne!(a, contract_id(LISTING_ID, 2, BUYER_WALLET, &[1u8; 16]).unwrap(), "版が違えば別の注文");
    assert_ne!(a, contract_id(LISTING_ID, 1, SELLER_WALLET, &[1u8; 16]).unwrap(), "買い手が違えば別の注文");
    assert_eq!(a, contract_id(LISTING_ID, 1, &BUYER_WALLET.to_ascii_uppercase().replacen("0X", "0x", 1), &[1u8; 16]).unwrap(), "アドレスの大文字小文字は無関係");
    assert!(contract_id("short", 1, BUYER_WALLET, &[1u8; 16]).is_none());
    assert!(contract_id(LISTING_ID, 1, "0x12", &[1u8; 16]).is_none());
    // 同じ出品を同じ人が続けて買う想定で、乱数ごとにエスクロー ID も別
    let c = escrow_id_for(BUYER_WALLET, &a).unwrap();
    assert_ne!(c, escrow_id_for(BUYER_WALLET, &b).unwrap());
    assert_ne!(c, escrow_id_for(SELLER_WALLET, &a).unwrap());
}

#[test]
fn escrow_id_matches_the_contract_formula() {
    // keccak256(abi.encode(keccak256("p2p"), buyer, contractId))
    let contract = [0x11u8; 32];
    let mut data = keccak(b"p2p").to_vec();
    data.extend_from_slice(&[0u8; 12]);
    data.extend_from_slice(&unhex(BUYER_WALLET).unwrap());
    data.extend_from_slice(&contract);
    assert_eq!(data.len(), 96);
    assert_eq!(escrow_id_for(BUYER_WALLET, &contract), Some(keccak(&data)));
}

#[test]
fn action_calldata_targets_the_order_and_only_the_known_actions_parse() {
    let id = [0x5au8; 32];
    for (name, signature) in [("markShipped", "markShipped(bytes32)"), ("confirm", "confirm(bytes32)"), ("release", "release(bytes32)"), ("reclaim", "reclaim(bytes32)"), ("refundBySeller", "refundBySeller(bytes32)")] {
        let action = Action::parse(name).expect(name);
        assert_eq!(action.name(), name);
        let (selector_hex, args) = words(&action_calldata(action, &id));
        assert_eq!((selector_hex, args), (hex(&selector(signature))[2..].to_owned(), vec!["5a".repeat(32)]));
    }
    // withdraw は引数なし
    let withdraw = action_calldata(Action::Withdraw, &id);
    assert_eq!(withdraw, hex(&selector("withdraw()")));
    for unknown in ["", "fundDirect", "transfer", "approve", "markShipped(bytes32)", "WITHDRAW", "owner"] {
        assert!(Action::parse(unknown).is_none(), "{unknown}");
    }
}

// ---------------------------------------------------------------------------
// 状態の読み取りと、いま押せる操作
// ---------------------------------------------------------------------------

fn escrow_hex(buyer: &str, seller: &str, amount: u128, ship_by: u128, release_at: u128, state: u128) -> String {
    format!("0x{}{}{}{}{}{}{}", pad_address(buyer), pad_address(seller), pad_amount(amount), pad_amount(0), pad_amount(ship_by), pad_amount(release_at), pad_amount(state))
}

fn state(code: u8) -> EscrowState {
    parse_escrow(&escrow_hex(BUYER_WALLET, SELLER_WALLET, 5, 1000, 2000, u128::from(code))).unwrap()
}

#[test]
fn escrow_answers_are_parsed_strictly() {
    let parsed = parse_escrow(&escrow_hex(BUYER_WALLET, SELLER_WALLET, 5, 1000, 2000, 2)).unwrap();
    assert_eq!((parsed.buyer.as_str(), parsed.seller.as_str(), parsed.amount, parsed.ship_by, parsed.release_at, parsed.state), (BUYER_WALLET, SELLER_WALLET, 5, 1000, 2000, 2));
    // 長さ違い・16進でない・状態が範囲外・アドレス語の上位が0でない・金額が128bitを超える
    assert!(parse_escrow("0x").is_err());
    assert!(parse_escrow("0x1234").is_err());
    assert!(parse_escrow(&format!("{}00", escrow_hex(BUYER_WALLET, SELLER_WALLET, 5, 1, 2, 1))).is_err());
    assert!(parse_escrow(&escrow_hex(BUYER_WALLET, SELLER_WALLET, 5, 1, 2, 9)).is_err());
    assert!(parse_escrow(&escrow_hex(BUYER_WALLET, SELLER_WALLET, 5, 1, 2, 1).replacen("0x0000", "0xffff", 1)).is_err());
    let huge = format!("0x{}{}{}{}{}{}{}", pad_address(BUYER_WALLET), pad_address(SELLER_WALLET), "f".repeat(64), pad_amount(0), pad_amount(1), pad_amount(2), pad_amount(1));
    assert!(parse_escrow(&huge).is_err());
    assert_eq!(parse_uint(&format!("0x{}", pad_amount(7))), Ok(7));
    assert!(parse_uint("0x7").is_err());
    assert_eq!(parse_address(&format!("0x{}", pad_address(BUYER_WALLET))).as_deref(), Ok(BUYER_WALLET));
    assert!(parse_address(&format!("0x{}", "f".repeat(64))).is_err());
}

#[test]
fn read_calls_use_the_contract_selectors() {
    assert_eq!(&escrow_read_data(&[1u8; 32])[..10], &hex(&selector("escrows(bytes32)"))[..10]);
    assert_eq!(escrow_read_data(&[1u8; 32]).len(), 2 + 8 + 64);
    let claimable = claimable_read_data(SELLER_WALLET).unwrap();
    assert_eq!(&claimable[..10], &hex(&selector("claimable(address)"))[..10]);
    assert!(claimable.ends_with(&pad_address(SELLER_WALLET)));
    assert!(claimable_read_data("nope").is_none());
    assert_eq!(token_read_data(), hex(&selector("token()")));
}

#[test]
fn roles_and_actions_follow_the_contract_conditions() {
    let funded = state(1);
    let shipped = state(2);
    assert_eq!((role_of(BUYER_WALLET, &funded), role_of(SELLER_WALLET, &funded), role_of("0x3333333333333333333333333333333333333333", &funded)), (Some("buyer"), Some("seller"), None));
    assert_eq!(role_of(BUYER_WALLET, &state(0)), None, "存在しない注文には役割が無い");
    let names = |role: &str, s: &EscrowState, claimable: u128, now: u64| available_actions(role, s, claimable, now).into_iter().map(Action::name).collect::<Vec<_>>();
    // 入金済み
    assert_eq!(names("seller", &funded, 0, 999), vec!["markShipped", "refundBySeller"]);
    assert_eq!(names("seller", &funded, 0, 1000), vec!["refundBySeller"], "出荷期限を過ぎたら出荷済みにはできない");
    assert!(names("buyer", &funded, 0, 999).is_empty());
    assert_eq!(names("buyer", &funded, 0, 1000), vec!["reclaim"]);
    // 出荷済み
    assert_eq!(names("buyer", &shipped, 0, 1999), vec!["confirm"]);
    assert_eq!(names("buyer", &shipped, 0, 2000), vec!["confirm", "release"]);
    assert_eq!(names("seller", &shipped, 0, 1999), vec!["refundBySeller"]);
    assert_eq!(names("seller", &shipped, 0, 2000), vec!["release", "refundBySeller"]);
    // 終わった注文には押せる操作が無い。引き出せる額があるときだけ withdraw
    for done in [state(3), state(4)] {
        assert!(names("buyer", &done, 0, 5000).is_empty() && names("seller", &done, 0, 5000).is_empty());
        assert_eq!(names("seller", &done, 10, 5000), vec!["withdraw"]);
    }
    assert!(available_actions("stranger", &funded, 10, 5000).is_empty());
}

// ---------------------------------------------------------------------------
// 金額の入出力
// ---------------------------------------------------------------------------

#[test]
fn human_prices_parse_exactly_and_refuse_ambiguity() {
    assert_eq!(parse_human_price("12.5", 18), Some(12_500_000_000_000_000_000));
    assert_eq!(parse_human_price("1500", 18), Some(1_500_000_000_000_000_000_000));
    assert_eq!(parse_human_price(" 0.000000000000000001 ", 18), Some(1));
    assert_eq!(parse_human_price("3.", 6), Some(3_000_000));
    for bad in ["", "0", "0.0", ".5", "-1", "1,5", "1e3", "abc", "1.0000000000000000001", "１２", "1 2", "+1", "0x10"] {
        assert_eq!(parse_human_price(bad, 18), None, "{bad:?}");
    }
    assert_eq!(parse_human_price(&"9".repeat(31), 18), None);
}

#[test]
fn amounts_format_without_trailing_zeros() {
    assert_eq!(format_amount(12_500_000_000_000_000_000, 18), "12.5");
    assert_eq!(format_amount(1_500_000_000_000_000_000_000, 18), "1500");
    assert_eq!(format_amount(1, 18), "0.000000000000000001");
    assert_eq!(format_amount(0, 18), "0");
    assert_eq!(format_amount(3_000_000, 6), "3");
    assert_eq!(parse_price("1500000000000000000000"), Some(1_500_000_000_000_000_000_000));
    for bad in ["0", "", "01", "-1", "1.5", "12a", &"9".repeat(40)] {
        assert_eq!(parse_price(bad), None, "{bad:?}");
    }
}

// ---------------------------------------------------------------------------
// 紹介（HubGoodsEscrowV2）。V2 のアドレスは偽の値の表で試す（本物の表は V2 が None のまま）。
// ---------------------------------------------------------------------------

const FAKE_V2: &str = "0x3333333333333333333333333333333333333333";
const FEE_RECIPIENT: &str = "0x4444444444444444444444444444444444444444";
const REFERRER: &str = "0x5555555555555555555555555555555555555555";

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

const SEED_WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

fn seller_key() -> crate::desktop_wallet::testkey::Key {
    let seed = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, SEED_WORDS).unwrap().to_seed("");
    crate::desktop_wallet::testkey::Key::ai_from_seed(&seed)
}

/// 版 2 の出品。`bps > 0` なら、売り手の財布が terms に署名した物。`sign_bps` で署名する率を食い違わせられる。
fn v2_doc(key: &NodeKey, did: &str, revision: u64, price: u128, bps: u16, sign_bps: u16) -> Value {
    let wallet = seller_key();
    let pay_to = wallet.address();
    let pin = &V2_PINS[0];
    let (issued, expires) = (iso(-60_000), iso(7 * 24 * 3_600_000));
    let new = NewListing { author: did, actor: ACTOR, listing_id: LISTING_ID, title: "紹介つき", body: "本文", kind: "digital", price, pay_to: &pay_to, revision };
    let terms = (bps > 0).then(|| {
        let contract = terms_contract_id(LISTING_ID, revision).unwrap();
        let typed = terms_typed_data(pin.chain_id, FAKE_V2, &contract, pin.token, price, sign_bps, terms_deadline(parse_ms(&expires).unwrap()));
        wallet.sign_typed(&typed, pin.chain_id).unwrap()
    });
    sign(key, did, listing_statement_v2(&new, pin, &issued, &expires, bps, terms.as_deref()).expect("v2 pinned"))
}

#[test]
fn the_real_pin_table_pins_the_fuji_v2_deployment_only_and_v1_keeps_working() {
    // The pin is the deployment record, byte for byte (address, token, chain); mainnet rows do not exist.
    let record: Value = serde_json::from_str(include_str!("../../../../smart-wallet-contracts/deployments/avalanche-fuji/HubGoodsEscrowV2.json")).unwrap();
    let pin = default_pin();
    assert_eq!(record["chainId"].as_u64(), Some(pin.chain_id));
    assert_eq!(record["address"].as_str().map(str::to_ascii_lowercase).as_deref(), pin.escrow_v2);
    assert_eq!(record["token"].as_str().map(str::to_ascii_lowercase).as_deref(), Some(pin.token));
    assert!(referral_enabled());
    assert!(PINS.iter().all(|p| !p.mainnet && p.chain_id == 43_113));
    let (key, did) = author();
    let doc = v2_doc(&key, &did, 1, 1_000, 500, 500);
    // 本物の表では版 2 は通らない（V2 が固定されていない）。
    assert_eq!(verify_listing(&doc, now()), Err("listing_escrow_unpinned"));
    assert_eq!(verify_listing(&listing_doc(&key, &did, 1), now()).map(|l| (l.version, l.referral_bps)), Ok((1, 0)));
}

#[test]
fn a_v2_listing_needs_the_sellers_wallet_signature_over_price_rate_and_listing() {
    let (key, did) = author();
    let ok = verify_listing_in(&V2_PINS, &v2_doc(&key, &did, 1, 2_000, 1_000, 1_000), now()).expect("valid");
    assert_eq!((ok.version, ok.referral_bps, ok.escrow.as_str()), (2, 1_000, FAKE_V2));
    assert_eq!(referral_amount(ok.price, ok.referral_bps), 200);
    // 署名した率と出品の率が違う・価格が違う・版が違う・別の財布が支払先、は全部通らない。
    assert_eq!(verify_listing_in(&V2_PINS, &v2_doc(&key, &did, 1, 2_000, 1_000, 999), now()), Err("listing_terms_invalid"));
    let mut price = v2_doc(&key, &did, 1, 2_000, 1_000, 1_000);
    price["price"] = json!("2001");
    assert_eq!(verify_listing_in(&V2_PINS, &sign(&key, &did, strip_proof(&price)), now()), Err("listing_terms_invalid"));
    let mut revision = v2_doc(&key, &did, 1, 2_000, 1_000, 1_000);
    revision["revision"] = json!(2);
    assert_eq!(verify_listing_in(&V2_PINS, &sign(&key, &did, strip_proof(&revision)), now()), Err("listing_terms_invalid"));
    let mut other_wallet = v2_doc(&key, &did, 1, 2_000, 1_000, 1_000);
    other_wallet["payTo"] = json!(SELLER_WALLET);
    assert_eq!(verify_listing_in(&V2_PINS, &sign(&key, &did, strip_proof(&other_wallet)), now()), Err("listing_terms_invalid"));
    // 率があるのに terms が無い・率が 0 なのに terms がある・率が上限超え、も通らない。
    let mut none = v2_doc(&key, &did, 1, 2_000, 1_000, 1_000);
    none.as_object_mut().unwrap().remove("terms");
    assert_eq!(verify_listing_in(&V2_PINS, &sign(&key, &did, strip_proof(&none)), now()), Err("listing_terms_invalid"));
    let mut zero = v2_doc(&key, &did, 1, 2_000, 1_000, 1_000);
    zero["referralBps"] = json!(0);
    assert_eq!(verify_listing_in(&V2_PINS, &sign(&key, &did, strip_proof(&zero)), now()), Err("listing_terms_invalid"));
    let mut over = v2_doc(&key, &did, 1, 2_000, 1_000, 1_000);
    over["referralBps"] = json!(10_001);
    assert_eq!(verify_listing_in(&V2_PINS, &sign(&key, &did, strip_proof(&over)), now()), Err("listing_malformed"));
    // 率 0 の版 2 は terms なしで通る。V1 の出品は V1 エスクローのまま通る（V2 の表でも）。
    assert_eq!(verify_listing_in(&V2_PINS, &v2_doc(&key, &did, 1, 2_000, 0, 0), now()).map(|l| l.referral_bps), Ok(0));
    assert_eq!(verify_listing_in(&V2_PINS, &listing_doc(&key, &did, 1), now()).map(|l| l.version), Ok(1));
    // 上限は決めない：10000（全額）まで。
    assert!(verify_listing_in(&V2_PINS, &v2_doc(&key, &did, 1, 2_000, 10_000, 10_000), now()).is_ok());
}

fn strip_proof(doc: &Value) -> Value {
    let mut copy = doc.clone();
    copy.as_object_mut().unwrap().remove("proof");
    copy
}

#[test]
fn the_terms_digest_matches_the_wallets_own_eip712_digest() {
    let wallet = seller_key();
    let contract = terms_contract_id(LISTING_ID, 3).unwrap();
    let typed = terms_typed_data(43113, FAKE_V2, &contract, V2_PINS[0].token, 12_345, 777, 1_900_000_000);
    let signature = wallet.sign_typed(&typed, 43113).unwrap();
    let digest = terms_digest(43113, FAKE_V2, &contract, V2_PINS[0].token, 12_345, 777, 1_900_000_000).unwrap();
    assert_eq!(recover_digest(&digest, &signature), Some(wallet.address()));
    // 率・価格・契約 ID・エスクロー・チェーンのどれかが違えば、別の人に復元される。
    for other in [
        terms_digest(43113, FAKE_V2, &contract, V2_PINS[0].token, 12_345, 778, 1_900_000_000),
        terms_digest(43113, FAKE_V2, &contract, V2_PINS[0].token, 12_346, 777, 1_900_000_000),
        terms_digest(43113, FAKE_V2, &terms_contract_id(LISTING_ID, 4).unwrap(), V2_PINS[0].token, 12_345, 777, 1_900_000_000),
        terms_digest(43113, "0x3333333333333333333333333333333333333334", &contract, V2_PINS[0].token, 12_345, 777, 1_900_000_000),
        terms_digest(1, FAKE_V2, &contract, V2_PINS[0].token, 12_345, 777, 1_900_000_000),
    ] {
        assert_ne!(recover_digest(&other.unwrap(), &signature), Some(wallet.address()));
    }
}

#[test]
fn a_v2_purchase_with_a_referrer_carries_the_rate_the_terms_and_the_listing_contract_id() {
    let (key, did) = author();
    let listing = verify_listing_in(&V2_PINS, &v2_doc(&key, &did, 2, 10_000, 2_500, 2_500), now()).unwrap();
    let nonce = [9u8; 16];
    let p = build_purchase_in(&V2_PINS, &listing, BUYER_WALLET, &nonce, Some(REFERRER), Some(FEE_RECIPIENT)).unwrap();
    assert_eq!((p.referrer.as_deref(), p.referral_bps, p.referral_amount, p.escrow.as_str()), (Some(REFERRER), 2_500, 2_500, FAKE_V2));
    let terms_id = terms_contract_id(LISTING_ID, 2).unwrap();
    assert_eq!(p.contract_id, hex(&terms_id));
    assert_eq!(p.calls[0].0, V2_PINS[0].token);
    assert_eq!(p.calls[0].1, approve_calldata(FAKE_V2, 10_000).unwrap());
    assert_eq!(p.calls[1].0, FAKE_V2);
    let sig = unhex(&listing.terms).unwrap();
    assert_eq!(p.calls[1].1, fund_direct_v2_calldata(&terms_id, &listing.pay_to, V2_PINS[0].token, 10_000, REFERRER, 2_500, terms_deadline(listing.expires_ms), &sig).unwrap());
    // 売り手の取り分から出る・買い手の支払いは同じ、が確認文に出る。
    assert!(p.summary.contains(REFERRER) && p.summary.contains("紹介額"));
    // 入金のあとの読み戻し：紹介者と紹介額まで一致して初めて「入金済み」。
    let escrow = |state: u8, referrer: Option<&str>, referral: u128| EscrowState { buyer: BUYER_WALLET.into(), seller: listing.pay_to.clone(), amount: 10_000, fee_base: 0, referral_amount: referral, referrer: referrer.map(str::to_owned), ship_by: 1, release_at: 2, state };
    assert!(funded_matches(&escrow(1, Some(REFERRER), 2_500), BUYER_WALLET, &listing, &p));
    assert!(!funded_matches(&escrow(1, None, 0), BUYER_WALLET, &listing, &p), "契約が terms を受けず紹介なしで入った");
    assert!(!funded_matches(&escrow(1, Some(REFERRER), 2_499), BUYER_WALLET, &listing, &p));
    assert!(!funded_matches(&escrow(1, Some(SELLER_WALLET), 2_500), BUYER_WALLET, &listing, &p));
}

#[test]
fn self_referral_by_the_buyer_the_seller_or_the_fee_recipient_is_dropped_before_the_call_is_built() {
    let (key, did) = author();
    let listing = verify_listing_in(&V2_PINS, &v2_doc(&key, &did, 1, 10_000, 1_000, 1_000), now()).unwrap();
    let nonce = [1u8; 16];
    for bad in [BUYER_WALLET, listing.pay_to.as_str(), FEE_RECIPIENT, "0x0000000000000000000000000000000000000000", "0x12", "nope"] {
        let p = build_purchase_in(&V2_PINS, &listing, BUYER_WALLET, &nonce, Some(bad), Some(FEE_RECIPIENT)).unwrap();
        assert_eq!((p.referrer, p.referral_amount), (None, 0), "{bad}");
        // 紹介なしの買い：注文ごとの乱数の contractId、紹介者ゼロ・率 0・terms 空。
        assert_eq!(p.contract_id, hex(&contract_id(LISTING_ID, 1, BUYER_WALLET, &nonce).unwrap()));
        let data = unhex(&p.calls[1].1).unwrap();
        assert_eq!(&data[4 + 4 * 32..4 + 7 * 32], &[0u8; 96][..], "{bad}");
        assert_eq!(data.len(), 4 + 9 * 32);
    }
    // 紹介者なし・率 0 の出品・V1 の出品では、紹介者を渡しても使わない。
    assert!(build_purchase_in(&V2_PINS, &listing, BUYER_WALLET, &nonce, None, None).unwrap().referrer.is_none());
    let zero = verify_listing_in(&V2_PINS, &v2_doc(&key, &did, 1, 10_000, 0, 0), now()).unwrap();
    assert!(build_purchase_in(&V2_PINS, &zero, BUYER_WALLET, &nonce, Some(REFERRER), None).unwrap().referrer.is_none());
    let v1 = verify_listing_in(&V2_PINS, &listing_doc(&key, &did, 1), now()).unwrap();
    let p = build_purchase_in(&V2_PINS, &v1, BUYER_WALLET, &nonce, Some(REFERRER), None).unwrap();
    assert_eq!((p.referrer, p.escrow.as_str()), (None, V2_PINS[0].escrow));
    // V2 の表でも、V1 の出品は V1 の fundDirect（4 引数）のまま。
    assert_eq!(unhex(&p.calls[1].1).unwrap().len(), 4 + 4 * 32);
}

#[test]
fn the_default_purchase_path_is_still_v1_while_v2_is_unset() {
    let (key, did) = author();
    let listing = verify_listing(&listing_doc(&key, &did, 1), now()).unwrap();
    let p = build_purchase(&listing, BUYER_WALLET, &[3u8; 16]).unwrap();
    assert_eq!((p.escrow.as_str(), p.referrer.is_none()), (default_pin().escrow, true));
    assert_eq!(unhex(&p.calls[1].1).unwrap().len(), 4 + 4 * 32);
}

#[test]
fn escrow_state_reads_both_the_v1_and_the_v2_layout() {
    let word = |n: u128| format!("{n:064x}");
    let addr = |a: &str| format!("{:0>64}", a.trim_start_matches("0x"));
    let v1 = format!("0x{}{}{}{}{}{}{}", addr(BUYER_WALLET), addr(SELLER_WALLET), word(5), word(0), word(1000), word(2000), word(1));
    let v2 = format!("0x{}{}{}{}{}{}{}{}{}", addr(BUYER_WALLET), addr(SELLER_WALLET), word(5), word(0), word(2), addr(REFERRER), word(1000), word(2000), word(2));
    let a = parse_escrow(&v1).unwrap();
    assert_eq!((a.referrer, a.referral_amount, a.state, a.ship_by), (None, 0, 1, 1000));
    let b = parse_escrow(&v2).unwrap();
    assert_eq!((b.referrer.as_deref(), b.referral_amount, b.state, b.ship_by, b.release_at), (Some(REFERRER), 2, 2, 1000, 2000));
    let zero = v2.replace(&addr(REFERRER), &addr("0x0000000000000000000000000000000000000000"));
    assert_eq!(parse_escrow(&zero).unwrap().referrer, None);
    assert!(parse_escrow(&format!("{v2}00")).is_err());
}

#[test]
fn the_referral_link_carries_the_listing_and_the_address_in_the_fragment_and_round_trips() {
    let link = referral_link("https://hub.example/", LISTING_ID, 3, "0xABCDEFabcdefABCDEFabcdefABCDEFabcdefABCD").unwrap();
    assert_eq!(link, format!("https://hub.example/p2p/listing/{LISTING_ID}?rev=3#ref=0xabcdefabcdefabcdefabcdefabcdefabcdefabcd"));
    assert!(!link.split('#').next().unwrap().contains("0xabcdef"), "アドレスは断片だけ");
    assert_eq!(parse_referral_link(&link), Some((LISTING_ID.to_owned(), 3, "0xabcdefabcdefabcdefabcdefabcdefabcdefabcd".to_owned())));
    assert!(referral_link("https://hub.example", LISTING_ID, 1, "0x0000000000000000000000000000000000000000").is_none());
    assert!(referral_link("https://hub.example", "xyz", 1, REFERRER).is_none());
    for bad in [
        format!("https://hub.example/p2p/listing/{LISTING_ID}"),
        format!("https://hub.example/p2p/listing/{LISTING_ID}#ref=0x12"),
        format!("https://hub.example/p2p/listing/{LISTING_ID}?rev=0#ref={REFERRER}"),
        format!("https://hub.example/market/products/{LISTING_ID}#ref={REFERRER}"),
        format!("ftp://hub.example/p2p/listing/{LISTING_ID}#ref={REFERRER}"),
        format!("https://hub.example/p2p/listing/{LISTING_ID}/x#ref={REFERRER}"),
    ] {
        assert_eq!(parse_referral_link(&bad), None, "{bad}");
    }
}

#[test]
fn a_v2_listing_publishes_through_the_statement_only_when_v2_is_pinned() {
    let (_, did) = author();
    let new = NewListing { author: &did, actor: ACTOR, listing_id: LISTING_ID, title: "t", body: "", kind: "digital", price: 1, pay_to: SELLER_WALLET, revision: 1 };
    // The real table pins the Fuji V2 escrow, so the statement names exactly that address.
    let real = listing_statement_v2(&new, default_pin(), &iso(0), &iso(1000), 0, None).unwrap();
    assert_eq!(real["escrow"].as_str(), default_pin().escrow_v2);
    let doc = listing_statement_v2(&new, &V2_PINS[0], &iso(0), &iso(1000), 0, Some("0xdead")).unwrap();
    assert_eq!((doc["v"].as_u64(), doc["escrow"].as_str(), doc["referralBps"].as_u64(), doc.get("terms").is_none()), (Some(2), Some(FAKE_V2), Some(0), true));
}