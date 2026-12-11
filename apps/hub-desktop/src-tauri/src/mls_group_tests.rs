//! Tests for lane L1. The MLS library is real everywhere (no mock at its boundary): every test runs actual
//! KeyPackages, Commits, Welcomes and encrypted application messages between separate `MlsDevice` states.

use super::store;
use super::*;

const T0: u64 = 1_700_000_000_000;

struct P {
    seed: [u8; 32],
    dev: MlsDevice,
}

fn new_seed() -> [u8; 32] {
    rand::random::<[u8; 32]>()
}

fn person() -> P {
    let seed = new_seed();
    P { seed, dev: MlsDevice::primary(&seed).unwrap() }
}

/// A second device of the same person, certified by the person's primary key.
fn extra_device(p: &P) -> P {
    let seed = new_seed();
    let cert = certify_device(&p.seed, &public_key(&seed));
    P { seed, dev: MlsDevice::new(&seed, p.dev.person(), cert).unwrap() }
}

fn kp(p: &P) -> Vec<u8> {
    p.dev.key_package().unwrap()
}

/// `a` creates a group of `kind` and adds `others` in one commit; each of them joins from the welcome.
fn form(a: &P, kind: Kind, admins: &[[u8; 32]], others: &[&P]) -> Vec<u8> {
    let gid = a.dev.create_group(kind, admins, T0).unwrap();
    let kps: Vec<Vec<u8>> = others.iter().map(|o| kp(o)).collect();
    let c = a.dev.commit_add(&gid, &kps).unwrap();
    let Settled::Won { hash, welcome } = a.dev.settle(&gid).unwrap() else { panic!("own commit must win alone") };
    assert_eq!(hash, c.hash);
    let w = welcome.expect("a welcome for the new devices");
    for o in others {
        assert_eq!(o.dev.join(&w, T0).unwrap(), gid);
    }
    gid
}

fn tag(p: &P, gid: &[u8]) -> Vec<u8> {
    p.dev.confirmation_tag(gid).unwrap()
}

fn msg_body(r: Received) -> Vec<u8> {
    match r {
        Received::Message { body, .. } => body,
        other => panic!("expected a message, got {other:?}"),
    }
}

#[test]
fn suite_is_0x0003() {
    assert_eq!(u16::from(CIPHERSUITE), 3);
    assert_eq!(Ciphersuite::MLS_128_DHKEMX25519_CHACHA20POLY1305_SHA256_Ed25519 as u16, 3);
}

#[test]
fn add_two_members_and_talk() {
    let (a, b, c) = (person(), person(), person());
    let gid = form(&a, Kind::Group, &[], &[&b]);
    assert_eq!(a.dev.epoch(&gid).unwrap(), 1);
    // C joins in a later epoch.
    let cm = a.dev.commit_add(&gid, &[kp(&c)]).unwrap();
    let (r, s) = b.dev.receive_and_settle(&gid, &cm.commit).unwrap();
    assert_eq!(r, Received::CommitQueued { hash: cm.hash });
    assert_eq!(s, Settled::Applied { hash: cm.hash, dropped_own: false });
    let Settled::Won { welcome, .. } = a.dev.settle(&gid).unwrap() else { panic!() };
    c.dev.join(&welcome.unwrap(), T0).unwrap();
    assert_eq!(tag(&a, &gid), tag(&b, &gid));
    assert_eq!(tag(&a, &gid), tag(&c, &gid));
    assert_eq!(a.dev.members(&gid).unwrap().len(), 3);

    let m = a.dev.send(&gid, "hello".as_bytes(), T0).unwrap();
    assert_eq!(msg_body(b.dev.receive(&gid, &m).unwrap()), b"hello");
    assert_eq!(msg_body(c.dev.receive(&gid, &m).unwrap()), b"hello");
    let m2 = c.dev.send(&gid, b"hi back", T0).unwrap();
    assert_eq!(msg_body(a.dev.receive(&gid, &m2).unwrap()), b"hi back");
    // The sender's own message does not decrypt for itself.
    assert!(a.dev.receive(&gid, &m).is_err());
}

