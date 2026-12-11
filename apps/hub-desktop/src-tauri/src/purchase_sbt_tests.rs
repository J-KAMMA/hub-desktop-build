//! 購入の証（SBT）の端末側の試験。共有の試験値（purchase-commitment-vectors.json）と1つずつ照らす。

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
fn h32(text: &str) -> [u8; 32] { unhex::<32>(text).unwrap() }
fn h20(text: &str) -> [u8; 20] { unhex::<20>(text).unwrap() }

fn store(v: &Value) -> MemStore { MemStore::with(s(&v["mnemonic"])) }

struct MemOrigins(Mutex<Vec<String>>);
impl MemOrigins { fn new() -> Self { MemOrigins(Mutex::new(Vec::new())) } }
impl OriginStore for MemOrigins {
    fn approved(&self, origin: &str) -> Result<bool, String> { Ok(self.0.lock().unwrap().iter().any(|o| o == origin)) }
    fn approve(&self, origin: &str) -> Result<(), String> { self.0.lock().unwrap().push(origin.to_owned()); Ok(()) }
}

fn request(v: &Value, index: u32) -> RevealRequest {
    let c = &v["revealChallenge"];
    let m = &c["message"];
    RevealRequest {
        index,
        chain_id: v["chainId"].as_u64().unwrap(),
        sbt: s(&v["sbtAddress"]).to_owned(),
        product_key: s(&v["product"]["productKey"]).to_owned(),
        hub_origin: s(&m["hubOrigin"]).to_owned(),
        gate_id: s(&m["gateId"]).to_owned(),
        gate_version: s(&m["gateVersion"]).parse().unwrap(),
        nonce: s(&m["nonce"]).to_owned(),
        expires_at: s(&m["expiresAt"]).parse().unwrap(),
    }
}

const NOW: u64 = 4_102_444_800 - 60;

/// holderOf / commitmentOf / eth_chainId に答える台本。`owners`: commitment(hex) -> holder、`commitments`: holder(小文字hex) -> commitment。
fn chain(owners: HashMap<String, [u8; 20]>, commitments: HashMap<String, [u8; 32]>) -> Fake {
    let fake = Fake::new();
    let holder_of = selector("holderOf(bytes32)");
    let commitment_of_sel = selector("commitmentOf(address)");
    *fake.rpc.lock().unwrap() = Some(Box::new(move |_url, method, params| {
        if method == "eth_chainId" { return Ok(json!("0xa869")); }
        assert_eq!(method, "eth_call");
        let data = unhex_vec(params[0]["data"].as_str().unwrap());
        let arg = &data[4..];
        if data[..4] == holder_of {
            let key = hex(arg);
            return Ok(json!(hex(&owners.get(&key).map(word_address).unwrap_or([0; 32]))));
        }
        assert_eq!(data[..4], commitment_of_sel);
        let address = hex(&arg[12..]);
        Ok(json!(hex(&commitments.get(&address).copied().unwrap_or([0; 32]))))
    }));
    fake
}

fn unhex_vec(text: &str) -> Vec<u8> {
    let body = text.strip_prefix("0x").unwrap();
    (0..body.len() / 2).map(|i| u8::from_str_radix(&body[i * 2..i * 2 + 2], 16).unwrap()).collect()
}

#[test]
fn every_vector_value_matches() {
    let v = vectors();
    let seeds = store(&v);
    let keys = Keys::load(&seeds).unwrap();
    let chain_id = v["chainId"].as_u64().unwrap();
    let sbt = h20(s(&v["sbtAddress"]));
    let product = &v["product"];
    assert_eq!(hex(&product_key_of(s(&product["commerceOrigin"]), s(&product["productUuid"]))), s(&product["productKey"]));
    for holder in v["holders"].as_array().unwrap() {
        let i = holder["index"].as_u64().unwrap() as u32;
        // 路径（硬化のみ）。文書の表記と実装の添字が一致する。
        assert_eq!(s(&holder["signingPath"]), format!("m/44'/60'/7713'/0'/{i}'"));
        assert_eq!(s(&holder["secretPath"]), format!("m/44'/60'/7713'/1'/{i}'"));
        assert_eq!(hex(&*keys.derive(BRANCH_SIGNING, i).unwrap()), s(&holder["signingPrivateKey"]));
        assert_eq!(hex(&*keys.derive(BRANCH_SECRET, i).unwrap()), s(&holder["secretIkm"]));
        let address = keys.holder(i).unwrap();
        assert_eq!(hex(&address).to_lowercase(), s(&holder["holder"]).to_lowercase());
        let secret = keys.secret(i).unwrap();
        assert_eq!(hex(&*secret), s(&holder["secret"]));
        let inner = inner_of(&secret, &address);
        assert_eq!(hex(&inner), s(&holder["inner"]));
        let commitment = commitment_of(chain_id, &sbt, &h32(s(&product["productKey"])), &inner);
        assert_eq!(hex(&commitment), s(&holder["commitment"]));
        assert_eq!(prepare(&seeds, i).unwrap().inner, s(&holder["inner"]));
    }
}

