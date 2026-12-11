//! Lane L3: what a DM node does beyond 1:1 messages (docs/hub-desktop-messaging/TELEGRAM_CLASS.md).
//!
//! * `grp` frames go to the group engine (`dm_groups`); the engine answers with an acknowledgement or asks for a retry.
//! * `sync` frames move between a person's own devices only: the primary forwards received 1:1 messages (the person
//!   publishes no device list, so peers only ever talk to the primary), hands out MLS certificates and collects key packages.
//! * `link` frames carry the device-link handshake (new device and primary) and, between two accepted contacts, the key
//!   package exchange that adds a person to a group.
//! * `file` frames carry one file (or sticker) between two accepted contacts, sealed under the `file|` domain.
//! * A person's own always-on second device can be their mailbox: it holds frames for the owner's devices and cannot open
//!   them (`dm_mailbox`). Senders re-send until acknowledged and fall back to the recipient's mailbox.
//!
//! Nothing here logs. Never log bodies, keys or onion addresses.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::{STANDARD as B64STD, URL_SAFE_NO_PAD as B64};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::dm_p2p_proto::device_link::{self as link, ApproverSession, HistoryPolicy, LinkBody, NewDeviceLink, OfferLedger};
use crate::dm_files::{self as files, FileBody, Incoming as FileIn, Manifest, Outgoing as FileOut, ReceiptPrefs, Scope, StickerRef, Verified};
use crate::dm_groups::{self as grp, Ctl, OutRow, SyncBody};
use crate::dm_mailbox::{self as mbx, MailboxNode, MailboxStore};
use crate::dm_p2p_net::{Check, Node, ACK_TIMEOUT, HELLO_TIMEOUT};
use crate::dm_p2p_proto::{self as proto, AnyFrame, Card, CardV2, DeviceEntry, Domain, Frame, FrameV2, MAX_CARD_LIFETIME_MS};

/// What the stream does after a frame.
pub enum Flow {
    /// Write `ack` for this frame id.
    Ack(String),
    /// Nothing to answer (a retry is wanted, or the frame is none of ours).
    Continue,
    /// A forged or unacceptable frame: end the connection.
    Close,
}

/// Frames a new device keeps while it waits for its person to type the code (history, sync from the primary).
const MAX_BUFFERED_FRAMES: usize = 600;
/// Own-device sync frames never queue for longer than this at the sender.
const KP_ASK_BELOW: i64 = 2;
const MAILBOX_REPUSH_MS: i64 = 6 * 60 * 60 * 1000;
/// Verified files that wait for the person to pick a place: at most this many, and this many bytes in all. Beyond that a
/// new file is refused and its staging file removed.
const MAX_DONE_FILES: usize = 16;
const MAX_DONE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// A staging file nobody finished or claimed is removed after this long (checked when the staging directory is set).
const STAGING_MAX_AGE_MS: u64 = 24 * 60 * 60 * 1000;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct Own {
    /// Set on a linked device: the primary's DM key.
    pub primary: Option<String>,
    /// The own-device card as this device knows it (a linked device keeps the one the primary granted).
    pub card: Option<CardV2>,
}

struct Offer {
    link: NewDeviceLink,
    mailbox_role: bool,
    req_primary: Option<String>,
    grant: Option<(String, LinkBody)>,
    buffer: Vec<(String, FrameV2)>,
}

struct Receiving {
    gref: Option<String>,
    peer: String,
    incoming: FileIn,
}

/// A received file that passed every check and waits in the staging area for the person to pick a place to save it.
pub struct Received {
    pub gref: Option<String>,
    pub peer: String,
    pub verified: Verified,
}

#[derive(Default)]
pub struct Multi {
    own: Mutex<Own>,
    offer: Mutex<Option<Offer>>,
    approver: Mutex<Option<ApproverSession>>,
    files: Mutex<HashMap<String, Receiving>>,
    done: Mutex<HashMap<String, Received>>,
    mailbox: Mutex<Option<Arc<MailboxNode>>>,
    mailbox_dir: Mutex<Option<PathBuf>>,
    staging: Mutex<Option<PathBuf>>,
    stickers: Mutex<Option<PathBuf>>,
    receipts: Mutex<ReceiptPrefs>,
    /// When this device last asked a group member for what it holds (member relay), per member device.
    relay_pulled: Mutex<HashMap<String, i64>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Multi {
    pub fn mailbox_role(&self) -> Option<Arc<MailboxNode>> {
        lock(&self.mailbox).clone()
    }

    pub fn set_mailbox_dir(&self, dir: PathBuf) {
        *lock(&self.mailbox_dir) = Some(dir);
    }

    pub fn set_staging_dir(&self, dir: PathBuf) {
        // Leftovers of earlier runs (a transfer that never finished, a file nobody saved) are removed.
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_millis() as u64 > STAGING_MAX_AGE_MS);
                if old && entry.path().extension().is_some_and(|e| e == "part") {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        *lock(&self.staging) = Some(dir);
    }

    pub fn set_sticker_root(&self, dir: PathBuf) {
        *lock(&self.stickers) = Some(dir);
    }

    pub fn receipts(&self) -> ReceiptPrefs {
        lock(&self.receipts).clone()
    }

    pub fn set_receipts(&self, prefs: ReceiptPrefs) {
        *lock(&self.receipts) = prefs;
    }

    pub fn received_files(&self) -> Vec<(String, String, String, u64, Option<String>)> {
        lock(&self.done).iter().map(|(id, r)| (id.clone(), r.peer.clone(), r.verified.name.clone(), r.verified.size, r.gref.clone())).collect()
    }
}

struct StoreLedger<'a>(&'a crate::dm_p2p_store::Store);

impl OfferLedger for StoreLedger<'_> {
    fn consume(&self, nonce: &str, now: i64) -> Result<bool, &'static str> {
        self.0.link_consume(nonce, now)
    }
}

fn key_of_onion(onion: &str) -> Option<String> {
    proto::public_from_onion(onion).map(|k| B64.encode(k))
}

fn onion_of_key(key: &str) -> Option<String> {
    let public = proto::parse_public(key)?;
    Some(proto::onion_from_public(&public.to_bytes()))
}

fn now() -> i64 {
    proto::now_ms()
}

// ---------------------------------------------------------------------------
// Roles and the own-device list
// ---------------------------------------------------------------------------

impl Node {
    /// This device is a linked device of somebody else's primary.
    pub fn is_linked(&self) -> bool {
        lock(&self.multi.own).primary.is_some()
    }

    pub fn linked_primary(&self) -> Option<String> {
        lock(&self.multi.own).primary.clone()
    }

    /// The mailbox device's DM key (from the card's mailbox onion).
    pub fn mailbox_key(&self) -> Option<String> {
        let onion = match self.linked_primary() {
            Some(_) => lock(&self.multi.own).card.as_ref().and_then(|c| c.mailbox.clone()),
            None => self.card_now().mailbox,
        }?;
        key_of_onion(&onion)
    }

    /// The devices this device talks to over `sync`: on the primary every certified device except the mailbox, on a linked
    /// device only the primary.
    pub fn sync_peers(&self) -> Vec<DeviceEntry> {
        if let Some(primary) = self.linked_primary() {
            return lock(&self.multi.own).card.as_ref().and_then(|c| c.devices.iter().find(|d| d.dm_key == primary).cloned()).into_iter().collect();
        }
        let mailbox = self.mailbox_key();
        self.store.own_devices().unwrap_or_default().into_iter().filter(|d| Some(&d.dm_key) != mailbox.as_ref()).collect()
    }

    fn is_own_device(&self, sender: &str) -> bool {
        if let Some(primary) = self.linked_primary() {
            return sender == primary;
        }
        self.store.own_devices().map(|d| d.iter().any(|d| d.dm_key == sender)).unwrap_or(false)
    }

    /// The own-device card with every device (primary only; a linked device returns the one it was granted).
    pub fn own_card(&self) -> Option<CardV2> {
        if self.is_linked() {
            return lock(&self.multi.own).card.clone();
        }
        let others = self.store.own_devices().ok()?;
        Some(proto::make_own_device_card_v2(&self.key, &others, self.card_now().mailbox, now(), MAX_CARD_LIFETIME_MS))
    }

