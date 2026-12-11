//! Adversarial review of the group messaging lanes (L1 to L4, origin/claude/msg-l3-delivery at 86dbeaf3c).
//!
//! Every test here states the secure behaviour. They were written against 86dbeaf3c, where each failed; the fixes
//! landed on claude/msg-l3b and the tests run with the normal suite.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine as _;
use tokio::io::DuplexStream;

use crate::dm_files::{FileBody, Outgoing as FileOut, Scope};
use crate::dm_mailbox::{self as mbx, Limits, MailboxNode, MailboxStore};
use crate::dm_p2p_net::{Events, Node};
use crate::dm_p2p_proto::device_link::{commit_of, ApproverSession, HistoryPolicy, LinkBody, LinkOffer, MemLedger, NewDeviceLink};
use crate::dm_p2p_proto::{self as proto, make_card, AnyFrame, DmKey, FrameV2, MAX_CARD_LIFETIME_MS};
use crate::dm_p2p_store::Store;

// ---------------------------------------------------------------------------
// Harness (a copy of the dm_l3_tests one: in-memory streams stand in for Tor)
// ---------------------------------------------------------------------------

struct Quiet;

impl Events for Quiet {
    fn message(&self, _peer_key: &str, _id: &str) {}
    fn status(&self, _id: &str, _status: &str) {}
    fn key_changed(&self, _peer_key: &str) {}
}

#[derive(Default)]
struct World {
    nodes: Mutex<HashMap<String, Arc<Node>>>,
}

impl World {
    fn dial(&self, onion: &str) -> Option<DuplexStream> {
        let node = self.nodes.lock().unwrap().get(onion)?.clone();
        let (client, server) = tokio::io::duplex(1 << 20);
        tokio::spawn(async move { node.serve(server).await });
        Some(client)
    }
}

fn mk_node(world: &Arc<World>, seed: u8, groups_on: bool) -> Arc<Node> {
    let key = Arc::new(DmKey::from_seed(&[seed; 32]));
    let card = make_card(&key, None, proto::now_ms(), MAX_CARD_LIFETIME_MS);
    let store = Arc::new(Store::open_memory([seed; 32]).unwrap());
    let node = Arc::new(Node::new(store, key, Arc::new(Quiet), card));
    if groups_on {
        node.start_groups();
    }
    world.nodes.lock().unwrap().insert(node.key.onion(), node.clone());
    node
}

fn pin_both(a: &Node, b: &Node) {
    let now = proto::now_ms();
    a.store.upsert_pin(&b.card_now(), None, None, None, "ok", now).unwrap();
    b.store.upsert_pin(&a.card_now(), None, None, None, "ok", now).unwrap();
}

async fn pump(world: &Arc<World>, nodes: &[&Arc<Node>]) {
    let dial = |onion: String| {
        let world = world.clone();
        async move { world.dial(&onion) }
    };
    let mut idle = 0;
    for _ in 0..40 {
        let mut moved = 0;
        for node in nodes {
            node.tick();
            moved += node.flush(&dial).await;
            node.push_mailbox_config(&dial).await;
        }
        if moved == 0 {
            idle += 1;
            if idle >= 2 {
                return;
            }
        } else {
            idle = 0;
        }
    }
}

async fn link(world: &Arc<World>, primary: &Arc<Node>, second: &Arc<Node>) {
    let offer = second.link_offer(false).unwrap();
    primary.link_begin(&offer).unwrap();
    pump(world, &[primary, second]).await;
    let code = primary.link_code_primary().unwrap();
    assert_eq!(second.link_code_new().unwrap(), code);
    primary.link_confirm(&code, HistoryPolicy::None, false).unwrap();
    pump(world, &[primary, second]).await;
    second.link_accept(&code).unwrap();
    pump(world, &[primary, second]).await;
}

