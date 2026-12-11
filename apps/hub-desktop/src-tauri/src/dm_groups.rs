//! Groups and channels of Hub Desktop, the part between the MLS core (`mls_group.rs`, lane L1) and the DM stream
//! (`dm_p2p_net.rs`, lane L3): which devices a frame goes to, what is kept on this device, how a person is invited,
//! when a commit is applied, and the retry queue for group and own-device frames.
//!
//! Everything here is synchronous and runs without a network, so it is tested end to end in process. The transport
//! (Tor streams, the mailbox) lives in `dm_p2p_net.rs` and `dm_mailbox.rs` and only moves the frames this module
//! produces (`out_due`) and hands the frames it receives to `on_grp`.
//!
//! Rules kept here:
//! - A group message goes to every DEVICE (leaf) of every member, one frame per device, from the sender's device key.
//!   The frame is retried per device with the same schedule as a 1:1 message, for 30 days.
//! - The `gid` of a `grp` frame is `gref`, 24 bytes of SHA-256 over the MLS group id, base64url (32 characters). The
//!   MLS id itself is 68 characters or more and does not fit the 64 of `dm_p2p_proto::valid_group_id`.
//! - A welcome is joined only for a group this device asked for: a key package of this device was handed out for that
//!   `gref` to that admin device (`gexpect`). Nobody can add a device to a group it never offered a key package for.
//! - Commits are applied after `SETTLE_DELAY_MS`, so that two commits at one epoch are both seen and the lower hash wins
//!   everywhere (L1). A commit this device made is applied the same way.
//! - Message bodies and group names are encrypted at rest under the DM store key. Nothing here logs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine as _;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::dm_p2p_proto::{self as proto, CardV2, DmKey, FrameV2};
use crate::mls_group::{self as mls, FrameKind, FrameOutcome, Kind, MlsDevice, MlsError, Received, Settled};

type R<T> = Result<T, &'static str>;

/// A commit is applied this long after it was seen or made.
pub const SETTLE_DELAY_MS: i64 = 8_000;
/// Link-domain frames (key package exchange) are only valid for ten minutes at the receiver, so they are retried for less.
pub const LINK_ROW_LIFETIME_MS: i64 = 8 * 60 * 1000;
pub const MAX_NAME_CHARS: usize = 100;
/// Key packages a device keeps in its person's primary for the primary to hand out for it.
pub const KP_BATCH: usize = 5;
const KP_CACHE_MAX: i64 = 10;
const MAX_KPS_PER_INVITE: usize = 10;
const EXPECT_LIFETIME_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const PEND_LIFETIME_MS: i64 = 60 * 60 * 1000;
const SEEN_LIFETIME_MS: i64 = 40 * 24 * 60 * 60 * 1000;

/// Prefix of a group message body that carries a file manifest or piece instead of text. It starts with a control
/// character, so an older receiver (which shows only valid text) drops it.
pub const FILE_MAGIC: &[u8] = b"\x01HFILE1\n";

#[path = "dm_groups_ext.rs"]
mod ext;
pub use ext::RelaySettings;

pub fn gref_of(gid: &[u8]) -> String {
    B64.encode(&Sha256::digest(gid)[..24])
}

fn code(e: &MlsError) -> &'static str {
    match e {
        MlsError::UnknownGroup => "group_unknown",
        MlsError::WrongGroup => "group_wrong",
        MlsError::WrongEpoch { .. } => "group_epoch",
        MlsError::Stale => "group_stale",
        MlsError::NotAdmin => "group_not_admin",
        MlsError::NotWriter => "group_not_writer",
        MlsError::LimitExceeded(_) => "group_limit",
        MlsError::DuplicateDevice => "group_duplicate",
        MlsError::OwnerRemoved => "group_owner",
        MlsError::BadCredential => "group_credential",
        MlsError::BadGroupId => "group_id",
        MlsError::ForbiddenProposal => "group_forbidden",
        MlsError::PendingCommit => "group_pending",
        MlsError::NothingToCommit => "group_nothing",
        MlsError::TooLarge => "group_too_large",
        MlsError::OwnMessage => "group_own",
        MlsError::Malformed(_) => "group_malformed",
        MlsError::Mls(_) => "group_mls",
        MlsError::Store(_) => "group_store",
    }
}

fn dev_b64(dev: &[u8; 32]) -> String {
    B64.encode(dev)
}

fn key32(b64: &str) -> R<[u8; 32]> {
    proto::decode32(b64).ok_or("bad_key")
}

// ---------------------------------------------------------------------------
// Control bodies
// ---------------------------------------------------------------------------

/// Person to person, in a sealed `link` frame (online only, never stored): the group invitation handshake.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "c", rename_all = "lowercase", deny_unknown_fields)]
pub enum Ctl {
    /// An admin device asks an accepted contact for key packages so it can add them to group `g`.
    KpReq { g: String, n: String, kind: String },
    /// The answer: one key package per device the person offers.
    Kp { g: String, kps: Vec<String> },
}

/// Between a person's own devices, in a sealed `sync` frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase", deny_unknown_fields)]
pub enum SyncBody {
    /// The primary forwards a 1:1 message it received.
    Fwd {
        peer: String,
        /// The peer's own card (the sibling pins the peer from it), and whether the primary has accepted the peer.
        card: proto::Card,
        ok: bool,
        id: String,
        ts: i64,
        body: String,
        #[serde(default, rename = "replyTo", skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
    },
    /// The primary gives a new device its MLS certificate (the person key vouches for the device key).
    Cert { cert: String },
    /// A device gives its primary key packages to hand out for it.
    Kps { kps: Vec<String> },
    /// The primary asks a device for more key packages.
    Kpask { n: u8 },
    /// The primary tells a device a welcome for group `g` from device `by` is expected (a key package of this device was
    /// handed out for it).
    Expect { g: String, n: String, kind: String, by: String },
    /// The primary's current own-device card.
    Card { card: CardV2 },
    /// A linked device asks its primary to send a 1:1 message in the person's name (peers only ever talk to the primary).
    Out {
        peer: String,
        id: String,
        ts: i64,
        body: String,
        #[serde(default, rename = "replyTo", skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
    },
}

pub fn seal_sync(sender: &DmKey, recipient_dm_key: &str, recipient_enc: &str, body: &SyncBody, now: i64) -> R<FrameV2> {
    let json = serde_json::to_string(body).map_err(|_| "sync_format")?;
    proto::make_sealed_frame(proto::Domain::Sync, sender, recipient_dm_key, recipient_enc, &proto::new_message_id(), now, &json)
}

pub fn open_sync(recipient: &DmKey, sender_dm_key: &str, frame: &FrameV2, now: i64) -> R<SyncBody> {
    if !matches!(frame, FrameV2::Sync { .. }) {
        return Err("sync_frame");
    }
    let (_, body) = proto::open_sealed_frame(recipient, sender_dm_key, frame, now)?;
    serde_json::from_str(&body).map_err(|_| "sync_format")
}