    /// Loads role state at start (a linked device remembers its primary; a mailbox device its owner).
    pub fn restore_roles(&self) {
        let primary = self.store.meta_get("own_primary").ok().flatten().filter(|v| !v.is_empty());
        let card = self.store.meta_get("own_card").ok().flatten().filter(|v| !v.is_empty()).and_then(|j| serde_json::from_str::<CardV2>(&j).ok());
        if let (Some(primary), Some(card)) = (primary, card) {
            *lock(&self.multi.own) = Own { primary: Some(primary), card: Some(card) };
        }
        if let Ok(Some(prefs)) = self.store.meta_get("receipt_prefs") {
            self.multi.set_receipts(ReceiptPrefs::from_json(&prefs));
        }
        if self.store.meta_get("role").ok().flatten().as_deref() == Some("mailbox") {
            let _ = self.start_mailbox_role();
        }
    }

    /// Starts the MLS engine for this device's role. A linked device activates when its primary sends the certificate.
    pub fn start_groups(&self) {
        if !self.is_linked() && self.multi.mailbox_role().is_none() {
            let _ = self.groups.activate_primary();
        }
    }

    fn start_mailbox_role(&self) -> Check<()> {
        let store = match lock(&self.multi.mailbox_dir).clone() {
            Some(dir) => {
                std::fs::create_dir_all(&dir).map_err(|_| "mailbox_store")?;
                MailboxStore::open(&dir.join("mailbox.db"))?
            }
            None => MailboxStore::open_memory()?,
        };
        let node = Arc::new(MailboxNode::new(store, self.key.clone()));
        *lock(&self.multi.mailbox) = Some(node);
        Ok(())
    }

    fn persist_own(&self) {
        let own = lock(&self.multi.own);
        if let (Some(primary), Some(card)) = (&own.primary, &own.card) {
            let _ = self.store.meta_set("own_primary", primary);
            if let Ok(json) = serde_json::to_string(card) {
                let _ = self.store.meta_set("own_card", &json);
            }
        }
    }

    pub fn set_receipts(&self, prefs: ReceiptPrefs) {
        let _ = self.store.meta_set("receipt_prefs", &prefs.to_json());
        self.multi.set_receipts(prefs);
    }

    // ---- sync ----

    fn sync_to(&self, entries: &[DeviceEntry], body: &SyncBody) {
        let at = now();
        for d in entries {
            if let Ok(frame) = grp::seal_sync(&self.key, &d.dm_key, &d.enc_key, body, at) {
                let _ = self.groups.enqueue(&d.dm_key, "sync", &frame, at);
            }
        }
    }

    /// A linked device starts or continues a 1:1 conversation in the person's own name: the message is stored here and
    /// handed to the primary, which sends it as itself (the peer only knows the primary's key). Needs a contact this
    /// device already knows as accepted (the primary forwards them). Returns the message id.
    pub fn send_via_primary(&self, peer: &str, body: &str, reply_to: Option<&str>) -> Check<String> {
        if !self.is_linked() {
            return Err("link_not_linked");
        }
        if !proto::valid_body(body) || reply_to.is_some_and(|r| !proto::valid_message_id(r)) {
            return Err("bad_body");
        }
        let pin = self.store.get_pin(peer).map_err(|_| "dm_store")?.ok_or("unknown_peer")?;
        if pin.state != "ok" {
            return Err("not_accepted");
        }
        let entries = self.sync_peers();
        if entries.is_empty() {
            return Err("link_no_primary");
        }
        let id = proto::new_message_id();
        let ts = now();
        self.store.insert_message(&id, peer, true, ts, body, reply_to, "pending", false).map_err(|_| "dm_store")?;
        self.sync_to(&entries, &SyncBody::Out { peer: peer.to_string(), id: id.clone(), ts, body: body.to_string(), reply_to: reply_to.map(String::from) });
        Ok(id)
    }

    /// The primary hands a received 1:1 message to the person's other devices.
    pub(crate) fn forward_to_siblings(&self, from: &Card, state: &str, id: &str, ts: i64, body: &str, reply_to: Option<&str>) {
        if self.is_linked() {
            return;
        }
        let peers = self.sync_peers();
        if peers.is_empty() {
            return;
        }
        let sync = SyncBody::Fwd { peer: from.dm_key.clone(), card: from.clone(), ok: state == "ok", id: id.to_string(), ts, body: body.to_string(), reply_to: reply_to.map(String::from) };
        self.sync_to(&peers, &sync);
    }

    // ---- frames of version 2 ----

    pub(crate) fn handle_v2(&self, from: &Card, state: Option<&str>, frame: FrameV2) -> Flow {
        match &frame {
            FrameV2::Grp { .. } => self.handle_grp(&from.dm_key, &frame),
            FrameV2::Sync { .. } => self.on_sync_frame(&from.dm_key, frame),
            FrameV2::Link { .. } => self.on_link_frame(from, state, frame),
            FrameV2::File { .. } => self.on_file_frame(from, state, frame),
        }
    }

    /// A `grp` frame from member device `from_key`, however it reached this device (straight, from a mailbox, or from a
    /// relaying member).
    fn handle_grp(&self, from_key: &str, frame: &FrameV2) -> Flow {
        let FrameV2::Grp { id, .. } = frame else { return Flow::Close };
        match self.groups.on_grp(from_key, frame, now()) {
            Ok(handled) => {
                for event in &handled.events {
                    if let grp::GroupEvent::File { gref, person, body } = event {
                        self.on_group_file(gref, person, body);
                    }
                    self.events.group(event);
                }
                if handled.ack {
                    Flow::Ack(id.clone())
                } else {
                    Flow::Continue
                }
            }
            Err(_) => Flow::Close,
        }
    }

    fn frame_id(frame: &FrameV2) -> String {
        match frame {
            FrameV2::Grp { id, .. } | FrameV2::File { id, .. } | FrameV2::Sync { id, .. } | FrameV2::Link { id, .. } => id.clone(),
        }
    }

    fn on_sync_frame(&self, sender: &str, frame: FrameV2) -> Flow {
        let id = Self::frame_id(&frame);
        if !self.is_own_device(sender) {
            // A new device holds what its future primary sends until the person has typed the code.
            let mut slot = lock(&self.multi.offer);
            if let Some(offer) = slot.as_mut() {
                if offer.req_primary.as_deref() == Some(sender) && offer.buffer.len() < MAX_BUFFERED_FRAMES {
                    offer.buffer.push((sender.to_string(), frame));
                    return Flow::Ack(id);
                }
            }
            return Flow::Close;
        }
        let at = now();
        let Ok(body) = grp::open_sync(&self.key, sender, &frame, at) else { return Flow::Close };
        self.apply_sync(sender, body, at);
        Flow::Ack(id)
    }

    fn apply_sync(&self, sender: &str, body: SyncBody, at: i64) {
        let linked_to_sender = self.linked_primary().as_deref() == Some(sender);
        match body {
            SyncBody::Fwd { peer, card, ok, id, ts, body, reply_to } => {
                if !linked_to_sender
                    || card.dm_key != peer
                    || proto::validate_card(&card, at).is_err()
                    || !proto::valid_message_id(&id)
                    || !proto::valid_body(&body)
                    || ts <= 0
                    || reply_to.as_deref().is_some_and(|r| !proto::valid_message_id(r))
                {
                    return;
                }
                if matches!(self.store.get_pin(&peer), Ok(None)) {
                    let _ = self.store.upsert_pin(&card, None, None, None, if ok { "ok" } else { "request" }, at);
                }
                if let Ok(true) = self.store.insert_message(&id, &peer, false, ts, &body, reply_to.as_deref(), "sent", true) {
                    self.events.message(&peer, &id);
                }
            }
            SyncBody::Cert { cert } => {
                if linked_to_sender && !self.groups.is_active() && self.groups.activate_linked(sender, &cert).is_ok() {
                    self.send_key_packages(grp::KP_BATCH, at);
                }
            }
            SyncBody::Kps { kps } => {
                if linked_to_sender {
                    return;
                }
                let decoded: Vec<Vec<u8>> = kps.iter().filter_map(|k| B64.decode(k).ok()).collect();
                if !decoded.is_empty() {
                    let _ = self.groups.db.kp_cache_put(sender, &decoded);
                    self.add_sibling_to_groups(sender, at);
                }
            }
            SyncBody::Kpask { n } => {
                if linked_to_sender {
                    self.send_key_packages((n as usize).max(1), at);
                }
            }
            SyncBody::Expect { g, n, kind, by } => {
                if linked_to_sender {
                    let _ = self.groups.expect_for_sibling(&by, &g, &n, &kind, at);
                }
            }
            SyncBody::Out { peer, id, ts, body, reply_to } => {
                // Only a primary sends, only to a contact it has accepted, and only for a device of the same person.
                if linked_to_sender
                    || self.is_linked()
                    || !proto::valid_message_id(&id)
                    || !proto::valid_body(&body)
                    || ts <= 0
                    || reply_to.as_deref().is_some_and(|r| !proto::valid_message_id(r))
                {
                    return;
                }
                let Ok(Some(pin)) = self.store.get_pin(&peer) else { return };
                if pin.state != "ok" {
                    return;
                }
                if let Ok(true) = self.store.insert_message(&id, &peer, true, ts, &body, reply_to.as_deref(), "pending", false) {
                    let _ = self.store.outbox_add(&id, ts);
                }
            }
            SyncBody::Card { card } => {
                if linked_to_sender && card.primary == sender && proto::validate_card_v2(&card, at).is_ok() {
                    let newer = lock(&self.multi.own).card.as_ref().map(|c| card.issued_at > c.issued_at).unwrap_or(true);
                    if newer {
                        lock(&self.multi.own).card = Some(card);
                        self.persist_own();
                        self.events.link("card");
                    }
                }
            }
        }
    }

