//! 公開投稿の署名つき物（hub.post.signed）と、その端末どうしの受け渡しの検査と保管（docs/hub-world-network/DESIGN.md §9 の段階 4、
//! AGENTS.md「Peer-to-peer object exchange」「Anything else (2026-12-03)」）。
//!
//! 通すのは、作者の根鍵（did:key, P-256）で署名された公開投稿と、その作者の署名つき取り消しだけ。
//! 門つき・フォロワー限定・下書き・隠された物・削除された物は、形（閉じた項目の集合と `visibility: "public"`）の時点で通らない。
//! 画像・動画・ファイルのバイトは運ばない（添付は種類と ID だけ）。
//! この端末が配るのは自分の投稿とフォロー中の作者の投稿だけ。購読中のブロックリスト（作者の鍵・Hub の origin・CID）に載る物は、
//! 保存も告知も表示もせず、保管済みなら消す。
//! 物の名前は CIDv1（json コーデック、sha2-256、RFC 8785 の正準バイト）で、Federation の network object と同じ綴り。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::artifact_store::sha256_hex;
use crate::media_manifest::normalize_origin;
use crate::portable_identity::{jcs, verify_document};

type Check<T> = Result<T, &'static str>;

pub const POST_TYPE: &str = "hub.post.signed";
pub const TOMBSTONE_TYPE: &str = "hub.post.signed.tombstone";
/// 作者ごとの群れ（feed swarm）の名前空間。群れの Worker には、この要約だけが見える。
pub const FEED_DOMAIN: &str = "hub.object.feed.v1";
pub const MAX_POST_BYTES: usize = 32 * 1024;
/// 取り消し 1 通の上限。ハイブリッド署名（PQ proof は約 8 KiB）を含めて収まる大きさ。
pub const MAX_TOMBSTONE_BYTES: usize = 16 * 1024;
pub const MAX_BODY_BYTES: usize = 16 * 1024;
pub const MAX_STORED: usize = 2000;
pub const MAX_PER_AUTHOR: usize = 500;

const POST_KEYS: [&str; 14] = ["v", "type", "post", "revision", "author", "issuedAt", "title", "body", "bodyFormat", "attachments", "previous", "hub", "visibility", "proof"];
const TOMBSTONE_KEYS: [&str; 7] = ["v", "type", "post", "revision", "author", "issuedAt", "proof"];
const ATTACHMENT_TYPES: [&str; 5] = ["image", "file", "audio", "video", "external_video"];

// ---------------------------------------------------------------------------
// 名前
// ---------------------------------------------------------------------------

const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