fn invite(a: &Arc<Node>, who: &Arc<Node>, gref: &str) {
    let now = proto::now_ms();
    let pin = a.store.get_pin(&who.key.public_b64()).unwrap().unwrap();
    let ctl = a.groups.invite_begin(gref, &who.key.public_b64(), now).unwrap();
    let frame = crate::dm_groups::seal_ctl(&a.key, &who.key.public_b64(), &pin.card.enc_key, &ctl, now).unwrap();
    a.groups.enqueue(&who.key.public_b64(), "link", &frame, now).unwrap();
}

// ---------------------------------------------------------------------------
// HIGH: the six-digit link code can be ground by a relay in the middle
// ---------------------------------------------------------------------------

/// Device linking (TELEGRAM_CLASS.md section 3). The code used to be SHA-256 over (offer, primary key, req nonce) with
/// the nonce picked after the primary's code was known, so an attacker that got its own offer in front of the primary
/// could grind a nonce for the honest device. Now the digits are commit-then-reveal: the fake primary has to commit
/// before it sees the honest device's value, and the real primary reveals only after the answer, so the attacker has
/// one guess in 10^6 per attempt. Here the attacker runs the best strategy it has (match nothing in advance) many times.
#[test]
fn msg_review_link_code_is_grindable_by_a_relay_in_the_middle() {
    let now = proto::now_ms();
    let primary = DmKey::from_seed(&[71; 32]);
    let honest = DmKey::from_seed(&[72; 32]);
    let attacker = DmKey::from_seed(&[73; 32]);
    let attacker_key = attacker.public_b64();
    let mut matches = 0u32;
    let mut certified_attacker = 0u32;
    for t in 0u32..200 {
        let (mut honest_link, honest_text) = NewDeviceLink::start(&honest, [(t % 250) as u8 + 1; 16], now).unwrap();
        let (_attacker_link, attacker_text) = NewDeviceLink::start(&attacker, [(t % 250) as u8 + 2; 16], now).unwrap();
        // The primary reads the substituted offer; its req (with only a commitment) goes to the attacker.
        let ledger = MemLedger::default();
        let (mut session, _req_to_attacker) = ApproverSession::begin(&primary, &[], &attacker_text, &ledger, now, [t as u8 ^ 3; 16]).unwrap();
        // The attacker answers the primary with a value of its choice, then holds the primary's real code.
        let _open = session.receive_rev(&attacker_key, &LinkBody::Rev { nonce: B64.encode([t as u8; 16]) }, now).unwrap();
        let primary_code = session.code().unwrap().to_string();
        // The attacker plays primary to the honest device: it must commit first, before it sees the honest value.
        let honest_offer = LinkOffer::from_text(&honest_text).unwrap();
        let _ = honest_offer;
        let fake_nonce = B64.encode([t as u8 ^ 0x77; 16]);
        let req = LinkBody::Req { primary: attacker_key.clone(), enc: attacker.enc_public_b64(), commit: commit_of(&fake_nonce).unwrap() };
        honest_link.receive_request(&attacker_key, &req, now, [t as u8 ^ 0x21; 16]).unwrap();
        honest_link.receive_open(&attacker_key, &LinkBody::Open { nonce: fake_nonce }, now).unwrap();
        let shown_on_new_device = honest_link.code().unwrap();
        if shown_on_new_device == primary_code {
            matches += 1;
            if session.confirm(&primary, &shown_on_new_device, now).map(|e| e.dm_key == attacker_key).unwrap_or(false) {
                certified_attacker += 1;
            }
        }
        // And opening with a value other than the commitment is refused outright.
        let (mut h2, _) = NewDeviceLink::start(&honest, [(t % 250) as u8 + 3; 16], now).unwrap();
        h2.receive_request(&attacker_key, &req, now, [9; 16]).unwrap();
        assert_eq!(h2.receive_open(&attacker_key, &LinkBody::Open { nonce: B64.encode([(t as u8 ^ 0x77) ^ 1; 16]) }, now).unwrap_err(), "link_commit");
    }
    // 200 tries at 10^-6 each. The old scheme matched every time.
    assert!(matches <= 1, "the attacker matched the digits {matches} times out of 200");
    assert_eq!(certified_attacker, 0);
}

// ---------------------------------------------------------------------------
// MEDIUM: removing a device fails open on the queue
// ---------------------------------------------------------------------------