    /// The person's new device joins the groups this device administers (its key packages just arrived). The device is told
    /// to expect the welcome, then an add commit is sent like any other.
    fn add_sibling_to_groups(&self, device: &str, at: i64) {
        let Ok(list) = self.groups.list() else { return };
        for info in list.into_iter().filter(|g| g.admin && !g.leaving) {
            if self.groups.person_of_device(&info.gref, device).is_some() {
                continue;
            }
            let Some((_, kp)) = self.groups.db.kp_cache_take(&[device.to_string()]).unwrap_or_default().into_iter().next() else { break };
            let Ok((name, kind)) = self.groups.info(&info.gref) else { continue };
            let peers = self.sync_peers();
            if let Some(entry) = peers.iter().find(|d| d.dm_key == device) {
                self.sync_to(std::slice::from_ref(entry), &SyncBody::Expect { g: info.gref.clone(), n: name, kind, by: self.key.public_b64() });
            }
            let _ = self.groups.add_own_devices(&info.gref, &[kp], at);
        }
        if self.groups.db.kp_cache_count(device).unwrap_or(0) < KP_ASK_BELOW {
            if let Some(entry) = self.sync_peers().iter().find(|d| d.dm_key == device) {
                self.sync_to(std::slice::from_ref(entry), &SyncBody::Kpask { n: grp::KP_BATCH as u8 });
            }
        }
    }

    /// A linked device gives its primary fresh key packages to hand out.
    fn send_key_packages(&self, n: usize, at: i64) {
        let Ok(kps) = self.groups.make_key_packages(n) else { return };
        let peers = self.sync_peers();
        self.sync_to(&peers, &SyncBody::Kps { kps: kps.iter().map(|k| B64.encode(k)).collect() });
        let _ = at;
    }

    fn on_link_frame(&self, from: &Card, state: Option<&str>, frame: FrameV2) -> Flow {
        let sender = from.dm_key.as_str();
        let at = now();
        let id = Self::frame_id(&frame);
        let Ok((_, text)) = proto::open_sealed_frame(&self.key, sender, &frame, at) else { return Flow::Close };
        let Ok(value) = serde_json::from_str::<Value>(&text) else { return Flow::Close };
        if value.get("c").is_some() {
            return self.on_ctl(from, state, &id, &text, at);
        }
        let Ok(body) = serde_json::from_str::<LinkBody>(&text) else { return Flow::Close };
        // The primary side of the digits handshake: the new device's `rev` answers the commitment, and the `open` that
        // goes back reveals the primary's value.
        if let LinkBody::Rev { .. } = &body {
            let mut slot = lock(&self.multi.approver);
            let Some(session) = slot.as_mut() else { return Flow::Close };
            let peer = session.peer().clone();
            let Ok(open) = session.receive_rev(sender, &body, at) else { return Flow::Close };
            drop(slot);
            let Ok(out) = link::seal_link(&self.key, &peer.dm_key, &peer.enc_key, &open, at) else { return Flow::Close };
            if self.groups.enqueue(&peer.dm_key, "link", &out, at).is_err() {
                return Flow::Close;
            }
            self.events.link("code");
            return Flow::Ack(id);
        }
        let mut slot = lock(&self.multi.offer);
        match body {
            LinkBody::Req { .. } => {
                let LinkBody::Req { enc, .. } = body.clone() else { return Flow::Close };
                let Some(offer) = slot.as_mut() else { return Flow::Close };
                let Ok(rev) = offer.link.receive_request(sender, &body, at, link::random_nonce()) else { return Flow::Close };
                offer.req_primary = Some(sender.to_string());
                drop(slot);
                let Ok(out) = link::seal_link(&self.key, sender, &enc, &rev, at) else { return Flow::Close };
                if self.groups.enqueue(sender, "link", &out, at).is_err() {
                    return Flow::Close;
                }
                self.events.link("request");
                Flow::Ack(id)
            }
            LinkBody::Open { .. } => {
                let Some(offer) = slot.as_mut() else { return Flow::Close };
                if offer.req_primary.as_deref() != Some(sender) || offer.link.receive_open(sender, &body, at).is_err() {
                    return Flow::Close;
                }
                drop(slot);
                self.events.link("code");
                Flow::Ack(id)
            }
            LinkBody::Rev { .. } => Flow::Close,
            LinkBody::Grant { .. } => {
                let Some(offer) = slot.as_mut() else { return Flow::Close };
                if offer.req_primary.as_deref() != Some(sender) {
                    return Flow::Close;
                }
                offer.grant = Some((sender.to_string(), body));
                drop(slot);
                self.events.link("grant");
                Flow::Ack(id)
            }
            LinkBody::Hist { .. } => {
                if self.linked_primary().as_deref() == Some(sender) {
                    drop(slot);
                    return match link::import_history(&self.store, &self.key, sender, &frame, at) {
                        Ok(_) => Flow::Ack(id),
                        Err(_) => Flow::Close,
                    };
                }
                let Some(offer) = slot.as_mut() else { return Flow::Close };
                if offer.req_primary.as_deref() != Some(sender) || offer.buffer.len() >= MAX_BUFFERED_FRAMES {
                    return Flow::Close;
                }
                offer.buffer.push((sender.to_string(), frame));
                Flow::Ack(id)
            }
            LinkBody::Deny {} => {
                let Some(offer) = slot.as_ref() else { return Flow::Close };
                if offer.req_primary.as_deref() != Some(sender) {
                    return Flow::Close;
                }
                *slot = None;
                drop(slot);
                self.events.link("denied");
                Flow::Ack(id)
            }
        }
    }