fn base32(bytes: &[u8]) -> String {
    let (mut bits, mut acc, mut out) = (0u32, 0u32, String::new());
    for byte in bytes {
        acc = (acc << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            out.push(ALPHABET[((acc >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
        acc &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(ALPHABET[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// 正準 JSON の CIDv1（`b` + base32(0x01 0x80 0x04 0x12 0x20 + sha256)）。署名を含む全体に対して計算する。
pub fn cid_of(doc: &Value) -> String {
    let digest = Sha256::digest(jcs(doc).as_bytes());
    let mut bytes = vec![0x01, 0x80, 0x04, 0x12, 0x20];
    bytes.extend_from_slice(&digest);
    format!("b{}", base32(&bytes))
}

/// 投稿の `hub` に書く Hub の origin（https、または開発の loopback。パス・認証情報なし）。
pub fn normalize_hub(raw: &str) -> Result<String, String> {
    normalize_origin(raw).map_err(|e| e.to_owned())
}

pub fn is_cid(value: &str) -> bool {
    value.len() == 61 && value.starts_with('b') && value[1..].bytes().all(|c| matches!(c, b'a'..=b'z' | b'2'..=b'7'))
}

/// 作者の群れの識別子。作者の公開鍵の要約だけで決まり、Hub・actor・プロフィールは入らない。
pub fn feed_swarm_id(author: &str) -> String {
    sha256_hex(format!("{FEED_DOMAIN}\n{author}").as_bytes())
}

pub(crate) fn author_ok(value: &str) -> bool {
    value.starts_with("did:key:zDn") && value.len() <= 120 && value[8..].bytes().all(|c| c.is_ascii_alphanumeric())
}

fn post_id_ok(value: &str) -> bool {
    (8..=64).contains(&value.len()) && value.as_bytes()[0].is_ascii_alphanumeric() && value.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

fn ref_id_ok(value: &str) -> bool {
    (1..=128).contains(&value.len()) && value.as_bytes()[0].is_ascii_alphanumeric() && value.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'-'))
}

/// 私的な項目の名前（Federation の hasPrivateKey と同じ）。閉じた項目の集合だけを通すので普通は先に落ちるが、念のため深さ全体を見る。
fn has_private_key(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(has_private_key),
        Value::Object(map) => map.iter().any(|(key, item)| private_name(key) || has_private_key(item)),
        _ => false,
    }
}

fn private_name(key: &str) -> bool {
    let k = key.to_ascii_lowercase().replace('_', "");
    matches!(
        k.as_str(),
        "profileid" | "accountsubject" | "pairwisesubject" | "subject" | "wallet" | "walletaddress" | "address" | "email" | "mail" | "phone" | "handle" | "createdby" | "createdbyprofileid" | "editor" | "editorprofileid" | "contributor" | "contributors"
    )
}

// ---------------------------------------------------------------------------
// 形と署名の検査
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Post {
    pub cid: String,
    pub post: String,
    pub revision: u64,
    pub author: String,
    pub hub: String,
    pub issued_at: String,
    pub title: String,
    pub body: String,
    pub attachments: Vec<(String, String)>,
    pub doc: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tombstone {
    pub cid: String,
    pub post: String,
    pub revision: u64,
    pub author: String,
    pub doc: Value,
}

fn closed<'a>(doc: &'a Value, keys: &[&str], expected_type: &str) -> Check<&'a serde_json::Map<String, Value>> {
    let object = doc.as_object().ok_or("object_malformed")?;
    if object.keys().any(|key| !keys.contains(&key.as_str())) || object.get("v").and_then(Value::as_u64) != Some(1) || object.get("type").and_then(Value::as_str) != Some(expected_type) {
        return Err("object_malformed");
    }
    Ok(object)
}

fn text<'a>(object: &'a serde_json::Map<String, Value>, key: &str) -> Check<&'a str> {
    object.get(key).and_then(Value::as_str).ok_or("object_malformed")
}

/// 公開投稿の形と、`author` の鍵による署名を検査する。
pub fn verify_post(doc: &Value) -> Check<Post> {
    if jcs(doc).len() > MAX_POST_BYTES {
        return Err("object_too_large");
    }
    let object = closed(doc, &POST_KEYS, POST_TYPE)?;
    // 公開だけ。門つき・フォロワー限定・下書きは項目の集合にも値にも無い。
    if text(object, "visibility")? != "public" || has_private_key(doc) {
        return Err("object_not_public");
    }
    let post = text(object, "post")?;
    let author = text(object, "author")?;
    let hub = text(object, "hub")?;
    let issued_at = text(object, "issuedAt")?;
    let title = text(object, "title")?;
    let body = text(object, "body")?;
    let revision = object.get("revision").and_then(Value::as_u64).filter(|r| (1..=2_147_483_647).contains(r)).ok_or("object_malformed")?;
    if !post_id_ok(post) || !author_ok(author) || DateTime::parse_from_rfc3339(issued_at).is_err() {
        return Err("object_malformed");
    }
    if title.chars().count() > 300 || body.len() > MAX_BODY_BYTES || (title.trim().is_empty() && body.trim().is_empty()) {
        return Err("object_malformed");
    }
    if !matches!(text(object, "bodyFormat")?, "plain" | "markdown") {
        return Err("object_malformed");
    }
    let hub = normalize_origin(hub).map_err(|_| "object_malformed")?;
    match object.get("previous") {
        Some(Value::Null) if revision == 1 => {}
        Some(Value::String(previous)) if revision > 1 && is_cid(previous) => {}
        _ => return Err("object_malformed"),
    }
    let mut attachments = Vec::new();
    for item in object.get("attachments").and_then(Value::as_array).ok_or("object_malformed")? {
        // 種類と ID だけ。URL もバイトも持たない。
        let entry = item.as_object().filter(|m| m.len() == 2).ok_or("object_malformed")?;
        let kind = entry.get("type").and_then(Value::as_str).filter(|t| ATTACHMENT_TYPES.contains(t)).ok_or("object_malformed")?;
        let id = entry.get("id").and_then(Value::as_str).filter(|id| ref_id_ok(id)).ok_or("object_malformed")?;
        attachments.push((kind.to_owned(), id.to_owned()));
        if attachments.len() > 8 {
            return Err("object_malformed");
        }
    }
    if !verify_document(doc, Some(author)) {
        return Err("object_bad_signature");
    }
    Ok(Post { cid: cid_of(doc), post: post.to_owned(), revision, author: author.to_owned(), hub, issued_at: issued_at.to_owned(), title: title.to_owned(), body: body.to_owned(), attachments, doc: doc.clone() })
}

/// 作者の取り消し：その投稿の `revision` 以下の全版を取り下げる。
pub fn verify_tombstone(doc: &Value) -> Check<Tombstone> {
    if jcs(doc).len() > MAX_TOMBSTONE_BYTES {
        return Err("object_too_large");
    }
    let object = closed(doc, &TOMBSTONE_KEYS, TOMBSTONE_TYPE)?;
    let post = text(object, "post")?;
    let author = text(object, "author")?;
    let revision = object.get("revision").and_then(Value::as_u64).filter(|r| (1..=2_147_483_647).contains(r)).ok_or("object_malformed")?;
    if !post_id_ok(post) || !author_ok(author) || DateTime::parse_from_rfc3339(text(object, "issuedAt")?).is_err() {
        return Err("object_malformed");
    }
    if !verify_document(doc, Some(author)) {
        return Err("object_bad_signature");
    }
    Ok(Tombstone { cid: cid_of(doc), post: post.to_owned(), revision, author: author.to_owned(), doc: doc.clone() })
}

// ---------------------------------------------------------------------------
// ブロックリスト
// ---------------------------------------------------------------------------

/// 購読中のブロックリスト。作者の鍵・Hub の origin・違法と確かめた CID。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Blocklist {
    pub authors: BTreeSet<String>,
    pub origins: BTreeSet<String>,
    pub cids: BTreeSet<String>,
}

impl Blocklist {
    /// Hub の答え `{ authors, origins, cids }`。形の違う項目は黙って捨てる。
    pub fn parse(body: &Value) -> Self {
        let list = |key: &str| body.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).take(20_000).map(str::to_owned).collect::<Vec<_>>()).unwrap_or_default();
        Self {
            authors: list("authors").into_iter().filter(|a| author_ok(a)).collect(),
            origins: list("origins").into_iter().filter_map(|o| normalize_origin(&o).ok()).collect(),
            cids: list("cids").into_iter().filter(|c| is_cid(c)).collect(),
        }
    }

    pub fn blocks(&self, post: &Post) -> bool {
        self.authors.contains(&post.author) || self.origins.contains(&post.hub) || self.cids.contains(&post.cid)
    }
}

// ---------------------------------------------------------------------------
// 保管
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Store {
    pub posts: Vec<Value>,
    pub tombstones: Vec<Value>,
    pub blocklist: Blocklist,
    /// Hub へ出し終えた自分の文書の CID。
    pub published: Vec<String>,
    /// 仲間の端末から受け取った投稿の CID（時間線に「仲間の端末から」と出す印）。
    pub via_peers: BTreeSet<String>,
    /// 署名つきの P2P 出品（`hub.market.listing.p2p`、p2p_market.rs）と、その作者の取り消し。投稿と同じ検査・ブロック・フォロー・配布の決まりで扱う。
    pub listings: Vec<Value>,
    pub listing_tombstones: Vec<Value>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Absorbed {
    pub posts: usize,
    pub tombstones: usize,
    pub refused: BTreeMap<&'static str, usize>,
}

impl Absorbed {
    pub(crate) fn refuse(&mut self, why: &'static str) {
        *self.refused.entry(why).or_insert(0) += 1;
    }
}

fn path(storage: &str) -> PathBuf {
    Path::new(storage).join("object-feed").join("store.json")
}

impl Store {
    pub fn load(storage: &str) -> Self {
        std::fs::read(path(storage)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, storage: &str) -> Result<(), String> {
        let target = path(storage);
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir).map_err(|_| "object_write")?;
        }
        let tmp = target.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(self).map_err(|_| "object_write")?).map_err(|_| "object_write")?;
        std::fs::rename(&tmp, &target).map_err(|_| "object_write".to_owned())
    }

    fn covered(&self, post: &Post) -> bool {
        self.tombstones.iter().filter_map(|t| verify_tombstone(t).ok()).any(|t| t.author == post.author && t.post == post.post && t.revision >= post.revision)
    }

    /// 保管・告知・表示してよいか。理由は固定の語。
    pub fn permit(&self, post: &Post, allowed: &BTreeSet<String>) -> Check<()> {
        if !allowed.contains(&post.author) {
            return Err("not_followed");
        }
        if self.blocklist.blocks(post) {
            return Err("blocked");
        }
        if self.covered(post) {
            return Err("tombstoned");
        }
        Ok(())
    }

    /// 取り込む。署名が通り、`allowed`（自分と、フォロー中の作者）の物で、ブロックも取り消しもされていない物だけ。
    /// `only_author` を渡すと、その群れの作者の物だけを通す。
    pub fn absorb(&mut self, posts: &[Value], tombstones: &[Value], allowed: &BTreeSet<String>, only_author: Option<&str>) -> Absorbed {
        let mut out = Absorbed::default();
        for doc in tombstones.iter().take(MAX_STORED) {
            if crate::p2p_market::is_tombstone_doc(doc) {
                crate::p2p_market::absorb_tombstone(self, doc, allowed, only_author, &mut out);
                continue;
            }
            let Ok(stone) = verify_tombstone(doc) else { out.refuse("invalid"); continue };
            if !allowed.contains(&stone.author) || only_author.is_some_and(|a| a != stone.author) {
                out.refuse("not_followed");
                continue;
            }
            if self.tombstones.iter().any(|t| cid_of(t) == stone.cid) {
                out.refuse("duplicate");
                continue;
            }
            self.tombstones.push(stone.doc);
            out.tombstones += 1;
        }
        for doc in posts.iter().take(MAX_STORED) {
            if crate::p2p_market::is_listing_doc(doc) {
                crate::p2p_market::absorb_listing(self, doc, allowed, only_author, &mut out);
                continue;
            }
            let post = match verify_post(doc) {
                Ok(post) => post,
                Err(why) => {
                    out.refuse(if why == "object_bad_signature" { "bad_signature" } else { "invalid" });
                    continue;
                }
            };
            if only_author.is_some_and(|a| a != post.author) {
                out.refuse("not_followed");
                continue;
            }
            if let Err(why) = self.permit(&post, allowed) {
                out.refuse(why);
                continue;
            }
            if self.posts.iter().any(|p| cid_of(p) == post.cid) {
                out.refuse("duplicate");
                continue;
            }
            let by_author = self.posts.iter().filter_map(|p| p.get("author").and_then(Value::as_str)).filter(|a| *a == post.author).count();
            if self.posts.len() >= MAX_STORED || by_author >= MAX_PER_AUTHOR {
                out.refuse("full");
                continue;
            }
            self.posts.push(post.doc);
            out.posts += 1;
        }
        self.prune(allowed);
        out
    }

    /// 取り消し・ブロック・フォロー解除で通らなくなった物を消す。消した数を返す。
    pub fn prune(&mut self, allowed: &BTreeSet<String>) -> usize {
        let before = self.posts.len();
        let keep: Vec<Value> = self.posts.iter().filter(|d| verify_post(d).ok().is_some_and(|p| self.permit(&p, allowed).is_ok())).cloned().collect();
        self.posts = keep;
        let held: BTreeSet<String> = self.posts.iter().map(cid_of).collect();
        self.via_peers.retain(|cid| held.contains(cid));
        // 取り消しは、作者がまだ対象のときだけ持つ（保管量の上限のため）。
        self.tombstones.retain(|t| verify_tombstone(t).ok().is_some_and(|s| allowed.contains(&s.author)));
        let dropped_listings = crate::p2p_market::prune(self, allowed);
        before - self.posts.len() + dropped_listings
    }

    /// 表示・告知してよい投稿（毎回、署名と許可を確かめ直す）。新しい順。
    pub fn live(&self, allowed: &BTreeSet<String>) -> Vec<Post> {
        let mut posts: Vec<Post> = self.posts.iter().filter_map(|d| verify_post(d).ok()).filter(|p| self.permit(p, allowed).is_ok()).collect();
        posts.sort_by(|a, b| b.issued_at.cmp(&a.issued_at).then(b.revision.cmp(&a.revision)));
        posts
    }

    /// この作者の群れで配る一式（投稿と、その作者の取り消し）。作者が対象外・ブロック中なら None。
    pub fn bundle_for(&self, author: &str, allowed: &BTreeSet<String>) -> Option<(Vec<Value>, Vec<Value>)> {
        if !allowed.contains(author) || self.blocklist.authors.contains(author) {
            return None;
        }
        let mut posts: Vec<Value> = self.live(allowed).into_iter().filter(|p| p.author == author).map(|p| p.doc).collect();
        let mut tombs: Vec<Value> = self.tombstones.iter().filter(|t| verify_tombstone(t).ok().is_some_and(|s| s.author == author)).cloned().collect();
        // P2P の出品とその取り消しも、同じ作者の群れで同じ入れ物（posts / tombs）に載って運ばれる。
        let (listings, listing_stones) = crate::p2p_market::bundle(self, author, allowed);
        posts.extend(listings);
        tombs.extend(listing_stones);
        if posts.is_empty() && tombs.is_empty() {
            return None;
        }
        Some((posts, tombs))
    }

    /// 配る群れの作者（投稿を1件以上持つ作者）。
    pub fn announcing_authors(&self, allowed: &BTreeSet<String>) -> BTreeSet<String> {
        self.live(allowed).into_iter().map(|p| p.author).collect()
    }
}