/// `link_remove` drops queued frames for the removed device only inside `Groups::remove_device_everywhere`, after the
/// MLS work; any error there (engine inactive, a failed commit) is swallowed by `unwrap_or_default()` and the purge
/// never runs. Already queued `sync` frames (the plaintext of 1:1 messages the primary forwards) then still go to the
/// removed device, which is never told it was removed and keeps accepting `sync` from its old primary.
#[tokio::test]

async fn msg_review_removed_device_keeps_queued_forwards() {
    let world = Arc::new(World::default());
    let a = mk_node(&world, 81, false); // primary whose MLS engine is not active
    let a2 = mk_node(&world, 82, true);
    let b = mk_node(&world, 83, true);
    pin_both(&a, &b);
    link(&world, &a, &a2).await;
    assert_eq!(a.own_device_list().len(), 1);

    // b writes to a; a forwards it to a2 (queued, not yet flushed).
    let id = proto::new_message_id();
    let ts = proto::now_ms();
    b.store.insert_message(&id, &a.key.public_b64(), true, ts, "secret for a only", None, "pending", false).unwrap();
    b.store.outbox_add(&id, ts).unwrap();
    let items = b.store.outbox_due(ts).unwrap();
    let stream = world.dial(&a.key.onion()).unwrap();
    assert_eq!(b.deliver(stream, &a.key.public_b64(), &items).await, vec![id]);

    a.link_remove(&a2.key.public_b64()).unwrap();
    let still_queued: Vec<String> =
        a.groups.db.out_due(i64::MAX / 2, 500).unwrap().into_iter().filter(|r| r.dest == a2.key.public_b64()).map(|r| r.kind).collect();
    assert!(still_queued.is_empty(), "frames still queued for the removed device: {still_queued:?}");
}

// ---------------------------------------------------------------------------
// MEDIUM: a mailbox restarted after its owner card expired can never be configured again
// ---------------------------------------------------------------------------

/// `MailboxNode::new` re-validates the stored owner card with `validate_card_v2(now)`; the card lives at most 30 days and
/// the primary only re-sends it when `mailbox_dirty` is set (a device change). After a restart past expiry the owner is
/// gone, every `put` is refused (`mailbox_not_owner`) and `take_config` requires an owner, so even a fresh card signed by
/// the right primary is refused: the mailbox is bricked until the person re-links it.
#[tokio::test]

async fn msg_review_mailbox_restart_after_card_expiry_is_bricked() {
    let now = proto::now_ms();
    let primary = DmKey::from_seed(&[91; 32]);
    let mailbox_key = Arc::new(DmKey::from_seed(&[92; 32]));
    let day = 24 * 60 * 60 * 1000;
    let old = proto::make_own_device_card_v2(&primary, &[], None, now - 31 * day, MAX_CARD_LIFETIME_MS);
    let store = MailboxStore::open_memory().unwrap();
    store.meta_set("owner_card", &serde_json::to_string(&old).unwrap()).unwrap();
    let node = Arc::new(MailboxNode::new(store, mailbox_key.clone()));

    // The real primary pushes a fresh own-device card.
    let fresh = proto::make_own_device_card_v2(&primary, &[], None, now, MAX_CARD_LIFETIME_MS);
    let frame = mbx::config_frame(&primary, &mailbox_key.public_b64(), &mailbox_key.enc_public_b64(), &fresh, now).unwrap();
    let primary_card = make_card(&primary, None, now, MAX_CARD_LIFETIME_MS);
    let (client, server) = tokio::io::duplex(1 << 20);
    let serving = node.clone();
    tokio::spawn(async move { serving.serve(server).await });
    let _ = mbx::deposit(client, &mailbox_key.public_b64(), &primary_card, &[frame]).await;
    assert_eq!(node.owner_primary(), Some(primary.public_b64()), "the owner's fresh card was refused after a restart");
}

// ---------------------------------------------------------------------------
// LOW-MEDIUM: any group member can re-stamp another member's message
// ---------------------------------------------------------------------------

