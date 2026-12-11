//! Dev-only hooks for the real-app media P2P test (`npm run test:media-p2p-desktop`).
//!
//! Every function here compiles to its ordinary release behaviour unless `debug_assertions` is on, which is true
//! only in `cargo build` without `--release`. Release builds contain no environment lookup for these names.

use std::collections::BTreeSet;

/// The loopback port that doubles as the single-instance lock (43127 in release builds).
pub const DEFAULT_PORT: u16 = 43127;

#[cfg(debug_assertions)]
pub fn loopback_port() -> u16 {
    std::env::var("HUB_DEV_LOOPBACK_PORT").ok().and_then(|v| v.parse::<u16>().ok()).filter(|p| *p >= 1024).unwrap_or(DEFAULT_PORT)
}
#[cfg(not(debug_assertions))]
pub fn loopback_port() -> u16 {
    DEFAULT_PORT
}

/// With `HUB_DEV_MEDIA_FOLLOW_DECLARED=1`, every author of a stored declaration counts as followed
/// (stands in for the Hub's followed-keys list, which a local run has no Hub to answer).
#[cfg(debug_assertions)]
pub fn follow_declared_authors(declarations: &[serde_json::Value]) -> BTreeSet<String> {
    if std::env::var("HUB_DEV_MEDIA_FOLLOW_DECLARED").as_deref() != Ok("1") {
        return BTreeSet::new();
    }
    declarations.iter().filter_map(|d| crate::media_declaration::verify_declaration(d).ok()).map(|d| d.author).collect()
}
#[cfg(not(debug_assertions))]
pub fn follow_declared_authors(_declarations: &[serde_json::Value]) -> BTreeSet<String> {
    BTreeSet::new()
}

/// With `HUB_DEV_P2P_CORRUPT_PIECE=<index>`, the seeder flips one byte of that piece before it is sent.
#[cfg(debug_assertions)]
pub fn tamper_served_piece(index: usize, mut bytes: Vec<u8>) -> Vec<u8> {
    let target = std::env::var("HUB_DEV_P2P_CORRUPT_PIECE").ok().and_then(|v| v.parse::<usize>().ok());
    if target == Some(index) {
        if let Some(first) = bytes.first_mut() {
            *first ^= 0xff;
        }
    }
    bytes
}
#[cfg(not(debug_assertions))]
pub fn tamper_served_piece(_index: usize, bytes: Vec<u8>) -> Vec<u8> {
    bytes
}

/// With `HUB_DEV_OBJECT_FOLLOW=<did:key>,<did:key>`, exactly those authors count as followed for the post exchange
/// (stands in for the Hub's followed-keys list, which a local run has no signed-in Hub to answer).
#[cfg(debug_assertions)]
pub fn object_followed_authors() -> Option<BTreeSet<String>> {
    std::env::var("HUB_DEV_OBJECT_FOLLOW").ok().map(|v| v.split(',').map(str::trim).filter(|s| s.starts_with("did:key:")).map(str::to_owned).collect())
}
#[cfg(not(debug_assertions))]
pub fn object_followed_authors() -> Option<BTreeSet<String>> {
    None
}

/// With `HUB_DEV_OBJECT_TAMPER=1`, the post seeder changes the body of the first post it sends (the signature then no longer matches).
#[cfg(debug_assertions)]
pub fn tamper_served_posts(posts: &mut [serde_json::Value]) {
    if std::env::var("HUB_DEV_OBJECT_TAMPER").as_deref() == Ok("1") {
        if let Some(body) = posts.first_mut().and_then(|p| p.get_mut("body")) {
            *body = serde_json::json!(format!("{}!", body.as_str().unwrap_or_default()));
        }
    }
}
#[cfg(not(debug_assertions))]
pub fn tamper_served_posts(_posts: &mut [serde_json::Value]) {}

/// With `HUB_DEV_OBJECT_NO_AUTH=1`, the post and blocklist reads from the Hub go without a Desktop assertion
/// (the local Hub-like source of the end-to-end test has no account to check one against).
#[cfg(debug_assertions)]
pub fn object_hub_without_auth() -> bool {
    std::env::var("HUB_DEV_OBJECT_NO_AUTH").as_deref() == Ok("1")
}
#[cfg(not(debug_assertions))]
pub fn object_hub_without_auth() -> bool {
    false
}