#[test]
fn a_removed_member_cannot_read_new_epochs() {
    let (a, b, c) = (person(), person(), person());
    let gid = form(&a, Kind::Group, &[], &[&b, &c]);
    // A copy of B as it was before the removal (what a thief or a backup would hold).
    let key = [7u8; 32];
    let sealed = store::seal(&b.dev, &key).unwrap();
    let b_before = store::open(&b.seed, b.dev.person(), certify_device(&b.seed, &b.dev.device()), &sealed, &key).unwrap();

    let rm = a.dev.commit_remove_person(&gid, &b.dev.person()).unwrap();
    assert!(matches!(a.dev.settle(&gid).unwrap(), Settled::Won { .. }));
    let (_, sc) = c.dev.receive_and_settle(&gid, &rm.commit).unwrap();
    assert_eq!(sc, Settled::Applied { hash: rm.hash, dropped_own: false });
    let (_, sb) = b.dev.receive_and_settle(&gid, &rm.commit).unwrap();
    assert_eq!(sb, Settled::Removed);
    assert!(!b.dev.has_group(&gid), "keys of a removed group are erased");

    assert_eq!(a.dev.epoch(&gid).unwrap(), 2);
    assert_eq!(a.dev.members(&gid).unwrap().len(), 2);
    let m = a.dev.send(&gid, b"after removal", T0).unwrap();
    assert_eq!(msg_body(c.dev.receive(&gid, &m).unwrap()), b"after removal");
    // The removed device: no group at all, and the stale copy at the old epoch fails closed.
    assert_eq!(b.dev.receive(&gid, &m), Err(MlsError::UnknownGroup));
    assert!(matches!(b_before.receive(&gid, &m), Err(MlsError::WrongEpoch { got: 2, current: 1 })));
    // It cannot catch up by replaying the commit that removed it either: that commit has no path secret for it.
    assert!(b_before.receive_and_settle(&gid, &rm.commit).is_err() || !b_before.has_group(&gid));
}

#[test]
fn leave_and_update_go_through_an_admin() {
    let (a, b, c) = (person(), person(), person());
    let gid = form(&a, Kind::Group, &[], &[&b, &c]);
    // B rotates its key by proposal; the admin commits it.
    let up = b.dev.propose_update(&gid, T0).unwrap();
    assert_eq!(a.dev.receive(&gid, &up).unwrap(), Received::ProposalStored);
    assert_eq!(c.dev.receive(&gid, &up).unwrap(), Received::ProposalStored);
    let cm = a.dev.commit_pending(&gid).unwrap();
    assert!(matches!(a.dev.settle(&gid).unwrap(), Settled::Won { .. }));
    for x in [&b, &c] {
        let (_, s) = x.dev.receive_and_settle(&gid, &cm.commit).unwrap();
        assert!(matches!(s, Settled::Applied { .. }));
    }
    assert_eq!(tag(&a, &gid), tag(&b, &gid));
    // C leaves by proposal.
    let leave = c.dev.propose_leave(&gid).unwrap();
    assert_eq!(a.dev.receive(&gid, &leave).unwrap(), Received::ProposalStored);
    assert_eq!(b.dev.receive(&gid, &leave).unwrap(), Received::ProposalStored);
    let cm2 = a.dev.commit_pending(&gid).unwrap();
    a.dev.settle(&gid).unwrap();
    assert!(matches!(b.dev.receive_and_settle(&gid, &cm2.commit).unwrap().1, Settled::Applied { .. }));
    assert_eq!(c.dev.receive_and_settle(&gid, &cm2.commit).unwrap().1, Settled::Removed);
    assert_eq!(a.dev.members(&gid).unwrap().len(), 2);
    // The owner cannot propose to leave.
    assert_eq!(a.dev.propose_leave(&gid), Err(MlsError::OwnerRemoved));
}

#[test]
fn only_admins_commit() {
    let (a, b, c, d) = (person(), person(), person(), person());
    let gid = form(&a, Kind::Group, &[], &[&b, &c]);
    // A normal member cannot commit through the API ...
    assert_eq!(b.dev.commit_add(&gid, &[kp(&d)]), Err(MlsError::NotAdmin));
    assert_eq!(b.dev.commit_remove_person(&gid, &c.dev.person()), Err(MlsError::NotAdmin));
    assert_eq!(b.dev.commit_update(&gid, T0), Err(MlsError::NotAdmin));
    // ... and a commit it builds by hand, bypassing its own checks, is dropped by everyone else.
    let rogue = b.dev.commit_add_unchecked(&gid, &[kp(&d)]).unwrap();
    assert_eq!(a.dev.receive(&gid, &rogue.commit), Err(MlsError::NotAdmin));
    assert_eq!(c.dev.receive(&gid, &rogue.commit), Err(MlsError::NotAdmin));
    assert_eq!(a.dev.settle(&gid).unwrap(), Settled::Nothing);
    assert_eq!(a.dev.epoch(&gid).unwrap(), 1);
}