    /// The group invitation handshake between two accepted contacts.
    fn on_ctl(&self, from: &Card, state: Option<&str>, id: &str, text: &str, at: i64) -> Flow {
        let sender = from.dm_key.as_str();
        let Ok(ctl) = serde_json::from_str::<Ctl>(text) else { return Flow::Close };
        match ctl {
            Ctl::KpReq { g, n, kind } => {
                // Only a primary answers, only an accepted contact is answered.
                if state != Some("ok") || self.is_linked() || self.multi.mailbox_role().is_some() {
                    return Flow::Continue;
                }
                let peers = self.sync_peers();
                let devices: Vec<String> = peers.iter().map(|d| d.dm_key.clone()).collect();
                let taken = self.groups.db.kp_cache_take(&devices).unwrap_or_default();
                let sibling_kps: Vec<Vec<u8>> = taken.iter().map(|(_, kp)| kp.clone()).collect();
                let Ok(answer) = self.groups.kpreq_answer(sender, &g, &n, &kind, sibling_kps, at) else { return Flow::Continue };
                let Ok(frame) = grp::seal_ctl(&self.key, sender, &from.enc_key, &answer, at) else { return Flow::Continue };
                if self.groups.enqueue(sender, "link", &frame, at).is_err() {
                    return Flow::Continue;
                }
                // The siblings whose key packages went out must expect the welcome, and the cache is refilled.
                for (device, _) in &taken {
                    if let Some(entry) = peers.iter().find(|d| &d.dm_key == device) {
                        self.sync_to(std::slice::from_ref(entry), &SyncBody::Expect { g: g.clone(), n: n.clone(), kind: kind.clone(), by: sender.to_string() });
                        if self.groups.db.kp_cache_count(device).unwrap_or(0) < KP_ASK_BELOW {
                            self.sync_to(std::slice::from_ref(entry), &SyncBody::Kpask { n: grp::KP_BATCH as u8 });
                        }
                    }
                }
                Flow::Ack(id.to_string())
            }
            Ctl::Kp { g, kps } => {
                if state != Some("ok") {
                    return Flow::Continue;
                }
                // The key packages must belong to the person this device pinned, not to whoever the sender names.
                let pin = self.store.get_pin(sender).ok().flatten();
                let _ = self.groups.kp_received(sender, &g, &kps, pin.as_ref().map(|p| (p.state.as_str(), &p.card)), at);
                Flow::Ack(id.to_string())
            }
        }
    }

    // ---- files ----

    fn staging_dir(&self) -> PathBuf {
        lock(&self.multi.staging).clone().unwrap_or_else(|| std::env::temp_dir().join("hub-dm-staging"))
    }

    fn on_file_frame(&self, from: &Card, state: Option<&str>, frame: FrameV2) -> Flow {
        let sender = from.dm_key.as_str();
        let id = Self::frame_id(&frame);
        // Files come only from accepted contacts and never in anonymous mode.
        if state != Some("ok") || self.multi.mailbox_role().is_some() || crate::dm_call::anonymous_now() {
            return Flow::Continue;
        }
        let at = now();
        let Ok((_, text)) = proto::open_sealed_frame(&self.key, sender, &frame, at) else { return Flow::Close };
        self.take_file_body(sender, Scope::OneToOne, None, &text, &id)
    }

    /// A manifest or piece of a file sent to a group, from member `person`. The file is staged like any other; nothing is
    /// saved before the person picks a place.
    pub(crate) fn on_group_file(&self, gref: &str, person: &str, text: &str) {
        if self.multi.mailbox_role().is_some() || crate::dm_call::anonymous_now() {
            return;
        }
        let _ = self.take_file_body(person, Scope::Group, Some(gref), text, "");
    }

    fn take_file_body(&self, sender: &str, scope: Scope, gref: Option<&str>, text: &str, id: &str) -> Flow {
        let id = id.to_string();
        let Ok(body) = FileBody::parse(text) else { return Flow::Close };
        let transfer = body.transfer_id().to_string();
        let slot_key = format!("{sender}:{transfer}");
        let mut map = lock(&self.multi.files);
        match body {
            FileBody::Manifest(manifest) => {
                if map.contains_key(&slot_key) || map.len() >= 8 {
                    return Flow::Close;
                }
                let sticker = manifest.sticker.clone();
                let n = manifest.n;
                let _ = sticker;
                let Ok(incoming) = FileIn::begin(manifest, scope, &self.staging_dir()) else { return Flow::Close };
                map.insert(slot_key.clone(), Receiving { peer: sender.to_string(), gref: gref.map(String::from), incoming });
                if n == 0 {
                    return self.finish_file(&mut map, &slot_key, &id);
                }
                drop(map);
                self.events.file(sender, &transfer, "begin");
                Flow::Ack(id)
            }
            FileBody::Piece { .. } => {
                let Some(receiving) = map.get_mut(&slot_key) else { return Flow::Close };
                if receiving.incoming.accept_piece(&body).is_err() {
                    map.remove(&slot_key);
                    drop(map);
                    self.events.file(sender, &transfer, "failed");
                    return Flow::Close;
                }
                if receiving.incoming.next_index() >= receiving.incoming.manifest().n {
                    return self.finish_file(&mut map, &slot_key, &id);
                }
                Flow::Ack(id)
            }
            FileBody::Abort { .. } => {
                map.remove(&slot_key);
                drop(map);
                self.events.file(sender, &transfer, "aborted");
                Flow::Ack(id)
            }
        }
    }

    fn finish_file(&self, map: &mut std::sync::MutexGuard<'_, HashMap<String, Receiving>>, slot_key: &str, id: &str) -> Flow {
        let Some(receiving) = map.remove(slot_key) else { return Flow::Close };
        let peer = receiving.peer.clone();
        let gref = receiving.gref.clone();
        let transfer = receiving.incoming.manifest().f.clone();
        match receiving.incoming.finish() {
            Ok(verified) => {
                if let Some(sticker) = verified.sticker.clone() {
                    let kept = lock(&self.multi.stickers)
                        .clone()
                        .map(|root| crate::dm_stickers::StickerStore::new(&root).keep_received(&sticker, &verified.staging))
                        .unwrap_or(Err("sticker_store"));
                    let _ = std::fs::remove_file(&verified.staging);
                    self.events.file(&peer, &transfer, if kept.is_ok() { "sticker" } else { "failed" });
                } else {
                    let mut done = lock(&self.multi.done);
                    let held: u64 = done.values().map(|r| r.verified.size).sum();
                    if done.len() >= MAX_DONE_FILES || held.saturating_add(verified.size) > MAX_DONE_BYTES {
                        drop(done);
                        let _ = std::fs::remove_file(&verified.staging);
                        self.events.file(&peer, &transfer, "failed");
                        return Flow::Close;
                    }
                    done.insert(transfer.clone(), Received { peer: peer.clone(), gref: gref.clone(), verified });
                    drop(done);
                    self.events.file(&peer, &transfer, "ready");
                }
                Flow::Ack(id.to_string())
            }
            Err(_) => {
                self.events.file(&peer, &transfer, "failed");
                Flow::Close
            }
        }
    }

    /// The person picked a place for a received file. The staging file moves there; the transfer is then forgotten.
    pub fn file_save(&self, transfer: &str, dest: &std::path::Path, overwrite: bool) -> Check<()> {
        let mut done = lock(&self.multi.done);
        let received = done.get(transfer).ok_or("file_unknown")?;
        files::save_to(&received.verified, dest, overwrite)?;
        // `save_to` consumed the staging file; make sure nothing is left behind either way.
        if let Some(gone) = done.remove(transfer) {
            let _ = std::fs::remove_file(&gone.verified.staging);
        }
        Ok(())
    }

    pub fn file_discard(&self, transfer: &str) {
        if let Some(received) = lock(&self.multi.done).remove(transfer) {
            let _ = std::fs::remove_file(&received.verified.staging);
        }
    }

    /// Sends a file (or sticker) to an accepted contact over an open stream: the manifest, then each piece, each one acknowledged.
    pub async fn send_file<S: AsyncRead + AsyncWrite + Unpin + Send>(&self, stream: S, peer_key: &str, mut outgoing: FileOut) -> Check<()> {
        let pin = self.store.get_pin(peer_key).map_err(|_| "dm_store")?.ok_or("peer_unknown")?;
        if pin.state != "ok" {
            return Err("peer_not_accepted");
        }
        let (mut reader, mut writer) = tokio::io::split(stream);
        if proto::write_frame(&mut writer, &self.hello()).await.is_err() {
            return Err("peer_unreachable");
        }
        let peer_card = match tokio::time::timeout(HELLO_TIMEOUT, proto::read_frame(&mut reader)).await {
            Ok(Ok(Some(Frame::Hello { v, from }))) if v == proto::PROTOCOL_VERSION && from.dm_key == peer_key && proto::validate_card(&from, now()).is_ok() => from,
            _ => return Err("peer_unreachable"),
        };
        let mut bodies = vec![outgoing.manifest_body()];
        let pieces = outgoing.piece_count();
        for index in 0..pieces {
            bodies.push(outgoing.piece_body(index)?);
        }
        let _ = Manifest::clone;
        for body in bodies {
            let id = proto::new_message_id();
            let frame = proto::make_sealed_frame(Domain::File, &self.key, peer_key, &peer_card.enc_key, &id, now(), &body.to_plaintext()?)?;
            proto::write_any_frame(&mut writer, &AnyFrame::V2(frame)).await?;
            let wait = async {
                loop {
                    match proto::read_frame(&mut reader).await {
                        Ok(Some(Frame::Ack { id: got })) if got == id => return true,
                        Ok(Some(_)) => {}
                        _ => return false,
                    }
                }
            };
            if !matches!(tokio::time::timeout(ACK_TIMEOUT, wait).await, Ok(true)) {
                return Err("peer_unreachable");
            }
        }
        Ok(())
    }

