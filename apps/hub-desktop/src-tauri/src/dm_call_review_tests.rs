//! Adversarial review of the 1:1 call rules (commit ac51daa21). Boundaries the spec does not name.
//! Every defect the review found is fixed and its test runs with the suite.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::dm_call::{check_sdp, first_seen, parse_call_payload, valid_candidate, MAX_SDP};
use crate::dm_p2p_net::{Events, Node};
use crate::dm_p2p_proto::{self as proto, make_card, valid_call_body, DmKey, Frame, MAX_CARD_LIFETIME_MS};
use crate::dm_p2p_store::Store;

const FP: &str = "AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89";

fn sdp(extra: &str) -> String {
    format!("v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=fingerprint:sha-256 {FP}\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\n{extra}")
}

fn cand(address: &str) -> String {
    format!("candidate:1 1 udp 2113937151 {address} 5000 typ host")
}

#[test]
fn dm_review_candidate_rejects_ipv4_mapped_lan() {
    for address in ["::ffff:192.168.1.4", "::ffff:c0a8:104", "::ffff:10.0.0.1", "::ffff:127.0.0.1", "64:ff9b::c0a8:104"] {
        assert!(!valid_candidate(&cand(address)), "{address}");
    }
}

#[test]
fn dm_review_candidate_rejects_reserved_ranges() {
    for address in ["240.0.0.1", "198.18.0.1", "192.0.0.1", "fec0::1"] {
        assert!(!valid_candidate(&cand(address)), "{address}");
    }
}

#[test]
fn dm_review_candidate_boundaries_that_hold() {
    for bad in ["100.64.0.0", "100.127.255.255", "169.254.255.255", "fe80::1", "febf::1", "fc00::1", "::", "0.1.2.3", "224.0.0.1", "255.255.255.255"] {
        assert!(!valid_candidate(&cand(bad)), "{bad}");
    }
    for ok in ["100.63.255.255", "100.128.0.0", "2001:4860::8888"] {
        assert!(valid_candidate(&cand(ok)), "{ok}");
    }
    // relay and srflx-with-mdns never travel; a bare foundation is fine; 9 components is not a u8 issue
    assert!(!valid_candidate("candidate:1 1 udp 1 8.8.8.8 9 typ relay raddr 1.1.1.1 rport 9"));
    assert!(!valid_candidate("candidate:1 1 udp 1 abc.local 9 typ srflx"));
    assert!(!valid_candidate("candidate:1 256 udp 1 8.8.8.8 9 typ host"));
    assert!(!valid_candidate("candidate:1 1 udp 4294967296 8.8.8.8 9 typ host"));
    assert!(!valid_candidate("candidate:1 1 udp 1 fe80::1%3 9 typ host"));
}

#[test]
fn dm_review_sdp_fingerprint_and_media_boundaries() {
    // uppercase hash name is refused (fail closed), lowercase hex accepted, one bad line among several refused
    assert_eq!(check_sdp(&sdp("").replace("sha-256", "SHA-256"), FP), Err("call_fingerprint"));
    assert_eq!(check_sdp(&sdp("").replace(FP, &FP.to_lowercase()), FP), Ok(()));
    let other = FP.replace("AB:", "AC:");
    assert_eq!(check_sdp(&sdp(&format!("m=video 9 UDP/TLS/RTP/SAVPF 96\r\na=fingerprint:sha-256 {other}\r\n")), FP), Err("call_fingerprint"));
    assert_eq!(check_sdp(&sdp(&format!("a=fingerprint:sha-256 {other} \r\n")), FP), Err("call_fingerprint"));
    assert_eq!(check_sdp(&sdp(&format!("a=fingerprint:sha-512 {FP}\r\n")), FP), Err("call_fingerprint"));
    // data channels and extra m-lines
    assert_eq!(check_sdp(&sdp("m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=sctp-port:5000\r\n"), FP), Err("call_sdp_media"));
    assert_eq!(check_sdp(&sdp("m=text 9 RTP/AVP 0\r\n"), FP), Err("call_sdp_media"));
    // size: exactly MAX_SDP passes the length check, one more byte does not
    let base = sdp("");
    let pad = MAX_SDP - base.len();
    let exact = format!("{base}{}", "a".repeat(pad));
    assert_eq!(exact.len(), MAX_SDP);
    assert_eq!(check_sdp(&exact, FP), Ok(()));
    assert_eq!(check_sdp(&format!("{exact}a"), FP), Err("call_sdp"));
}

#[test]
fn dm_review_every_accepted_payload_can_be_sealed() {
    // An SDP within MAX_SDP whose JSON form exceeds MAX_CALL_BODY_CHARS (each \r\n becomes 4 characters, `"` becomes 2).
    let base = sdp("");
    let filler = "a=x:\"\"\"\"\"\"\r\n".repeat((MAX_SDP - base.len()) / 13);
    let body = serde_json::json!({ "k": "answer", "c": "0123456789abcdef0123456789abcdef", "fp": FP, "sdp": format!("{base}{filler}") }).to_string();
    // Whatever parse accepts must be sealable; a payload too big for one frame is refused up front.
    match parse_call_payload(&body) {
        Ok(_) => assert!(valid_call_body(&body), "parse ok but seal refuses: {} bytes", body.len()),
        Err(code) => assert_eq!(code, "call_body"),
    }
    assert_eq!(parse_call_payload(&body), Err("call_body"));
}