/// A group app message carries no inner time (only channel posts sign one), so `on_grp` stores the OUTER frame's `ts`
/// and `id`, which are signed by whichever device relays the frame, not by the MLS sender. Every member receives the
/// same MLS ciphertext, so member C can re-wrap member B's message with any past time and its own id and hand it to A
/// first; A shows it as B's message at C's chosen time, and B's real frame is then dropped as a replay.
#[tokio::test]

async fn msg_review_member_can_restamp_another_members_group_message() {
    let world = Arc::new(World::default());
    let a = mk_node(&world, 61, true);
    let b = mk_node(&world, 62, true);
    let c = mk_node(&world, 63, true);
    pin_both(&a, &b);
    pin_both(&a, &c);
    let gref = a.groups.create("group", "team", &[], proto::now_ms()).unwrap();
    invite(&a, &b, &gref);
    pump(&world, &[&a, &b, &c]).await;
    invite(&a, &c, &gref);
    pump(&world, &[&a, &b, &c]).await;
    assert_eq!(c.groups.list().unwrap().len(), 1, "c joined");

    let now = proto::now_ms();
    b.groups.send_text(&gref, "meet at noon", now).unwrap();
    // c reads b's frame for c out of the wire (here: b's queue) and re-wraps the MLS bytes.
    let row = b.groups.db.out_due(i64::MAX / 2, 500).unwrap().into_iter().find(|r| r.dest == c.key.public_b64()).expect("a frame for c");
    let FrameV2::Grp { ct, gid, .. } = serde_json::from_str::<FrameV2>(&row.frame).unwrap() else { panic!("grp") };
    let mls_bytes = B64.decode(ct).unwrap();
    let forged = proto::make_grp_frame(&c.key, &gid, "app", &mls_bytes, now).unwrap();
    let _ = a.handle_frame(&c.card_now(), AnyFrame::V2(forged));
    // c's re-wrapped frame carries another id than the one b signed inside the message: it is dropped, not shown.
    assert!(a.groups.thread(&gref, None, 50).unwrap().iter().all(|m| m.body != "meet at noon"), "the re-stamped frame was shown");
    // b's own frame (the same MLS bytes) still reads afterwards.
    let genuine = serde_json::from_str::<FrameV2>(&row.frame).unwrap();
    let _ = a.handle_frame(&b.card_now(), AnyFrame::V2(genuine));

    let thread = a.groups.thread(&gref, None, 50).unwrap();
    let got = thread.iter().find(|m| m.body == "meet at noon").expect("a stored b's message");
    assert_eq!(got.person, b.groups.person_b64().unwrap());
    assert!(got.ts > now - 60_000, "b's message is shown at a time c chose ({})", got.ts);
}

// ---------------------------------------------------------------------------
// LOW-MEDIUM: strangers can fill the mailbox past the per-depositor share
// ---------------------------------------------------------------------------

/// The per-depositor share (one tenth) is keyed on the depositor's self-made v1 card. Any key with a self-signed card
/// counts as a new depositor, so ten throwaway keys fill the whole mailbox and a real contact's frame is then refused.
#[test]
fn msg_review_mailbox_share_is_sybil_bypassable() {
    let now = proto::now_ms();
    let primary = DmKey::from_seed(&[150; 32]);
    let device = DmKey::from_seed(&[151; 32]);
    let entry = proto::sign_device_entry(&primary, &device.public_b64(), &device.enc_public_b64(), &device.onion(), now);
    let card = proto::make_own_device_card_v2(&primary, &[entry], None, now, MAX_CARD_LIFETIME_MS);
    let node = MailboxNode::new(MailboxStore::open_memory().unwrap(), Arc::new(DmKey::from_seed(&[152; 32])));
    node.set_owner_card(&card, now).unwrap();
    let contact = DmKey::from_seed(&[200; 32]);
    node.set_allowed(&[contact.public_b64()]).unwrap();
    let gid = proto::new_message_id();
    let put = |key: &DmKey| {
        let frame = serde_json::to_value(proto::make_grp_frame(key, &gid, "app", &[7u8; 40], now).unwrap()).unwrap();
        node.on_put(&device.public_b64(), &make_card(key, None, now, 60_000), &frame, now)
    };
    // Throwaway keys with self-made cards get nothing, however many there are.
    for seed in 100u8..130 {
        match put(&DmKey::from_seed(&[seed; 32])) {
            mbx::MbxFrame::Refused { why, .. } => assert_eq!(why, "mailbox_depositor"),
            other => panic!("a throwaway depositor was accepted: {other:?}"),
        }
    }
    assert_eq!(node.store.count().unwrap(), 0);
    // A pinned contact still gets through.
    assert!(matches!(put(&contact), mbx::MbxFrame::Stored { .. }), "a real contact is locked out");
    // And the owner's own devices always can.
    assert!(matches!(put(&device), mbx::MbxFrame::Stored { .. }));
}

