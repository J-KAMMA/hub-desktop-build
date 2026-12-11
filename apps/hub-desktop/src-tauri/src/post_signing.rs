//! Desktop で公開した投稿を、端末の根鍵で署名して Hub と仲間の端末へ渡す（docs/hub-world-network/DESIGN.md §9 段階 4、AGENTS.md「Hubpedia」の World network）。
//!
//! 根鍵は Personal Node の鍵（portable_identity.rs が使うもの）。新しい鍵の置き場は作らず、鍵が無い端末では何も変わらない（署名もしない・何も表示しない）。
//! 署名は端末の中だけで行い、Hub へ送るのは署名済みの公開物だけ（秘密鍵は渡らない）。
//!
//! 署名するのは、Desktop から出した「公開で、門が無く、予約でも返信・引用でもない」投稿だけ：
//!   create_post → hub.post.signed の第 1 版 / edit_post → 次の版（previous に直前の版の CID）/ delete_post → 作者署名の取り消し。
//! フォロワー限定・予約・門つき（Hub が返す印・Hub 側の検査の両方で落とす）・Web から出した投稿は署名しない。
//! 順序は「Hub が受け取ってから端末へ置く」。Hub が断った物（門つき・隠された・版の食い違い）は端末にも残さない。取り消しだけは先に端末へ置き、Hub へは出せるまで送り直す。
//! 画像などのバイトは運ばない（添付は種類と ID だけ）。投稿の署名は投稿を出す操作の成否に影響せず、失敗は黙って捨てる。

use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::object_post::{cid_of, normalize_hub, verify_post, Store, MAX_BODY_BYTES, POST_TYPE, TOMBSTONE_TYPE};

pub type Signer<'a> = &'a dyn Fn(&[u8]) -> Option<[u8; 64]>;

/// 署名してよい操作かどうかの判断。Hub の応答（`toClientPost` の形）と操作の入力だけで決める。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Skip(&'static str),
    Sign { post: String, body: String, images: Vec<String> },
    Withdraw { post: String },
}

fn gate_marked(post: &Value) -> bool {
    ["gate", "gated", "accessGate", "gateId", "gateIds", "locked"].iter().any(|key| match post.get(*key) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(_) => true,
    })
}

pub fn plan(action: &str, target: Option<&str>, options: Option<&Value>, response: &Value) -> Plan {
    if action == "delete_post" {
        return match target.filter(|t| !t.is_empty()) {
            Some(post) => Plan::Withdraw { post: post.to_owned() },
            None => Plan::Skip("no_target"),
        };
    }
    if !matches!(action, "create_post" | "edit_post") {
        return Plan::Skip("not_a_post_write");
    }
    // 入力の側で落とす：フォロワー限定と予約は公開物ではない。
    if let Some(options) = options {
        if options.get("audience").and_then(Value::as_str).is_some_and(|a| a != "public") {
            return Plan::Skip("not_public");
        }
        if options.get("scheduledAt").is_some_and(|v| !v.is_null()) {
            return Plan::Skip("scheduled");
        }
    }
    if response.get("scheduled").is_some_and(|v| !v.is_null()) {
        return Plan::Skip("scheduled");
    }
    let Some(post) = response.get("post").filter(|p| p.is_object()) else { return Plan::Skip("no_post") };
    if post.get("audience").and_then(Value::as_str).is_some_and(|a| a != "public") {
        return Plan::Skip("not_public");
    }
    if gate_marked(post) {
        return Plan::Skip("gated");
    }
    let (Some(id), Some(body)) = (post.get("id").and_then(Value::as_str), post.get("body").and_then(Value::as_str)) else { return Plan::Skip("no_post") };
    if action == "edit_post" && target != Some(id) {
        return Plan::Skip("mismatch");
    }
    // 返信・引用・再投稿は、元の投稿の文脈なしには意味が通らないので運ばない。
    if ["replyToPostId", "quoteOfTargetId", "repostOfTargetId", "referenced"].iter().any(|key| post.get(*key).is_some_and(|v| !v.is_null())) {
        return Plan::Skip("not_standalone");
    }
    if body.trim().is_empty() || body.len() > MAX_BODY_BYTES {
        return Plan::Skip("body");
    }
    let images = post.get("images").and_then(Value::as_array).map(|a| a.iter().filter_map(|i| i.get("id").and_then(Value::as_str)).take(8).map(str::to_owned).collect()).unwrap_or_default();
    Plan::Sign { post: id.to_owned(), body: body.to_owned(), images }
}