#[test]
fn reveal_digest_and_signature_match_the_vector() {
    let v = vectors();
    let c = &v["revealChallenge"];
    let m = &c["message"];
    let digest = reveal_digest(
        v["chainId"].as_u64().unwrap(), &h20(s(&v["sbtAddress"])), s(&m["hubOrigin"]), s(&m["gateId"]), s(&m["gateVersion"]).parse().unwrap(),
        &h32(s(&m["nonce"])), s(&m["expiresAt"]).parse().unwrap(), &h32(s(&m["commitment"])),
    );
    assert_eq!(hex(&digest), s(&c["digest"]));
    let keys = Keys::load(&store(&v)).unwrap();
    assert_eq!(sign_digest(&keys.signing_key(0).unwrap(), &digest).unwrap(), s(&c["signature"]));
    // 署名から戻した人が、ベクトルの signer。
    let signature = unhex_vec(s(&c["signature"]));
    let sig = k256::ecdsa::Signature::from_slice(&signature[..64]).unwrap();
    let rec = k256::ecdsa::RecoveryId::from_byte(signature[64] - 27).unwrap();
    let key = k256::ecdsa::VerifyingKey::recover_from_prehash(&digest, &sig, rec).unwrap();
    let point = key.to_encoded_point(false);
    assert_eq!(hex(&keccak(&point.as_bytes()[1..])[12..]).to_lowercase(), s(&c["signer"]).to_lowercase());
}

#[test]
fn full_reveal_produces_the_vector_signature() {
    let v = vectors();
    let seeds = store(&v);
    let holder = keys_holder(&seeds, 0);
    let commitment = s(&v["revealChallenge"]["message"]["commitment"]).to_owned();
    let net = chain(HashMap::from([(commitment.clone(), holder)]), HashMap::new());
    let answer = Answer::yes();
    let origins = MemOrigins::new();
    let out = block_on(reveal(&net, &answer, &seeds, &origins, &request(&v, 0), &|| NOW)).unwrap();
    assert_eq!(out.signature, s(&v["revealChallenge"]["signature"]));
    assert_eq!(out.commitment, commitment);
    assert_eq!(&*out.secret, s(&v["holders"][0]["secret"]));
    assert_eq!(out.product_key, s(&v["product"]["productKey"]));
    assert_eq!(answer.asked(), 1);
}

fn keys_holder(seeds: &MemStore, index: u32) -> [u8; 20] { Keys::load(seeds).unwrap().holder(index).unwrap() }