#[test]
fn a_designated_admin_may_commit_and_the_owner_cannot_be_removed() {
    let (a, b, c) = (person(), person(), person());
    let gid = form(&a, Kind::Group, &[b.dev.person()], &[&b, &c]);
    assert_eq!(b.dev.commit_remove_person(&gid, &a.dev.person()), Err(MlsError::OwnerRemoved));
    let cm = b.dev.commit_remove_person(&gid, &c.dev.person()).unwrap();
    assert!(matches!(b.dev.settle(&gid).unwrap(), Settled::Won { .. }));
    assert!(matches!(a.dev.receive_and_settle(&gid, &cm.commit).unwrap().1, Settled::Applied { .. }));
    assert_eq!(c.dev.receive_and_settle(&gid, &cm.commit).unwrap().1, Settled::Removed);
}

#[test]
fn conflicting_commits_keep_the_lowest_hash_everywhere() {
    let (a, b, e, f, c, d) = (person(), person(), person(), person(), person(), person());
    let gid = form(&a, Kind::Group, &[b.dev.person()], &[&b, &e, &f]);
    // Both admins commit at the same epoch.
    let ca = a.dev.commit_add(&gid, &[kp(&c)]).unwrap();
    let cb = b.dev.commit_add(&gid, &[kp(&d)]).unwrap();
    assert_ne!(ca.hash, cb.hash);
    let (low, high, low_owner, high_owner) = if ca.hash < cb.hash { (&ca, &cb, &a, &b) } else { (&cb, &ca, &b, &a) };
    // Each admin sees the other's commit; observers see them in opposite orders.
    a.dev.receive(&gid, &cb.commit).unwrap();
    b.dev.receive(&gid, &ca.commit).unwrap();
    e.dev.receive(&gid, &ca.commit).unwrap();
    e.dev.receive(&gid, &cb.commit).unwrap();
    f.dev.receive(&gid, &cb.commit).unwrap();
    f.dev.receive(&gid, &ca.commit).unwrap();
    // Receiving the same bytes twice is harmless.
    f.dev.receive(&gid, &ca.commit).unwrap();

    let Settled::Won { hash, welcome } = low_owner.dev.settle(&gid).unwrap() else { panic!("the low-hash admin must win") };
    assert_eq!(hash, low.hash);
    let Settled::Applied { hash, dropped_own } = high_owner.dev.settle(&gid).unwrap() else { panic!("loser applies the winner") };
    assert_eq!((hash, dropped_own), (low.hash, true));
    for x in [&e, &f] {
        assert_eq!(x.dev.settle(&gid).unwrap(), Settled::Applied { hash: low.hash, dropped_own: false });
    }
    assert_ne!(low.hash, high.hash);
    // Everyone is on one epoch and one state.
    let t = tag(&a, &gid);
    for x in [&b, &e, &f] {
        assert_eq!(tag(x, &gid), t);
        assert_eq!(x.dev.epoch(&gid).unwrap(), 2);
    }
    // Only the winner's new member can join; the loser's welcome was never released.
    let (winner_new, loser_new) = if low_owner.dev.person() == a.dev.person() { (&c, &d) } else { (&d, &c) };
    winner_new.dev.join(&welcome.unwrap(), T0).unwrap();
    assert!(!loser_new.dev.has_group(&gid));
    assert_eq!(tag(winner_new, &gid), t);
    // The loser's commit arriving late is stale.
    assert_eq!(e.dev.receive(&gid, &high.commit), Err(MlsError::Stale));
}

// ---- limits ----------------------------------------------------------------------------------------------------------

fn kps_of_new_people(n: usize) -> (Vec<P>, Vec<Vec<u8>>) {
    let ps: Vec<P> = (0..n).map(|_| person()).collect();
    let k = ps.iter().map(kp).collect();
    (ps, k)
}