pub fn seal_ctl(sender: &DmKey, recipient_dm_key: &str, recipient_enc: &str, body: &Ctl, now: i64) -> R<FrameV2> {
    let json = serde_json::to_string(body).map_err(|_| "ctl_format")?;
    proto::make_sealed_frame(proto::Domain::Link, sender, recipient_dm_key, recipient_enc, &proto::new_message_id(), now, &json)
}

pub fn open_ctl(recipient: &DmKey, sender_dm_key: &str, frame: &FrameV2, now: i64) -> R<Ctl> {
    let (_, body) = proto::open_sealed_frame(recipient, sender_dm_key, frame, now)?;
    serde_json::from_str(&body).map_err(|_| "ctl_format")
}

// ---------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupInfo {
    pub gref: String,
    pub name: String,
    pub kind: String,
    pub admin: bool,
    pub owner: bool,
    pub people: usize,
    pub devices: usize,
    pub last_text: String,
    pub last_at: i64,
    pub unread: i64,
    pub leaving: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupMessage {
    pub id: String,
    pub mine: bool,
    pub person: String,
    pub device: String,
    pub ts: i64,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberView {
    pub person: String,
    pub devices: usize,
    pub admin: bool,
    pub owner: bool,
    pub me: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupEvent {
    Message { gref: String, id: String },
    Changed { gref: String },
    Left { gref: String },
    /// A manifest or piece of a file sent to the group (`body` is the `FileBody` JSON), from `person`.
    File { gref: String, person: String, body: String },
}

/// What the stream does with a received `grp` frame.
pub struct Handled {
    /// Acknowledge it, so the sender stops retrying. `false` only for what may become readable later (a commit that has
    /// not arrived yet).
    pub ack: bool,
    pub events: Vec<GroupEvent>,
}

#[derive(Clone, Debug)]
pub struct OutRow {
    pub id: String,
    pub dest: String,
    pub kind: String,
    pub frame: String,
    pub attempts: u32,
    pub created_at: i64,
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

pub struct GroupStore {
    conn: Mutex<Connection>,
    key: [u8; 32],
}

fn db<T>(r: rusqlite::Result<T>) -> R<T> {
    r.map_err(|_| "group_store")
}

struct GroupRow {
    gref: String,
    gid: Vec<u8>,
    name: String,
    kind: String,
    leaving: bool,
}

impl GroupStore {
    pub fn open(path: &Path, key: [u8; 32]) -> R<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| "group_store")?;
        }
        Self::init(db(Connection::open(path))?, key)
    }

    pub fn open_memory(key: [u8; 32]) -> R<Self> {
        Self::init(db(Connection::open_in_memory())?, key)
    }

    fn init(conn: Connection, key: [u8; 32]) -> R<Self> {
        db(conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS groups(
               gref TEXT PRIMARY KEY, gid BLOB NOT NULL, name BLOB NOT NULL, kind TEXT NOT NULL,
               created_at INTEGER NOT NULL, leaving INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS gmsgs(
               id TEXT NOT NULL, gref TEXT NOT NULL, person TEXT NOT NULL, device TEXT NOT NULL, mine INTEGER NOT NULL,
               ts INTEGER NOT NULL, body BLOB NOT NULL, unread INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(gref,id));
             CREATE INDEX IF NOT EXISTS gmsgs_g ON gmsgs(gref, ts);
             CREATE TABLE IF NOT EXISTS gout(
               id TEXT NOT NULL, dest TEXT NOT NULL, kind TEXT NOT NULL, frame TEXT NOT NULL,
               attempts INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY(id,dest));
             CREATE TABLE IF NOT EXISTS gseen(id TEXT PRIMARY KEY, seen_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS gexpect(
               gref TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL, asked_by TEXT NOT NULL, at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS gpend(gref TEXT NOT NULL, person TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY(gref,person));
             CREATE TABLE IF NOT EXISTS gsettle(gref TEXT PRIMARY KEY, due INTEGER NOT NULL, pre TEXT);
             CREATE TABLE IF NOT EXISTS kpcache(n INTEGER PRIMARY KEY AUTOINCREMENT, dm_key TEXT NOT NULL, kp BLOB NOT NULL);",
        ))?;
        ext::init_tables(&conn)?;
        Ok(Self { conn: Mutex::new(conn), key })
    }

    fn lock(&self) -> R<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| "group_store")
    }

    fn seal(&self, aad: &str, plain: &str) -> R<Vec<u8>> {
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|_| "group_store")?;
        let mut nonce = [0u8; 12];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
        let sealed = cipher.encrypt(Nonce::from_slice(&nonce), Payload { msg: plain.as_bytes(), aad: aad.as_bytes() }).map_err(|_| "group_store")?;
        let mut out = nonce.to_vec();
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    fn open_sealed(&self, aad: &str, blob: &[u8]) -> R<String> {
        if blob.len() < 12 + 16 {
            return Err("group_store");
        }
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|_| "group_store")?;
        let plain = cipher.decrypt(Nonce::from_slice(&blob[..12]), Payload { msg: &blob[12..], aad: aad.as_bytes() }).map_err(|_| "group_store")?;
        String::from_utf8(plain).map_err(|_| "group_store")
    }

    // ---- groups ----

    fn group_put(&self, gref: &str, gid: &[u8], name: &str, kind: &str, now: i64) -> R<()> {
        let blob = self.seal(&format!("gname|{gref}"), name)?;
        let conn = self.lock()?;
        db(conn.execute(
            "INSERT INTO groups(gref,gid,name,kind,created_at) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(gref) DO NOTHING",
            params![gref, gid, blob, kind, now],
        ))?;
        Ok(())
    }

    fn group_get(&self, gref: &str) -> R<Option<GroupRow>> {
        let raw: Option<(String, Vec<u8>, Vec<u8>, String, i64)> = {
            let conn = self.lock()?;
            db(conn
                .query_row("SELECT gref,gid,name,kind,leaving FROM groups WHERE gref=?1", params![gref], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
                .optional())?
        };
        raw.map(|(gref, gid, blob, kind, leaving)| {
            let name = self.open_sealed(&format!("gname|{gref}"), &blob)?;
            Ok(GroupRow { gref, gid, name, kind, leaving: leaving != 0 })
        })
        .transpose()
    }

    fn group_all(&self) -> R<Vec<GroupRow>> {
        let refs: Vec<String> = {
            let conn = self.lock()?;
            let mut stmt = db(conn.prepare("SELECT gref FROM groups ORDER BY created_at"))?;
            let mapped = db(stmt.query_map([], |r| r.get(0)))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        let mut out = Vec::new();
        for gref in refs {
            if let Some(row) = self.group_get(&gref)? {
                out.push(row);
            }
        }
        Ok(out)
    }

    fn group_delete(&self, gref: &str) -> R<()> {
        let conn = self.lock()?;
        for sql in [
            "DELETE FROM groups WHERE gref=?1",
            "DELETE FROM gmsgs WHERE gref=?1",
            "DELETE FROM gsettle WHERE gref=?1",
            "DELETE FROM gpend WHERE gref=?1",
            "DELETE FROM gexpect WHERE gref=?1",
            "DELETE FROM gheld WHERE gref=?1",
            "DELETE FROM gfrag WHERE gref=?1",
            "DELETE FROM grelay WHERE gref=?1",
        ] {
            db(conn.execute(sql, params![gref]))?;
        }
        Ok(())
    }

    fn set_leaving(&self, gref: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("UPDATE groups SET leaving=1 WHERE gref=?1", params![gref]))?;
        Ok(())
    }

    // ---- messages ----

    #[allow(clippy::too_many_arguments)]
    fn msg_put(&self, id: &str, gref: &str, person: &str, device: &str, mine: bool, ts: i64, body: &str, unread: bool) -> R<bool> {
        let blob = self.seal(&format!("gmsg|{gref}|{id}"), body)?;
        let conn = self.lock()?;
        Ok(db(conn.execute(
            "INSERT OR IGNORE INTO gmsgs(id,gref,person,device,mine,ts,body,unread) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![id, gref, person, device, mine as i64, ts, blob, unread as i64],
        ))? > 0)
    }

    pub fn thread(&self, gref: &str, before: Option<i64>, limit: usize) -> R<Vec<GroupMessage>> {
        let limit = limit.clamp(1, 200) as i64;
        let rows: Vec<(String, i64, String, String, i64, Vec<u8>)> = {
            let conn = self.lock()?;
            let mut stmt = db(conn.prepare("SELECT id,mine,person,device,ts,body FROM gmsgs WHERE gref=?1 AND ts < ?2 ORDER BY ts DESC, id DESC LIMIT ?3"))?;
            let mapped = db(stmt.query_map(params![gref, before.unwrap_or(i64::MAX), limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        let mut out = Vec::with_capacity(rows.len());
        for (id, mine, person, device, ts, blob) in rows.into_iter().rev() {
            let body = self.open_sealed(&format!("gmsg|{gref}|{id}"), &blob)?;
            out.push(GroupMessage { id, mine: mine != 0, person, device, ts, body });
        }
        Ok(out)
    }

    fn last_and_unread(&self, gref: &str) -> R<(String, i64, i64)> {
        let (last, unread) = {
            let conn = self.lock()?;
            let last: Option<(String, i64, Vec<u8>)> = db(conn
                .query_row("SELECT id,ts,body FROM gmsgs WHERE gref=?1 ORDER BY ts DESC, id DESC LIMIT 1", params![gref], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional())?;
            let unread: i64 = db(conn.query_row("SELECT COUNT(*) FROM gmsgs WHERE gref=?1 AND unread=1", params![gref], |r| r.get(0)))?;
            (last, unread)
        };
        Ok(match last {
            Some((id, ts, blob)) => (self.open_sealed(&format!("gmsg|{gref}|{id}"), &blob)?, ts, unread),
            None => (String::new(), 0, unread),
        })
    }

    pub fn mark_read(&self, gref: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("UPDATE gmsgs SET unread=0 WHERE gref=?1", params![gref]))?;
        Ok(())
    }

    // ---- seen frames ----

    /// `true` the first time a frame id is seen.
    fn seen_insert(&self, id: &str, now: i64) -> R<bool> {
        let conn = self.lock()?;
        Ok(db(conn.execute("INSERT OR IGNORE INTO gseen(id,seen_at) VALUES(?1,?2)", params![id, now]))? > 0)
    }

    fn seen_remove(&self, id: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM gseen WHERE id=?1", params![id]))?;
        Ok(())
    }

    // ---- invitations ----

    fn expect_put(&self, gref: &str, name: &str, kind: &str, asked_by: &str, now: i64) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute(
            "INSERT INTO gexpect(gref,name,kind,asked_by,at) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(gref) DO UPDATE SET name=excluded.name, kind=excluded.kind, asked_by=excluded.asked_by, at=excluded.at",
            params![gref, name, kind, asked_by, now],
        ))?;
        Ok(())
    }

    fn expect_get(&self, gref: &str, now: i64) -> R<Option<(String, String, String)>> {
        let conn = self.lock()?;
        db(conn
            .query_row("SELECT name,kind,asked_by FROM gexpect WHERE gref=?1 AND at > ?2", params![gref, now - EXPECT_LIFETIME_MS], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional())
    }

    fn expect_delete(&self, gref: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM gexpect WHERE gref=?1", params![gref]))?;
        Ok(())
    }

    fn pend_put(&self, gref: &str, person: &str, now: i64) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("INSERT INTO gpend(gref,person,at) VALUES(?1,?2,?3) ON CONFLICT(gref,person) DO UPDATE SET at=excluded.at", params![gref, person, now]))?;
        Ok(())
    }

    fn pend_take(&self, gref: &str, person: &str, now: i64) -> R<bool> {
        let conn = self.lock()?;
        Ok(db(conn.execute("DELETE FROM gpend WHERE gref=?1 AND person=?2 AND at > ?3", params![gref, person, now - PEND_LIFETIME_MS]))? > 0)
    }

    // ---- settle schedule ----

    fn settle_schedule(&self, gref: &str, due: i64, pre: Option<&[String]>) -> R<()> {
        let pre = pre.map(|p| serde_json::to_string(p).unwrap_or_default());
        let conn = self.lock()?;
        db(conn.execute(
            "INSERT INTO gsettle(gref,due,pre) VALUES(?1,?2,?3)
             ON CONFLICT(gref) DO UPDATE SET due=MIN(due, excluded.due), pre=COALESCE(pre, excluded.pre)",
            params![gref, due, pre],
        ))?;
        Ok(())
    }

    fn settle_due(&self, now: i64) -> R<Vec<(String, Option<Vec<String>>)>> {
        let rows: Vec<(String, Option<String>)> = {
            let conn = self.lock()?;
            let mut stmt = db(conn.prepare("SELECT gref,pre FROM gsettle WHERE due<=?1"))?;
            let mapped = db(stmt.query_map(params![now], |r| Ok((r.get(0)?, r.get(1)?))))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        Ok(rows.into_iter().map(|(g, pre)| (g, pre.and_then(|p| serde_json::from_str(&p).ok()))).collect())
    }

    fn settle_done(&self, gref: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM gsettle WHERE gref=?1", params![gref]))?;
        Ok(())
    }

    // ---- key package cache (primary side) ----

    pub fn kp_cache_put(&self, dm_key: &str, kps: &[Vec<u8>]) -> R<()> {
        let conn = self.lock()?;
        for kp in kps {
            db(conn.execute("INSERT INTO kpcache(dm_key,kp) VALUES(?1,?2)", params![dm_key, kp]))?;
        }
        db(conn.execute(
            "DELETE FROM kpcache WHERE dm_key=?1 AND n NOT IN (SELECT n FROM kpcache WHERE dm_key=?1 ORDER BY n DESC LIMIT ?2)",
            params![dm_key, KP_CACHE_MAX],
        ))?;
        Ok(())
    }

    /// One cached key package for each of `devices` that has one. Each is removed: a key package is used once.
    pub fn kp_cache_take(&self, devices: &[String]) -> R<Vec<(String, Vec<u8>)>> {
        let conn = self.lock()?;
        let mut out = Vec::new();
        for device in devices {
            let row: Option<(i64, Vec<u8>)> = db(conn.query_row("SELECT n,kp FROM kpcache WHERE dm_key=?1 ORDER BY n ASC LIMIT 1", params![device], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
            if let Some((n, kp)) = row {
                db(conn.execute("DELETE FROM kpcache WHERE n=?1", params![n]))?;
                out.push((device.clone(), kp));
            }
        }
        Ok(out)
    }

    pub fn kp_cache_count(&self, dm_key: &str) -> R<i64> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT COUNT(*) FROM kpcache WHERE dm_key=?1", params![dm_key], |r| r.get(0)))
    }

    pub fn kp_cache_drop_device(&self, dm_key: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM kpcache WHERE dm_key=?1", params![dm_key]))?;
        Ok(())
    }

    // ---- outbox for group, sync and link frames ----

    pub fn out_put(&self, id: &str, dest: &str, kind: &str, frame: &str, now: i64) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("INSERT OR IGNORE INTO gout(id,dest,kind,frame,attempts,next_at,created_at) VALUES(?1,?2,?3,?4,0,?5,?5)", params![id, dest, kind, frame, now]))?;
        Ok(())
    }

    pub fn out_due(&self, now: i64, limit: usize) -> R<Vec<OutRow>> {
        let conn = self.lock()?;
        let mut stmt = db(conn.prepare("SELECT id,dest,kind,frame,attempts,created_at FROM gout WHERE next_at<=?1 ORDER BY created_at ASC LIMIT ?2"))?;
        let mapped = db(stmt.query_map(params![now, limit as i64], |r| {
            Ok(OutRow { id: r.get(0)?, dest: r.get(1)?, kind: r.get(2)?, frame: r.get(3)?, attempts: r.get(4)?, created_at: r.get(5)? })
        }))?;
        db(mapped.collect::<rusqlite::Result<Vec<_>>>())
    }

    pub fn out_done(&self, id: &str, dest: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM gout WHERE id=?1 AND dest=?2", params![id, dest]))?;
        Ok(())
    }

    pub fn out_failed(&self, id: &str, dest: &str, now: i64, delay_ms: i64) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("UPDATE gout SET attempts=attempts+1, next_at=?3 WHERE id=?1 AND dest=?2", params![id, dest, now + delay_ms]))?;
        Ok(())
    }

    pub fn out_count(&self) -> R<i64> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT COUNT(*) FROM gout", [], |r| r.get(0)))
    }

    /// A destination that no longer exists (a removed device, a left group) must not keep rows alive.
    pub fn out_drop_dest(&self, dest: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM gout WHERE dest=?1", params![dest]))?;
        Ok(())
    }

    fn out_expire(&self, now: i64) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM gout WHERE kind='link' AND created_at<=?1", params![now - LINK_ROW_LIFETIME_MS]))?;
        db(conn.execute("DELETE FROM gout WHERE created_at<=?1", params![now - proto::OUTBOX_GIVE_UP_MS]))?;
        db(conn.execute("DELETE FROM gseen WHERE seen_at<=?1", params![now - SEEN_LIFETIME_MS]))?;
        db(conn.execute("DELETE FROM gexpect WHERE at<=?1", params![now - EXPECT_LIFETIME_MS]))?;
        db(conn.execute("DELETE FROM gpend WHERE at<=?1", params![now - PEND_LIFETIME_MS]))?;
        Ok(())
    }

    fn wipe(&self) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute_batch(
            "DELETE FROM groups; DELETE FROM gmsgs; DELETE FROM gout; DELETE FROM gseen; DELETE FROM gexpect; DELETE FROM gpend; DELETE FROM gsettle; DELETE FROM kpcache; DELETE FROM gheld; DELETE FROM gfrag; DELETE FROM grelay;",
        ))
    }
}