#[test]
fn wrong_index_and_hardened_mismatch() {
    let v = vectors();
    let seeds = store(&v);
    let keys = Keys::load(&seeds).unwrap();
    // 添字が違えば、鍵も秘密も別。
    assert_ne!(*keys.derive(BRANCH_SIGNING, 1).unwrap(), *keys.derive(BRANCH_SIGNING, 0).unwrap());
    assert_ne!(*keys.secret(1).unwrap(), *keys.secret(0).unwrap());
    // 硬化の印がついた添字（2^31 以上）は拒否する。
    assert_eq!(keys.derive(BRANCH_SIGNING, 0x8000_0000).unwrap_err(), "purchase_sbt_index_invalid");
    assert_eq!(prepare(&seeds, 0x8000_0000).err().unwrap(), "purchase_sbt_index_invalid");
    // 最後の硬化でない道は、ベクトルの鍵と一致しない（硬化で導出していることの裏）。
    let seed = seed_bytes(&seeds).unwrap();
    let master = Xpriv::new_master(Network::Bitcoin, &seed.0).unwrap();
    let secp = Secp256k1::new();
    let soft: Vec<ChildNumber> = vec![
        ChildNumber::from_hardened_idx(44).unwrap(), ChildNumber::from_hardened_idx(60).unwrap(), ChildNumber::from_hardened_idx(7713).unwrap(),
        ChildNumber::from_hardened_idx(0).unwrap(), ChildNumber::from_normal_idx(0).unwrap(),
    ];
    let soft_key = master.derive_priv(&secp, &soft).unwrap().private_key.secret_bytes();
    assert_ne!(hex(&soft_key), s(&v["holders"][0]["signingPrivateKey"]));
    // 署名の道と秘密の道は別の枝。
    assert_ne!(*keys.derive(BRANCH_SIGNING, 0).unwrap(), *keys.derive(BRANCH_SECRET, 0).unwrap());
    // 違う添字で作った署名は、そのトークンの持ち主ではないので明かさない。
    let holder0 = keys_holder(&seeds, 0);
    let net = chain(HashMap::from([(s(&v["revealChallenge"]["message"]["commitment"]).to_owned(), holder0)]), HashMap::new());
    let answer = Answer::yes();
    let err = block_on(reveal(&net, &answer, &seeds, &MemOrigins::new(), &request(&v, 1), &|| NOW)).unwrap_err();
    assert_eq!(err, "purchase_sbt_not_held");
    assert_eq!(answer.asked(), 0, "持っていないものを示す確認は出さない");
}

#[test]
fn expired_challenge_is_refused_before_anything_else() {
    let v = vectors();
    let seeds = store(&v);
    let net = Fake::new();
    let answer = Answer::yes();
    let origins = MemOrigins::new();
    let mut req = request(&v, 0);
    req.expires_at = 1_000;
    let err = block_on(reveal(&net, &answer, &seeds, &origins, &req, &|| 1_000)).unwrap_err();
    assert_eq!(err, "purchase_sbt_challenge_expired");
    assert!(net.log.lock().unwrap().is_empty(), "期限切れでチェーンに触れない");
    assert_eq!(answer.asked(), 0);
    assert!(origins.0.lock().unwrap().is_empty());
    // 遠すぎる期限も受けない。
    let mut far = request(&v, 0);
    far.expires_at = NOW + MAX_CHALLENGE_TTL_SECS + 1;
    assert_eq!(block_on(reveal(&net, &answer, &seeds, &origins, &far, &|| NOW)).unwrap_err(), "purchase_sbt_challenge_invalid");
}

#[test]
fn challenge_that_expires_during_confirmation_is_not_signed() {
    let v = vectors();
    let seeds = store(&v);
    let holder = keys_holder(&seeds, 0);
    let net = chain(HashMap::from([(s(&v["revealChallenge"]["message"]["commitment"]).to_owned(), holder)]), HashMap::new());
    let ticks = std::sync::atomic::AtomicU64::new(0);
    // clock は呼ぶたびに進む: 最初の検査は通り、確認のあとの再検査で期限切れ。
    let clock = || { let t = ticks.fetch_add(1, std::sync::atomic::Ordering::SeqCst); if t == 0 { NOW } else { 4_102_444_800 } };
    let err = block_on(reveal(&net, &Answer::yes(), &seeds, &MemOrigins::new(), &request(&v, 0), &clock)).unwrap_err();
    assert_eq!(err, "purchase_sbt_challenge_expired");
}

#[test]
fn a_different_hub_origin_gives_a_different_signature() {
    let v = vectors();
    let seeds = store(&v);
    let holder = keys_holder(&seeds, 0);
    let net = chain(HashMap::from([(s(&v["revealChallenge"]["message"]["commitment"]).to_owned(), holder)]), HashMap::new());
    let origins = MemOrigins::new();
    let a = block_on(reveal(&net, &Answer::yes(), &seeds, &origins, &request(&v, 0), &|| NOW)).unwrap();
    let mut other = request(&v, 0);
    other.hub_origin = "https://hub.example.org".into();
    let b = block_on(reveal(&net, &Answer::yes(), &seeds, &origins, &other, &|| NOW)).unwrap();
    assert_ne!(a.signature, b.signature);
    // gate・版・nonce・期限のどれが違っても署名は変わる。
    let base = request(&v, 0);
    let sign_with = |edit: &dyn Fn(&mut RevealRequest)| {
        let mut r = request(&v, 0);
        edit(&mut r);
        block_on(reveal(&net, &Answer::yes(), &seeds, &origins, &r, &|| NOW)).unwrap().signature
    };
    let same = sign_with(&|_| {});
    assert_eq!(same, a.signature);
    assert_ne!(sign_with(&|r| r.gate_id = "gate-vector-2".into()), same);
    assert_ne!(sign_with(&|r| r.gate_version = base.gate_version + 1), same);
    assert_ne!(sign_with(&|r| r.nonce = format!("0x{}", "11".repeat(32))), same);
    assert_ne!(sign_with(&|r| r.expires_at -= 1), same);
}