// ---------------------------------------------------------------------------
// LOW: a primary with linked devices can turn itself into somebody else's linked device
// ---------------------------------------------------------------------------

/// `link_offer` refuses only a device that is already linked or a mailbox. A primary that has its own linked devices can
/// still make an offer and accept a grant: `link_accept` then resets its MLS state (every group it administers is lost)
/// and its own linked devices keep treating it as their primary.
#[tokio::test]

async fn msg_review_primary_with_devices_can_become_a_linked_device() {
    let world = Arc::new(World::default());
    let a = mk_node(&world, 51, true);
    let a2 = mk_node(&world, 52, true);
    link(&world, &a, &a2).await;
    assert_eq!(a.own_device_list().len(), 1);
    assert!(a.link_offer(false).is_err(), "a primary with linked devices made a link offer");
}

// ---------------------------------------------------------------------------
// LOW: the per-file key is in Debug output
// ---------------------------------------------------------------------------

/// `Manifest` and `FileBody` derive `Debug`, and the manifest carries the per-file AES key. Any `{:?}` of a manifest
/// (a panic message, a future log line) prints the key that opens every piece.
#[test]

fn msg_review_manifest_debug_prints_file_key() {
    let dir = std::env::temp_dir().join(format!("hub-msg-review-{}", proto::new_message_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.txt");
    std::fs::write(&path, b"hello").unwrap();
    let outgoing = FileOut::open(&path, "a.txt", Scope::OneToOne, None).unwrap();
    let body = outgoing.manifest_body();
    let FileBody::Manifest(manifest) = &body else { panic!("manifest") };
    let printed = format!("{body:?}");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!printed.contains(&manifest.key), "Debug output contains the per-file key");
}

// ---------------------------------------------------------------------------
// LOW-MEDIUM: any accepted contact can replace a received sticker of somebody else's pack
// ---------------------------------------------------------------------------

fn review_png(w: u32, h: u32, extra: usize) -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 6, 0, 0, 0]);
    v.extend(13u32.to_be_bytes());
    v.extend(b"IHDR");
    v.extend(&ihdr);
    v.extend([0, 0, 0, 0]);
    v.extend((extra as u32).to_be_bytes());
    v.extend(b"IDAT");
    v.extend(vec![1u8; extra]);
    v.extend([0, 0, 0, 0]);
    v.extend(0u32.to_be_bytes());
    v.extend(b"IEND");
    v.extend([0, 0, 0, 0]);
    v
}