#[test]
fn group_people_limit_is_50_exactly() {
    let a = person();
    let gid = a.dev.create_group(Kind::Group, &[], T0).unwrap();
    let (_p, k) = kps_of_new_people(GROUP_MAX_PEOPLE - 1);
    a.dev.commit_add(&gid, &k).unwrap();
    assert!(matches!(a.dev.settle(&gid).unwrap(), Settled::Won { .. }));
    assert_eq!(a.dev.members(&gid).unwrap().len(), 50);
    let extra = person();
    assert_eq!(a.dev.commit_add(&gid, &[kp(&extra)]), Err(MlsError::LimitExceeded("people")));
    // One over in a single commit is refused too.
    let b = person();
    let gid2 = b.dev.create_group(Kind::Group, &[], T0).unwrap();
    let (_q, k2) = kps_of_new_people(GROUP_MAX_PEOPLE);
    assert_eq!(b.dev.commit_add(&gid2, &k2), Err(MlsError::LimitExceeded("people")));
    // A new device of an existing person is not a new member.
    let (p, k3) = kps_of_new_people(GROUP_MAX_PEOPLE - 1);
    let c = person();
    let gid3 = c.dev.create_group(Kind::Group, &[], T0).unwrap();
    c.dev.commit_add(&gid3, &k3).unwrap();
    c.dev.settle(&gid3).unwrap();
    let second = extra_device(&p[0]);
    c.dev.commit_add(&gid3, &[kp(&second)]).unwrap();
}

#[test]
fn group_device_limit_is_150_exactly() {
    // 30 people x 5 devices = 150.
    let a = person();
    let gid = a.dev.create_group(Kind::Group, &[], T0).unwrap();
    let mut all: Vec<Vec<u8>> = Vec::new();
    let mut keep: Vec<P> = Vec::new();
    for _ in 0..4 {
        let d = extra_device(&a);
        all.push(kp(&d));
        keep.push(d);
    }
    for _ in 0..29 {
        let p = person();
        all.push(kp(&p));
        for _ in 0..4 {
            let d = extra_device(&p);
            all.push(kp(&d));
            keep.push(d);
        }
        keep.push(p);
    }
    assert_eq!(all.len() + 1, GROUP_MAX_DEVICES);
    a.dev.commit_add(&gid, &all).unwrap();
    assert!(matches!(a.dev.settle(&gid).unwrap(), Settled::Won { .. }));
    assert_eq!(a.dev.members(&gid).unwrap().len(), 150);
    // One more device of an existing person: 151.
    let more = extra_device(&keep[8]);
    let r = a.dev.commit_add(&gid, &[kp(&more)]);
    assert_eq!(r, Err(MlsError::LimitExceeded("devices")));
}

#[test]
fn ten_devices_per_person() {
    let a = person();
    let gid = a.dev.create_group(Kind::Group, &[], T0).unwrap();
    let ds: Vec<P> = (0..9).map(|_| extra_device(&a)).collect();
    let k: Vec<Vec<u8>> = ds.iter().map(kp).collect();
    a.dev.commit_add(&gid, &k).unwrap();
    a.dev.settle(&gid).unwrap();
    assert_eq!(a.dev.members(&gid).unwrap().len(), PERSON_MAX_DEVICES);
    let eleventh = extra_device(&a);
    assert_eq!(a.dev.commit_add(&gid, &[kp(&eleventh)]), Err(MlsError::LimitExceeded("person_devices")));
}

#[test]
fn a_receiver_refuses_an_admin_that_breaks_the_limit() {
    let a = person();
    let b = person();
    let gid = a.dev.create_group(Kind::Group, &[], T0).unwrap();
    let (_p, mut k) = kps_of_new_people(GROUP_MAX_PEOPLE - 2);
    k.push(kp(&b));
    a.dev.commit_add(&gid, &k).unwrap();
    let Settled::Won { welcome, .. } = a.dev.settle(&gid).unwrap() else { panic!() };
    b.dev.join(&welcome.unwrap(), T0).unwrap();
    assert_eq!(b.dev.members(&gid).unwrap().len(), GROUP_MAX_PEOPLE);
    // The admin skips its own check and adds a 51st person.
    let over = person();
    let rogue = a.dev.commit_add_unchecked(&gid, &[kp(&over)]).unwrap();
    assert_eq!(b.dev.receive(&gid, &rogue.commit), Err(MlsError::LimitExceeded("people")));
    assert_eq!(b.dev.epoch(&gid).unwrap(), 1);
    assert_eq!(b.dev.settle(&gid).unwrap(), Settled::Nothing);
}