    // ---- device link: the new device ----

    /// The new device makes an offer (show it as text or a QR code). `as_mailbox`: this device is meant to be the person's
    /// always-on mailbox.
    pub fn link_offer(&self, as_mailbox: bool) -> Check<String> {
        if self.is_linked() || self.multi.mailbox_role().is_some() {
            return Err("link_already");
        }
        // A device that is somebody's primary (it has linked devices, or is in groups) would lose its groups by becoming
        // a linked device, and its own devices would go on treating it as their primary.
        if !self.store.own_devices().map_err(|_| "dm_store")?.is_empty() || self.groups.list().map(|l| !l.is_empty()).unwrap_or(true) {
            return Err("link_has_state");
        }
        let (session, text) = NewDeviceLink::start(&self.key, link::random_nonce(), now())?;
        *lock(&self.multi.offer) = Some(Offer { link: session, mailbox_role: as_mailbox, req_primary: None, grant: None, buffer: Vec::new() });
        Ok(text)
    }

    /// The six digits for the new device's screen once the primary's request arrived.
    pub fn link_code_new(&self) -> Check<String> {
        lock(&self.multi.offer).as_ref().ok_or("link_no_offer")?.link.code()
    }

    /// The person typed the code shown on the primary. On success this device is linked: it keeps the granted card, takes
    /// the history and key material the primary sent meanwhile, and (for the mailbox role) starts holding frames.
    pub fn link_accept(&self, entered: &str) -> Check<()> {
        let at = now();
        let (card, buffer, mailbox_role) = {
            let mut slot = lock(&self.multi.offer);
            let offer = slot.as_mut().ok_or("link_no_offer")?;
            let (sender, grant) = offer.grant.clone().ok_or("link_no_grant")?;
            let card = offer.link.accept(&self.key, entered, &sender, &grant, at)?;
            let result = (card, std::mem::take(&mut offer.buffer), offer.mailbox_role);
            *slot = None;
            result
        };
        let primary = card.primary.clone();
        if mailbox_role {
            let _ = self.store.meta_set("role", "mailbox");
            self.start_mailbox_role()?;
            if let Some(mailbox) = self.multi.mailbox_role() {
                mailbox.set_owner_card(&card, at)?;
            }
        }
        // This device started as its own person's primary; as a linked device it has no MLS identity of its own. The
        // certificate from the primary (in the buffer or still on its way) activates it as a leaf of the primary's person.
        let _ = self.groups.reset();
        *lock(&self.multi.own) = Own { primary: Some(primary.clone()), card: Some(card) };
        self.persist_own();
        for (sender, frame) in buffer {
            match &frame {
                FrameV2::Sync { .. } => {
                    if let Ok(body) = grp::open_sync(&self.key, &sender, &frame, at) {
                        self.apply_sync(&sender, body, at);
                    }
                }
                FrameV2::Link { .. } => {
                    let _ = link::import_history(&self.store, &self.key, &primary, &frame, at);
                }
                _ => {}
            }
        }
        self.events.link("linked");
        Ok(())
    }

    // ---- device link: the primary ----

    /// The primary reads an offer and sends its commitment. The six digits are not known yet: they appear (event
    /// `link:code`, then `link_code_primary`) once the new device has answered.
    pub fn link_begin(&self, offer_text: &str) -> Check<()> {
        if self.is_linked() || self.multi.mailbox_role().is_some() {
            return Err("link_not_primary");
        }
        let at = now();
        let existing = self.store.own_devices()?;
        let (session, body) = ApproverSession::begin(&self.key, &existing, offer_text, &StoreLedger(&self.store), at, link::random_nonce())?;
        let peer = session.peer().clone();
        let frame = link::seal_link(&self.key, &peer.dm_key, &peer.enc_key, &body, at)?;
        self.groups.enqueue(&peer.dm_key, "link", &frame, at)?;
        *lock(&self.multi.approver) = Some(session);
        Ok(())
    }

    /// The primary's six digits, once the new device answered the commitment.
    pub fn link_code_primary(&self) -> Check<String> {
        let slot = lock(&self.multi.approver);
        slot.as_ref().ok_or("link_no_session")?.code().map(str::to_string).ok_or("link_no_code")
    }

    /// The person typed the code that the new device shows. Certifies the new device, sends the grant, the chosen history,
    /// the MLS certificate, and tells the other devices. Returns the new device's DM key.
    pub fn link_confirm(&self, entered: &str, history: HistoryPolicy, as_mailbox: bool) -> Check<String> {
        let at = now();
        let (entry, peer) = {
            let mut slot = lock(&self.multi.approver);
            let session = slot.as_mut().ok_or("link_no_session")?;
            let entry = session.confirm(&self.key, entered, at)?;
            let peer = session.peer().clone();
            *slot = None;
            (entry, peer)
        };
        self.store.own_device_put(&entry)?;
        if as_mailbox {
            let onion = entry.onion.clone();
            let mut card = self.card_now();
            card.mailbox = Some(onion);
            let fresh = proto::make_card(&self.key, card.mailbox.clone(), at, MAX_CARD_LIFETIME_MS);
            *lock(&self.card) = fresh;
            let _ = self.store.meta_set("mailbox_onion", &entry.onion);
            let _ = self.store.meta_set("mailbox_dirty", "1");
        }
        let card = self.own_card().ok_or("link_card")?;
        let grant = link::seal_link(&self.key, &peer.dm_key, &peer.enc_key, &LinkBody::Grant { card: card.clone() }, at)?;
        self.groups.enqueue(&peer.dm_key, "link", &grant, at)?;
        if !as_mailbox {
            if let Ok(rows) = link::export_history(&self.store, history, at) {
                if let Ok(frames) = link::seal_history(&self.key, &peer.dm_key, &peer.enc_key, &rows, at) {
                    for frame in &frames {
                        let _ = self.groups.enqueue(&peer.dm_key, "link", frame, at);
                    }
                }
            }
            if let Ok(cert) = self.groups.issue_cert(&peer.dm_key) {
                self.sync_to(std::slice::from_ref(&entry), &SyncBody::Cert { cert });
            }
        }
        self.broadcast_card(Some(&peer.dm_key));
        self.events.link("added");
        Ok(entry.dm_key)
    }

    /// The primary tells every other own device the current card (and marks the mailbox for a new configuration).
    fn broadcast_card(&self, except: Option<&str>) {
        let Some(card) = self.own_card() else { return };
        let peers: Vec<DeviceEntry> = self.sync_peers().into_iter().filter(|d| Some(d.dm_key.as_str()) != except).collect();
        self.sync_to(&peers, &SyncBody::Card { card });
        if self.mailbox_key().is_some() {
            let _ = self.store.meta_set("mailbox_dirty", "1");
        }
    }

    /// The person refuses a pending offer.
    pub fn link_deny(&self) -> Check<()> {
        let session = lock(&self.multi.approver).take().ok_or("link_no_session")?;
        let peer = session.peer().clone();
        let at = now();
        let frame = link::seal_link(&self.key, &peer.dm_key, &peer.enc_key, &LinkBody::Deny {}, at)?;
        self.groups.enqueue(&peer.dm_key, "link", &frame, at)
    }