/// Received stickers are kept under `received/<pack id>/<sticker id>` with no sender and no author-key check (the spec
/// signs sets with the author key, but the receiving side never verifies it). Pack ids travel inside every sticker
/// manifest, so contact X can send a sticker carrying contact Y's pack id and overwrite the image this device shows for
/// Y's sticker.
#[test]
fn msg_review_received_sticker_can_be_overwritten_by_another_sender() {
    use crate::dm_stickers::{build_pack, new_author_key, signing_text, License, LicenseKind, StickerPack};
    let root = std::env::temp_dir().join(format!("hub-msg-review-st-{}", proto::new_message_id()));
    std::fs::create_dir_all(&root).unwrap();
    let store = crate::dm_stickers::StickerStore::new(&root.join("stickers"));
    let license = || License { kind: LicenseKind::Own, holder: "x".into(), scope: String::new() };
    let a_pack = build_pack(&new_author_key(), "a", license(), &[("s0".to_string(), review_png(64, 64, 100))]).unwrap();
    let b_pack = build_pack(&new_author_key(), "b", license(), &[("s0".to_string(), review_png(64, 64, 300))]).unwrap();
    let reference = |p: &StickerPack, pack_id: &str| crate::dm_files::StickerRef {
        pack: pack_id.to_string(),
        id: "s0".into(),
        author: p.author.clone(),
        text: signing_text(p).unwrap(),
        sig: p.sig.clone(),
    };
    let stage = |name: &str, p: &StickerPack| {
        let path = root.join(name);
        std::fs::write(&path, B64.decode(&p.stickers[0].data).unwrap()).unwrap();
        path
    };
    store.keep_received(&reference(&a_pack, &a_pack.id), &stage("a.part", &a_pack)).unwrap();
    let (_, original) = store.image_from(&a_pack.author, &a_pack.id, "s0").unwrap();
    // 1. the attacker names A's pack id but can only sign its own pack text: refused
    assert!(store.keep_received(&reference(&b_pack, &a_pack.id), &stage("b.part", &b_pack)).is_err());
    // 2. the attacker names A's pack and signature but brings its own image: the hash is not listed, refused
    assert!(store.keep_received(&reference(&a_pack, &a_pack.id), &stage("b2.part", &b_pack)).is_err());
    // 3. the attacker's own consistent pack is kept, but under its own author and never over A's
    store.keep_received(&reference(&b_pack, &b_pack.id), &stage("b3.part", &b_pack)).unwrap();
    let (_, now_shown) = store.image_from(&a_pack.author, &a_pack.id, "s0").unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(original, now_shown, "another sender replaced the image of somebody else's sticker");
}

// ---------------------------------------------------------------------------
// LOW-MEDIUM: turning the mailbox off keeps every held frame and the old owner on disk
// ---------------------------------------------------------------------------

/// `dm_mailbox_disable` on a mailbox device calls `reset_multi`, which drops the in-memory node but never calls
/// `MailboxStore::wipe` (documented as "the owner turned the mailbox off"). `mailbox.db` keeps the held ciphertext and
/// the old owner card; re-enabling the role later reloads that owner, so linking it as somebody else's mailbox fails in
/// `set_owner_card` and the old owner's devices can still pull.
#[tokio::test]

async fn msg_review_mailbox_disable_keeps_held_frames_on_disk() {
    let world = Arc::new(World::default());
    let a = mk_node(&world, 41, true);
    let c = mk_node(&world, 43, true);
    let dir = std::env::temp_dir().join(format!("hub-msg-review-mbx-{}", proto::new_message_id()));
    c.multi.set_mailbox_dir(dir.clone());
    let offer = c.link_offer(true).unwrap();
    a.link_begin(&offer).unwrap();
    pump(&world, &[&a, &c]).await;
    let code = a.link_code_primary().unwrap();
    a.link_confirm(&code, HistoryPolicy::None, true).unwrap();
    pump(&world, &[&a, &c]).await;
    c.link_accept(&code).unwrap();
    {
        let mailbox = c.multi.mailbox_role().expect("mailbox role");
        let depositor = make_card(&DmKey::from_seed(&[44; 32]), None, proto::now_ms(), 60_000);
        let frame = serde_json::json!({ "t": "msg", "id": proto::new_message_id() });
        mailbox.store.put(&a.key.public_b64(), &depositor, &frame, proto::now_ms(), Limits::default()).unwrap();
    }
    c.reset_multi();
    assert!(c.multi.mailbox_role().is_none());
    let reopened = MailboxStore::open(&dir.join("mailbox.db")).unwrap();
    let held = reopened.count().unwrap();
    let owner = reopened.meta_get("owner_card").unwrap();
    drop(reopened);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(held, 0, "held frames survive turning the mailbox off");
    assert!(owner.is_none(), "the old owner card survives turning the mailbox off");
}