#[test]
fn first_reveal_to_an_origin_asks_once_and_the_decision_is_kept() {
    let v = vectors();
    let seeds = store(&v);
    let holder = keys_holder(&seeds, 0);
    let net = chain(HashMap::from([(s(&v["revealChallenge"]["message"]["commitment"]).to_owned(), holder)]), HashMap::new());
    let origins = MemOrigins::new();
    let answer = Answer::yes();
    block_on(reveal(&net, &answer, &seeds, &origins, &request(&v, 0), &|| NOW)).unwrap();
    block_on(reveal(&net, &answer, &seeds, &origins, &request(&v, 0), &|| NOW)).unwrap();
    assert_eq!(answer.asked(), 1);
    assert!(answer.1.lock().unwrap()[0].1.contains("https://hub.jkamma.com"));
    // 別の origin はまた聞く。
    let mut other = request(&v, 0);
    other.hub_origin = "https://hub.example.org".into();
    block_on(reveal(&net, &answer, &seeds, &origins, &other, &|| NOW)).unwrap();
    assert_eq!(answer.asked(), 2);
    // 断ったら署名せず、承認も残さない。
    let no = Answer::no();
    let fresh = MemOrigins::new();
    assert_eq!(block_on(reveal(&net, &no, &seeds, &fresh, &request(&v, 0), &|| NOW)).unwrap_err(), "wallet_user_rejected");
    assert!(fresh.0.lock().unwrap().is_empty());
}

#[test]
fn file_origin_store_persists_across_instances() {
    let dir = std::env::temp_dir().join(format!("purchase-sbt-origins-{}", std::process::id()));
    let path = dir.join("origins.json");
    let first = FileOrigins(Some(path.clone()));
    assert!(!first.approved("https://hub.jkamma.com").unwrap());
    first.approve("https://hub.jkamma.com").unwrap();
    let second = FileOrigins(Some(path));
    assert!(second.approved("https://hub.jkamma.com").unwrap());
    assert!(!second.approved("https://hub.example.org").unwrap());
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(FileOrigins(None).approved("x").unwrap_err(), "purchase_sbt_store_unavailable", "保存先が無いときは閉じる");
}

#[test]
fn bad_inputs_are_refused() {
    let v = vectors();
    let seeds = store(&v);
    let net = Fake::new();
    let origins = MemOrigins::new();
    for edit in [
        (|r: &mut RevealRequest| r.hub_origin = "http://hub.jkamma.com".into()) as fn(&mut RevealRequest),
        |r| r.hub_origin = "https://hub.jkamma.com/".into(),
        |r| r.hub_origin = "https://HUB.jkamma.com".into(),
        |r| r.hub_origin = "https://user@hub.jkamma.com".into(),
        |r| r.gate_id = String::new(),
        |r| r.gate_id = "gate\u{202e}x".into(),
        |r| r.gate_id = "has space".into(),
        |r| r.nonce = "0x1234".into(),
        |r| r.product_key = "nothex".into(),
    ] {
        let mut r = request(&v, 0);
        edit(&mut r);
        assert_eq!(block_on(reveal(&net, &Answer::yes(), &seeds, &origins, &r, &|| NOW)).unwrap_err(), "purchase_sbt_params_invalid");
    }
    let mut mainnet = request(&v, 0);
    mainnet.chain_id = 43114;
    assert_eq!(block_on(reveal(&net, &Answer::yes(), &seeds, &origins, &mainnet, &|| NOW)).unwrap_err(), "purchase_sbt_chain_unsupported");
    assert!(net.log.lock().unwrap().is_empty());
    assert!(valid_origin("http://localhost:3020") && valid_origin("http://127.0.0.1:3020") && !valid_origin("http://example.com"));
}

