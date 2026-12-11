//! Media Tracker の匿名 pass（docs/hub-p2p-anonymous/DESIGN.md 7章）。
//!
//! Tor の出口からの要求は IP の区分では数えられないので、Tracker は SHA-256 の proof-of-work を解いた端末に
//! 10 分で切れる pass を渡し、pass ごとに数える。pass は乱数 ID と失効時刻だけの HMAC で、Tracker は何も保存しない。
//! この端末は pass をメモリにだけ置く（ログにも出さない）。pass の取得も必ず Tor 経由。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::tor_net::{Check, Dest, Method, Route, Sender, WireRequest};

pub const PASS_HEADER: &str = "x-hub-anon-pass";
/// 失効のこの手前で取り直す（要求の途中で切れない）。
const REFRESH_MARGIN: Duration = Duration::from_secs(60);
/// Worker の下限は 8、上限は 28。それより難しい要求は受けない（悪意ある応答で CPU を使い切られない）。
const MAX_BITS: u32 = 28;
const MAX_REPLY: usize = 4096;

fn leading_zero_bits(bytes: &[u8]) -> u32 {
    let mut bits = 0;
    for byte in bytes {
        if *byte == 0 {
            bits += 8;
            continue;
        }
        bits += byte.leading_zeros();
        break;
    }
    bits
}