// ---------------------------------------------------------------------------
// The engine
// ---------------------------------------------------------------------------

pub struct Persist {
    pub path: PathBuf,
    pub key: [u8; 32],
}

pub struct Groups {
    key: Arc<DmKey>,
    mls: Mutex<Option<MlsDevice>>,
    pub db: GroupStore,
    persist: Option<Persist>,
    /// Zero in tests, `SETTLE_DELAY_MS` in the app.
    pub settle_delay_ms: i64,
    /// Plaintexts of group messages that were decrypted, keyed by the hash of the MLS bytes, for an hour. A relaying
    /// member can wrap somebody's MLS bytes in a frame with another id; the genuine frame (the same bytes) must still be
    /// readable afterwards, because decrypting consumes the key.
    plain: Mutex<std::collections::HashMap<[u8; 32], PlainEntry>>,
}

type PlainEntry = (i64, [u8; 32], [u8; 32], Vec<u8>);
const PLAIN_TTL_MS: i64 = 60 * 60 * 1000;
const PLAIN_MAX: usize = 512;
/// First byte of every group app message body: then the author's id (16 bytes) and time (8 bytes, big endian), signed
/// as part of the MLS message by the sending device.
const APP_INNER: u8 = 0x02;

fn inner_wrap(id: &str, ts: i64, payload: &[u8]) -> Option<Vec<u8>> {
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = vec![APP_INNER];
    for i in 0..16 {
        out.push(u8::from_str_radix(&id[i * 2..i * 2 + 2], 16).ok()?);
    }
    out.extend_from_slice(&(ts as u64).to_be_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

fn inner_open(body: &[u8]) -> Option<(String, i64, &[u8])> {
    if body.len() < 25 || body[0] != APP_INNER {
        return None;
    }
    let id: String = body[1..17].iter().map(|b| format!("{b:02x}")).collect();
    let ts = u64::from_be_bytes(body[17..25].try_into().ok()?) as i64;
    Some((id, ts, &body[25..]))
}

impl Groups {
    pub fn new(key: Arc<DmKey>, db: GroupStore, persist: Option<Persist>) -> Self {
        Self { key, mls: Mutex::new(None), db, persist, settle_delay_ms: SETTLE_DELAY_MS, plain: Mutex::new(std::collections::HashMap::new()) }
    }

    pub fn new_memory(key: Arc<DmKey>) -> Self {
        let mut groups = Self::new(key, GroupStore::open_memory([9u8; 32]).expect("memory group store"), None);
        groups.settle_delay_ms = 0;
        groups
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<MlsDevice>> {
        self.mls.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn is_active(&self) -> bool {
        self.lock().is_some()
    }

    /// The person's key (the primary DM key), once active.
    pub fn person_b64(&self) -> Option<String> {
        self.lock().as_ref().map(|m| dev_b64(&m.person()))
    }

    fn build(&self, person: [u8; 32], cert: [u8; 64]) -> R<MlsDevice> {
        let seed = self.key.seed();
        if let Some(p) = &self.persist {
            if p.path.exists() {
                if let Ok(device) = mls::store::load(&seed, person, cert, &p.path, &p.key) {
                    return Ok(device);
                }
                // A file that does not open (another key, damage) is not reused; groups start empty.
                let _ = std::fs::remove_file(&p.path);
            }
        }
        MlsDevice::new(&seed, person, cert).map_err(|e| code(&e))
    }

    /// This device is its own person's primary.
    pub fn activate_primary(&self) -> R<()> {
        let mut slot = self.lock();
        if slot.is_some() {
            return Ok(());
        }
        let seed = self.key.seed();
        let person = mls::public_key(&seed);
        let device = self.build(person, mls::certify_device(&seed, &person))?;
        *slot = Some(device);
        Ok(())
    }

    /// This device is a linked device: `person` is the primary's key and `cert` the primary's MLS certificate for it.
    pub fn activate_linked(&self, person_b64: &str, cert_b64: &str) -> R<()> {
        let mut slot = self.lock();
        if slot.is_some() {
            return Ok(());
        }
        let person = key32(person_b64)?;
        let cert: [u8; 64] = B64.decode(cert_b64).ok().and_then(|b| b.try_into().ok()).ok_or("bad_cert")?;
        let device = self.build(person, cert)?;
        *slot = Some(device);
        Ok(())
    }

    /// The primary's MLS certificate for one of its devices (`dm_key` as in the device list).
    pub fn issue_cert(&self, dev_dm_key: &str) -> R<String> {
        let slot = self.lock();
        let device = slot.as_ref().ok_or("group_inactive")?;
        let seed = self.key.seed();
        if device.person() != mls::public_key(&seed) {
            return Err("group_not_primary");
        }
        Ok(B64.encode(mls::certify_device(&seed, &key32(dev_dm_key)?)))
    }

    /// Forgets every group, key package and queued frame, and the saved MLS state (a new DM key, a removed device).
    pub fn reset(&self) -> R<()> {
        *self.lock() = None;
        if let Some(p) = &self.persist {
            let _ = std::fs::remove_file(&p.path);
        }
        self.db.wipe()
    }

    fn save(&self, slot: &Option<MlsDevice>) {
        if let (Some(p), Some(device)) = (&self.persist, slot.as_ref()) {
            let _ = mls::store::save(device, &p.path, &p.key);
        }
    }

    fn with<T>(&self, f: impl FnOnce(&MlsDevice) -> Result<T, MlsError>) -> R<T> {
        let slot = self.lock();
        let device = slot.as_ref().ok_or("group_inactive")?;
        let out = f(device).map_err(|e| code(&e));
        self.save(&slot);
        out
    }

    fn gid_of(&self, gref: &str) -> R<Vec<u8>> {
        Ok(self.db.group_get(gref)?.ok_or("group_unknown")?.gid)
    }

    // ---- key packages ----

    pub fn make_key_packages(&self, n: usize) -> R<Vec<Vec<u8>>> {
        let n = n.clamp(1, MAX_KPS_PER_INVITE);
        self.with(|m| (0..n).map(|_| m.key_package()).collect())
    }

    // ---- who gets a frame ----

    /// Every device of the group except this one, with the person it belongs to.
    fn roster(&self, gid: &[u8]) -> R<Vec<(String, String)>> {
        let me = self.key.public_b64();
        self.with(|m| m.members(gid)).map(|members| {
            members
                .into_iter()
                .map(|x| (dev_b64(&x.device), dev_b64(&x.person)))
                .filter(|(dev, _)| *dev != me)
                .collect()
        })
    }

    pub fn person_of_device(&self, gref: &str, device: &str) -> Option<String> {
        let gid = self.gid_of(gref).ok()?;
        self.roster(&gid).ok()?.into_iter().find(|(d, _)| d == device).map(|(_, p)| p)
    }

    /// Queues one frame for each destination. Returns the frame id.
    fn out_frame(&self, frame: &FrameV2, kind: &str, dests: &[String], now: i64) -> R<()> {
        let id = match frame {
            FrameV2::Grp { id, .. } | FrameV2::File { id, .. } | FrameV2::Sync { id, .. } | FrameV2::Link { id, .. } => id.clone(),
        };
        let json = serde_json::to_string(frame).map_err(|_| "frame_encode")?;
        for dest in dests {
            self.db.out_put(&id, dest, kind, &json, now)?;
        }
        Ok(())
    }

    /// Queues any v2 frame (a `sync`, a `link`) for one destination.
    pub fn enqueue(&self, dest: &str, kind: &str, frame: &FrameV2, now: i64) -> R<()> {
        self.out_frame(frame, kind, &[dest.to_string()], now)
    }

    fn out_grp(&self, gid: &[u8], kind: FrameKind, bytes: &[u8], dests: &[String], now: i64) -> R<String> {
        self.out_grp_id(gid, kind, bytes, dests, now, None)
    }

    fn out_grp_id(&self, gid: &[u8], kind: FrameKind, bytes: &[u8], dests: &[String], now: i64, id: Option<&str>) -> R<String> {
        if bytes.len() > ext::SINGLE_MAX_RAW {
            return self.out_fragments(gid, kind, bytes, dests, now);
        }
        let frame = match id {
            Some(id) => proto::make_grp_frame_with_id(&self.key, &gref_of(gid), kind.as_str(), bytes, now, id)?,
            None => proto::make_grp_frame(&self.key, &gref_of(gid), kind.as_str(), bytes, now)?,
        };
        self.out_frame(&frame, "grp", dests, now)?;
        match frame {
            FrameV2::Grp { id, .. } => Ok(id),
            _ => Err("frame_kind"),
        }
    }

    fn commit_and_send(&self, gid: &[u8], commit: &mls::OwnCommit, now: i64) -> R<()> {
        // Everyone in the group as it is now hears the commit, the person it removes included.
        let pre_all: Vec<String> = {
            let slot = self.lock();
            let device = slot.as_ref().ok_or("group_inactive")?;
            device.members(gid).map_err(|e| code(&e))?.into_iter().map(|x| dev_b64(&x.device)).collect()
        };
        let me = self.key.public_b64();
        let dests: Vec<String> = pre_all.iter().filter(|d| **d != me).cloned().collect();
        self.out_grp(gid, FrameKind::Commit, &commit.commit, &dests, now)?;
        self.db.settle_schedule(&gref_of(gid), now + self.settle_delay_ms, Some(&pre_all))
    }

    // ---- creating and listing ----

    pub fn create(&self, kind: &str, name: &str, admin_people: &[String], now: i64) -> R<String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME_CHARS || name.chars().any(|c| c.is_control()) {
            return Err("bad_name");
        }
        let kind_enum = match kind {
            "group" => Kind::Group,
            "channel" => Kind::Channel,
            _ => return Err("bad_kind"),
        };
        let mut admins = Vec::new();
        for person in admin_people {
            admins.push(key32(person)?);
        }
        let gid = self.with(|m| m.create_group(kind_enum, &admins, now as u64))?;
        let gref = gref_of(&gid);
        self.db.group_put(&gref, &gid, name, kind, now)?;
        Ok(gref)
    }

    pub fn list(&self) -> R<Vec<GroupInfo>> {
        let rows = self.db.group_all()?;
        let mut out = Vec::new();
        for row in rows {
            let (meta, members) = match (self.with(|m| m.meta(&row.gid)), self.with(|m| m.members(&row.gid))) {
                (Ok(meta), Ok(members)) => (meta, members),
                _ => continue,
            };
            let me = self.person_b64().and_then(|p| key32(&p).ok()).unwrap_or_default();
            let people: HashSet<[u8; 32]> = members.iter().map(|x| x.person).collect();
            let (last_text, last_at, unread) = self.db.last_and_unread(&row.gref)?;
            out.push(GroupInfo {
                gref: row.gref,
                name: row.name,
                kind: row.kind,
                admin: meta.is_admin(&me),
                owner: meta.owner == me,
                people: people.len(),
                devices: members.len(),
                last_text,
                last_at,
                unread,
                leaving: row.leaving,
            });
        }
        out.sort_by(|a, b| b.last_at.cmp(&a.last_at));
        Ok(out)
    }

    /// The DM key of every device in every group this device is in (empty while the engine is inactive).
    pub fn all_member_devices(&self) -> Vec<String> {
        let mut out = Vec::new();
        for info in self.list().unwrap_or_default() {
            let Ok(gid) = self.gid_of(&info.gref) else { continue };
            if let Ok(members) = self.with(|m| m.members(&gid)) {
                out.extend(members.iter().map(|m| dev_b64(&m.device)));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    pub fn members(&self, gref: &str) -> R<Vec<MemberView>> {
        let gid = self.gid_of(gref)?;
        let meta = self.with(|m| m.meta(&gid))?;
        let members = self.with(|m| m.members(&gid))?;
        let me = self.person_b64().and_then(|p| key32(&p).ok()).unwrap_or_default();
        let mut by_person: Vec<([u8; 32], usize)> = Vec::new();
        for member in members {
            match by_person.iter_mut().find(|(p, _)| *p == member.person) {
                Some((_, n)) => *n += 1,
                None => by_person.push((member.person, 1)),
            }
        }
        Ok(by_person
            .into_iter()
            .map(|(person, devices)| MemberView { person: dev_b64(&person), devices, admin: meta.is_admin(&person), owner: meta.owner == person, me: person == me })
            .collect())
    }

    pub fn thread(&self, gref: &str, before: Option<i64>, limit: usize) -> R<Vec<GroupMessage>> {
        self.db.group_get(gref)?.ok_or("group_unknown")?;
        self.db.thread(gref, before, limit)
    }

    pub fn mark_read(&self, gref: &str) -> R<()> {
        self.db.mark_read(gref)
    }

    // ---- sending ----

    pub fn send_text(&self, gref: &str, text: &str, now: i64) -> R<String> {
        if !proto::valid_body(text) {
            return Err("bad_body");
        }
        let gid = self.gid_of(gref)?;
        let id = self.send_app(&gid, text.as_bytes(), now)?;
        let person = self.person_b64().unwrap_or_default();
        self.db.msg_put(&id, gref, &person, &self.key.public_b64(), true, now, text, false)?;
        Ok(id)
    }

    /// Sends one application message: the author's id and time go inside the encrypted body and into the outer frame.
    pub(crate) fn send_app(&self, gid: &[u8], payload: &[u8], now: i64) -> R<String> {
        let id = proto::new_message_id();
        let inner = inner_wrap(&id, now, payload).ok_or("bad_body")?;
        let bytes = self.with(|m| m.send(gid, &inner, now as u64))?;
        let dests: Vec<String> = self.roster(gid)?.into_iter().map(|(d, _)| d).collect();
        self.out_grp_id(gid, FrameKind::App, &bytes, &dests, now, Some(&id))
    }

    // ---- inviting ----

    /// Admin: start adding a person. Returns the body to send to that person's primary device.
    pub fn invite_begin(&self, gref: &str, person: &str, now: i64) -> R<Ctl> {
        let row = self.db.group_get(gref)?.ok_or("group_unknown")?;
        let person_key = key32(person)?;
        let meta = self.with(|m| m.meta(&row.gid))?;
        let me = self.with(|m| Ok(m.person()))?;
        if !meta.is_admin(&me) {
            return Err("group_not_admin");
        }
        let members = self.with(|m| m.members(&row.gid))?;
        if members.iter().any(|x| x.person == person_key) {
            return Err("group_duplicate");
        }
        let people: HashSet<[u8; 32]> = members.iter().map(|x| x.person).collect();
        if people.len() >= meta.max_people() {
            return Err("group_limit");
        }
        self.db.pend_put(gref, person, now)?;
        Ok(Ctl::KpReq { g: gref.to_string(), n: row.name, kind: row.kind })
    }

    /// Invitee primary: answer an admin's request with key packages (its own and `sibling_kps` of its other devices) and
    /// remember that a welcome for `g` from `asked_by` is expected.
    pub fn kpreq_answer(&self, asked_by: &str, g: &str, name: &str, kind: &str, sibling_kps: Vec<Vec<u8>>, now: i64) -> R<Ctl> {
        if !proto::valid_group_id(g) || !matches!(kind, "group" | "channel") {
            return Err("bad_request");
        }
        let name = name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME_CHARS || name.chars().any(|c| c.is_control()) {
            return Err("bad_name");
        }
        let mut kps = vec![self.with(|m| m.key_package())?];
        kps.extend(sibling_kps.into_iter().take(MAX_KPS_PER_INVITE - 1));
        self.db.expect_put(g, name, kind, asked_by, now)?;
        Ok(Ctl::Kp { g: g.to_string(), kps: kps.iter().map(|k| B64.encode(k)).collect() })
    }

    /// Siblings that expect a welcome too: they hold the private halves of the key packages handed out for them, so the
    /// welcome opens only if they also know to expect it.
    pub fn expect_for_sibling(&self, asked_by: &str, g: &str, name: &str, kind: &str, now: i64) -> R<()> {
        if !proto::valid_group_id(g) || !matches!(kind, "group" | "channel") {
            return Err("bad_request");
        }
        self.db.expect_put(g, name.trim(), kind, asked_by, now)
    }

    /// Admin: the invitee's key packages arrived. Commits their devices into the group.
    ///
    /// `pin` is the sender's pinned contact (state and card) as this device holds it. Every key package must belong to that
    /// person: a certified credential whose person key is the pinned DM key, signed by the device key in it. A sender that
    /// is not pinned and accepted, a card that does not name the sender, or one package of anybody else refuses the whole
    /// answer (the invitation is spent; the admin invites again).
    pub fn kp_received(&self, from_dev: &str, g: &str, kps: &[String], pin: Option<(&str, &proto::Card)>, now: i64) -> R<()> {
        if kps.is_empty() || kps.len() > MAX_KPS_PER_INVITE {
            return Err("bad_request");
        }
        if !self.db.pend_take(g, from_dev, now)? {
            return Err("kp_unsolicited");
        }
        let Some(("ok", card)) = pin else { return Err("kp_unpinned") };
        if card.dm_key != from_dev || proto::validate_card(card, now).is_err() {
            return Err("kp_card");
        }
        let person = key32(&card.dm_key)?;
        let gid = self.gid_of(g)?;
        let mut decoded = Vec::new();
        for kp in kps {
            decoded.push(B64.decode(kp).map_err(|_| "bad_request")?);
        }
        let mut devices = HashSet::new();
        for raw in &decoded {
            let ident = self.with(|m| m.inspect_key_package(raw))?;
            if ident.person != person || !devices.insert(ident.dev) {
                return Err("kp_person_mismatch");
            }
        }
        let commit = self.with(|m| m.commit_add(&gid, &decoded))?;
        self.commit_and_send(&gid, &commit, now)
    }

    /// Admin: add the person's own other devices (their key packages come from the primary's cache). `kps` are
    /// `(device, key package)` pairs.
    pub fn add_own_devices(&self, gref: &str, kps: &[Vec<u8>], now: i64) -> R<()> {
        if kps.is_empty() {
            return Ok(());
        }
        let gid = self.gid_of(gref)?;
        let commit = self.with(|m| m.commit_add(&gid, kps))?;
        self.commit_and_send(&gid, &commit, now)
    }

    // ---- removing and leaving ----

    pub fn remove_person(&self, gref: &str, person: &str, now: i64) -> R<()> {
        let gid = self.gid_of(gref)?;
        let target = key32(person)?;
        let commit = self.with(|m| m.commit_remove_person(&gid, &target))?;
        self.commit_and_send(&gid, &commit, now)
    }

    /// A member asks to leave (an admin commits it). The owner cannot leave; they delete the group.
    pub fn leave(&self, gref: &str, now: i64) -> R<()> {
        let gid = self.gid_of(gref)?;
        let proposal = self.with(|m| m.propose_leave(&gid))?;
        let dests: Vec<String> = self.roster(&gid)?.into_iter().map(|(d, _)| d).collect();
        self.out_grp(&gid, FrameKind::Proposal, &proposal, &dests, now)?;
        self.db.set_leaving(gref)
    }

    /// Erases this device's copy of a group. Nobody else is told.
    pub fn forget(&self, gref: &str) -> R<()> {
        let gid = self.gid_of(gref)?;
        let _ = self.with(|m| m.forget_group(&gid));
        self.db.group_delete(gref)
    }

    /// The person's device was removed: remove it from every group this device may commit in. Returns the groups where
    /// another admin has to do it.
    pub fn remove_device_everywhere(&self, device_dm_key: &str, now: i64) -> R<Vec<String>> {
        let device = key32(device_dm_key)?;
        let (done, not_admin) = {
            let slot = self.lock();
            let m = slot.as_ref().ok_or("group_inactive")?;
            m.remove_device_everywhere(&device)
        };
        for (gid, commit) in &done {
            self.commit_and_send(gid, commit, now)?;
        }
        self.save(&self.lock());
        self.db.kp_cache_drop_device(device_dm_key)?;
        self.db.out_drop_dest(device_dm_key)?;
        Ok(not_admin.iter().map(|g| gref_of(g)).collect())
    }

    // ---- receiving ----

    /// A verified-by-the-stream `grp` frame from device `sender_dev`. `Err` closes the connection (a forged frame).
    pub fn on_grp(&self, sender_dev: &str, frame: &FrameV2, now: i64) -> R<Handled> {
        let bytes = proto::verify_grp(sender_dev, frame, now)?;
        let FrameV2::Grp { id, ts, gid: gref, k, .. } = frame else { return Err("frame_kind") };
        let mut handled = self.process_any(sender_dev, id, *ts, gref, k, &bytes, now)?;
        // The group moved on (a join): what could not be read before may be readable now.
        if handled.events.iter().any(|e| matches!(e, GroupEvent::Changed { .. })) {
            let more = self.retry_pending(now);
            handled.events.extend(more);
        }
        Ok(handled)
    }

    /// One verified grp message (a frame, a reassembled commit or welcome, or a held frame being tried again).
    fn process_any(&self, sender_dev: &str, id: &str, ts: i64, gref: &str, k: &str, bytes: &[u8], now: i64) -> R<Handled> {
        if k == "frag" {
            return self.on_frag(sender_dev, id, ts, gref, bytes, now);
        }
        self.process(sender_dev, id, ts, gref, k, bytes, now)
    }

    #[allow(clippy::too_many_arguments)]
    fn process(&self, sender_dev: &str, id: &str, ts: i64, gref: &str, k: &str, bytes: &[u8], now: i64) -> R<Handled> {
        let id = &id.to_string();
        let ts = &ts;
        let gref = &gref.to_string();
        let ct = &B64.encode(bytes);
        let bytes = bytes.to_vec();
        let mut events = Vec::new();
        if !self.db.seen_insert(id, now)? {
            return Ok(Handled { ack: true, events });
        }
        let retry = |this: &Self| -> R<Handled> {
            let _ = this.db.seen_remove(id);
            Ok(Handled { ack: false, events: Vec::new() })
        };
        if k == "welcome" {
            let (events, ack) = self.try_join(sender_dev, gref, &bytes, now)?;
            if !ack {
                let _ = self.db.seen_remove(id);
            }
            return Ok(Handled { ack, events });
        }
        let Some(row) = self.db.group_get(gref)? else {
            // Nothing is known about this group yet. A commit or a welcome may still be on its way.
            return retry(self);
        };
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        let cached = if k == "app" { self.plain_get(&digest, now) } else { None };
        let outcome = match cached {
            Some((person, device, body)) => Ok(FrameOutcome::Received(Received::Message { person, device, body, ts_ms: 0 })),
            None => {
                let slot = self.lock();
                let Some(device) = slot.as_ref() else { drop(slot); return retry(self) };
                let r = device.receive_frame(&row.gid, k, ct, now as u64);
                self.save(&slot);
                r
            }
        };
        // An application message must carry the author's id and time inside; they have to match the outer frame, or a
        // relaying member re-stamped it. Such a frame is dropped without burning the id, and the plaintext is kept so the
        // genuine frame (the same MLS bytes) still reads.
        let outcome = match outcome {
            Ok(FrameOutcome::Received(Received::Message { person, device, body, .. })) => {
                self.plain_put(digest, now, person, device, &body);
                match inner_open(&body) {
                    Some((iid, its, payload)) if iid == *id && its == *ts => {
                        Ok(FrameOutcome::Received(Received::Message { person, device, body: payload.to_vec(), ts_ms: its as u64 }))
                    }
                    _ => {
                        let _ = self.db.seen_remove(id);
                        return Ok(Handled { ack: true, events });
                    }
                }
            }
            other => other,
        };
        match outcome {
            Ok(FrameOutcome::Received(Received::Message { person, device, body, .. })) if body.starts_with(FILE_MAGIC) => {
                // A file manifest or piece of a group file. Only the file receiver reads it.
                if dev_b64(&device) != self.key.public_b64() {
                    if let Ok(text) = String::from_utf8(body[FILE_MAGIC.len()..].to_vec()) {
                        events.push(GroupEvent::File { gref: gref.clone(), person: dev_b64(&person), body: text });
                    }
                }
            }
            Ok(FrameOutcome::Received(Received::Message { person, device, body, ts_ms })) => {
                let text = String::from_utf8(body).ok().filter(|t| proto::valid_body(t));
                if let Some(text) = text {
                    let at = if ts_ms > 0 { ts_ms as i64 } else { *ts };
                    let mine_person = self.person_b64().unwrap_or_default();
                    let person = dev_b64(&person);
                    let mine = person == mine_person && dev_b64(&device) == self.key.public_b64();
                    if self.db.msg_put(id, gref, &person, &dev_b64(&device), mine, at, &text, !mine)? {
                        events.push(GroupEvent::Message { gref: gref.clone(), id: id.clone() });
                    }
                }
            }
            Ok(FrameOutcome::Received(Received::ProposalStored)) => {
                // An admin commits what members propose (their own key update, their leaving).
                let is_admin = {
                    let slot = self.lock();
                    slot.as_ref().is_some_and(|m| m.meta(&row.gid).map(|meta| meta.is_admin(&m.person())).unwrap_or(false))
                };
                if is_admin {
                    if let Ok(commit) = self.with(|m| m.commit_pending(&row.gid)) {
                        self.commit_and_send(&row.gid, &commit, now)?;
                    }
                }
            }
            Ok(FrameOutcome::Received(Received::CommitQueued { .. })) => {
                self.db.settle_schedule(gref, now + self.settle_delay_ms, None)?;
            }
            Ok(FrameOutcome::Joined(_)) => {}
            // Not readable yet: the commit that makes it readable may still arrive. The sender keeps trying.
            Err(MlsError::WrongEpoch { .. }) | Err(MlsError::UnknownGroup) => return retry(self),
            // Everything else will never become valid. Acknowledge it so the sender stops.
            Err(_) => {}
        }
        Ok(Handled { ack: true, events })
    }

    fn plain_get(&self, digest: &[u8; 32], now: i64) -> Option<([u8; 32], [u8; 32], Vec<u8>)> {
        let mut map = self.plain.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, v| now - v.0 < PLAIN_TTL_MS);
        map.get(digest).map(|v| (v.1, v.2, v.3.clone()))
    }

    fn plain_put(&self, digest: [u8; 32], now: i64, person: [u8; 32], device: [u8; 32], body: &[u8]) {
        let mut map = self.plain.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, v| now - v.0 < PLAIN_TTL_MS);
        if map.len() < PLAIN_MAX {
            map.insert(digest, (now, person, device, body.to_vec()));
        }
    }

    /// `(events, ack)`. A welcome for a group nobody asked this device to join is not acknowledged: the expectation may
    /// still be on its way (a sibling is told by the primary), and an unsolicited welcome is simply left unread.
    fn try_join(&self, sender_dev: &str, gref: &str, welcome: &[u8], now: i64) -> R<(Vec<GroupEvent>, bool)> {
        let Some((name, kind, asked_by)) = self.db.expect_get(gref, now)? else { return Ok((Vec::new(), false)) };
        if asked_by != sender_dev {
            return Ok((Vec::new(), false));
        }
        let slot = self.lock();
        let Some(device) = slot.as_ref() else { return Ok((Vec::new(), false)) };
        let Ok(gid) = device.join(welcome, now as u64) else { return Ok((Vec::new(), true)) };
        if gref_of(&gid) != gref {
            let _ = device.forget_group(&gid);
            return Ok((Vec::new(), true));
        }
        self.save(&slot);
        drop(slot);
        self.db.group_put(gref, &gid, &name, &kind, now)?;
        self.db.expect_delete(gref)?;
        Ok((vec![GroupEvent::Changed { gref: gref.to_string() }], true))
    }

    // ---- clock ----

    /// Applies commits whose time has come, sends welcomes, renews keys, drops old state. Called by the worker.
    pub fn tick(&self, now: i64) -> Vec<GroupEvent> {
        let mut events = Vec::new();
        for (gref, pre) in self.db.settle_due(now).unwrap_or_default() {
            let Ok(gid) = self.gid_of(&gref) else {
                let _ = self.db.settle_done(&gref);
                continue;
            };
            let settled = self.with(|m| m.settle(&gid));
            let _ = self.db.settle_done(&gref);
            match settled {
                Ok(Settled::Won { welcome, .. }) => {
                    if let (Some(welcome), Some(pre)) = (welcome, pre) {
                        let after: Vec<String> = self.with(|m| m.members(&gid)).unwrap_or_default().into_iter().map(|x| dev_b64(&x.device)).collect();
                        let added: Vec<String> = after.into_iter().filter(|d| !pre.contains(d)).collect();
                        let _ = self.out_grp(&gid, FrameKind::Welcome, &welcome, &added, now);
                    }
                    events.push(GroupEvent::Changed { gref });
                }
                Ok(Settled::Applied { .. }) => events.push(GroupEvent::Changed { gref }),
                Ok(Settled::Removed) => {
                    let _ = self.db.group_delete(&gref);
                    events.push(GroupEvent::Left { gref });
                }
                Ok(Settled::Nothing) | Err(_) => {}
            }
        }
        // Key renewal: a member proposes a new key, an admin commits one.
        let groups = self.db.group_all().unwrap_or_default();
        for row in groups {
            let due = self.with(|m| Ok(m.update_due(&row.gid, now as u64))).unwrap_or(false);
            if !due {
                continue;
            }
            let admin = self.with(|m| m.meta(&row.gid).map(|meta| meta.is_admin(&m.person()))).unwrap_or(false);
            if admin {
                if let Ok(commit) = self.with(|m| m.commit_update(&row.gid, now as u64)) {
                    let _ = self.commit_and_send(&row.gid, &commit, now);
                }
            } else if let Ok(proposal) = self.with(|m| m.propose_update(&row.gid, now as u64)) {
                let dests: Vec<String> = self.roster(&row.gid).unwrap_or_default().into_iter().map(|(d, _)| d).collect();
                let _ = self.out_grp(&row.gid, FrameKind::Proposal, &proposal, &dests, now);
            }
            let _ = self.with(|m| m.maintain(&row.gid));
        }
        let _ = self.db.out_expire(now);
        let _ = self.db.ext_expire(now);
        let mut moved = false;
        for e in &events {
            if let GroupEvent::Changed { gref } = e {
                moved = true;
                let _ = self.relay_prune(gref);
            }
        }
        if moved {
            let more = self.retry_pending(now);
            events.extend(more);
        }
        events
    }
}

impl Groups {
    /// Name and kind of a group, for the messages that announce it to the person's own devices.
    pub fn info(&self, gref: &str) -> R<(String, String)> {
        let row = self.db.group_get(gref)?.ok_or("group_unknown")?;
        Ok((row.name, row.kind))
    }
}