#[test]
fn a_joiner_refuses_a_welcome_over_the_limit() {
    let a = person();
    let b = person();
    let gid = a.dev.create_group(Kind::Group, &[], T0).unwrap();
    let (_p, mut k) = kps_of_new_people(GROUP_MAX_PEOPLE);
    k.push(kp(&b));
    // Honest admins refuse to build this, so build it unchecked.
    a.dev.commit_add_unchecked(&gid, &k).unwrap();
    let Settled::Won { welcome, .. } = a.dev.settle(&gid).unwrap() else { panic!() };
    assert_eq!(b.dev.join(&welcome.unwrap(), T0), Err(MlsError::LimitExceeded("people")));
    assert!(!b.dev.has_group(&gid), "nothing is left behind");
}

#[test]
fn channel_limits_are_200_people_and_600_devices() {
    let o = person();
    let gid = o.dev.create_group(Kind::Channel, &[], T0).unwrap();
    let (_p, k) = kps_of_new_people(CHANNEL_MAX_PEOPLE - 1);
    o.dev.commit_add(&gid, &k).unwrap();
    o.dev.settle(&gid).unwrap();
    assert_eq!(o.dev.members(&gid).unwrap().len(), 200);
    assert_eq!(o.dev.commit_add(&gid, &[kp(&person())]), Err(MlsError::LimitExceeded("people")));

    // 200 people x 3 devices = 600 devices; the 601st is refused.
    let o2 = person();
    let gid2 = o2.dev.create_group(Kind::Channel, &[], T0).unwrap();
    let mut all: Vec<Vec<u8>> = Vec::new();
    let mut keep: Vec<P> = Vec::new();
    for _ in 0..2 {
        let d = extra_device(&o2);
        all.push(kp(&d));
        keep.push(d);
    }
    for _ in 0..199 {
        let p = person();
        all.push(kp(&p));
        for _ in 0..2 {
            let d = extra_device(&p);
            all.push(kp(&d));
            keep.push(d);
        }
        keep.push(p);
    }
    assert_eq!(all.len() + 1, CHANNEL_MAX_DEVICES);
    o2.dev.commit_add(&gid2, &all).unwrap();
    o2.dev.settle(&gid2).unwrap();
    assert_eq!(o2.dev.members(&gid2).unwrap().len(), 600);
    let more = extra_device(&keep[4]);
    assert_eq!(o2.dev.commit_add(&gid2, &[kp(&more)]), Err(MlsError::LimitExceeded("devices")));
}

// ---- replay, epochs ---------------------------------------------------------------------------------------------------

#[test]
fn replayed_application_messages_fail_closed() {
    let (a, b) = (person(), person());
    let gid = form(&a, Kind::Group, &[], &[&b]);
    let m = a.dev.send(&gid, b"once", T0).unwrap();
    assert_eq!(msg_body(b.dev.receive(&gid, &m).unwrap()), b"once");
    assert!(b.dev.receive(&gid, &m).is_err(), "second delivery of the same ciphertext");
    // Also after the device restarts from its saved state.
    let key = [9u8; 32];
    let sealed = store::seal(&b.dev, &key).unwrap();
    let b2 = store::open(&b.seed, b.dev.person(), certify_device(&b.seed, &b.dev.device()), &sealed, &key).unwrap();
    assert!(b2.receive(&gid, &m).is_err());
}

#[test]
fn wrong_epoch_messages_fail_closed() {
    let (a, b, c) = (person(), person(), person());
    let gid = form(&a, Kind::Group, &[], &[&b]);
    let old = a.dev.send(&gid, b"epoch one", T0).unwrap();
    let cm = a.dev.commit_add(&gid, &[kp(&c)]).unwrap();
    a.dev.settle(&gid).unwrap();
    let newer = a.dev.send(&gid, b"epoch two", T0).unwrap();
    // B has not applied the commit yet: a message from the future is refused, not buffered, not guessed.
    assert_eq!(b.dev.receive(&gid, &newer), Err(MlsError::WrongEpoch { got: 2, current: 1 }));
    b.dev.receive_and_settle(&gid, &cm.commit).unwrap();
    // A delayed message from the previous epoch still reads (the last 3 epochs are kept) ...
    assert_eq!(msg_body(b.dev.receive(&gid, &old).unwrap()), b"epoch one");
    assert_eq!(msg_body(b.dev.receive(&gid, &newer).unwrap()), b"epoch two");
    // ... but a commit from a past epoch never applies.
    assert_eq!(b.dev.receive(&gid, &cm.commit), Err(MlsError::Stale));
    // Another group's ciphertext is not accepted under this group id.
    let other = form(&a, Kind::Group, &[], &[&person()]);
    let foreign = a.dev.send(&other, b"x", T0).unwrap();
    assert_eq!(b.dev.receive(&gid, &foreign), Err(MlsError::WrongGroup));
}