fn base36(mut n: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_owned();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// `sha256("<challenge>:<solution>")` の先頭 `bits` ビットが 0 になる解（Worker の `redeemChallenge` と同じ式）。
pub fn solve(challenge: &str, bits: u32) -> String {
    let mut counter = 0u64;
    loop {
        let solution = base36(counter);
        let mut hasher = Sha256::new();
        hasher.update(challenge.as_bytes());
        hasher.update(b":");
        hasher.update(solution.as_bytes());
        if leading_zero_bits(&hasher.finalize()) >= bits {
            return solution;
        }
        counter += 1;
    }
}

struct Held {
    value: String,
    until: Instant,
}

#[derive(Default)]
pub struct PassCache {
    held: Mutex<HashMap<String, Held>>,
    gate: tokio::sync::Mutex<()>,
}

impl PassCache {
    fn get(&self, base: &str) -> Option<String> {
        let held = self.held.lock().unwrap_or_else(|p| p.into_inner());
        held.get(base).filter(|h| Instant::now() + REFRESH_MARGIN < h.until).map(|h| h.value.clone())
    }

    pub fn forget(&self, base: &str) {
        self.held.lock().unwrap_or_else(|p| p.into_inner()).remove(base);
    }

    #[cfg(test)]
    pub fn count(&self) -> usize {
        self.held.lock().unwrap_or_else(|p| p.into_inner()).len()
    }
}

fn request(base: &str, body: serde_json::Value) -> WireRequest {
    WireRequest {
        method: Method::Post,
        url: format!("{base}/anon-pass"),
        headers: vec![("content-type".into(), "application/json".into())],
        body: body.to_string().into_bytes(),
        timeout: Duration::from_secs(30),
        max_reply: MAX_REPLY,
        dest: Dest::Tracker,
    }
}

fn json_of(reply: &crate::tor_net::WireReply) -> Check<serde_json::Value> {
    if reply.status != 200 {
        return Err("anon_pass_refused");
    }
    serde_json::from_slice(&reply.body).map_err(|_| "anon_pass_reply")
}

/// `base` は `<origin>/swarm/api/v1`。今の pass を返し、無い・切れかけなら Tor 経由でチャレンジを解いて取る。
pub async fn pass_for(sender: &dyn Sender, cache: &PassCache, base: &str) -> Check<String> {
    if let Some(value) = cache.get(base) {
        return Ok(value);
    }
    let _one_at_a_time = cache.gate.lock().await;
    if let Some(value) = cache.get(base) {
        return Ok(value);
    }
    let issued = json_of(&sender.send(Route::Tor, request(base, serde_json::json!({}))).await?)?;
    let challenge = issued.get("challenge").and_then(|v| v.as_str()).ok_or("anon_pass_reply")?.to_owned();
    let bits = issued.get("bits").and_then(|v| v.as_u64()).ok_or("anon_pass_reply")? as u32;
    if bits > MAX_BITS {
        return Err("anon_pass_difficulty");
    }
    let to_solve = challenge.clone();
    let solution = tokio::task::spawn_blocking(move || solve(&to_solve, bits)).await.map_err(|_| "anon_pass_work")?;
    let granted = json_of(&sender.send(Route::Tor, request(base, serde_json::json!({ "challenge": challenge, "solution": solution }))).await?)?;
    let value = granted.get("pass").and_then(|v| v.as_str()).ok_or("anon_pass_reply")?.to_owned();
    let expires_ms = granted.get("expiresAt").and_then(|v| v.as_u64()).ok_or("anon_pass_reply")?;
    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let lifetime = Duration::from_millis(expires_ms.saturating_sub(now_ms));
    cache.held.lock().unwrap_or_else(|p| p.into_inner()).insert(base.to_owned(), Held { value: value.clone(), until: Instant::now() + lifetime });
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tor_net::{BoxFut, WireReply};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn solution_meets_the_worker_rule() {
        let solution = solve("c1.example", 12);
        let mut hasher = Sha256::new();
        hasher.update(b"c1.example:");
        hasher.update(solution.as_bytes());
        assert!(leading_zero_bits(&hasher.finalize()) >= 12);
        assert!(solution.bytes().all(|b| b.is_ascii_alphanumeric()) && solution.len() <= 64);
        assert_eq!(leading_zero_bits(&[0x0f]), 4);
        assert_eq!(leading_zero_bits(&[0, 0x01]), 15);
        assert_eq!(leading_zero_bits(&[0, 0, 0]), 24);
    }

    struct Fake {
        calls: AtomicUsize,
        routes: Mutex<Vec<Route>>,
        bits: u32,
        lifetime_ms: i64,
    }

    impl Sender for Fake {
        fn send<'a>(&'a self, route: Route, req: WireRequest) -> BoxFut<'a, Check<WireReply>> {
            Box::pin(async move {
                self.routes.lock().unwrap().push(route);
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                let body = if n % 2 == 0 {
                    serde_json::json!({ "challenge": "c1.test", "bits": self.bits })
                } else {
                    let sent: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                    assert_eq!(sent["challenge"], "c1.test");
                    assert!(sent["solution"].as_str().is_some());
                    serde_json::json!({ "pass": "p1.fake", "expiresAt": chrono::Utc::now().timestamp_millis() + self.lifetime_ms })
                };
                assert!(req.url.ends_with("/anon-pass"));
                Ok(WireReply { status: 200, headers: vec![], body: body.to_string().into_bytes() })
            })
        }
    }

    #[tokio::test]
    async fn gets_a_pass_over_tor_only_and_reuses_it() {
        let fake = Fake { calls: AtomicUsize::new(0), routes: Mutex::new(vec![]), bits: 8, lifetime_ms: 600_000 };
        let cache = PassCache::default();
        assert_eq!(pass_for(&fake, &cache, "https://hub.example/swarm/api/v1").await.unwrap(), "p1.fake");
        assert_eq!(pass_for(&fake, &cache, "https://hub.example/swarm/api/v1").await.unwrap(), "p1.fake");
        assert_eq!(fake.calls.load(Ordering::SeqCst), 2, "one challenge and one redemption, then reuse");
        assert!(fake.routes.lock().unwrap().iter().all(|r| *r == Route::Tor));
        cache.forget("https://hub.example/swarm/api/v1");
        assert_eq!(cache.count(), 0);
    }

    #[tokio::test]
    async fn a_pass_about_to_expire_is_replaced_and_an_absurd_difficulty_is_refused() {
        let short = Fake { calls: AtomicUsize::new(0), routes: Mutex::new(vec![]), bits: 8, lifetime_ms: 30_000 };
        let cache = PassCache::default();
        pass_for(&short, &cache, "https://h/swarm/api/v1").await.unwrap();
        pass_for(&short, &cache, "https://h/swarm/api/v1").await.unwrap();
        assert_eq!(short.calls.load(Ordering::SeqCst), 4, "inside the refresh margin a new pass is taken");
        let hard = Fake { calls: AtomicUsize::new(0), routes: Mutex::new(vec![]), bits: 40, lifetime_ms: 600_000 };
        assert_eq!(pass_for(&hard, &PassCache::default(), "https://h/swarm/api/v1").await, Err("anon_pass_difficulty"));
        assert_eq!(hard.calls.load(Ordering::SeqCst), 1, "no work is done for it");
    }
}
