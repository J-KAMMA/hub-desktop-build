//! The own-device mailbox (docs/hub-desktop-messaging/TELEGRAM_CLASS.md section 2, method D; lane L3).
//!
//! A mailbox is the person's own always-on second device that runs Hub Desktop in the "mailbox" role. It holds frames
//! that other people (or the person's own devices) could not deliver while a device of the person was offline, and hands
//! each frame to the device it is addressed to when that device connects.
//!
//! What it is not, on purpose:
//! - It is not an MLS leaf and holds no key that opens a frame. Every frame is sealed to (or, for `grp`, encrypted for)
//!   a device of the person; the mailbox has its own key pair only to own an onion address, to receive sealed
//!   configuration from its owner, and to authenticate itself.
//! - It holds only frames addressed to a device of its OWNER. A frame for anybody else is refused at `put`. It never
//!   relays, forwards or stores for another person (that is a separate owner decision, not implemented).
//! - It is no Hub server and no operator service.
//!
//! Wire: the same 4-byte length + JSON framing as the DM stream, with its own frame set (`MbxFrame`), spoken on the
//! mailbox onion only. A depositor sends `put` frames, an owner device sends `pull`, answers a challenge signed with its
//! DM key, receives `item`s and confirms each with `done`; a confirmed frame is deleted, so it is handed over once.
//!
//! Nothing here logs. Never log frames, onion addresses or keys.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine as _;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::dm_p2p_proto::{self as proto, AnyFrame, Card, CardV2, DmKey, Domain, Frame, FrameV2};

type R<T> = Result<T, &'static str>;

/// Default amount a mailbox keeps for its owner (the owner may lower or raise it).
pub const DEFAULT_MAX_BYTES: i64 = 2 * 1024 * 1024 * 1024;
/// Frames older than this are dropped.
pub const TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// One depositor may fill at most this share of the mailbox.
pub const PER_SENDER_SHARE: i64 = 10;
/// A frame inside a `put`/`item` is a normal DM frame (64 KiB) plus the card of the sender.
pub const MAX_MBX_FRAME: usize = 160 * 1024;
const MAX_FRAME_JSON: usize = proto::MAX_FRAME;
const MAX_PUTS_PER_CONNECTION: usize = 64;
const MAX_ITEMS_PER_PULL: usize = 500;
const IO_TIMEOUT: Duration = Duration::from_secs(45);
const PULL_DOMAIN: &str = "hub.mbx.pull.v1";

// ---------------------------------------------------------------------------
// Wire frames
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase", deny_unknown_fields)]
pub enum MbxFrame {
    /// Depositor to mailbox: `frame` is a complete DM wire frame (`msg`, `grp`, `sync`, `file` or `link`) from `from`,
    /// addressed to the device `to`.
    Put { to: String, from: Card, frame: serde_json::Value },
    Stored { id: String },
    Refused { id: String, why: String },
    /// Owner device to mailbox: "I am `device`, hand me what you hold for me".
    Pull { device: String },
    Challenge { nonce: String },
    Auth { sig: String },
    Item { id: String, from: Card, frame: serde_json::Value },
    Done { id: String },
    End {},
}

pub fn encode(frame: &MbxFrame) -> R<Vec<u8>> {
    let json = serde_json::to_vec(frame).map_err(|_| "frame_encode")?;
    if json.len() > MAX_MBX_FRAME {
        return Err("frame_too_large");
    }
    let mut out = Vec::with_capacity(4 + json.len());
    out.extend_from_slice(&(json.len() as u32).to_be_bytes());
    out.extend_from_slice(&json);
    Ok(out)
}

pub async fn write<W: AsyncWrite + Unpin>(writer: &mut W, frame: &MbxFrame) -> R<()> {
    let bytes = encode(frame)?;
    writer.write_all(&bytes).await.map_err(|_| "io")?;
    writer.flush().await.map_err(|_| "io")
}

pub async fn read<R_: AsyncRead + Unpin>(reader: &mut R_) -> R<Option<MbxFrame>> {
    let mut header = [0u8; 4];
    match reader.read(&mut header[..1]).await {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(_) => return Err("io"),
    }
    reader.read_exact(&mut header[1..]).await.map_err(|_| "io")?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_MBX_FRAME {
        return Err("frame_too_large");
    }
    let mut buffer = vec![0u8; length];
    reader.read_exact(&mut buffer).await.map_err(|_| "io")?;
    serde_json::from_slice(&buffer).map(Some).map_err(|_| "frame_decode")
}