#[test]
fn past_epoch_keys_are_kept_for_three_epochs_only() {
    let (a, b) = (person(), person());
    let gid = form(&a, Kind::Group, &[], &[&b]);
    let old = a.dev.send(&gid, b"from epoch 1", T0).unwrap();
    for _ in 0..4 {
        let cm = a.dev.commit_update(&gid, T0).unwrap();
        a.dev.settle(&gid).unwrap();
        b.dev.receive_and_settle(&gid, &cm.commit).unwrap();
    }
    assert_eq!(b.dev.epoch(&gid).unwrap(), 5);
    assert!(b.dev.receive(&gid, &old).is_err(), "epoch 1 is four epochs back");
    // Three back still reads.
    let c1 = a.dev.send(&gid, b"from epoch 5", T0).unwrap();
    let cm = a.dev.commit_update(&gid, T0).unwrap();
    a.dev.settle(&gid).unwrap();
    b.dev.receive_and_settle(&gid, &cm.commit).unwrap();
    assert_eq!(msg_body(b.dev.receive(&gid, &c1).unwrap()), b"from epoch 5");
    b.dev.maintain(&gid).unwrap();
}

#[test]
fn update_is_due_after_seven_days_or_a_hundred_messages() {
    let (a, b) = (person(), person());
    let gid = form(&a, Kind::Group, &[b.dev.person()], &[&b]);
    assert!(!a.dev.update_due(&gid, T0 + 1000));
    assert!(a.dev.update_due(&gid, T0 + UPDATE_EVERY_MS));
    for i in 0..UPDATE_EVERY_MESSAGES {
        assert!(!a.dev.update_due(&gid, T0 + 1000), "after {i} messages");
        a.dev.send(&gid, b"x", T0).unwrap();
    }
    assert!(a.dev.update_due(&gid, T0 + 1000));
    a.dev.commit_update(&gid, T0 + 2000).unwrap();
    assert!(!a.dev.update_due(&gid, T0 + 3000));
}

// ---- channels --------------------------------------------------------------------------------------------------------

#[test]
fn only_the_owner_writes_in_a_channel() {
    let (o, s, t) = (person(), person(), person());
    let gid = form(&o, Kind::Channel, &[], &[&s, &t]);
    // The owner posts; subscribers read the body and the signed time.
    let post = o.dev.send(&gid, b"news", T0 + 5).unwrap();
    match s.dev.receive(&gid, &post).unwrap() {
        Received::Message { body, ts_ms, person, .. } => {
            assert_eq!((body.as_slice(), ts_ms, person), (&b"news"[..], T0 + 5, o.dev.person()));
        }
        other => panic!("{other:?}"),
    }
    // A subscriber cannot write through the API ...
    assert_eq!(s.dev.send(&gid, b"spam", T0), Err(MlsError::NotWriter));
    // ... a hand-built plain message is dropped by the other subscribers and the owner ...
    let plain = s.dev.send_raw_payload(&gid, &[TAG_GROUP_MESSAGE, b'h', b'i']).unwrap();
    assert_eq!(t.dev.receive(&gid, &plain), Err(MlsError::NotWriter));
    let plain2 = s.dev.send_raw_payload(&gid, &[TAG_GROUP_MESSAGE, b'h', b'i']).unwrap();
    assert_eq!(o.dev.receive(&gid, &plain2), Err(MlsError::NotWriter));
    // ... a post signed with the subscriber's own key is not the owner's ...
    let own_sig = s.dev.forge_post(&gid, &s.seed, b"fake", T0).unwrap();
    assert_eq!(t.dev.receive(&gid, &own_sig), Err(MlsError::NotWriter));
    // ... and neither is one signed with the owner's key by somebody else: the signature is checked
    // against the sender's own device key.
    let forged = s.dev.forge_post(&gid, &o.seed, b"fake", T0).unwrap();
    assert_eq!(o.dev.receive(&gid, &forged), Err(MlsError::NotWriter));
}