fn own_revisions(store: &Store, did: &str, post: &str) -> Vec<(u64, String)> {
    store
        .posts
        .iter()
        .filter_map(|doc| verify_post(doc).ok())
        .filter(|p| p.author == did && p.post == post)
        .map(|p| (p.revision, p.cid))
        .collect()
}

/// 次の版を署名して返す（まだ保管しない）。直前の版が端末に無ければ第 1 版。
pub fn build_revision(sign: Signer<'_>, pq: Option<&crate::pq_identity::PqKey>, did: &str, hub: &str, post: &str, body: &str, images: &[String], store: &Store, issued: &str) -> Result<Value, String> {
    let newest = own_revisions(store, did, post).into_iter().max_by_key(|(revision, _)| *revision);
    let (revision, previous) = match newest {
        Some((revision, cid)) => (revision + 1, Value::String(cid)),
        None => (1, Value::Null),
    };
    let attachments: Vec<Value> = images.iter().map(|id| json!({ "type": "image", "id": id })).collect();
    let statement = json!({
        "v": 1, "type": POST_TYPE, "post": post, "revision": revision, "author": did, "issuedAt": issued, "title": "", "body": body,
        "bodyFormat": "plain", "attachments": attachments, "previous": previous, "hub": hub, "visibility": "public",
    });
    let signed = sign_document(sign, pq, did, statement, issued)?;
    // 形と署名が自分の検査（verify_post）を通る物だけを外へ出す。
    verify_post(&signed).map_err(|why| why.to_owned())?;
    Ok(signed)
}

fn sign_document(sign: Signer<'_>, pq: Option<&crate::pq_identity::PqKey>, did: &str, statement: Value, issued: &str) -> Result<Value, String> {
    crate::portable_identity::sign_document_hybrid(sign, pq, did, statement, issued).ok_or_else(|| "portable_identity_unavailable".to_owned())
}

/// 取り消し（その投稿の端末にある最新の版まで）を署名して返す。この端末で一度も署名していない投稿には作らない。
pub fn build_tombstone(sign: Signer<'_>, pq: Option<&crate::pq_identity::PqKey>, did: &str, post: &str, store: &Store, issued: &str) -> Result<Option<Value>, String> {
    let Some((revision, _)) = own_revisions(store, did, post).into_iter().max_by_key(|(revision, _)| *revision) else { return Ok(None) };
    let statement = json!({ "v": 1, "type": TOMBSTONE_TYPE, "post": post, "revision": revision, "author": did, "issuedAt": issued });
    sign_document(sign, pq, did, statement, issued).map(Some)
}

fn allowed_of(did: &str) -> BTreeSet<String> {
    std::iter::once(did.to_owned()).collect()
}

