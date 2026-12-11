//! Lane L3 end to end, in one process: nodes talk over in-memory streams that stand in for Tor (docs/hub-desktop-messaging/
//! TELEGRAM_CLASS.md sections 3 to 5). Every node runs the real `Node::serve`, the real sender queue (`flush`) and the real
//! mailbox; only the network is replaced.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use tokio::io::DuplexStream;

use crate::dm_files::{Outgoing as FileOut, Scope};
use crate::dm_p2p_net::{Events, Node};
use crate::dm_p2p_proto::device_link::HistoryPolicy;
use crate::dm_p2p_proto::{self as proto, make_card, DmKey, Frame, MAX_CARD_LIFETIME_MS};
use crate::dm_p2p_store::Store;

#[derive(Default)]
struct Log {
    messages: Mutex<Vec<(String, String)>>,
    files: Mutex<Vec<(String, String)>>,
}

impl Events for Log {
    fn message(&self, peer_key: &str, id: &str) {
        self.messages.lock().unwrap().push((peer_key.into(), id.into()));
    }
    fn status(&self, _id: &str, _status: &str) {}
    fn key_changed(&self, _peer_key: &str) {}
    fn file(&self, _peer_key: &str, transfer: &str, state: &str) {
        self.files.lock().unwrap().push((transfer.into(), state.into()));
    }
}

#[derive(Default)]
struct World {
    nodes: Mutex<HashMap<String, Arc<Node>>>,
    offline: Mutex<HashSet<String>>,
}

impl World {
    fn dial(&self, onion: &str) -> Option<DuplexStream> {
        if self.offline.lock().unwrap().contains(onion) {
            return None;
        }
        let node = self.nodes.lock().unwrap().get(onion)?.clone();
        let (client, server) = tokio::io::duplex(1 << 20);
        tokio::spawn(async move { node.serve(server).await });
        Some(client)
    }

    fn set_offline(&self, node: &Node, offline: bool) {
        let onion = node.key.onion();
        let mut set = self.offline.lock().unwrap();
        if offline {
            set.insert(onion);
        } else {
            set.remove(&onion);
        }
    }
}