#[test]
fn a_channel_admin_may_write_and_a_group_message_in_a_channel_is_refused() {
    let (o, m, s) = (person(), person(), person());
    let gid = form(&o, Kind::Channel, &[m.dev.person()], &[&m, &s]);
    let post = m.dev.send(&gid, b"from the moderator", T0).unwrap();
    assert_eq!(msg_body(s.dev.receive(&gid, &post).unwrap()), b"from the moderator");
    // A group-style payload from an admin is not a channel post.
    let wrong = m.dev.send_raw_payload(&gid, &[TAG_GROUP_MESSAGE, b'x']).unwrap();
    assert_eq!(s.dev.receive(&gid, &wrong), Err(MlsError::NotWriter));
}

#[test]
fn a_post_is_bound_to_its_epoch() {
    let (o, s) = (person(), person());
    let gid = form(&o, Kind::Channel, &[], &[&s]);
    let post = o.dev.send(&gid, b"v1", T0).unwrap();
    assert!(s.dev.receive(&gid, &post).is_ok());
    // The same plaintext re-encrypted under another epoch's signature domain does not verify: build a post at epoch 1
    // whose signature was made for epoch 9.
    let mut g = o.dev.load(&gid).unwrap();
    let sk = SigningKey::from_bytes(&o.seed);
    let sig = sk.sign(&MlsDevice::post_message(&gid, 9, T0, b"late")).to_bytes();
    let mut p = vec![TAG_CHANNEL_POST];
    p.extend_from_slice(&T0.to_be_bytes());
    p.extend_from_slice(&sig);
    p.extend_from_slice(b"late");
    let m = o.dev.protect(&mut g, &gid, &p).unwrap();
    assert_eq!(s.dev.receive(&gid, &m), Err(MlsError::NotWriter));
}

// ---- credentials, devices, storage -----------------------------------------------------------------------------------

#[test]
fn a_device_needs_a_valid_certificate() {
    let seed = new_seed();
    let person_seed = new_seed();
    let bad = certify_device(&new_seed(), &public_key(&seed));
    assert_eq!(MlsDevice::new(&seed, public_key(&person_seed), bad).err(), Some(MlsError::BadCredential));
    // A forged certificate that slips past the local constructor is refused by the admin that is asked to add it.
    let a = person();
    let forged_ident = Ident { dev: public_key(&seed), person: public_key(&person_seed), cert: bad };
    let rogue = MlsDevice::build(&seed, forged_ident, Provider::default());
    let gid = a.dev.create_group(Kind::Group, &[], T0).unwrap();
    assert_eq!(a.dev.commit_add(&gid, &[rogue.key_package().unwrap()]), Err(MlsError::BadCredential));
}

#[test]
fn a_second_device_joins_and_a_removed_device_loses_access() {
    let (a, b) = (person(), person());
    let b2 = extra_device(&b);
    let gid = form(&a, Kind::Group, &[], &[&b, &b2]);
    assert_eq!(a.dev.members(&gid).unwrap().len(), 3);
    let m = a.dev.send(&gid, b"to both", T0).unwrap();
    assert_eq!(msg_body(b.dev.receive(&gid, &m).unwrap()), b"to both");
    assert_eq!(msg_body(b2.dev.receive(&gid, &m).unwrap()), b"to both");
    // Remove only the second device.
    let cm = a.dev.commit_remove_devices(&gid, &[b2.dev.device()]).unwrap();
    a.dev.settle(&gid).unwrap();
    assert_eq!(b2.dev.receive_and_settle(&gid, &cm.commit).unwrap().1, Settled::Removed);
    assert!(matches!(b.dev.receive_and_settle(&gid, &cm.commit).unwrap().1, Settled::Applied { .. }));
    let m2 = a.dev.send(&gid, b"only one device now", T0).unwrap();
    assert_eq!(msg_body(b.dev.receive(&gid, &m2).unwrap()), b"only one device now");
    assert!(b2.dev.receive(&gid, &m2).is_err());
    // The same device key cannot be added twice.
    let again = a.dev.commit_add(&gid, &[kp(&b)]);
    assert_eq!(again, Err(MlsError::DuplicateDevice));
}