// ---------------------------------------------------------------------------
// 試験
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_identity::NodeKey;
    use crate::portable_identity::{did_key_from_jwk, sign_document};
    use serde_json::json;

    fn author() -> (NodeKey, String) {
        let key = NodeKey::create();
        let did = did_key_from_jwk(&key.public_jwk()).expect("did");
        (key, did)
    }

    fn sign(key: &NodeKey, did: &str, doc: Value) -> Value {
        sign_document(&|data| Some(key.sign_bytes(data)), did, doc, "2026-12-03T00:00:00.000Z").expect("signed")
    }

    fn post_doc(key: &NodeKey, did: &str, id: &str, revision: u64, extra: Value) -> Value {
        let mut doc = json!({ "v": 1, "type": POST_TYPE, "post": id, "revision": revision, "author": did, "issuedAt": format!("2026-12-03T00:00:{:02}.000Z", revision), "title": "t", "body": "hello", "bodyFormat": "plain", "attachments": [], "previous": if revision == 1 { Value::Null } else { json!("b".to_owned() + &"a".repeat(60)) }, "hub": "https://hub.example", "visibility": "public" });
        if let (Some(target), Some(more)) = (doc.as_object_mut(), extra.as_object()) {
            for (k, v) in more {
                target.insert(k.clone(), v.clone());
            }
        }
        sign(key, did, doc)
    }

    fn tomb_doc(key: &NodeKey, did: &str, id: &str, revision: u64) -> Value {
        sign(key, did, json!({ "v": 1, "type": TOMBSTONE_TYPE, "post": id, "revision": revision, "author": did, "issuedAt": "2026-12-03T01:00:00.000Z" }))
    }

    fn allow(dids: &[&str]) -> BTreeSet<String> {
        dids.iter().map(|d| (*d).to_owned()).collect()
    }

    #[test]
    fn cid_has_the_federation_shape_and_covers_the_signature() {
        let (k, d) = author();
        let doc = post_doc(&k, &d, "post-0001", 1, json!({}));
        let cid = cid_of(&doc);
        assert!(is_cid(&cid), "{cid}");
        let mut changed = doc.clone();
        changed["body"] = json!("other");
        assert_ne!(cid_of(&changed), cid);
        // 既知の値：空の JSON オブジェクト `{}` の CIDv1(json, sha2-256)
        assert_eq!(cid_of(&json!({})), "bagaaieraiqjw7i2vwntyuekgvulpp2det2kpwt6cd7tx5ayqybqpmhfk76fa");
    }

    #[test]
    fn a_valid_signed_public_post_verifies() {
        let (k, d) = author();
        let post = verify_post(&post_doc(&k, &d, "post-0001", 1, json!({ "attachments": [{ "type": "image", "id": "img-1" }] }))).expect("ok");
        assert_eq!((post.author.as_str(), post.revision, post.hub.as_str()), (d.as_str(), 1, "https://hub.example"));
        assert_eq!(post.attachments, vec![("image".to_owned(), "img-1".to_owned())]);
    }

    #[test]
    fn a_forged_or_tampered_signature_is_refused() {
        let (k, d) = author();
        let (k2, _) = author();
        let good = post_doc(&k, &d, "post-0001", 1, json!({}));
        let mut tampered = good.clone();
        tampered["body"] = json!("changed after signing");
        assert_eq!(verify_post(&tampered), Err("object_bad_signature"));
        // 別の鍵の署名を author に貼る
        let forged = sign(&k2, &did_key_from_jwk(&k2.public_jwk()).unwrap(), good.as_object().map(|o| { let mut o = o.clone(); o.remove("proof"); Value::Object(o) }).unwrap());
        assert_eq!(verify_post(&forged), Err("object_bad_signature"));
        let mut unsigned = good.clone();
        unsigned.as_object_mut().unwrap().remove("proof");
        assert!(verify_post(&unsigned).is_err());
    }

    #[test]
    fn gated_followers_only_draft_hidden_deleted_and_extra_fields_never_pass() {
        let (k, d) = author();
        for extra in [
            json!({ "visibility": "followers" }),
            json!({ "visibility": "gated" }),
            json!({ "visibility": "draft" }),
            json!({ "gate": { "kind": "token" } }),
            json!({ "gated": true }),
            json!({ "hidden": true }),
            json!({ "deleted": true }),
            json!({ "wallet": "0xabc" }),
            json!({ "profileId": "p1" }),
        ] {
            assert!(verify_post(&post_doc(&k, &d, "post-0001", 1, extra.clone())).is_err(), "{extra}");
        }
        // 添付に URL を持たせない
        assert!(verify_post(&post_doc(&k, &d, "post-0001", 1, json!({ "attachments": [{ "type": "image", "id": "x", "url": "https://x/y.png" }] }))).is_err());
        assert!(verify_post(&post_doc(&k, &d, "post-0001", 1, json!({ "attachments": [{ "type": "gate", "id": "x" }] }))).is_err());
        assert!(verify_post(&post_doc(&k, &d, "post-0001", 1, json!({ "body": "x".repeat(MAX_BODY_BYTES + 1) }))).is_err());
        assert!(verify_post(&post_doc(&k, &d, "post-0001", 1, json!({ "hub": "https://hub.example/path" }))).is_err());
    }

    #[test]
    fn only_own_and_followed_authors_are_taken() {
        let (k, d) = author();
        let (k2, d2) = author();
        let mut store = Store::default();
        let docs = [post_doc(&k, &d, "post-0001", 1, json!({})), post_doc(&k2, &d2, "post-0002", 1, json!({}))];
        let out = store.absorb(&docs, &[], &allow(&[&d]), None);
        assert_eq!((out.posts, out.refused.get("not_followed").copied()), (1, Some(1)));
        assert_eq!(store.live(&allow(&[&d])).len(), 1);
        // 重複は数えない
        assert_eq!(store.absorb(&docs[..1], &[], &allow(&[&d]), None).refused.get("duplicate").copied(), Some(1));
        // フォロー解除で整理すると消える
        assert_eq!(store.prune(&allow(&[])), 1);
        assert!(store.posts.is_empty());
    }

    #[test]
    fn a_swarm_only_takes_its_own_author() {
        let (k, d) = author();
        let (k2, d2) = author();
        let mut store = Store::default();
        let out = store.absorb(&[post_doc(&k2, &d2, "post-0002", 1, json!({}))], &[], &allow(&[&d, &d2]), Some(&d));
        assert_eq!(out.posts, 0);
        let _ = k;
    }

    #[test]
    fn a_signed_tombstone_removes_held_posts_and_blocks_later_ones() {
        let (k, d) = author();
        let a = allow(&[&d]);
        let mut store = Store::default();
        let (v1, v2) = (post_doc(&k, &d, "post-0001", 1, json!({})), post_doc(&k, &d, "post-0001", 2, json!({})));
        assert_eq!(store.absorb(&[v1.clone(), v2.clone()], &[], &a, None).posts, 2);
        let out = store.absorb(&[], &[tomb_doc(&k, &d, "post-0001", 2)], &a, None);
        assert_eq!(out.tombstones, 1);
        assert!(store.live(&a).is_empty() && store.posts.is_empty());
        // 後から届いた版は取り込まない
        assert_eq!(store.absorb(&[v1], &[], &a, None).refused.get("tombstoned").copied(), Some(1));
        // 別の投稿は影響を受けない
        assert_eq!(store.absorb(&[post_doc(&k, &d, "post-0009", 1, json!({}))], &[], &a, None).posts, 1);
        // 配る一式に取り消しが載る（他の端末も消せる）
        let (posts, tombs) = store.bundle_for(&d, &a).unwrap();
        assert_eq!((posts.len(), tombs.len()), (1, 1));
        // 他人の鍵で作った取り消しは、作者の物に効かない
        let (k2, d2) = author();
        let mut other = Store::default();
        other.absorb(&[post_doc(&k, &d, "post-0001", 1, json!({}))], &[tomb_doc(&k2, &d2, "post-0001", 9)], &allow(&[&d, &d2]), None);
        assert_eq!(other.live(&allow(&[&d, &d2])).len(), 1);
    }

    #[test]
    fn the_blocklist_matches_author_hub_origin_and_cid_and_deletes_what_is_held() {
        let (k, d) = author();
        let a = allow(&[&d]);
        let doc = post_doc(&k, &d, "post-0001", 1, json!({}));
        let cid = cid_of(&doc);
        for list in [json!({ "authors": [d] }), json!({ "origins": ["https://hub.example/"] }), json!({ "cids": [cid] })] {
            let mut store = Store::default();
            store.absorb(&[doc.clone()], &[], &a, None);
            assert_eq!(store.live(&a).len(), 1);
            store.blocklist = Blocklist::parse(&list);
            assert_eq!(store.prune(&a), 1, "{list}");
            assert!(store.bundle_for(&d, &a).is_none());
            assert_eq!(store.absorb(&[doc.clone()], &[], &a, None).refused.get("blocked").copied(), Some(1));
        }
        let parsed = Blocklist::parse(&json!({ "authors": ["did:web:x", 3], "origins": ["ftp://x"], "cids": ["nope"] }));
        assert_eq!(parsed, Blocklist::default());
    }

    #[test]
    fn the_store_round_trips_through_disk() {
        let (k, d) = author();
        let dir = std::env::temp_dir().join(format!("object-post-{}", crate::artifact_store::sha256_hex(d.as_bytes())));
        let storage = dir.to_string_lossy().into_owned();
        let mut store = Store::default();
        store.absorb(&[post_doc(&k, &d, "post-0001", 1, json!({}))], &[], &allow(&[&d]), None);
        store.save(&storage).unwrap();
        assert_eq!(Store::load(&storage).live(&allow(&[&d])).len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_feed_swarm_id_depends_only_on_the_author_key() {
        assert_eq!(feed_swarm_id("did:key:zDnabc").len(), 64);
        assert_ne!(feed_swarm_id("did:key:zDnabc"), feed_swarm_id("did:key:zDnabd"));
        assert_eq!(feed_swarm_id("did:key:zDnabc"), sha256_hex(b"hub.object.feed.v1\ndid:key:zDnabc"));
    }
}