fn mk(world: &Arc<World>, seed: u8) -> (Arc<Node>, Arc<Log>) {
    let key = Arc::new(DmKey::from_seed(&[seed; 32]));
    let card = make_card(&key, None, proto::now_ms(), MAX_CARD_LIFETIME_MS);
    let log = Arc::new(Log::default());
    let store = Arc::new(Store::open_memory([seed; 32]).unwrap());
    let node = Arc::new(Node::new(store, key, log.clone(), card));
    node.start_groups();
    world.nodes.lock().unwrap().insert(node.key.onion(), node.clone());
    (node, log)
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

/// Links `second` to `primary` through the real flow (offer, request, code on both screens, grant, key material).
async fn link(world: &Arc<World>, primary: &Arc<Node>, second: &Arc<Node>, as_mailbox: bool) {
    let offer = second.link_offer(as_mailbox).unwrap();
    primary.link_begin(&offer).unwrap();
    pump(world, &[primary, second]).await;
    let code = primary.link_code_primary().unwrap();
    assert_eq!(second.link_code_new().unwrap(), code, "both screens show the same digits");
    primary.link_confirm(&code, HistoryPolicy::parse("none"), as_mailbox).unwrap();
    pump(world, &[primary, second]).await;
    second.link_accept(&code).unwrap();
    pump(world, &[primary, second]).await;
}

fn thread_bodies(node: &Node, gref: &str) -> Vec<String> {
    node.groups.thread(gref, None, 50).unwrap().into_iter().map(|m| m.body).collect()
}

/// `a` creates a group first, then links `a2`, then invites `b`. Returns the group reference.
async fn group_with_two_devices(world: &Arc<World>, a: &Arc<Node>, a2: &Arc<Node>, b: &Arc<Node>) -> String {
    pin_both(a, b);
    let gref = a.groups.create("group", "team", &[], proto::now_ms()).unwrap();
    link(world, a, a2, false).await;
    assert!(a2.groups.is_active(), "the linked device got its certificate");
    // The primary added its new device to the group it administers (the key packages arrived after the link).
    pump(world, &[a, a2, b]).await;
    assert_eq!(
        a2.groups.list().unwrap().len(),
        1,
        "the linked device joined the group the primary administers (active {}, kps cached {}, a queue {}, a2 queue {})",
        a2.groups.is_active(),
        a.groups.db.kp_cache_count(&a2.key.public_b64()).unwrap_or(-1),
        a.groups.db.out_count().unwrap_or(-1),
        a2.groups.db.out_count().unwrap_or(-1)
    );
    // Invite b.
    let now = proto::now_ms();
    let ctl = b_invites(a, b, &gref, now);
    drop(ctl);
    pump(world, &[a, a2, b]).await;
    gref
}

/// Admin `a` invites `b` (what `dm_group_invite` does).
fn b_invites(a: &Arc<Node>, b: &Arc<Node>, gref: &str, now: i64) -> crate::dm_groups::Ctl {
    let pin = a.store.get_pin(&b.key.public_b64()).unwrap().unwrap();
    let ctl = a.groups.invite_begin(gref, &b.key.public_b64(), now).unwrap();
    let frame = crate::dm_groups::seal_ctl(&a.key, &b.key.public_b64(), &pin.card.enc_key, &ctl, now).unwrap();
    a.groups.enqueue(&b.key.public_b64(), "link", &frame, now).unwrap();
    ctl
}

#[tokio::test]
async fn dm_l3_group_message_reaches_both_devices_of_a_member() {
    let world = Arc::new(World::default());
    let (a, _) = mk(&world, 1);
    let (a2, _) = mk(&world, 2);
    let (b, _) = mk(&world, 3);
    let gref = group_with_two_devices(&world, &a, &a2, &b).await;
    assert_eq!(b.groups.list().unwrap().len(), 1, "the invited person joined");

    b.groups.send_text(&gref, "hello both", proto::now_ms()).unwrap();
    pump(&world, &[&a, &a2, &b]).await;
    assert_eq!(thread_bodies(&a, &gref), vec!["hello both".to_string()]);
    assert_eq!(thread_bodies(&a2, &gref), vec!["hello both".to_string()]);

    // and the other way round: the linked device writes, everyone reads
    a2.groups.send_text(&gref, "from the second", proto::now_ms()).unwrap();
    pump(&world, &[&a, &a2, &b]).await;
    assert!(thread_bodies(&b, &gref).contains(&"from the second".to_string()));
    assert!(thread_bodies(&a, &gref).contains(&"from the second".to_string()));
}

#[tokio::test]
async fn dm_l3_removed_device_cannot_decrypt() {
    let world = Arc::new(World::default());
    let (a, _) = mk(&world, 1);
    let (a2, _) = mk(&world, 2);
    let (b, _) = mk(&world, 3);
    let gref = group_with_two_devices(&world, &a, &a2, &b).await;
    b.groups.send_text(&gref, "before", proto::now_ms()).unwrap();
    pump(&world, &[&a, &a2, &b]).await;
    assert_eq!(thread_bodies(&a2, &gref), vec!["before".to_string()]);

    // the person removes the second device everywhere
    let a2_key = a2.key.public_b64();
    let others = a.link_remove(&a2_key).unwrap();
    assert!(others.is_empty(), "the primary administers the group, so nobody else has to act");
    pump(&world, &[&a, &a2, &b]).await;
    assert!(a.own_device_list().is_empty());

    b.groups.send_text(&gref, "after", proto::now_ms()).unwrap();
    pump(&world, &[&a, &a2, &b]).await;
    assert!(thread_bodies(&a, &gref).contains(&"after".to_string()));
    assert!(!thread_bodies(&a2, &gref).contains(&"after".to_string()), "the removed device reads nothing from now on");
    // nothing is even queued for it
    assert_eq!(b.groups.db.out_count().unwrap(), 0);
}

#[tokio::test]
async fn dm_l3_primary_forwards_one_to_one_messages_to_the_linked_device() {
    let world = Arc::new(World::default());
    let (a, _) = mk(&world, 1);
    let (a2, log2) = mk(&world, 2);
    let (b, _) = mk(&world, 3);
    pin_both(&a, &b);
    link(&world, &a, &a2, false).await;

    let id = proto::new_message_id();
    let ts = proto::now_ms();
    b.store.insert_message(&id, &a.key.public_b64(), true, ts, "hi from b", None, "pending", false).unwrap();
    b.store.outbox_add(&id, ts).unwrap();
    let items = b.store.outbox_due(ts).unwrap();
    let stream = world.dial(&a.key.onion()).unwrap();
    assert_eq!(b.deliver(stream, &a.key.public_b64(), &items).await, vec![id.clone()]);
    pump(&world, &[&a, &a2, &b]).await;

    let thread = a2.store.thread(&b.key.public_b64(), None, 10).unwrap();
    assert_eq!(thread.len(), 1);
    assert_eq!(thread[0].body, "hi from b");
    assert_eq!(log2.messages.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn dm_l3_mailbox_stores_but_cannot_open_and_hands_over_once() {
    let world = Arc::new(World::default());
    let (a, _) = mk(&world, 1);
    let (c, _) = mk(&world, 4);
    let (b, _) = mk(&world, 3);
    link(&world, &a, &c, true).await;
    let mailbox = c.multi.mailbox_role().expect("the second device now runs as the mailbox");
    assert_eq!(a.mailbox_key(), Some(c.key.public_b64()));
    // the primary's card now names the mailbox; b pins that card
    assert_eq!(a.card_now().mailbox, Some(c.key.onion()));
    b.store.upsert_pin(&a.card_now(), None, None, None, "ok", proto::now_ms()).unwrap();
    a.store.upsert_pin(&b.card_now(), None, None, None, "ok", proto::now_ms()).unwrap();
    pump(&world, &[&a, &b]).await;

    // a is offline: b's message cannot be delivered, so it goes into the mailbox
    world.set_offline(&a, true);
    let id = proto::new_message_id();
    let ts = proto::now_ms();
    b.store.insert_message(&id, &a.key.public_b64(), true, ts, "while you were away", None, "pending", false).unwrap();
    b.store.outbox_add(&id, ts).unwrap();
    let items = b.store.outbox_due(ts).unwrap();
    let dial = |onion: String| {
        let world = world.clone();
        async move { world.dial(&onion) }
    };
    assert!(world.dial(&a.key.onion()).is_none());
    assert_eq!(b.deposit_messages(&dial, &a.key.public_b64(), &items).await, vec![id.clone()]);

    // the mailbox holds it and cannot open it
    let held = mailbox.store.for_device(&a.key.public_b64(), 10).unwrap();
    assert_eq!(held.len(), 1);
    let frame: Frame = serde_json::from_value(held[0].frame.clone()).unwrap();
    let Frame::Msg { id: held_id, ts: held_ts, ct, nonce, epk, .. } = frame else { panic!("a msg frame") };
    assert_eq!(held_id, id);
    let sealed = proto::Sealed { ct, nonce, epk };
    assert!(proto::open_body(&c.key, &b.key.public_b64(), &held_id, held_ts, &sealed).is_err(), "the mailbox's own key opens nothing");
    assert!(!format!("{:?}", held[0].frame).contains("while you were away"));
    // nobody but the owner's devices may pull
    assert_eq!(mailbox.store.count().unwrap(), 1);

    // a comes back: the frame is handed over exactly once
    world.set_offline(&a, false);
    assert_eq!(a.collect_mailbox(&dial).await, 1);
    let thread = a.store.thread(&b.key.public_b64(), None, 10).unwrap();
    assert_eq!(thread.len(), 1);
    assert_eq!(thread[0].body, "while you were away");
    assert_eq!(a.collect_mailbox(&dial).await, 0, "handed over once");
    assert_eq!(mailbox.store.count().unwrap(), 0);
}

#[tokio::test]
async fn dm_l3_file_arrives_in_staging_and_is_saved_only_when_asked() {
    let world = Arc::new(World::default());
    let (a, _) = mk(&world, 1);
    let (b, log_b) = mk(&world, 3);
    pin_both(&a, &b);
    let dir = std::env::temp_dir().join(format!("hub-l3-files-{}", proto::new_message_id()));
    std::fs::create_dir_all(&dir).unwrap();
    b.multi.set_staging_dir(dir.join("staging"));
    let source = dir.join("note.txt");
    std::fs::write(&source, b"x".repeat(40_000)).unwrap();
    let outgoing = FileOut::open(&source, "note.txt", Scope::OneToOne, None).unwrap();
    let transfer = outgoing.transfer_id().to_string();
    let stream = world.dial(&b.key.onion()).unwrap();
    a.send_file(stream, &b.key.public_b64(), outgoing).await.unwrap();

    assert!(log_b.files.lock().unwrap().contains(&(transfer.clone(), "ready".to_string())));
    let received = b.multi.received_files();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].2, "note.txt");
    // nothing is outside staging yet
    let target = dir.join("saved.txt");
    assert!(!target.exists());
    b.file_save(&transfer, &target, false).unwrap();
    assert_eq!(std::fs::read(&target).unwrap().len(), 40_000);
    assert!(b.multi.received_files().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dm_l3_files_from_strangers_are_dropped() {
    let world = Arc::new(World::default());
    let (a, _) = mk(&world, 1);
    let (b, log_b) = mk(&world, 3);
    // b has not accepted a: the file frame is dropped without an answer, whatever it carries
    b.store.upsert_pin(&a.card_now(), None, None, None, "request", proto::now_ms()).unwrap();
    let body = serde_json::json!({ "k": "abort", "f": proto::new_message_id() }).to_string();
    let frame = proto::make_sealed_frame(proto::Domain::File, &a.key, &b.key.public_b64(), &b.key.enc_public_b64(), &proto::new_message_id(), proto::now_ms(), &body).unwrap();
    assert!(matches!(b.handle_frame(&a.card_now(), proto::AnyFrame::V2(frame.clone())), crate::dm_multi::Flow::Continue));
    b.store.set_state(&a.key.public_b64(), "ok").unwrap();
    assert!(matches!(b.handle_frame(&a.card_now(), proto::AnyFrame::V2(frame)), crate::dm_multi::Flow::Ack(_)));
    assert_eq!(log_b.files.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn dm_l3b_group_file_reaches_every_device_of_every_member_and_is_saved_only_when_asked() {
    let world = Arc::new(World::default());
    let (a, _) = mk(&world, 1);
    let (a2, _) = mk(&world, 2);
    let (b, _) = mk(&world, 3);
    let gref = group_with_two_devices(&world, &a, &a2, &b).await;
    let dir = std::env::temp_dir().join(format!("hub-l3b-gfile-{}", proto::new_message_id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (n, node) in [(&"a", &a), (&"a2", &a2), (&"b", &b)] {
        node.multi.set_staging_dir(dir.join(format!("staging-{n}")));
    }
    let source = dir.join("plan.txt");
    let content: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&source, &content).unwrap();
    let mut outgoing = FileOut::open(&source, "plan.txt", Scope::Group, None).unwrap();
    let transfer = b.groups.send_file(&gref, &mut outgoing, proto::now_ms()).unwrap();
    pump(&world, &[&a, &a2, &b]).await;
    for node in [&a, &a2] {
        let received = node.multi.received_files();
        assert_eq!(received.len(), 1, "every device of the other member got the file");
        assert_eq!(received[0].0, transfer);
        assert_eq!(received[0].2, "plan.txt");
        assert_eq!(received[0].4.as_deref(), Some(gref.as_str()));
    }
    assert!(b.multi.received_files().is_empty(), "the sender does not receive its own file");
    let target = dir.join("saved.txt");
    assert!(!target.exists());
    a2.file_save(&transfer, &target, false).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), content);
    a.file_discard(&transfer);
    assert!(a.multi.received_files().is_empty());
    let leftovers: Vec<_> = std::fs::read_dir(dir.join("staging-a")).map(|d| d.flatten().collect()).unwrap_or_default();
    assert!(leftovers.is_empty(), "a discarded file leaves nothing in staging");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn dm_l3b_linked_device_replies_in_the_users_name_and_peers_only_see_the_primary() {
    let world = Arc::new(World::default());
    let (a, _) = mk(&world, 1);
    let (a2, _) = mk(&world, 2);
    let (b, _) = mk(&world, 3);
    pin_both(&a, &b);
    link(&world, &a, &a2, false).await;
    // a conversation the second device does not know yet cannot be started from it
    assert_eq!(a2.send_via_primary(&b.key.public_b64(), "hello", None).unwrap_err(), "unknown_peer");
    // b writes; the primary forwards, so the second device knows b
    let id = proto::new_message_id();
    let ts = proto::now_ms();
    b.store.insert_message(&id, &a.key.public_b64(), true, ts, "first", None, "pending", false).unwrap();
    b.store.outbox_add(&id, ts).unwrap();
    let items = b.store.outbox_due(ts).unwrap();
    let stream = world.dial(&a.key.onion()).unwrap();
    assert_eq!(b.deliver(stream, &a.key.public_b64(), &items).await, vec![id]);
    pump(&world, &[&a, &a2, &b]).await;
    assert_eq!(a2.store.thread(&b.key.public_b64(), None, 10).unwrap().len(), 1);

    // the second device answers; the primary sends it as itself
    a2.send_via_primary(&b.key.public_b64(), "reply from my other device", None).unwrap();
    pump(&world, &[&a, &a2, &b]).await;
    // the primary queued it like any message of its own; the usual delivery loop sends it to b
    let due = a.store.outbox_due(proto::now_ms() + 1000).unwrap();
    assert_eq!(due.len(), 1, "the primary queued the message of its second device");
    let stream = world.dial(&b.key.onion()).unwrap();
    assert_eq!(a.deliver(stream, &b.key.public_b64(), &due).await.len(), 1);
    let at_b = b.store.thread(&a.key.public_b64(), None, 10).unwrap();
    assert!(at_b.iter().any(|m| m.body == "reply from my other device" && !m.mine), "b sees it from the primary");
    assert!(b.store.get_pin(&a2.key.public_b64()).unwrap().is_none(), "b never learns the second device");
    let at_a = a.store.thread(&b.key.public_b64(), None, 10).unwrap();
    assert!(at_a.iter().any(|m| m.body == "reply from my other device" && m.mine), "the primary keeps it as sent by the person");
    // a primary cannot use it, and an unaccepted peer is refused
    assert_eq!(a.send_via_primary(&b.key.public_b64(), "x", None).unwrap_err(), "link_not_linked");
}

// ---------------------------------------------------------------------------
// Member relay on the wire (owner decision 2026-12-07)
// ---------------------------------------------------------------------------

/// `a` (admin), `b` and `c` are in one group; `c` holds ciphertext for the others (relay on). Returns the group reference.
async fn three_members(world: &Arc<World>, a: &Arc<Node>, b: &Arc<Node>, c: &Arc<Node>) -> String {
    pin_both(a, b);
    pin_both(a, c);
    let gref = a.groups.create("group", "team", &[], proto::now_ms()).unwrap();
    b_invites(a, b, &gref, proto::now_ms());
    pump(world, &[a, b, c]).await;
    b_invites(a, c, &gref, proto::now_ms());
    pump(world, &[a, b, c]).await;
    assert_eq!(b.groups.list().unwrap().len(), 1, "b joined");
    assert_eq!(c.groups.list().unwrap().len(), 1, "c joined");
    c.groups.relay_set(crate::dm_groups::RelaySettings { quota_bytes: 1 << 20, ttl_ms: 24 * 60 * 60 * 1000 }).unwrap();
    gref
}

fn dial_fn(world: &Arc<World>) -> impl Fn(String) -> std::future::Ready<Option<DuplexStream>> + '_ {
    move |onion: String| std::future::ready(world.dial(&onion))
}

#[tokio::test]
async fn dm_relay_frame_reaches_an_offline_member_through_a_relaying_member_exactly_once() {
    let world = Arc::new(World::default());
    let (a, _) = mk(&world, 1);
    let (b, _) = mk(&world, 2);
    let (c, _) = mk(&world, 3);
    let gref = three_members(&world, &a, &b, &c).await;

    world.set_offline(&b, true);
    a.groups.send_text(&gref, "while b was away", proto::now_ms()).unwrap();
    pump(&world, &[&a, &c]).await;
    assert!(thread_bodies(&c, &gref).contains(&"while b was away".to_string()), "c read it straight from a");
    assert_eq!(c.groups.db.relay_count().unwrap(), 1, "c also holds b's copy, as ciphertext");
    assert!(thread_bodies(&b, &gref).is_empty(), "b has not seen it");
    assert_eq!(a.groups.db.out_count().unwrap(), 0, "a is done: the copy for b is held by c");

    world.set_offline(&b, false);
    let dial = dial_fn(&world);
    assert_eq!(b.collect_relays(&dial).await, 1, "b pulled it from c");
    assert_eq!(thread_bodies(&b, &gref), vec!["while b was away".to_string()]);
    assert_eq!(c.groups.db.relay_count().unwrap(), 0, "c deleted it once b confirmed");

    // asking again, from every side, delivers nothing new
    let stream = world.dial(&c.key.onion()).unwrap();
    assert_eq!(b.relay_pull(stream, &c.key.public_b64()).await, 0);
    pump(&world, &[&a, &b, &c]).await;
    assert_eq!(b.collect_relays(&dial).await, 0);
    assert_eq!(thread_bodies(&b, &gref), vec!["while b was away".to_string()], "exactly once");
    assert_eq!(thread_bodies(&a, &gref).len(), 1);
}

#[tokio::test]
async fn dm_relay_refuses_non_members_one_to_one_frames_and_a_holder_with_relay_off() {
    let world = Arc::new(World::default());
    let (a, _) = mk(&world, 1);
    let (b, _) = mk(&world, 2);
    let (c, _) = mk(&world, 3);
    let (d, _) = mk(&world, 4);
    let gref = three_members(&world, &a, &b, &c).await;
    let (c_key, b_key) = (c.key.public_b64(), b.key.public_b64());

    // a real group frame a made for b, taken out of a's queue
    world.set_offline(&b, true);
    a.groups.send_text(&gref, "secret", proto::now_ms()).unwrap();
    let row = a.groups.db.out_due(proto::now_ms(), 100).unwrap().into_iter().find(|r| r.dest == b_key && r.kind == "grp").unwrap();
    let frame: serde_json::Value = serde_json::from_str(&row.frame).unwrap();

    // a stranger cannot deposit it (it is not theirs and they are not in the group), nor ask for a pickup
    let stream = world.dial(&c.key.onion()).unwrap();
    let answers = d.relay_deposit(stream, &c_key, &b_key, std::slice::from_ref(&frame)).await;
    assert_eq!(answers.len(), 1);
    assert!(answers[0].1.is_some(), "a non-member's deposit is refused");
    // nor can a member deposit for somebody who is not in the group
    let stream = world.dial(&c.key.onion()).unwrap();
    let answers = a.relay_deposit(stream, &c_key, &d.key.public_b64(), std::slice::from_ref(&frame)).await;
    assert_eq!(answers[0].1.as_deref(), Some("relay_not_member"), "the destination is not in the group");
    assert_eq!(c.groups.db.relay_count().unwrap(), 0, "nothing was kept");
    let stream = world.dial(&c.key.onion()).unwrap();
    assert_eq!(d.relay_pull(stream, &c_key).await, 0, "a stranger gets no pickup");

    // a 1:1 message is never held, however it is offered
    let id = proto::new_message_id();
    let ts = proto::now_ms();
    let pin = a.store.get_pin(&b_key).unwrap().unwrap();
    let msg = a.msg_frame(&pin.card, &crate::dm_p2p_store::Outgoing { id, peer_key: b_key.clone(), ts, body: "private".into(), reply_to: None, attempts: 0 }).unwrap();
    let stream = world.dial(&c.key.onion()).unwrap();
    let answers = a.relay_deposit(stream, &c_key, &b_key, &[serde_json::to_value(&msg).unwrap()]).await;
    assert_eq!(answers[0].1.as_deref(), Some("relay_not_group"));
    assert_eq!(c.groups.db.relay_count().unwrap(), 0);

    // a holder with relay switched off refuses even a good frame, and drops what it held
    c.groups.relay_set(crate::dm_groups::RelaySettings { quota_bytes: 0, ttl_ms: 24 * 60 * 60 * 1000 }).unwrap();
    let stream = world.dial(&c.key.onion()).unwrap();
    let answers = a.relay_deposit(stream, &c_key, &b_key, std::slice::from_ref(&frame)).await;
    assert_eq!(answers[0].1.as_deref(), Some("relay_off"));
}

#[tokio::test]
async fn dm_relay_removed_member_stops_relaying() {
    let world = Arc::new(World::default());
    let (a, _) = mk(&world, 1);
    let (b, _) = mk(&world, 2);
    let (c, _) = mk(&world, 3);
    let gref = three_members(&world, &a, &b, &c).await;
    let (c_key, b_key) = (c.key.public_b64(), b.key.public_b64());

    world.set_offline(&b, true);
    a.groups.send_text(&gref, "held at c", proto::now_ms()).unwrap();
    pump(&world, &[&a, &c]).await;
    assert_eq!(c.groups.db.relay_count().unwrap(), 1);

    // a removes c; c stops holding for the group
    a.groups.remove_person(&gref, &c_key, proto::now_ms()).unwrap();
    pump(&world, &[&a, &c]).await;
    for _ in 0..3 {
        a.tick();
        c.tick();
    }
    assert_eq!(c.groups.db.relay_count().unwrap(), 0, "what c held for the group is gone");
    world.set_offline(&b, false);
    let stream = world.dial(&c.key.onion()).unwrap();
    assert_eq!(b.relay_pull(stream, &c_key).await, 0, "a removed member hands out nothing");

    // and takes nothing new: a deposit is refused, and a is no longer offering to c
    world.set_offline(&b, true);
    a.groups.send_text(&gref, "after the removal", proto::now_ms()).unwrap();
    pump(&world, &[&a, &c]).await;
    assert_eq!(c.groups.db.relay_count().unwrap(), 0, "nothing arrived at c");
    let row = a.groups.db.out_due(proto::now_ms() + 3_600_000, 100).unwrap().into_iter().find(|r| r.dest == b_key && r.kind == "grp");
    let frame: serde_json::Value = serde_json::from_str(&row.expect("the copy for b is still queued at a").frame).unwrap();
    let stream = world.dial(&c.key.onion()).unwrap();
    let answers = a.relay_deposit(stream, &c_key, &b_key, std::slice::from_ref(&frame)).await;
    assert!(answers.first().is_some_and(|(_, why)| why.is_some()), "c refuses");
    assert_eq!(c.groups.db.relay_count().unwrap(), 0);
}