#[test]
fn mainnet_deployment_needs_the_pinned_sbt_and_an_empty_row_closes() {
    const PINNED: &str = "0xf53dfd33d9c63500c91428c84421827b668edf96";
    let row = Some(("0x6f53dec7941fbae5b6a50947394cb5c421ffed1e", PINNED));
    let dep = deployment_in(row, 43114, PINNED).unwrap();
    assert_eq!((dep.chain_id, dep.sbt), (43114, h20(PINNED)));
    assert_eq!(dep.rpcs, ["https://api.avax.network/ext/bc/C/rpc", "https://avalanche-c-chain-rpc.publicnode.com"]);
    assert!(deployment_in(row, 43114, "0xF53DFD33D9c63500c91428c84421827b668eDf96").is_ok(), "大文字小文字は問わない");
    for refused in [
        deployment_in(row, 43114, "0x6ef1c3212d95003b437054cfcc0e7608dcc15a41"),
        deployment_in(row, 43114, "0x0000000000000000000000000000000000000000"),
        deployment_in(None, 43114, PINNED),
        deployment_in(Some(("0x6f53dec7941fbae5b6a50947394cb5c421ffed1e", "0x0000000000000000000000000000000000000000")), 43114, "0x0000000000000000000000000000000000000000"),
        deployment_in(row, 1, PINNED),
    ] {
        assert_eq!(refused.unwrap_err(), "purchase_sbt_chain_unsupported");
    }
    assert!(deployment_in(None, 43113, "0x6ef1c3212d95003b437054cfcc0e7608dcc15a41").is_ok(), "Fuji は表が空でも読める");
    // 生成表そのものが、配備の記録の SBT を指す。
    let (_, generated) = crate::p2p_market_pins::MAINNET_MARKET.expect("本番網の行が埋まっている");
    assert!(deployment(43114, generated).is_ok());
}

#[test]
fn providers_disagreeing_or_wrong_chain_fails_closed() {
    let v = vectors();
    let seeds = store(&v);
    let holder = keys_holder(&seeds, 0);
    let commitment = s(&v["revealChallenge"]["message"]["commitment"]).to_owned();
    // 2つ目の提供元だけ別の持ち主を答える。
    let owners = HashMap::from([(commitment.clone(), holder)]);
    let net = Fake::new();
    let first_url = deployment(43113, s(&v["sbtAddress"])).unwrap().rpcs[0];
    *net.rpc.lock().unwrap() = Some(Box::new(move |url, method, _| {
        if method == "eth_chainId" { return Ok(json!("0xa869")); }
        let who = if url == first_url { owners[&commitment] } else { [9u8; 20] };
        Ok(json!(hex(&word_address(&who))))
    }));
    let answer = Answer::yes();
    let err = block_on(reveal(&net, &answer, &seeds, &MemOrigins::new(), &request(&v, 0), &|| NOW)).unwrap_err();
    assert_eq!(err, "wallet_providers_disagree");
    assert_eq!(answer.asked(), 0);
    // チェーンIDが違う提供元。
    let wrong = Fake::new();
    *wrong.rpc.lock().unwrap() = Some(Box::new(|_, _, _| Ok(json!("0x1"))));
    let err = block_on(reveal(&wrong, &Answer::yes(), &seeds, &MemOrigins::new(), &request(&v, 0), &|| NOW)).unwrap_err();
    assert_eq!(err, "purchase_sbt_chain_mismatch");
    // 片方が落ちたら閉じる。
    let down = Fake::new();
    let down_url = first_url;
    *down.rpc.lock().unwrap() = Some(Box::new(move |url, method, _| {
        if url == down_url { return Err("rpc_unreachable".into()); }
        if method == "eth_chainId" { Ok(json!("0xa869")) } else { Ok(json!(hex(&[0u8; 32]))) }
    }));
    assert!(block_on(reveal(&down, &Answer::yes(), &seeds, &MemOrigins::new(), &request(&v, 0), &|| NOW)).is_err());
}