#[test]
fn state_survives_a_restart_including_a_staged_commit() {
    let (a, b, c) = (person(), person(), person());
    let gid = form(&a, Kind::Group, &[], &[&b]);
    let cm = a.dev.commit_add(&gid, &[kp(&c)]).unwrap();
    let key = [3u8; 32];
    let dir = std::env::temp_dir().join(format!("mls-l1-{}", hex(&new_seed()[..6])));
    let path = dir.join("a.mls");
    store::save(&a.dev, &path, &key).unwrap();
    let a2 = store::load(&a.seed, a.dev.person(), certify_device(&a.seed, &a.dev.device()), &path, &key).unwrap();
    // The reloaded device still owns the staged commit and releases its welcome.
    let Settled::Won { hash, welcome } = a2.settle(&gid).unwrap() else { panic!() };
    assert_eq!(hash, cm.hash);
    c.dev.join(&welcome.unwrap(), T0).unwrap();
    b.dev.receive_and_settle(&gid, &cm.commit).unwrap();
    let m = a2.send(&gid, b"after reload", T0).unwrap();
    assert_eq!(msg_body(c.dev.receive(&gid, &m).unwrap()), b"after reload");
    // Wrong key, another device's file and a damaged file all fail closed.
    assert!(store::load(&a.seed, a.dev.person(), certify_device(&a.seed, &a.dev.device()), &path, &[4u8; 32]).is_err());
    assert!(store::load(&b.seed, b.dev.person(), certify_device(&b.seed, &b.dev.device()), &path, &key).is_err());
    let mut bytes = std::fs::read(&path).unwrap();
    let n = bytes.len();
    bytes[n / 2] ^= 1;
    assert!(store::open(&a.seed, a.dev.person(), certify_device(&a.seed, &a.dev.device()), &bytes, &key).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn group_id_descriptor_is_strict() {
    let owner = [1u8; 32];
    let m = Meta { kind: Kind::Channel, owner, admins: vec![[2u8; 32]] };
    let id = m.encode_id([9u8; 16]);
    assert_eq!(Meta::parse_id(&id).unwrap(), m);
    assert_eq!(Meta::parse_id(&id[..id.len() - 1]), Err(MlsError::BadGroupId));
    let mut bad = id.clone();
    bad[0] = 2;
    assert_eq!(Meta::parse_id(&bad), Err(MlsError::BadGroupId));
    // The owner cannot be listed as an admin as well.
    let dup = Meta { kind: Kind::Group, owner, admins: vec![owner] }.encode_id([0u8; 16]);
    assert_eq!(Meta::parse_id(&dup), Err(MlsError::BadGroupId));
}

#[test]
fn frame_pairs_round_trip_and_must_match_their_kind() {
    let (a, b, c) = (person(), person(), person());
    let gid = a.dev.create_group(Kind::Group, &[], T0).unwrap();
    let cm = a.dev.commit_add(&gid, &[kp(&b)]).unwrap();
    let Settled::Won { welcome, .. } = a.dev.settle(&gid).unwrap() else { panic!() };
    let (k, ct) = frame_parts(FrameKind::Welcome, &welcome.unwrap());
    assert_eq!(k, "welcome");
    assert!(matches!(b.dev.receive_frame(&gid, k, &ct, T0).unwrap(), FrameOutcome::Joined(g) if g == gid));
    let (k, ct) = frame_parts(FrameKind::App, &a.dev.send(&gid, b"x", T0).unwrap());
    // Wrong k for the content is refused; the right one reads.
    assert!(b.dev.receive_frame(&gid, "commit", &ct, T0).is_err());
    assert!(b.dev.receive_frame(&gid, "nope", &ct, T0).is_err());
    match b.dev.receive_frame(&gid, k, &ct, T0).unwrap() {
        FrameOutcome::Received(r) => assert_eq!(msg_body(r), b"x"),
        _ => panic!(),
    }
    let _ = (cm, c);
}

#[test]
fn removing_a_device_everywhere_commits_in_every_admin_group() {
    let (a, b) = (person(), person());
    let b2 = extra_device(&b);
    let g1 = form(&a, Kind::Group, &[], &[&b, &b2]);
    let g2 = form(&a, Kind::Channel, &[], &[&b, &b2]);
    let (done, not_admin) = a.dev.remove_device_everywhere(&b2.dev.device());
    assert_eq!((done.len(), not_admin.len()), (2, 0));
    for (gid, c) in &done {
        a.dev.settle(gid).unwrap();
        assert_eq!(b2.dev.receive_and_settle(gid, &c.commit).unwrap().1, Settled::Removed);
    }
    assert!(done.iter().any(|(g, _)| *g == g1) && done.iter().any(|(g, _)| *g == g2));
    // A non-admin finds the groups but cannot commit; it reports them.
    let (done, not_admin) = b.dev.remove_device_everywhere(&a.dev.device());
    assert_eq!((done.len(), not_admin.len()), (0, 2));
}