    /// The primary removes one of its devices: it leaves the list and every group this device may commit in, and nothing
    /// more is queued for it. Returns the groups where another admin has to remove it.
    pub fn link_remove(&self, device: &str) -> Check<Vec<String>> {
        if self.is_linked() {
            return Err("link_not_primary");
        }
        let at = now();
        let others = self.store.own_devices()?;
        link::without_device(&others, &self.key.public_b64(), device)?;
        // The group work comes first: if it fails the removal fails and nothing was changed. No error is swallowed.
        let not_admin = if self.groups.is_active() { self.groups.remove_device_everywhere(device, at)? } else { Vec::new() };
        self.store.own_device_remove(device)?;
        // Nothing queued for the removed device is sent, whether or not the group engine ran: no forwarded 1:1 message,
        // no key package request, no card.
        self.groups.db.out_drop_dest(device)?;
        self.groups.db.kp_cache_drop_device(device)?;
        let is_mailbox = self.mailbox_key().as_deref() == Some(device);
        if is_mailbox {
            let fresh = proto::make_card(&self.key, None, at, MAX_CARD_LIFETIME_MS);
            *lock(&self.card) = fresh;
            let _ = self.store.meta_set("mailbox_onion", "");
        }
        self.broadcast_card(None);
        self.events.link("removed");
        Ok(not_admin)
    }

    /// Own devices as the screen lists them: key, when it was added, and whether it is the mailbox.
    pub fn own_device_list(&self) -> Vec<(String, i64, bool)> {
        let mailbox = self.mailbox_key();
        self.store.own_devices().unwrap_or_default().into_iter().map(|d| (d.dm_key.clone(), d.added_at, Some(&d.dm_key) == mailbox.as_ref())).collect()
    }

    // ---- the sender: re-send, mailbox fallback ----

    fn mailbox_onion_for(&self, dest: &str, row: &OutRow) -> Option<String> {
        if self.is_own_device(dest) {
            return match self.linked_primary() {
                Some(_) => lock(&self.multi.own).card.as_ref().and_then(|c| c.mailbox.clone()),
                None => self.card_now().mailbox,
            };
        }
        let person = if row.kind == "grp" {
            let gref = serde_json::from_str::<Value>(&row.frame).ok()?.get("gid")?.as_str()?.to_string();
            self.groups.person_of_device(&gref, dest)?
        } else {
            dest.to_string()
        };
        self.store.get_pin(&person).ok()??.card.mailbox
    }

    pub(crate) async fn deliver_rows<S: AsyncRead + AsyncWrite + Unpin + Send>(&self, stream: S, expected: &str, rows: &[OutRow]) -> Vec<String> {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let mut acked = Vec::new();
        if proto::write_frame(&mut writer, &self.hello()).await.is_err() {
            return acked;
        }
        match tokio::time::timeout(HELLO_TIMEOUT, proto::read_frame(&mut reader)).await {
            Ok(Ok(Some(Frame::Hello { v, from }))) if v == proto::PROTOCOL_VERSION && from.dm_key == expected && proto::validate_card(&from, now()).is_ok() => {}
            _ => return acked,
        }
        for row in rows {
            let Ok(frame) = serde_json::from_str::<FrameV2>(&row.frame) else {
                // A row nobody can read again is dropped, not retried for ever.
                acked.push(row.id.clone());
                continue;
            };
            if proto::write_any_frame(&mut writer, &AnyFrame::V2(frame)).await.is_err() {
                break;
            }
            let wait = async {
                loop {
                    match proto::read_frame(&mut reader).await {
                        Ok(Some(Frame::Ack { id })) if id == row.id => return true,
                        Ok(Some(_)) => {}
                        _ => return false,
                    }
                }
            };
            if !matches!(tokio::time::timeout(ACK_TIMEOUT, wait).await, Ok(true)) {
                break;
            }
            acked.push(row.id.clone());
        }
        acked
    }

    /// Sends every due group, sync and link frame: straight to the device, or into the recipient's mailbox when the device
    /// cannot be reached. Returns how many frames left the queue.
    pub async fn flush<S, Fut, F>(&self, dial: &F) -> usize
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
        Fut: Future<Output = Option<S>>,
        F: Fn(String) -> Fut,
    {
        let at = now();
        let rows = self.groups.db.out_due(at, 500).unwrap_or_default();
        let mut by_dest: std::collections::BTreeMap<String, Vec<OutRow>> = Default::default();
        for row in rows {
            by_dest.entry(row.dest.clone()).or_default().push(row);
        }
        let mut sent = 0;
        for (dest, rows) in by_dest {
            let Some(onion) = onion_of_key(&dest) else { continue };
            let mut acked: Vec<String> = Vec::new();
            if let Some(stream) = dial(onion).await {
                acked = self.deliver_rows(stream, &dest, &rows).await;
            }
            let rest: Vec<&OutRow> = rows.iter().filter(|r| !acked.contains(&r.id)).collect();
            if let Some(first) = rest.first() {
                if let Some(mailbox) = self.mailbox_onion_for(&dest, first) {
                    let values: Vec<Value> = rest.iter().filter_map(|r| serde_json::from_str::<Value>(&r.frame).ok()).collect();
                    if let Some(stream) = dial(mailbox).await {
                        acked.extend(mbx::deposit(stream, &dest, &self.card_now(), &values).await);
                    }
                }
            }
            // Still not delivered: another member of the group may hold group frames until `dest` is back.
            let rest: Vec<&OutRow> = rows.iter().filter(|r| !acked.contains(&r.id)).collect();
            if !rest.is_empty() && !self.is_own_device(&dest) {
                acked.extend(self.relay_offer(dial, &dest, &rest).await);
            }
            for row in &rows {
                if acked.contains(&row.id) {
                    let _ = self.groups.db.out_done(&row.id, &row.dest);
                    sent += 1;
                } else {
                    let _ = self.groups.db.out_failed(&row.id, &row.dest, at, proto::backoff_ms(row.attempts));
                }
            }
        }
        sent
    }

    /// Re-sends 1:1 messages that could not be delivered directly into the recipient's mailbox. `Outgoing` rows are those the
    /// caller already tried. Returns the ids the mailbox holds.
    pub async fn deposit_messages<S, Fut, F>(&self, dial: &F, peer: &str, items: &[crate::dm_p2p_store::Outgoing]) -> Vec<String>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
        Fut: Future<Output = Option<S>>,
        F: Fn(String) -> Fut,
    {
        let Ok(Some(pin)) = self.store.get_pin(peer) else { return Vec::new() };
        let Some(mailbox) = pin.card.mailbox.clone() else { return Vec::new() };
        let mut frames = Vec::new();
        for item in items {
            if let Ok(frame) = self.msg_frame(&pin.card, item) {
                if let Ok(value) = serde_json::to_value(&frame) {
                    frames.push(value);
                }
            }
        }
        let Some(stream) = dial(mailbox).await else { return Vec::new() };
        let stored = mbx::deposit(stream, peer, &self.card_now(), &frames).await;
        for id in &stored {
            if self.store.set_status(id, "sent").is_ok() && self.store.outbox_done(id).is_ok() {
                self.events.status(id, "sent");
            }
        }
        stored
    }

    /// The owner's device pulls what its mailbox holds. Every frame is handled as if it had arrived on the wire.
    pub async fn collect_mailbox<S, Fut, F>(&self, dial: &F) -> usize
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
        Fut: Future<Output = Option<S>>,
        F: Fn(String) -> Fut,
    {
        let Some(mailbox_key) = self.mailbox_key() else { return 0 };
        let Some(onion) = onion_of_key(&mailbox_key) else { return 0 };
        let Some(stream) = dial(onion).await else { return 0 };
        mbx::collect(stream, &self.key, &mailbox_key, |from, frame| {
            let Ok(bytes) = serde_json::to_vec(frame) else { return true };
            let Ok(any) = proto::decode_any_frame(&bytes) else { return true };
            if proto::validate_card(from, now()).is_err() {
                return true;
            }
            // Whatever the frame turns out to be, it is stored or refused; a forged one must not block the rest.
            let held = match &any {
                AnyFrame::V2(f @ FrameV2::Grp { .. }) => Some(f.clone()),
                _ => None,
            };
            let flow = self.handle_frame(from, any);
            // A group frame that cannot be read yet (a later epoch, a group not joined) is kept, not dropped: the mailbox
            // deletes it once confirmed, so this device must hold it until a later epoch can read it.
            if let (Flow::Continue, Some(frame)) = (flow, held) {
                let _ = self.groups.hold_pending(&from.dm_key, &frame, now());
            }
            true
        })
        .await
    }