/// 署名済みの物を端末に置く（自分の鍵の物だけ）。置けたら CID。
/// `allowed` は自分とフォロー中の作者（整理で他の作者の保管を消さないため、自分だけの集合を渡さない）。
pub fn keep_local(store: &mut Store, did: &str, allowed: &BTreeSet<String>, doc: &Value) -> Result<String, String> {
    let is_stone = doc.get("type").and_then(Value::as_str) == Some(TOMBSTONE_TYPE);
    if doc.get("author").and_then(Value::as_str) != Some(did) {
        return Err("object_refused:not_followed".into());
    }
    let out = if is_stone { store.absorb(&[], std::slice::from_ref(doc), allowed, None) } else { store.absorb(std::slice::from_ref(doc), &[], allowed, None) };
    if out.posts + out.tombstones != 1 {
        return Err(format!("object_refused:{}", out.refused.keys().next().copied().unwrap_or("invalid")));
    }
    Ok(cid_of(doc))
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn hub_base() -> String {
    crate::hub_window::hub_url(std::env::var("HUB_APP_URL").ok().as_deref())
}

/// Hub が答えて断ったか（もう一度送っても通らない）。届かない・一時的な不調は false。
fn refused_for_good(error: &str) -> bool {
    match error.strip_prefix("media_declaration_hub:") {
        Some(code) => !matches!(code, "unavailable" | "suspended" | "429" | "500" | "502" | "503" | "504"),
        None => false,
    }
}

static GUARD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 投稿の書き込みが Hub に通ったあとで呼ぶ。鍵が無ければ何もしない。失敗は黙って捨てる。
pub async fn after_write(node: &crate::personal_node::PersonalNodeService, action: &str, target: Option<&str>, options: Option<&Value>, response: &Value) {
    if node.public_identity().is_none() {
        return;
    }
    let decided = plan(action, target, options, response);
    if matches!(decided, Plan::Skip(_)) {
        return;
    }
    let _serial = GUARD.lock().await;
    let _ = run(node, decided).await;
}

async fn run(node: &crate::personal_node::PersonalNodeService, decided: Plan) -> Result<(), String> {
    let did = crate::media_declaration::own_did(node)?;
    let storage = node.status().await.storage_path;
    if storage.is_empty() {
        return Err("media_unavailable:node_storage".into());
    }
    let base = hub_base();
    let hub = normalize_hub(&base)?;
    let sign = |data: &[u8]| node.sign_bytes(data);
    let pq = node.pq_key();
    if pq.is_none() && crate::pq_identity::is_published(&did) {
        return Err("portable_identity_unavailable".into());
    }
    let mut store = Store::load(&storage);
    crate::object_swarm::refresh_context(&storage, &base, Some(did.clone())).await;
    let mut allowed = crate::object_swarm::allowed_authors();
    allowed.insert(did.clone());
    match decided {
        Plan::Skip(_) => return Ok(()),
        Plan::Sign { post, body, images } => {
            let doc = build_revision(&sign, pq.as_deref(), &did, &hub, &post, &body, &images, &store, &now_iso())?;
            // Hub が受け取った物だけを端末へ置く。断られた物（門つき・隠された・版の食い違い）は残さない。
            crate::object_feed_net::push_object(&base, &doc).await?;
            let cid = keep_local(&mut store, &did, &allowed, &doc)?;
            store.published.push(cid);
        }
        Plan::Withdraw { post } => {
            let Some(doc) = build_tombstone(&sign, pq.as_deref(), &did, &post, &store, &now_iso())? else { return Ok(()) };
            // 取り消しは先に端末で効かせる。Hub へは出せるまで送り直す。
            let cid = keep_local(&mut store, &did, &allowed, &doc)?;
            if crate::object_feed_net::push_object(&base, &doc).await.is_ok() {
                store.published.push(cid);
            }
        }
    }
    store.save(&storage)?;
    // 仲間の端末への告知は設定（posts）がオンのときだけ行われる。
    let _ = crate::object_swarm::announce_feeds(&storage, &base).await;
    Ok(())
}

/// Hub へ出せていない自分の取り消しを送り直す。Hub が断った物は、そのまま済みにする（送り続けない）。送った数を返す。
pub async fn flush_unpublished(node: &crate::personal_node::PersonalNodeService) -> usize {
    let Ok(did) = crate::media_declaration::own_did(node) else { return 0 };
    let storage = node.status().await.storage_path;
    if storage.is_empty() {
        return 0;
    }
    let _serial = GUARD.lock().await;
    let base = hub_base();
    let mut store = Store::load(&storage);
    let pending: Vec<Value> = store.tombstones.iter().filter(|t| t.get("author").and_then(Value::as_str) == Some(did.as_str()) && !store.published.contains(&cid_of(t))).take(20).cloned().collect();
    let mut sent = 0;
    for doc in pending {
        match crate::object_feed_net::push_object(&base, &doc).await {
            Ok(_) => {
                store.published.push(cid_of(&doc));
                sent += 1;
            }
            Err(error) if refused_for_good(&error) => store.published.push(cid_of(&doc)),
            Err(_) => break,
        }
    }
    if sent > 0 || !store.published.is_empty() {
        let _ = store.save(&storage);
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_identity::NodeKey;
    use crate::portable_identity::{did_key_from_jwk, verify_document};

    const HUB: &str = "https://hub.example";
    const POST: &str = "11111111-1111-4111-8111-111111111111";

    fn author() -> (NodeKey, String) {
        let key = NodeKey::create();
        let did = did_key_from_jwk(&key.public_jwk()).expect("did");
        (key, did)
    }

    fn response(body: &str) -> Value {
        json!({ "post": { "id": POST, "body": body, "images": [] } })
    }

    #[test]
    fn a_plain_public_post_is_signed_and_everything_else_is_not() {
        let create = |options: Option<Value>, response: Value| plan("create_post", None, options.as_ref(), &response);
        assert_eq!(create(None, response("hello")), Plan::Sign { post: POST.into(), body: "hello".into(), images: vec![] });
        assert_eq!(create(Some(json!({ "audience": "followers" })), response("hello")), Plan::Skip("not_public"));
        assert_eq!(create(Some(json!({ "scheduledAt": "2026-12-05T00:00:00Z" })), response("hello")), Plan::Skip("scheduled"));
        assert_eq!(create(None, json!({ "post": null, "scheduled": { "id": "s" } })), Plan::Skip("scheduled"));
        assert_eq!(create(None, json!({ "post": { "id": POST, "body": "x", "audience": "followers" } })), Plan::Skip("not_public"));
        for key in ["gate", "gated", "accessGate", "gateId"] {
            let marked = json!({ "post": { "id": POST, "body": "secret", key: if key == "gated" { json!(true) } else { json!("g1") } } });
            assert_eq!(create(None, marked), Plan::Skip("gated"), "{key}");
        }
        assert_eq!(create(None, json!({ "post": { "id": POST, "body": "r", "replyToPostId": "x" } })), Plan::Skip("not_standalone"));
        assert_eq!(create(None, response("   ")), Plan::Skip("body"));
        assert_eq!(create(None, response(&"x".repeat(MAX_BODY_BYTES + 1))), Plan::Skip("body"));
        assert_eq!(plan("like", Some(POST), None, &response("x")), Plan::Skip("not_a_post_write"));
        assert_eq!(plan("create_article", None, None, &response("x")), Plan::Skip("not_a_post_write"));
    }

    #[test]
    fn an_edit_must_answer_for_the_post_it_targets_and_a_delete_withdraws() {
        assert_eq!(plan("edit_post", Some(POST), None, &response("new")), Plan::Sign { post: POST.into(), body: "new".into(), images: vec![] });
        assert_eq!(plan("edit_post", Some("22222222-2222-4222-8222-222222222222"), None, &response("new")), Plan::Skip("mismatch"));
        assert_eq!(plan("delete_post", Some(POST), None, &json!({})), Plan::Withdraw { post: POST.into() });
        assert_eq!(plan("delete_post", None, None, &json!({})), Plan::Skip("no_target"));
    }

    #[test]
    fn only_image_ids_are_carried_as_attachments() {
        let with_images = json!({ "post": { "id": POST, "body": "pic", "images": [{ "id": "img-1", "url": "https://hub.example/i.png" }, { "url": "no-id" }] } });
        assert_eq!(plan("create_post", None, None, &with_images), Plan::Sign { post: POST.into(), body: "pic".into(), images: vec!["img-1".into()] });
    }

    #[test]
    fn publishing_signs_revision_one_with_the_device_key_and_it_verifies() {
        let (key, did) = author();
        let store = Store::default();
        let sign = |data: &[u8]| Some(key.sign_bytes(data));
        let doc = build_revision(&sign, None, &did, HUB, POST, "hello", &["img-1".into()], &store, "2026-12-03T00:00:00.000Z").unwrap();
        assert_eq!(doc["revision"], 1);
        assert_eq!(doc["previous"], Value::Null);
        assert_eq!(doc["visibility"], "public");
        assert_eq!(doc["attachments"], json!([{ "type": "image", "id": "img-1" }]));
        assert!(verify_document(&doc, Some(&did)));
        // 別の鍵の名では通らない。
        assert!(!verify_document(&doc, Some(&author().1)));
    }

    #[test]
    fn a_device_with_an_ml_dsa_key_signs_every_revision_and_tombstone_with_both_proofs() {
        use crate::pq_identity::PqKey;
        let (key, did) = author();
        let pq = PqKey::create();
        let sign = |data: &[u8]| Some(key.sign_bytes(data));
        let mut store = Store::default();
        let one = build_revision(&sign, Some(&pq), &did, HUB, POST, "hybrid", &[], &store, "2026-12-03T00:00:00.000Z").unwrap();
        assert_eq!(one["proof"].as_array().map(Vec::len), Some(2));
        assert!(crate::portable_identity::jcs(&one).len() < crate::object_post::MAX_POST_BYTES);
        keep_local(&mut store, &did, &allowed_of(&did), &one).unwrap();
        let stone = build_tombstone(&sign, Some(&pq), &did, POST, &store, "2026-12-03T00:02:00.000Z").unwrap().expect("tombstone");
        assert_eq!(stone["proof"].as_array().map(Vec::len), Some(2));
        let size = crate::portable_identity::jcs(&stone).len();
        assert!(size > 4096 && size < crate::object_post::MAX_TOMBSTONE_BYTES, "a hybrid tombstone ({size} bytes) needs the larger limit");
        keep_local(&mut store, &did, &allowed_of(&did), &stone).unwrap();
        assert!(store.live(&allowed_of(&did)).is_empty());
        // Once this author's ML-DSA key is known, a revision signed without it no longer passes the device's own check.
        assert!(build_revision(&sign, None, &did, HUB, POST, "downgraded", &[], &Store::default(), "2026-12-03T00:05:00.000Z").is_err());
    }

    #[test]
    fn an_edit_is_the_next_revision_pointing_at_the_one_before_and_a_delete_tombstones_the_newest() {
        let (key, did) = author();
        let sign = |data: &[u8]| Some(key.sign_bytes(data));
        let mut store = Store::default();
        let one = build_revision(&sign, None, &did, HUB, POST, "v1", &[], &store, "2026-12-03T00:00:00.000Z").unwrap();
        let one_cid = keep_local(&mut store, &did, &allowed_of(&did), &one).unwrap();
        let two = build_revision(&sign, None, &did, HUB, POST, "v2", &[], &store, "2026-12-03T00:01:00.000Z").unwrap();
        assert_eq!((two["revision"].as_u64(), two["previous"].as_str()), (Some(2), Some(one_cid.as_str())));
        keep_local(&mut store, &did, &allowed_of(&did), &two).unwrap();
        let stone = build_tombstone(&sign, None, &did, POST, &store, "2026-12-03T00:02:00.000Z").unwrap().expect("tombstone");
        assert_eq!(stone["revision"], 2);
        assert!(verify_document(&stone, Some(&did)));
        keep_local(&mut store, &did, &allowed_of(&did), &stone).unwrap();
        assert!(store.live(&allowed_of(&did)).is_empty(), "the tombstone removes every revision from what the device serves");
    }

    #[test]
    fn a_post_this_device_never_signed_gets_no_tombstone_and_a_gated_shape_is_never_built() {
        let (key, did) = author();
        let sign = |data: &[u8]| Some(key.sign_bytes(data));
        assert_eq!(build_tombstone(&sign, None, &did, POST, &Store::default(), "2026-12-03T00:00:00.000Z").unwrap(), None);
        // 本文が上限を超える投稿は署名にも至らない。
        let huge = "x".repeat(MAX_BODY_BYTES + 1);
        assert!(build_revision(&sign, None, &did, HUB, POST, &huge, &[], &Store::default(), "2026-12-03T00:00:00.000Z").is_err());
        // 取り込む側も、公開以外・項目外の物は通さない（門つきの物は表せない）。
        let mut store = Store::default();
        let gated = crate::portable_identity::sign_document(&sign, &did, json!({ "v": 1, "type": POST_TYPE, "post": POST, "revision": 1, "author": did, "issuedAt": "2026-12-03T00:00:00.000Z", "title": "", "body": "SECRET", "bodyFormat": "plain", "attachments": [], "previous": null, "hub": HUB, "visibility": "gated" }), "2026-12-03T00:00:00.000Z").unwrap();
        assert!(keep_local(&mut store, &did, &allowed_of(&did), &gated).is_err());
        assert!(store.posts.is_empty());
    }

    #[test]
    fn another_authors_document_is_not_kept_as_ours() {
        let (key, did) = author();
        let (other_key, other_did) = author();
        let theirs = build_revision(&|d: &[u8]| Some(other_key.sign_bytes(d)), None, &other_did, HUB, POST, "x", &[], &Store::default(), "2026-12-03T00:00:00.000Z").unwrap();
        let mut store = Store::default();
        assert!(keep_local(&mut store, &did, &allowed_of(&did), &theirs).is_err());
        let _ = key;
    }

    #[test]
    fn only_a_definite_answer_from_the_hub_counts_as_a_refusal() {
        assert!(refused_for_good("media_declaration_hub:not_public"));
        assert!(refused_for_good("media_declaration_hub:revision_conflict"));
        assert!(!refused_for_good("media_declaration_hub:unavailable"));
        assert!(!refused_for_good("media_declaration_hub:503"));
        assert!(!refused_for_good("ハブへ届きません"));
        assert!(!refused_for_good("desktop_not_connected"));
    }
}