// ---------------------------------------------------------------------------
// Which frames may be held, and what the mailbox can check about them
// ---------------------------------------------------------------------------

/// The kinds a mailbox accepts. Calls are live signalling and `hello`, `ack`, `read` belong to a connection: none of
/// them is ever held.
const HOLDABLE: [&str; 5] = ["msg", "grp", "sync", "file", "link"];

/// The id of a holdable frame, or `None` when it is not one. The frame must also decode as a real DM frame.
pub fn frame_id(value: &serde_json::Value) -> Option<String> {
    let kind = value.get("t")?.as_str()?;
    if !HOLDABLE.contains(&kind) {
        return None;
    }
    let id = value.get("id")?.as_str()?;
    proto::valid_message_id(id).then(|| id.to_string())
}

fn decode_value(value: &serde_json::Value) -> R<AnyFrame> {
    let bytes = serde_json::to_vec(value).map_err(|_| "frame_decode")?;
    if bytes.len() > MAX_FRAME_JSON {
        return Err("frame_too_large");
    }
    proto::decode_any_frame(&bytes)
}

/// The signature check a mailbox CAN do without opening anything: the frame is signed by `from`'s DM key. It proves who
/// deposited (so a quota can be charged), not what is inside.
pub fn signed_by(from: &str, frame: &AnyFrame, now: i64) -> bool {
    match frame {
        AnyFrame::V1(Frame::Msg { id, ts, ct, nonce, epk, reply_to, sig }) => {
            let sealed = proto::Sealed { ct: ct.clone(), nonce: nonce.clone(), epk: epk.clone() };
            proto::verify_msg(from, id, *ts, &sealed, reply_to.as_deref(), sig, now).is_ok()
        }
        AnyFrame::V2(f @ FrameV2::Grp { .. }) => proto::verify_grp(from, f, now).is_ok(),
        AnyFrame::V2(FrameV2::File { id, ts, ct, nonce, epk, sig }) => domain_ok(Domain::File, from, id, *ts, ct, nonce, epk, sig, now),
        AnyFrame::V2(FrameV2::Sync { id, ts, ct, nonce, epk, sig }) => domain_ok(Domain::Sync, from, id, *ts, ct, nonce, epk, sig, now),
        AnyFrame::V2(FrameV2::Link { id, ts, ct, nonce, epk, sig }) => domain_ok(Domain::Link, from, id, *ts, ct, nonce, epk, sig, now),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn domain_ok(domain: Domain, from: &str, id: &str, ts: i64, ct: &str, nonce: &str, epk: &str, sig: &str, now: i64) -> bool {
    let sealed = proto::Sealed { ct: ct.to_string(), nonce: nonce.to_string(), epk: epk.to_string() };
    proto::verify_domain(domain, from, id, ts, &sealed, sig, now).is_ok()
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_bytes: i64,
    pub ttl_ms: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Self { max_bytes: DEFAULT_MAX_BYTES, ttl_ms: TTL_MS }
    }
}

pub struct MailboxStore {
    conn: Mutex<Connection>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub id: String,
    pub from: Card,
    pub frame: serde_json::Value,
}

fn db<T>(r: rusqlite::Result<T>) -> R<T> {
    r.map_err(|_| "mailbox_store")
}

impl MailboxStore {
    pub fn open(path: &Path) -> R<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| "mailbox_store")?;
        }
        Self::init(db(Connection::open(path))?)
    }

    pub fn open_memory() -> R<Self> {
        Self::init(db(Connection::open_in_memory())?)
    }

    fn init(conn: Connection) -> R<Self> {
        db(conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS held(
               n INTEGER PRIMARY KEY AUTOINCREMENT, to_dev TEXT NOT NULL, id TEXT NOT NULL, from_key TEXT NOT NULL,
               from_card TEXT NOT NULL, frame TEXT NOT NULL, size INTEGER NOT NULL, at INTEGER NOT NULL, UNIQUE(to_dev,id));
             CREATE INDEX IF NOT EXISTS held_to ON held(to_dev, n);
             CREATE TABLE IF NOT EXISTS mbx_meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);",
        ))?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn lock(&self) -> R<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| "mailbox_store")
    }

    pub fn meta_get(&self, k: &str) -> R<Option<String>> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT v FROM mbx_meta WHERE k=?1", params![k], |r| r.get(0)).optional())
    }

    pub fn meta_set(&self, k: &str, v: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("INSERT INTO mbx_meta(k,v) VALUES(?1,?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v", params![k, v]))?;
        Ok(())
    }

    pub fn used_bytes(&self) -> R<i64> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT COALESCE(SUM(size),0) FROM held", [], |r| r.get(0)))
    }

    pub fn count(&self) -> R<i64> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT COUNT(*) FROM held", [], |r| r.get(0)))
    }

    /// Holds a frame. `Ok(false)` when this exact (device, id) is already held (a retry of a deposit whose answer was
    /// lost). Over the total quota, or over one depositor's share, is refused.
    pub fn put(&self, to: &str, from: &Card, frame: &serde_json::Value, now: i64, limits: Limits) -> R<bool> {
        let id = frame_id(frame).ok_or("mailbox_frame")?;
        let json = serde_json::to_string(frame).map_err(|_| "mailbox_frame")?;
        let card = serde_json::to_string(from).map_err(|_| "mailbox_frame")?;
        let size = (json.len() + card.len()) as i64;
        if size as usize > MAX_MBX_FRAME {
            return Err("mailbox_frame");
        }
        // The quota checks and the insert run under one lock and one transaction, so concurrent deposits cannot slip past
        // the total or the per-depositor limit between the check and the write.
        let mut conn = self.lock()?;
        let tx = db(conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate))?;
        let used: i64 = db(tx.query_row("SELECT COALESCE(SUM(size),0) FROM held", [], |r| r.get(0)))?;
        if used + size > limits.max_bytes {
            return Err("mailbox_full");
        }
        let per_sender = (limits.max_bytes / PER_SENDER_SHARE).max(size);
        let theirs: i64 = db(tx.query_row("SELECT COALESCE(SUM(size),0) FROM held WHERE from_key=?1", params![from.dm_key], |r| r.get(0)))?;
        if theirs + size > per_sender {
            return Err("mailbox_sender_full");
        }
        let inserted = db(tx.execute(
            "INSERT OR IGNORE INTO held(to_dev,id,from_key,from_card,frame,size,at) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![to, id, from.dm_key, card, json, size, now],
        ))?;
        db(tx.commit())?;
        Ok(inserted > 0)
    }

    /// The oldest held frames for a device, in arrival order. They stay held until `done`.
    pub fn for_device(&self, to: &str, limit: usize) -> R<Vec<Held>> {
        let rows: Vec<(String, String, String)> = {
            let conn = self.lock()?;
            let mut stmt = db(conn.prepare("SELECT id,from_card,frame FROM held WHERE to_dev=?1 ORDER BY n ASC LIMIT ?2"))?;
            let mapped = db(stmt.query_map(params![to, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        rows.into_iter()
            .map(|(id, card, frame)| {
                Ok(Held { id, from: serde_json::from_str(&card).map_err(|_| "mailbox_store")?, frame: serde_json::from_str(&frame).map_err(|_| "mailbox_store")? })
            })
            .collect()
    }

    /// The device confirmed it stored the frame: it is deleted and never handed over again.
    pub fn done(&self, to: &str, id: &str) -> R<bool> {
        let conn = self.lock()?;
        Ok(db(conn.execute("DELETE FROM held WHERE to_dev=?1 AND id=?2", params![to, id]))? > 0)
    }

    /// Drops everything older than the time limit. Returns how many.
    pub fn purge(&self, now: i64, limits: Limits) -> R<usize> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM held WHERE at <= ?1", params![now - limits.ttl_ms]))
    }

    /// Forgets everything (the owner turned the mailbox off).
    pub fn wipe(&self) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute_batch("PRAGMA secure_delete=ON; DELETE FROM held; DELETE FROM mbx_meta; VACUUM;"))?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The mailbox side of the stream
// ---------------------------------------------------------------------------

pub struct MailboxNode {
    pub store: MailboxStore,
    /// The mailbox device's own key. It owns the onion and authenticates the mailbox; it opens nothing but the sealed
    /// configuration its owner sends it.
    pub key: Arc<DmKey>,
    pub limits: Mutex<Limits>,
    owner: Mutex<Option<Owner>>,
    /// Who besides the owner's own devices may deposit: the owner's pinned contacts and members of the owner's groups.
    /// Pushed by the primary with its card. Empty means nobody: the mailbox fails closed.
    allowed: Mutex<HashSet<String>>,
}

#[derive(Clone)]
struct Owner {
    primary: String,
    /// Device keys of the person (the primary included), the mailbox itself excluded.
    devices: HashSet<String>,
    issued_at: i64,
}

/// At most this many extra depositor keys (the owner's pinned contacts and group member devices) are kept.
pub const MAX_ALLOWED: usize = 500;

impl MailboxNode {
    pub fn new(store: MailboxStore, key: Arc<DmKey>) -> Self {
        let node = Self { store, key, limits: Mutex::new(Limits::default()), owner: Mutex::new(None), allowed: Mutex::new(HashSet::new()) };
        if let Ok(Some(json)) = node.store.meta_get("owner_card") {
            if let Ok(card) = serde_json::from_str::<CardV2>(&json) {
                // The stored card was valid when the primary issued it. It may have expired while the device was off
                // (30 day lifetime), which must not forget who the owner is: a fresh card from the same primary is
                // then accepted, so the mailbox is never bricked.
                let _ = node.set_owner_card(&card, card.issued_at);
            }
        }
        if let Ok(Some(json)) = node.store.meta_get("allowed") {
            if let Ok(keys) = serde_json::from_str::<Vec<String>>(&json) {
                let _ = node.set_allowed(&keys);
            }
        }
        node
    }

    pub fn limits(&self) -> Limits {
        self.limits.lock().map(|l| *l).unwrap_or_default()
    }

    pub fn set_max_bytes(&self, max_bytes: i64) {
        if let Ok(mut limits) = self.limits.lock() {
            limits.max_bytes = max_bytes.max(1024 * 1024);
        }
    }

    /// The person's own-device card, as the primary signed it. Only a newer valid card replaces an earlier one, and a
    /// card for another person is refused once an owner is set.
    pub fn set_owner_card(&self, card: &CardV2, now: i64) -> R<()> {
        proto::validate_card_v2(card, now)?;
        let me = self.key.public_b64();
        let mut slot = self.owner.lock().map_err(|_| "mailbox_owner")?;
        if let Some(owner) = slot.as_ref() {
            if owner.primary != card.primary {
                return Err("mailbox_owner");
            }
            if card.issued_at <= owner.issued_at {
                return Ok(());
            }
        }
        let devices: HashSet<String> = card.devices.iter().filter(|d| d.dm_key != me).map(|d| d.dm_key.clone()).collect();
        *slot = Some(Owner { primary: card.primary.clone(), devices, issued_at: card.issued_at });
        drop(slot);
        let json = serde_json::to_string(card).map_err(|_| "mailbox_owner")?;
        self.store.meta_set("owner_card", &json)
    }

    /// Replaces the list of extra depositor keys (at most `MAX_ALLOWED`).
    pub fn set_allowed(&self, keys: &[String]) -> R<()> {
        if keys.len() > MAX_ALLOWED {
            return Err("mailbox_config");
        }
        let set: HashSet<String> = keys.iter().filter(|k| proto::parse_public(k).is_some()).cloned().collect();
        let json = serde_json::to_string(&set.iter().collect::<Vec<_>>()).map_err(|_| "mailbox_config")?;
        *self.allowed.lock().map_err(|_| "mailbox_owner")? = set;
        self.store.meta_set("allowed", &json)
    }

    fn may_deposit(&self, dm_key: &str) -> bool {
        self.is_owner_device(dm_key) || self.allowed.lock().ok().is_some_and(|a| a.contains(dm_key))
    }

    pub fn owner_primary(&self) -> Option<String> {
        self.owner.lock().ok().and_then(|o| o.as_ref().map(|o| o.primary.clone()))
    }

    fn is_owner_device(&self, dm_key: &str) -> bool {
        self.owner.lock().ok().is_some_and(|o| o.as_ref().is_some_and(|o| o.devices.contains(dm_key)))
    }

    /// A frame for the mailbox itself: the owner's sealed configuration (a fresh own-device card). Nothing else is ever
    /// opened here.
    fn take_config(&self, from: &Card, frame: &serde_json::Value, now: i64) -> R<()> {
        let AnyFrame::V2(frame @ FrameV2::Sync { .. }) = decode_value(frame)? else { return Err("mailbox_config") };
        let owner = self.owner_primary().ok_or("mailbox_owner")?;
        if from.dm_key != owner {
            return Err("mailbox_config");
        }
        let (_, body) = proto::open_sealed_frame(&self.key, &from.dm_key, &frame, now)?;
        let value: serde_json::Value = serde_json::from_str(&body).map_err(|_| "mailbox_config")?;
        if value.get("k").and_then(|k| k.as_str()) != Some("card") {
            return Err("mailbox_config");
        }
        let card: CardV2 = serde_json::from_value(value.get("card").cloned().ok_or("mailbox_config")?).map_err(|_| "mailbox_config")?;
        self.set_owner_card(&card, now)?;
        if let Some(list) = value.get("allow") {
            let keys: Vec<String> = serde_json::from_value(list.clone()).map_err(|_| "mailbox_config")?;
            self.set_allowed(&keys)?;
        }
        Ok(())
    }

    /// Handles one `put`. Returns the answer to send.
    pub(crate) fn on_put(&self, to: &str, from: &Card, frame: &serde_json::Value, now: i64) -> MbxFrame {
        let id = frame_id(frame).unwrap_or_default();
        let refuse = |why: &str| MbxFrame::Refused { id: id.clone(), why: why.to_string() };
        if id.is_empty() {
            return refuse("mailbox_frame");
        }
        if proto::validate_card(from, now).is_err() {
            return refuse("mailbox_card");
        }
        let Ok(parsed) = decode_value(frame) else { return refuse("mailbox_frame") };
        if !signed_by(&from.dm_key, &parsed, now) {
            return refuse("mailbox_signature");
        }
        if to == self.key.public_b64() {
            return match self.take_config(from, frame, now) {
                Ok(()) => MbxFrame::Stored { id },
                Err(why) => refuse(why),
            };
        }
        // Only frames for a device of the owner are held. Everybody else's mail is none of this device's business.
        if !self.is_owner_device(to) {
            return refuse("mailbox_not_owner");
        }
        // Only the owner's own devices, the owner's pinned contacts and members of the owner's groups may deposit.
        // A stranger with a self-made card gets nothing, so throwaway keys cannot fill the mailbox.
        if !self.may_deposit(&from.dm_key) {
            return refuse("mailbox_depositor");
        }
        match self.store.put(to, from, frame, now, self.limits()) {
            Ok(_) => MbxFrame::Stored { id },
            Err(why) => refuse(why),
        }
    }

    /// Serves one connection: any number of `put`s from a depositor, or one `pull` by an owner device.
    pub async fn serve<S: AsyncRead + AsyncWrite + Unpin + Send>(&self, stream: S) {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let _ = self.store.purge(proto::now_ms(), self.limits());
        let mut puts = 0usize;
        loop {
            let frame = match tokio::time::timeout(IO_TIMEOUT, read(&mut reader)).await {
                Ok(Ok(Some(frame))) => frame,
                _ => return,
            };
            match frame {
                MbxFrame::Put { to, from, frame } => {
                    puts += 1;
                    if puts > MAX_PUTS_PER_CONNECTION {
                        return;
                    }
                    let answer = self.on_put(&to, &from, &frame, proto::now_ms());
                    if write(&mut writer, &answer).await.is_err() {
                        return;
                    }
                }
                MbxFrame::Pull { device } => {
                    self.serve_pull(&mut reader, &mut writer, &device).await;
                    return;
                }
                _ => return,
            }
        }
    }

    async fn serve_pull<Rd: AsyncRead + Unpin, Wr: AsyncWrite + Unpin>(&self, reader: &mut Rd, writer: &mut Wr, device: &str) {
        // Unknown devices get no answer at all, so a stranger cannot tell what this mailbox belongs to.
        if !self.is_owner_device(device) {
            return;
        }
        let mut nonce = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
        let nonce = B64.encode(nonce);
        if write(writer, &MbxFrame::Challenge { nonce: nonce.clone() }).await.is_err() {
            return;
        }
        let Ok(Ok(Some(MbxFrame::Auth { sig }))) = tokio::time::timeout(IO_TIMEOUT, read(reader)).await else { return };
        if !proto::verify_sig(device, pull_message(&self.key.public_b64(), device, &nonce).as_bytes(), &sig) {
            return;
        }
        let held = match self.store.for_device(device, MAX_ITEMS_PER_PULL) {
            Ok(held) => held,
            Err(_) => return,
        };
        for item in held {
            if write(writer, &MbxFrame::Item { id: item.id.clone(), from: item.from, frame: item.frame }).await.is_err() {
                return;
            }
            // The frame is deleted only after the device says it stored it. A broken connection leaves it held.
            match tokio::time::timeout(IO_TIMEOUT, read(reader)).await {
                Ok(Ok(Some(MbxFrame::Done { id }))) if id == item.id => {
                    let _ = self.store.done(device, &id);
                }
                _ => return,
            }
        }
        let _ = write(writer, &MbxFrame::End {}).await;
    }
}

fn pull_message(mailbox: &str, device: &str, nonce: &str) -> String {
    format!("{PULL_DOMAIN}\n{mailbox}\n{device}\n{nonce}")
}

// ---------------------------------------------------------------------------
// The client side: depositing and collecting
// ---------------------------------------------------------------------------

/// Deposits frames for `to` at a mailbox. `Ok` holds the ids the mailbox confirmed it holds; a refused or unanswered
/// frame is not in the list and stays with the sender.
pub async fn deposit<S: AsyncRead + AsyncWrite + Unpin + Send>(stream: S, to: &str, from: &Card, frames: &[serde_json::Value]) -> Vec<String> {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut stored = Vec::new();
    for frame in frames.iter().take(MAX_PUTS_PER_CONNECTION) {
        let Some(id) = frame_id(frame) else { continue };
        if write(&mut writer, &MbxFrame::Put { to: to.to_string(), from: from.clone(), frame: frame.clone() }).await.is_err() {
            break;
        }
        match tokio::time::timeout(IO_TIMEOUT, read(&mut reader)).await {
            Ok(Ok(Some(MbxFrame::Stored { id: got }))) if got == id => stored.push(id),
            Ok(Ok(Some(MbxFrame::Refused { .. }))) => {}
            _ => break,
        }
    }
    stored
}

/// An owner device collects what the mailbox holds for it. Every item goes to `handle`, which must return `true` once it
/// has stored the frame; only then is the item confirmed (and so deleted at the mailbox). Returns how many were handed
/// over and confirmed.
pub async fn collect<S, F>(stream: S, key: &DmKey, mailbox_key: &str, mut handle: F) -> usize
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
    F: FnMut(&Card, &serde_json::Value) -> bool,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let me = key.public_b64();
    if write(&mut writer, &MbxFrame::Pull { device: me.clone() }).await.is_err() {
        return 0;
    }
    let Ok(Ok(Some(MbxFrame::Challenge { nonce }))) = tokio::time::timeout(IO_TIMEOUT, read(&mut reader)).await else { return 0 };
    let sig = key.sign(pull_message(mailbox_key, &me, &nonce).as_bytes());
    if write(&mut writer, &MbxFrame::Auth { sig }).await.is_err() {
        return 0;
    }
    let mut handed = 0;
    loop {
        match tokio::time::timeout(IO_TIMEOUT, read(&mut reader)).await {
            Ok(Ok(Some(MbxFrame::Item { id, from, frame }))) => {
                if frame_id(&frame).as_deref() != Some(id.as_str()) || !handle(&from, &frame) {
                    return handed;
                }
                if write(&mut writer, &MbxFrame::Done { id }).await.is_err() {
                    return handed;
                }
                handed += 1;
            }
            _ => return handed,
        }
    }
}

/// The sealed configuration frame that tells the mailbox the owner's current own-device card. The sender is the
/// primary; the body is sealed to the mailbox's encryption key.
pub fn config_frame(primary: &DmKey, mailbox_key: &str, mailbox_enc: &str, card: &CardV2, now: i64) -> R<serde_json::Value> {
    config_frame_with(primary, mailbox_key, mailbox_enc, card, None, now)
}

/// The same, with the list of extra depositors (replaces the mailbox's list; `None` leaves it as it was).
pub fn config_frame_with(primary: &DmKey, mailbox_key: &str, mailbox_enc: &str, card: &CardV2, allow: Option<&[String]>, now: i64) -> R<serde_json::Value> {
    let mut value = serde_json::json!({ "k": "card", "card": card });
    if let Some(allow) = allow {
        value["allow"] = serde_json::json!(allow);
    }
    let body = value.to_string();
    let frame = proto::make_sealed_frame(Domain::Sync, primary, mailbox_key, mailbox_enc, &proto::new_message_id(), now, &body)?;
    serde_json::to_value(frame).map_err(|_| "mailbox_config")
}

#[cfg(test)]
mod dm_mailbox_unit_tests {
    use super::*;

    #[test]
    fn dm_mailbox_holds_only_listed_kinds() {
        let id = proto::new_message_id();
        for kind in ["msg", "grp", "sync", "file", "link"] {
            assert_eq!(frame_id(&serde_json::json!({ "t": kind, "id": id })), Some(id.clone()));
        }
        for kind in ["call", "hello", "ack", "read", "zap"] {
            assert_eq!(frame_id(&serde_json::json!({ "t": kind, "id": id })), None);
        }
        assert_eq!(frame_id(&serde_json::json!({ "t": "msg", "id": "short" })), None);
    }

    #[test]
    fn dm_mailbox_store_dedupes_and_hands_over_once() {
        let store = MailboxStore::open_memory().unwrap();
        let key = DmKey::from_seed(&[3; 32]);
        let card = proto::make_card(&key, None, proto::now_ms(), 60_000);
        let id = proto::new_message_id();
        let frame = serde_json::json!({ "t": "msg", "id": id });
        let limits = Limits::default();
        assert!(store.put("dev", &card, &frame, 10, limits).unwrap());
        assert!(!store.put("dev", &card, &frame, 11, limits).unwrap());
        assert_eq!(store.for_device("dev", 10).unwrap().len(), 1);
        assert_eq!(store.for_device("other", 10).unwrap().len(), 0);
        assert!(store.done("dev", &id).unwrap());
        assert!(!store.done("dev", &id).unwrap());
        assert_eq!(store.for_device("dev", 10).unwrap().len(), 0);
    }

    #[test]
    fn dm_mailbox_quota_and_ttl() {
        let store = MailboxStore::open_memory().unwrap();
        let key = DmKey::from_seed(&[4; 32]);
        let other = DmKey::from_seed(&[5; 32]);
        let card = proto::make_card(&key, None, proto::now_ms(), 60_000);
        let other_card = proto::make_card(&other, None, proto::now_ms(), 60_000);
        let one = |n: u8| serde_json::json!({ "t": "msg", "id": format!("{n:032x}"), "pad": "x".repeat(1000) });
        let size = serde_json::to_string(&one(1)).unwrap().len() as i64 + serde_json::to_string(&card).unwrap().len() as i64;
        // room for a few frames in total, a tenth of it per depositor
        let limits = Limits { max_bytes: size * 20, ttl_ms: 1000 };
        assert!(store.put("dev", &card, &one(1), 10, limits).unwrap());
        assert!(store.put("dev", &card, &one(2), 10, limits).unwrap());
        assert_eq!(store.put("dev", &card, &one(3), 10, limits), Err("mailbox_sender_full"));
        // another depositor still has its own share
        assert!(store.put("dev", &other_card, &one(4), 10, limits).unwrap());
        let tiny = Limits { max_bytes: size, ttl_ms: 1000 };
        assert_eq!(store.put("dev", &other_card, &one(5), 10, tiny), Err("mailbox_full"));
        // time limit
        assert_eq!(store.purge(10 + 999, limits).unwrap(), 0);
        assert_eq!(store.purge(10 + 1000, limits).unwrap(), 3);
        assert_eq!(store.count().unwrap(), 0);
    }
}