    /// The primary tells its mailbox the current own-device card (only when it changed).
    pub async fn push_mailbox_config<S, Fut, F>(&self, dial: &F) -> bool
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
        Fut: Future<Output = Option<S>>,
        F: Fn(String) -> Fut,
    {
        if self.is_linked() {
            return false;
        }
        let (Some(mailbox_key), Some(card)) = (self.mailbox_key(), self.own_card()) else { return false };
        // Who may deposit: the pinned contacts and the devices of the groups this person is in (never the mailbox itself).
        let mut allow = self.store.ok_pin_keys().unwrap_or_default();
        allow.extend(self.groups.all_member_devices());
        allow.sort();
        allow.dedup();
        allow.retain(|k| *k != mailbox_key);
        allow.truncate(mbx::MAX_ALLOWED);
        let allow_hash = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(allow.join(",").as_bytes()));
        let dirty = self.store.meta_get("mailbox_dirty").ok().flatten().as_deref() == Some("1");
        let changed = self.store.meta_get("mailbox_allow_hash").ok().flatten().as_deref() != Some(allow_hash.as_str());
        // The primary also re-sends its card now and then: the mailbox's copy expires after 30 days, and a reconnect after
        // a long absence must find a fresh one.
        let pushed_at: i64 = self.store.meta_get("mailbox_pushed_at").ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(0);
        let stale = now() - pushed_at > MAILBOX_REPUSH_MS;
        if !dirty && !changed && !stale {
            return false;
        }
        let Some(entry) = self.store.own_devices().unwrap_or_default().into_iter().find(|d| d.dm_key == mailbox_key) else { return false };
        let Ok(frame) = mbx::config_frame_with(&self.key, &mailbox_key, &entry.enc_key, &card, Some(&allow), now()) else { return false };
        let Some(onion) = onion_of_key(&mailbox_key) else { return false };
        let Some(stream) = dial(onion).await else { return false };
        let stored = mbx::deposit(stream, &mailbox_key, &self.card_now(), &[frame]).await;
        if stored.is_empty() {
            return false;
        }
        let _ = self.store.meta_set("mailbox_dirty", "0");
        let _ = self.store.meta_set("mailbox_allow_hash", &allow_hash);
        let _ = self.store.meta_set("mailbox_pushed_at", &now().to_string());
        true
    }

    /// Clock work for groups (settling commits, welcomes, key renewal). Emits the events.
    pub fn tick(&self) {
        for event in self.groups.tick(now()) {
            self.events.group(&event);
        }
    }

    /// Forgets all multi-device and group state (a new DM key, or this device was removed).
    pub fn reset_multi(&self) {
        *lock(&self.multi.own) = Own::default();
        *lock(&self.multi.offer) = None;
        *lock(&self.multi.approver) = None;
        lock(&self.multi.files).clear();
        lock(&self.multi.done).clear();
        // Turning the mailbox off forgets what it held: the ciphertext, the old owner's card and the depositor list, in
        // the database and then the files.
        let node = lock(&self.multi.mailbox).take();
        if let Some(node) = node {
            let _ = node.store.wipe();
            drop(node);
            if let Some(dir) = lock(&self.multi.mailbox_dir).clone() {
                for name in ["mailbox.db", "mailbox.db-wal", "mailbox.db-shm"] {
                    let _ = std::fs::remove_file(dir.join(name));
                }
            }
        }
        for key in ["own_primary", "own_card", "role", "mailbox_onion", "mailbox_dirty", "mailbox_allow_hash", "mailbox_pushed_at"] {
            let _ = self.store.meta_set(key, "");
        }
        let _ = self.groups.reset();
        let _ = B64STD;
        let _ = StickerRef::clone;
    }
}

// ---------------------------------------------------------------------------
// Member relay on the wire (owner decision 2026-12-07)
//
// The same shape as the mailbox (`dm_mailbox`): a sender that cannot reach a member deposits the frame at another member
// of the same group, and the member that was away pulls it from there after it is back. It travels on an ordinary DM
// connection after the `hello`, as length-prefixed JSON whose tag starts with `r` (no other frame does).
//
// * deposit: only a `grp` frame the depositor signed itself, from a member, for another member, into a group the holder is
//   an active member of, with relay switched on and room left (all checked by `Groups::relay_hold`). A 1:1 `msg`, a
//   non-member, a removed device, or a holder with relay off is refused.
// * pull: the member proves its key (challenge and signature); the holder hands over only what it holds for that device
//   while both are still in the group, and deletes a frame only after the device confirmed it stored it.
// ---------------------------------------------------------------------------

const RELAY_FRAME_MAX: usize = 160 * 1024;
const RELAY_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);
const RELAY_PULL_DOMAIN: &str = "hub.relay.pull.v1";
/// The most holders a sender asks per destination and flush.
const RELAY_MAX_HOLDERS: usize = 3;
const RELAY_MAX_PUTS: usize = 64;
const RELAY_MAX_ITEMS: usize = 200;
/// A member is asked for what it holds at most this often, and only this many members per round.
const RELAY_PULL_EVERY_MS: i64 = 5 * 60 * 1000;
const RELAY_PULL_MAX_PEERS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase", deny_unknown_fields)]
pub enum RelayFrame {
    /// Depositor to holder: `frame` is a complete `grp` frame meant for member device `to`.
    RPut { to: String, frame: Value },
    RStored { id: String },
    RRefused { id: String, why: String },
    /// A member device to a holder: "I am `device`, hand me what you hold for me".
    RPull { device: String },
    RChallenge { nonce: String },
    RAuth { sig: String },
    RItem { id: String, from: String, frame: Value },
    RDone { id: String },
    REnd {},
}

/// What a connection carries after the hello.
pub enum Wire {
    Dm(AnyFrame),
    Relay(RelayFrame),
}

fn relay_pull_message(holder: &str, device: &str, nonce: &str) -> String {
    format!("{RELAY_PULL_DOMAIN}\n{holder}\n{device}\n{nonce}")
}

pub async fn write_relay<W: AsyncWrite + Unpin>(writer: &mut W, frame: &RelayFrame) -> Result<(), &'static str> {
    let json = serde_json::to_vec(frame).map_err(|_| "frame_encode")?;
    if json.len() > RELAY_FRAME_MAX {
        return Err("frame_too_large");
    }
    let mut out = Vec::with_capacity(4 + json.len());
    out.extend_from_slice(&(json.len() as u32).to_be_bytes());
    out.extend_from_slice(&json);
    writer.write_all(&out).await.map_err(|_| "io")?;
    writer.flush().await.map_err(|_| "io")
}

/// Reads one frame of either kind. A DM frame keeps its own size limit; only a relay frame may be larger.
pub async fn read_wire<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Wire>, &'static str> {
    let mut header = [0u8; 4];
    match reader.read(&mut header[..1]).await {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(_) => return Err("io"),
    }
    reader.read_exact(&mut header[1..]).await.map_err(|_| "io")?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > RELAY_FRAME_MAX {
        return Err("frame_too_large");
    }
    let mut buffer = vec![0u8; length];
    reader.read_exact(&mut buffer).await.map_err(|_| "io")?;
    if length <= proto::MAX_FRAME {
        if let Ok(frame) = proto::decode_any_frame(&buffer) {
            return Ok(Some(Wire::Dm(frame)));
        }
    }
    serde_json::from_slice::<RelayFrame>(&buffer).map(|f| Some(Wire::Relay(f))).map_err(|_| "frame_decode")
}

fn frame_id_of(value: &Value) -> String {
    value.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string()
}

impl Node {
    /// Holder side: one relay frame received after a hello from `from`. `Some(answer)` is written back; a `pull` is
    /// served by `serve_relay_pull` instead.
    pub(crate) fn on_relay_put(&self, from: &Card, to: &str, frame: &Value) -> RelayFrame {
        let id = frame_id_of(frame);
        match self.groups.relay_hold(&from.dm_key, to, frame, now()) {
            Ok(_) => RelayFrame::RStored { id },
            Err(why) => RelayFrame::RRefused { id, why: why.to_string() },
        }
    }