fn recover_with_token_at(index: u32) -> Recovered {
    let v = vectors();
    let seeds = store(&v);
    let keys = Keys::load(&seeds).unwrap();
    let dep = deployment(43113, s(&v["sbtAddress"])).unwrap();
    let product = h32(s(&v["product"]["productKey"]));
    let holder = keys.holder(index).unwrap();
    let inner = inner_of(&keys.secret(index).unwrap(), &holder);
    let commitment = commitment_of(dep.chain_id, &dep.sbt, &product, &inner);
    let net = chain(HashMap::new(), HashMap::from([(hex(&holder), commitment)]));
    block_on(recover(&net, &seeds, &dep, &[s(&v["product"]["productKey"]).to_owned()])).unwrap()
}

#[test]
fn recovery_gap_boundary_at_19_20_and_21() {
    // 添字19: 前に19個の空き（< 20）なので見つかる。
    let r19 = recover_with_token_at(19);
    assert_eq!(r19.found.len(), 1);
    assert_eq!(r19.found[0].index, 19);
    assert_eq!(r19.next_index, 20);
    assert!(r19.found[0].product_key.is_some(), "候補の商品鍵と合う");
    // 添字20: 20個の空きで止まるので見つからない。
    let r20 = recover_with_token_at(20);
    assert!(r20.found.is_empty());
    assert_eq!(r20.next_index, 0);
    // 添字21: 同じく見つからない。
    assert!(recover_with_token_at(21).found.is_empty());
}

#[test]
fn recovery_continues_past_found_tokens_and_keeps_unknown_purchases() {
    let v = vectors();
    let seeds = store(&v);
    let keys = Keys::load(&seeds).unwrap();
    let dep = deployment(43113, s(&v["sbtAddress"])).unwrap();
    let product = h32(s(&v["product"]["productKey"]));
    let mut commitments = HashMap::new();
    // 0 は候補の商品、15 は一覧に無い商品、34 は 15 から19個の空きの後なので見つかる。
    for (index, key) in [(0u32, product), (15, [7u8; 32]), (34, product)] {
        let holder = keys.holder(index).unwrap();
        commitments.insert(hex(&holder), commitment_of(dep.chain_id, &dep.sbt, &key, &inner_of(&keys.secret(index).unwrap(), &holder)));
    }
    let net = chain(HashMap::new(), commitments);
    let out = block_on(recover(&net, &seeds, &dep, &[s(&v["product"]["productKey"]).to_owned()])).unwrap();
    assert_eq!(out.found.iter().map(|f| f.index).collect::<Vec<_>>(), [0, 15, 34]);
    assert!(out.found[0].product_key.is_some() && out.found[1].product_key.is_none() && out.found[2].product_key.is_some());
    assert_eq!(out.next_index, 35);
}

#[test]
fn no_secret_in_debug_output() {
    let v = vectors();
    let seeds = store(&v);
    let keys = Keys::load(&seeds).unwrap();
    let holder = &v["holders"][0];
    let secret = keys.secret(0).unwrap();
    let reveal_value = Reveal { product_key: s(&v["product"]["productKey"]).into(), secret: Zeroizing::new(hex(&*secret)), commitment: s(&holder["commitment"]).into(), signature: s(&v["revealChallenge"]["signature"]).into() };
    let req = request(&v, 0);
    let shown = format!("{keys:?} {reveal_value:?} {req:?}");
    assert_eq!(shown, "Keys(..) Reveal(..) RevealRequest(..)");
    for secret_text in [s(&holder["secret"]), s(&holder["signingPrivateKey"]), s(&holder["secretIkm"]), s(&v["mnemonic"])] {
        assert!(!shown.contains(secret_text.trim_start_matches("0x")));
    }
    // 窓へ返す JSON には、明かす値だけが載る（鍵・24語・使い捨てアドレスは載らない）。
    let json = serde_json::to_string(&reveal_value).unwrap();
    assert!(json.contains(s(&holder["secret"])));
    for forbidden in [s(&holder["signingPrivateKey"]), s(&holder["secretIkm"]), &s(&holder["holder"]).to_lowercase()] {
        assert!(!json.to_lowercase().contains(&forbidden.to_lowercase()));
    }
}

#[test]
fn production_source_never_logs_or_prints() {
    let text = include_str!("purchase_sbt.rs");
    let production = text.split("#[cfg(test)]
#[path").next().unwrap();
    for needle in ["println!", "eprintln!", "dbg!", "log::", "tracing::", "console_log"] {
        assert!(!production.contains(needle), "{needle} が本体にある");
    }
}