#[test]
fn dm_review_call_history_is_not_lost_on_call_id_reuse() {
    let store = Store::open_memory([7; 32]).unwrap();
    let (a, b) = ("a".repeat(43), "b".repeat(43));
    let id = "f".repeat(32);
    assert!(store.insert_call(&id, &a, false, 100, "missed").unwrap());
    // the same peer reuses its id for a later call, and another peer happens to use it
    let second = store.insert_call(&id, &a, false, 200, "missed").unwrap();
    let other = store.insert_call(&id, &b, false, 300, "missed").unwrap();
    assert!(second && other, "history lines dropped: same-peer {second}, other-peer {other}");
}

#[test]
fn dm_review_replay_guard_forgets_after_cap() {
    // Documents: the guard is a global FIFO of 512 ids, so a frame id seen 512 frames ago is accepted again while
    // still inside the 10-minute skew window. Only the recipient holds a frame (Tor end to end), so impact is low.
    let id = format!("{:032x}", 0xabcdef_u64 + std::process::id() as u64 * 7);
    assert!(first_seen(&id));
    for n in 0..512u32 {
        first_seen(&format!("{:024x}{n:08x}", 0x1234_u64));
    }
    assert!(first_seen(&id), "replay accepted again after 512 other frames");
}

#[derive(Default)]
struct Calls(Mutex<Vec<String>>);
impl Events for Calls {
    fn message(&self, _: &str, _: &str) {}
    fn status(&self, _: &str, _: &str) {}
    fn key_changed(&self, _: &str) {}
    fn call(&self, _: &str, payload: &str) {
        self.0.lock().unwrap().push(payload.into());
    }
}

fn node(seed: u8) -> (Arc<Node>, Arc<Calls>) {
    let key = Arc::new(DmKey::from_seed(&[seed; 32]));
    let card = make_card(&key, None, proto::now_ms(), MAX_CARD_LIFETIME_MS);
    let events = Arc::new(Calls::default());
    let store = Arc::new(Store::open_memory([seed; 32]).unwrap());
    (Arc::new(Node::new(store, key, events.clone(), card)), events)
}

/// Takes ~62 s of real time (no tokio test-util in this crate).
#[tokio::test]
async fn dm_review_signalling_after_a_quiet_minute_still_arrives() {
    let (alice, _) = node(41);
    let (bob, bob_calls) = node(42);
    bob.store.upsert_pin(&alice.card.lock().unwrap().clone(), None, None, None, "ok", 1).unwrap();
    let (a_side, b_side) = tokio::io::duplex(1 << 16);
    let bob2 = bob.clone();
    let server = tokio::spawn(async move { bob2.serve(b_side).await });
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let alice2 = alice.clone();
    let bob_key = bob.key.public_b64();
    let link = tokio::spawn(async move { alice2.call_link(a_side, &bob_key, rx).await });
    let end = |why: &str| serde_json::json!({ "k": "end", "c": proto::new_message_id(), "why": why }).to_string();
    tx.send(end("hangup")).unwrap();
    tokio::time::sleep(Duration::from_secs(62)).await;
    // The sender closes a quiet link before the receiver does, so the next signal opens a new one and is not lost.
    assert!(tx.is_closed(), "the sender still holds a link the receiver has already dropped");
    let _ = link.await;
    let _ = server.await;
    let (a_side, b_side) = tokio::io::duplex(1 << 16);
    let bob3 = bob.clone();
    let server = tokio::spawn(async move { bob3.serve(b_side).await });
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(end("hangup")).unwrap();
    drop(tx);
    alice.call_link(a_side, &bob.key.public_b64(), rx).await.unwrap();
    let _ = server.await;
    assert_eq!(bob_calls.0.lock().unwrap().len(), 2, "the second payload was lost");
}

#[tokio::test]
async fn dm_review_a_failed_write_is_kept_for_a_new_link() {
    let (alice, _) = node(43);
    let (bob, bob_calls) = node(44);
    bob.store.upsert_pin(&alice.card.lock().unwrap().clone(), None, None, None, "ok", 1).unwrap();
    let end = serde_json::json!({ "k": "end", "c": proto::new_message_id(), "why": "hangup" }).to_string();
    // First link: the peer answers hello and then the connection dies before the frame can be written.
    let (a_side, mut b_side) = tokio::io::duplex(1 << 16);
    let bob_card = bob.card.lock().unwrap().clone();
    let dead = tokio::spawn(async move {
        let _ = proto::read_frame(&mut b_side).await;
        let _ = proto::write_frame(&mut b_side, &Frame::Hello { v: proto::PROTOCOL_VERSION, from: bob_card }).await;
        drop(b_side);
    });
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(end.clone()).unwrap();
    let mut carry = None;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let first = alice.call_link_with(a_side, &bob.key.public_b64(), &mut rx, &mut carry).await;
    let _ = dead.await;
    assert!(first.is_err());
    assert_eq!(carry.as_deref(), Some(end.as_str()), "the unsent payload is kept");
    // Second link carries it first.
    let (a_side, b_side) = tokio::io::duplex(1 << 16);
    let bob2 = bob.clone();
    let server = tokio::spawn(async move { bob2.serve(b_side).await });
    drop(tx);
    alice.call_link_with(a_side, &bob.key.public_b64(), &mut rx, &mut carry).await.unwrap();
    let _ = server.await;
    assert_eq!(bob_calls.0.lock().unwrap().iter().cloned().collect::<Vec<_>>(), vec![end]);
}

#[test]
fn dm_review_rejects_nat64_6to4_and_v4_compatible_lan() {
    for address in ["2002:c0a8:104::1", "::192.168.1.4", "::a00:1", "64:ff9b:1::1", "64:ff9b::7f00:1"] {
        assert!(!valid_candidate(&cand(address)), "{address}");
    }
    for ok in ["::ffff:8.8.8.8", "64:ff9b::808:808", "2002:808:808::1"] {
        assert!(valid_candidate(&cand(ok)), "{ok}");
    }
}