    /// Holder side: a member device asks for what is held for it. A device that is in none of this device's groups gets no
    /// answer at all.
    pub(crate) async fn serve_relay_pull<Rd: AsyncRead + Unpin, Wr: AsyncWrite + Unpin>(&self, reader: &mut Rd, writer: &mut Wr, from: &Card, device: &str) {
        // The hello card names the asker; the pull must be for that same device.
        if device != from.dm_key || !self.groups.is_group_peer(device) {
            return;
        }
        let mut nonce = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
        let nonce = B64.encode(nonce);
        if write_relay(writer, &RelayFrame::RChallenge { nonce: nonce.clone() }).await.is_err() {
            return;
        }
        let Ok(Ok(Some(Wire::Relay(RelayFrame::RAuth { sig })))) = tokio::time::timeout(RELAY_IO_TIMEOUT, read_wire(reader)).await else { return };
        if !proto::verify_sig(device, relay_pull_message(&self.key.public_b64(), device, &nonce).as_bytes(), &sig) {
            return;
        }
        let Ok(items) = self.groups.relay_pickup(device, RELAY_MAX_ITEMS) else { return };
        for (id, depositor, frame) in items {
            if write_relay(writer, &RelayFrame::RItem { id: id.clone(), from: depositor, frame }).await.is_err() {
                return;
            }
            // Deleted only after the device says it stored it; a broken connection leaves it held.
            match tokio::time::timeout(RELAY_IO_TIMEOUT, read_wire(reader)).await {
                Ok(Ok(Some(Wire::Relay(RelayFrame::RDone { id: done })))) if done == id => {
                    let _ = self.groups.relay_done(device, &id);
                }
                _ => return,
            }
        }
        let _ = write_relay(writer, &RelayFrame::REnd {}).await;
    }

    /// Opens the conversation with `expected` (hello both ways) and returns the halves.
    async fn relay_connect<S: AsyncRead + AsyncWrite + Unpin + Send>(&self, stream: S, expected: &str) -> Option<(tokio::io::ReadHalf<S>, tokio::io::WriteHalf<S>)> {
        let (mut reader, mut writer) = tokio::io::split(stream);
        proto::write_frame(&mut writer, &self.hello()).await.ok()?;
        match tokio::time::timeout(HELLO_TIMEOUT, proto::read_frame(&mut reader)).await {
            Ok(Ok(Some(Frame::Hello { v, from }))) if v == proto::PROTOCOL_VERSION && from.dm_key == expected && proto::validate_card(&from, now()).is_ok() => Some((reader, writer)),
            _ => None,
        }
    }

    /// Sender side: asks the member `holder` to keep these frames for member device `to`. Returns one answer per frame
    /// asked: `(id, None)` when it holds it, `(id, Some(why))` when it refused. A broken connection ends the list.
    pub async fn relay_deposit<S: AsyncRead + AsyncWrite + Unpin + Send>(&self, stream: S, holder: &str, to: &str, frames: &[Value]) -> Vec<(String, Option<String>)> {
        let mut answers = Vec::new();
        let Some((mut reader, mut writer)) = self.relay_connect(stream, holder).await else { return answers };
        for frame in frames.iter().take(RELAY_MAX_PUTS) {
            let id = frame_id_of(frame);
            if write_relay(&mut writer, &RelayFrame::RPut { to: to.to_string(), frame: frame.clone() }).await.is_err() {
                break;
            }
            match tokio::time::timeout(RELAY_IO_TIMEOUT, read_wire(&mut reader)).await {
                Ok(Ok(Some(Wire::Relay(RelayFrame::RStored { id: got })))) if got == id => answers.push((id, None)),
                Ok(Ok(Some(Wire::Relay(RelayFrame::RRefused { why, .. })))) => answers.push((id, Some(why))),
                _ => break,
            }
        }
        answers
    }

    /// Member side: asks `holder` for what it holds for this device. Every frame is handled as if it had arrived straight
    /// from the member that signed it. Returns how many were handed over and confirmed.
    pub async fn relay_pull<S: AsyncRead + AsyncWrite + Unpin + Send>(&self, stream: S, holder: &str) -> usize {
        let Some((mut reader, mut writer)) = self.relay_connect(stream, holder).await else { return 0 };
        let me = self.key.public_b64();
        if write_relay(&mut writer, &RelayFrame::RPull { device: me.clone() }).await.is_err() {
            return 0;
        }
        let Ok(Ok(Some(Wire::Relay(RelayFrame::RChallenge { nonce })))) = tokio::time::timeout(RELAY_IO_TIMEOUT, read_wire(&mut reader)).await else { return 0 };
        let sig = self.key.sign(relay_pull_message(holder, &me, &nonce).as_bytes());
        if write_relay(&mut writer, &RelayFrame::RAuth { sig }).await.is_err() {
            return 0;
        }
        let mut handed = 0;
        for _ in 0..RELAY_MAX_ITEMS {
            let Ok(Ok(Some(Wire::Relay(RelayFrame::RItem { id, from, frame })))) = tokio::time::timeout(RELAY_IO_TIMEOUT, read_wire(&mut reader)).await else { return handed };
            if frame_id_of(&frame) != id {
                return handed;
            }
            if let Ok(bytes) = serde_json::to_vec(&frame) {
                if let Ok(AnyFrame::V2(parsed @ FrameV2::Grp { .. })) = proto::decode_any_frame(&bytes) {
                    let blocked = matches!(self.store.get_pin(&from), Ok(Some(pin)) if pin.state == "blocked");
                    if !blocked {
                        // Stored or refused, a forged frame must not block the rest. One that cannot be read yet is kept.
                        if matches!(self.handle_grp(&from, &parsed), Flow::Continue) {
                            let _ = self.groups.hold_pending(&from, &parsed, now());
                        }
                    }
                }
            }
            if write_relay(&mut writer, &RelayFrame::RDone { id }).await.is_err() {
                return handed;
            }
            handed += 1;
        }
        handed
    }

    /// Group frames that could not be sent straight or through a mailbox are offered to other members of the group.
    /// `rows` are the unsent rows for `dest`. Returns the ids a member holds now.
    pub(crate) async fn relay_offer<S, Fut, F>(&self, dial: &F, dest: &str, rows: &[&OutRow]) -> Vec<String>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
        Fut: Future<Output = Option<S>>,
        F: Fn(String) -> Fut,
    {
        let mut by_holder: std::collections::BTreeMap<String, Vec<&OutRow>> = Default::default();
        for row in rows.iter().filter(|r| r.kind == "grp") {
            let Some(gref) = serde_json::from_str::<Value>(&row.frame).ok().and_then(|v| v.get("gid").and_then(|g| g.as_str()).map(str::to_string)) else { continue };
            for holder in self.groups.relay_peers(&gref, dest) {
                by_holder.entry(holder).or_default().push(row);
            }
        }
        let mut held: Vec<String> = Vec::new();
        for (holder, holder_rows) in by_holder.into_iter().take(RELAY_MAX_HOLDERS) {
            let todo: Vec<Value> = holder_rows.iter().filter(|r| !held.contains(&r.id)).filter_map(|r| serde_json::from_str::<Value>(&r.frame).ok()).collect();
            if todo.is_empty() {
                continue;
            }
            let Some(onion) = onion_of_key(&holder) else { continue };
            let Some(stream) = dial(onion).await else { continue };
            for (id, refused) in self.relay_deposit(stream, &holder, dest, &todo).await {
                if refused.is_none() {
                    held.push(id);
                }
            }
        }
        held
    }

    /// A member that was away asks the other members of its groups for what they hold for it (not more often than every
    /// few minutes per member, and only a few members per round). Returns how many frames were handed over.
    pub async fn collect_relays<S, Fut, F>(&self, dial: &F) -> usize
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
        Fut: Future<Output = Option<S>>,
        F: Fn(String) -> Fut,
    {
        if self.multi.mailbox_role().is_some() || !self.groups.is_active() {
            return 0;
        }
        let at = now();
        let me = self.key.public_b64();
        let mut total = 0;
        let mut asked = 0;
        for holder in self.groups.all_member_devices() {
            if holder == me || self.is_own_device(&holder) {
                continue;
            }
            if asked >= RELAY_PULL_MAX_PEERS {
                break;
            }
            {
                let mut seen = lock(&self.multi.relay_pulled);
                if seen.get(&holder).is_some_and(|last| at - last < RELAY_PULL_EVERY_MS) {
                    continue;
                }
                seen.insert(holder.clone(), at);
            }
            asked += 1;
            let Some(onion) = onion_of_key(&holder) else { continue };
            let Some(stream) = dial(onion).await else { continue };
            total += self.relay_pull(stream, &holder).await;
        }
        total
    }
}
