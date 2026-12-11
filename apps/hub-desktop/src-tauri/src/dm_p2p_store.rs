//! DM storage on the device (docs/hub-dm-p2p/DESIGN.md section 6): conversations, messages, outbox and pinned peer
//! cards in SQLite under `%LOCALAPPDATA%\Hub Local Runner\dm\`. Message bodies are encrypted at rest with AES-256-GCM
//! under a key the caller keeps in the OS keyring (the message id is the associated data, so a body cannot be moved
//! to another row). Nothing here is part of any Hub export bundle, and nothing here logs.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::dm_p2p_proto::device_link::HistRow;
use crate::dm_p2p_proto::{new_devices, validate_card_v2, Card, CardV2, DeviceEntry, OUTBOX_GIVE_UP_MS};

pub fn dm_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("Hub Local Runner").join("dm")
}

pub struct Store {
    conn: Mutex<Connection>,
    key: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub peer_key: String,
    pub card: Card,
    pub profile_id: Option<String>,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    /// "ok" | "request" | "blocked"
    pub state: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    pub peer_key: String,
    pub profile_id: Option<String>,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    pub last_text: String,
    pub last_at: i64,
    pub unread: i64,
    pub state: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadMessage {
    pub id: String,
    pub mine: bool,
    pub body: String,
    pub ts: i64,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallLine {
    pub id: String,
    pub mine: bool,
    pub ts: i64,
    pub outcome: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub id: String,
    pub peer_key: String,
    pub ts: i64,
    pub body: String,
    pub reply_to: Option<String>,
    pub attempts: u32,
}

type R<T> = Result<T, &'static str>;

fn db<T>(r: rusqlite::Result<T>) -> R<T> {
    r.map_err(|_| "dm_store")
}

impl Store {
    pub fn open(path: &Path, key: [u8; 32]) -> R<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| "dm_store")?;
        }
        Self::init(db(Connection::open(path))?, key)
    }

    #[cfg(test)]
    pub fn open_memory(key: [u8; 32]) -> R<Self> {
        Self::init(db(Connection::open_in_memory())?, key)
    }

    fn init(conn: Connection, key: [u8; 32]) -> R<Self> {
        db(conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS pins(
               peer_key TEXT PRIMARY KEY, card_json TEXT NOT NULL, profile_id TEXT, handle TEXT, display_name TEXT,
               state TEXT NOT NULL DEFAULT 'ok', pinned_at INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS pins_profile ON pins(profile_id);
             CREATE TABLE IF NOT EXISTS messages(
               id TEXT PRIMARY KEY, peer_key TEXT NOT NULL, mine INTEGER NOT NULL, ts INTEGER NOT NULL,
               body BLOB NOT NULL, reply_to TEXT, status TEXT NOT NULL, unread INTEGER NOT NULL DEFAULT 0);
             CREATE INDEX IF NOT EXISTS messages_peer_ts ON messages(peer_key, ts);
             CREATE TABLE IF NOT EXISTS outbox(
               id TEXT PRIMARY KEY, attempts INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL, created_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS call_lines(
               n INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL, peer_key TEXT NOT NULL, mine INTEGER NOT NULL, ts INTEGER NOT NULL, outcome TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS call_lines_peer_ts ON call_lines(peer_key, ts);
             CREATE TABLE IF NOT EXISTS own_devices(
               dm_key TEXT PRIMARY KEY, enc_key TEXT NOT NULL, onion TEXT NOT NULL, added_at INTEGER NOT NULL, cert TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS link_offers(nonce TEXT PRIMARY KEY, seen_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS peer_cards_v2(peer_key TEXT PRIMARY KEY, card_json TEXT NOT NULL, issued_at INTEGER NOT NULL);",
        ))?;
        // The first version keyed history on the call id alone, which a caller chooses. Rows move to the table keyed on a
        // local row number.
        let old: i64 = db(conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='calls'", [], |r| r.get(0)))?;
        if old > 0 {
            db(conn.execute_batch(
                "BEGIN;
                 INSERT INTO call_lines(id,peer_key,mine,ts,outcome) SELECT id,peer_key,mine,ts,outcome FROM calls ORDER BY ts;
                 DROP TABLE calls;
                 COMMIT;",
            ))?;
        }
        Ok(Self { conn: Mutex::new(conn), key })
    }

    fn lock(&self) -> R<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| "dm_store")
    }

    // ---- encryption -------------------------------------------------------------------------------------------

    fn seal(&self, id: &str, plain: &str) -> R<Vec<u8>> {
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|_| "dm_store")?;
        let mut nonce = [0u8; 12];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut nonce);
        let sealed = cipher
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: plain.as_bytes(), aad: id.as_bytes() })
            .map_err(|_| "dm_store")?;
        let mut out = nonce.to_vec();
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    fn open_body(&self, id: &str, blob: &[u8]) -> R<String> {
        if blob.len() < 12 + 16 {
            return Err("dm_store");
        }
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|_| "dm_store")?;
        let plain = cipher
            .decrypt(Nonce::from_slice(&blob[..12]), Payload { msg: &blob[12..], aad: id.as_bytes() })
            .map_err(|_| "dm_store")?;
        String::from_utf8(plain).map_err(|_| "dm_store")
    }

    // ---- meta -------------------------------------------------------------------------------------------------

    pub fn meta_get(&self, k: &str) -> R<Option<String>> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT v FROM meta WHERE k=?1", params![k], |r| r.get(0)).optional())
    }

    pub fn meta_set(&self, k: &str, v: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("INSERT INTO meta(k,v) VALUES(?1,?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v", params![k, v]))?;
        Ok(())
    }

    // ---- pins -------------------------------------------------------------------------------------------------

    fn pin_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, String, Option<String>, Option<String>, Option<String>, String)> {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))
    }

    fn pin_build(raw: (String, String, Option<String>, Option<String>, Option<String>, String)) -> R<Pin> {
        let card: Card = serde_json::from_str(&raw.1).map_err(|_| "dm_store")?;
        Ok(Pin { peer_key: raw.0, card, profile_id: raw.2, handle: raw.3, display_name: raw.4, state: raw.5 })
    }

    pub fn get_pin(&self, peer_key: &str) -> R<Option<Pin>> {
        let conn = self.lock()?;
        let raw = db(conn
            .query_row(
                "SELECT peer_key,card_json,profile_id,handle,display_name,state FROM pins WHERE peer_key=?1",
                params![peer_key],
                Self::pin_from_row,
            )
            .optional())?;
        raw.map(Self::pin_build).transpose()
    }

    /// The newest pin recorded for a Hub profile (used to notice that its key changed).
    pub fn pin_by_profile(&self, profile_id: &str) -> R<Option<Pin>> {
        let conn = self.lock()?;
        let raw = db(conn
            .query_row(
                "SELECT peer_key,card_json,profile_id,handle,display_name,state FROM pins WHERE profile_id=?1 ORDER BY pinned_at DESC LIMIT 1",
                params![profile_id],
                Self::pin_from_row,
            )
            .optional())?;
        raw.map(Self::pin_build).transpose()
    }

    /// Insert a pin. An existing pin keeps its state and profile details; only a card with a later `issuedAt` replaces
    /// the stored card (same key by construction, since the key is the row's identity).
    pub fn upsert_pin(&self, card: &Card, profile_id: Option<&str>, handle: Option<&str>, display_name: Option<&str>, state: &str, now: i64) -> R<()> {
        let json = serde_json::to_string(card).map_err(|_| "dm_store")?;
        let conn = self.lock()?;
        db(conn.execute(
            "INSERT INTO pins(peer_key,card_json,profile_id,handle,display_name,state,pinned_at) VALUES(?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(peer_key) DO UPDATE SET
               card_json=CASE WHEN ?8 > COALESCE((SELECT json_extract(card_json,'$.issuedAt') FROM pins WHERE peer_key=?1),0) THEN ?2 ELSE card_json END,
               profile_id=COALESCE(?3,profile_id), handle=COALESCE(?4,handle), display_name=COALESCE(?5,display_name)",
            params![card.dm_key, json, profile_id, handle, display_name, state, now, card.issued_at],
        ))?;
        Ok(())
    }

    pub fn set_state(&self, peer_key: &str, state: &str) -> R<bool> {
        let conn = self.lock()?;
        Ok(db(conn.execute("UPDATE pins SET state=?2 WHERE peer_key=?1", params![peer_key, state]))? > 0)
    }

    // ---- messages ---------------------------------------------------------------------------------------------

    /// `false` when the id already exists (a replay or a resend after a lost ack).
    #[allow(clippy::too_many_arguments)]
    pub fn insert_message(&self, id: &str, peer_key: &str, mine: bool, ts: i64, body: &str, reply_to: Option<&str>, status: &str, unread: bool) -> R<bool> {
        let blob = self.seal(id, body)?;
        let conn = self.lock()?;
        Ok(db(conn.execute(
            "INSERT OR IGNORE INTO messages(id,peer_key,mine,ts,body,reply_to,status,unread) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![id, peer_key, mine as i64, ts, blob, reply_to, status, unread as i64],
        ))? > 0)
    }

    pub fn thread(&self, peer_key: &str, before: Option<i64>, limit: usize) -> R<Vec<ThreadMessage>> {
        let limit = limit.clamp(1, 200) as i64;
        let rows: Vec<(String, i64, i64, Vec<u8>, Option<String>, String)> = {
            let conn = self.lock()?;
            let mut stmt = db(conn.prepare(
                "SELECT id,mine,ts,body,reply_to,status FROM messages WHERE peer_key=?1 AND ts < ?2 ORDER BY ts DESC, id DESC LIMIT ?3",
            ))?;
            let mapped = db(stmt.query_map(params![peer_key, before.unwrap_or(i64::MAX), limit], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            }))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        let mut out = Vec::with_capacity(rows.len());
        for (id, mine, ts, blob, reply_to, status) in rows.into_iter().rev() {
            let body = self.open_body(&id, &blob)?;
            out.push(ThreadMessage { id, mine: mine != 0, body, ts, status, reply_to });
        }
        Ok(out)
    }

    /// The DM keys of every accepted contact (state `ok`).
    pub fn ok_pin_keys(&self) -> R<Vec<String>> {
        let conn = self.lock()?;
        let mut stmt = db(conn.prepare("SELECT peer_key FROM pins WHERE state='ok'"))?;
        let mapped = db(stmt.query_map([], |r| r.get::<_, String>(0)))?;
        db(mapped.collect::<rusqlite::Result<Vec<_>>>())
    }

    pub fn conversations(&self) -> R<Vec<Conversation>> {
        let pins: Vec<(String, String, Option<String>, Option<String>, Option<String>, String)> = {
            let conn = self.lock()?;
            let mut stmt = db(conn.prepare("SELECT peer_key,card_json,profile_id,handle,display_name,state FROM pins"))?;
            let mapped = db(stmt.query_map([], Self::pin_from_row))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        let mut out = Vec::new();
        for raw in pins {
            let (peer_key, profile_id, handle, display_name, state) = (raw.0, raw.2, raw.3, raw.4, raw.5);
            let (last, unread) = {
                let conn = self.lock()?;
                let last: Option<(String, i64, Vec<u8>)> = db(conn
                    .query_row("SELECT id,ts,body FROM messages WHERE peer_key=?1 ORDER BY ts DESC, id DESC LIMIT 1", params![peer_key], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })
                    .optional())?;
                let unread: i64 = db(conn.query_row("SELECT COUNT(*) FROM messages WHERE peer_key=?1 AND unread=1", params![peer_key], |r| r.get(0)))?;
                (last, unread)
            };
            let (last_text, last_at) = match last {
                Some((id, ts, blob)) => (self.open_body(&id, &blob)?, ts),
                None => (String::new(), 0),
            };
            out.push(Conversation { peer_key, profile_id, handle, display_name, last_text, last_at, unread, state });
        }
        out.sort_by(|a, b| b.last_at.cmp(&a.last_at));
        Ok(out)
    }

    /// Received (not own) messages whose text contains `needle`, from conversations in exactly `state` ("ok" or "request"), as
    /// (peer key, text). Read-only: no pin state, read mark or message changes.
    pub fn held_containing(&self, needle: &str, max_conversations: usize, state: &str) -> R<Vec<(String, String)>> {
        let mut found = Vec::new();
        for conversation in self.conversations()?.into_iter().take(max_conversations) {
            if conversation.state != state {
                continue;
            }
            for message in self.thread(&conversation.peer_key, None, 50)? {
                if !message.mine && message.body.contains(needle) {
                    found.push((conversation.peer_key.clone(), message.body));
                }
            }
        }
        Ok(found)
    }

    pub fn set_status(&self, id: &str, status: &str) -> R<bool> {
        let conn = self.lock()?;
        Ok(db(conn.execute("UPDATE messages SET status=?2 WHERE id=?1", params![id, status]))? > 0)
    }

    /// Marks a peer's incoming messages as read; returns their ids (to send `read` frames for).
    pub fn mark_read(&self, peer_key: &str) -> R<Vec<String>> {
        let conn = self.lock()?;
        let ids: Vec<String> = {
            let mut stmt = db(conn.prepare("SELECT id FROM messages WHERE peer_key=?1 AND mine=0 AND unread=1"))?;
            let mapped = db(stmt.query_map(params![peer_key], |r| r.get(0)))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        db(conn.execute("UPDATE messages SET unread=0 WHERE peer_key=?1 AND unread=1", params![peer_key]))?;
        Ok(ids)
    }

    /// An acknowledged-as-read mark from the peer for messages we sent: only our own, only forward (sent -> read).
    pub fn mark_mine_read(&self, peer_key: &str, ids: &[String]) -> R<Vec<String>> {
        let conn = self.lock()?;
        let mut changed = Vec::new();
        for id in ids {
            let n = db(conn.execute(
                "UPDATE messages SET status='read' WHERE id=?1 AND peer_key=?2 AND mine=1 AND status IN ('sent','pending')",
                params![id, peer_key],
            ))?;
            if n > 0 {
                changed.push(id.clone());
            }
        }
        Ok(changed)
    }

    pub fn count_incoming(&self, peer_key: &str) -> R<i64> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT COUNT(*) FROM messages WHERE peer_key=?1 AND mine=0", params![peer_key], |r| r.get(0)))
    }

    // ---- outbox -----------------------------------------------------------------------------------------------

    pub fn outbox_add(&self, id: &str, now: i64) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("INSERT OR IGNORE INTO outbox(id,attempts,next_at,created_at) VALUES(?1,0,?2,?2)", params![id, now]))?;
        Ok(())
    }

    pub fn outbox_done(&self, id: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM outbox WHERE id=?1", params![id]))?;
        Ok(())
    }

    /// Items whose retry time has come, oldest first.
    pub fn outbox_due(&self, now: i64) -> R<Vec<Outgoing>> {
        let rows: Vec<(String, u32, String, i64, Vec<u8>, Option<String>)> = {
            let conn = self.lock()?;
            let mut stmt = db(conn.prepare(
                "SELECT o.id,o.attempts,m.peer_key,m.ts,m.body,m.reply_to FROM outbox o JOIN messages m ON m.id=o.id
                 WHERE o.next_at<=?1 ORDER BY o.created_at ASC LIMIT 50",
            ))?;
            let mapped = db(stmt.query_map(params![now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        let mut out = Vec::with_capacity(rows.len());
        for (id, attempts, peer_key, ts, blob, reply_to) in rows {
            let body = self.open_body(&id, &blob)?;
            out.push(Outgoing { id, peer_key, ts, body, reply_to, attempts });
        }
        Ok(out)
    }

    pub fn outbox_failed_attempt(&self, id: &str, now: i64, delay_ms: i64) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("UPDATE outbox SET attempts=attempts+1, next_at=?2 WHERE id=?1", params![id, now + delay_ms]))?;
        Ok(())
    }

    /// Gives up on anything older than 30 days: the message is marked failed and leaves the outbox. Returns the ids.
    pub fn outbox_expire(&self, now: i64) -> R<Vec<String>> {
        let conn = self.lock()?;
        let ids: Vec<String> = {
            let mut stmt = db(conn.prepare("SELECT id FROM outbox WHERE created_at<=?1"))?;
            let mapped = db(stmt.query_map(params![now - OUTBOX_GIVE_UP_MS], |r| r.get(0)))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        for id in &ids {
            db(conn.execute("UPDATE messages SET status='failed' WHERE id=?1", params![id]))?;
            db(conn.execute("DELETE FROM outbox WHERE id=?1", params![id]))?;
        }
        Ok(ids)
    }

    // ---- call history -----------------------------------------------------------------------------------------

    /// One line per call: direction, time, `missed` or `ended`. No duration. The call id is the peer's choice, so it is not
    /// a key: every call gets its own local row.
    pub fn insert_call(&self, id: &str, peer_key: &str, mine: bool, ts: i64, outcome: &str) -> R<bool> {
        if !crate::dm_call::valid_outcome(outcome) {
            return Err("dm_store");
        }
        let conn = self.lock()?;
        Ok(db(conn.execute("INSERT INTO call_lines(id,peer_key,mine,ts,outcome) VALUES(?1,?2,?3,?4,?5)", params![id, peer_key, mine, ts, outcome]))? > 0)
    }

    pub fn calls_of(&self, peer_key: &str, limit: usize) -> R<Vec<CallLine>> {
        let conn = self.lock()?;
        let mut stmt = db(conn.prepare("SELECT id,mine,ts,outcome FROM call_lines WHERE peer_key=?1 ORDER BY ts DESC, n DESC LIMIT ?2"))?;
        let rows = db(stmt.query_map(params![peer_key, limit.min(200) as i64], |r| Ok(CallLine { id: r.get(0)?, mine: r.get(1)?, ts: r.get(2)?, outcome: r.get(3)? })))?;
        let mut out: Vec<CallLine> = rows.collect::<Result<_, _>>().map_err(|_| "dm_store")?;
        out.reverse();
        Ok(out)
    }

    pub fn pending_count(&self) -> R<i64> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0)))
    }

    // ---- own devices and device linking (lane L2, TELEGRAM_CLASS.md section 3) -----------------------------------

    /// The person's other devices that this device (the primary) has certified. The primary itself is not listed here.
    pub fn own_devices(&self) -> R<Vec<DeviceEntry>> {
        let conn = self.lock()?;
        let mut stmt = db(conn.prepare("SELECT dm_key,enc_key,onion,added_at,cert FROM own_devices ORDER BY added_at, dm_key"))?;
        let mapped = db(stmt.query_map([], |r| Ok(DeviceEntry { dm_key: r.get(0)?, enc_key: r.get(1)?, onion: r.get(2)?, added_at: r.get(3)?, cert: r.get(4)? })))?;
        db(mapped.collect::<rusqlite::Result<Vec<_>>>())
    }

    /// Adds or replaces a certified device. The caller has already verified the certificate.
    pub fn own_device_put(&self, device: &DeviceEntry) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute(
            "INSERT INTO own_devices(dm_key,enc_key,onion,added_at,cert) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(dm_key) DO UPDATE SET enc_key=excluded.enc_key, onion=excluded.onion, added_at=excluded.added_at, cert=excluded.cert",
            params![device.dm_key, device.enc_key, device.onion, device.added_at, device.cert],
        ))?;
        Ok(())
    }

    pub fn own_device_remove(&self, dm_key: &str) -> R<bool> {
        let conn = self.lock()?;
        Ok(db(conn.execute("DELETE FROM own_devices WHERE dm_key=?1", params![dm_key]))? > 0)
    }

    /// Burns a link offer's one-time value. `true` the first time, `false` for every replay. Burnt values are kept for a
    /// day; an offer lives five minutes, so an older one is refused as expired before it gets here.
    pub fn link_consume(&self, nonce: &str, now: i64) -> R<bool> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM link_offers WHERE seen_at < ?1", params![now - 24 * 60 * 60 * 1000]))?;
        Ok(db(conn.execute("INSERT OR IGNORE INTO link_offers(nonce,seen_at) VALUES(?1,?2)", params![nonce, now]))? > 0)
    }

    /// Plaintext history from `since` on, oldest first, at most `limit` rows. Only for the history hand-over the person
    /// chose when linking a device.
    pub fn messages_since(&self, since: i64, limit: usize) -> R<Vec<HistRow>> {
        let rows: Vec<(String, String, i64, i64, Vec<u8>, Option<String>)> = {
            let conn = self.lock()?;
            let mut stmt = db(conn.prepare("SELECT id,peer_key,mine,ts,body,reply_to FROM messages WHERE ts >= ?1 ORDER BY ts, id LIMIT ?2"))?;
            let mapped = db(stmt.query_map(params![since, limit.min(i64::MAX as usize) as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            }))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        let mut out = Vec::with_capacity(rows.len());
        for (id, peer, mine, ts, blob, reply_to) in rows {
            let body = self.open_body(&id, &blob)?;
            out.push(HistRow { id, peer, mine: mine != 0, ts, body, reply_to });
        }
        Ok(out)
    }

    /// Remembers the newest valid v2 card of a peer (the v1 pin stays as it is). Returns the device keys the previous v2
    /// card did not list, so the screen can say "a new device". An older card than the stored one changes nothing. The
    /// card must already have passed `validate_card_v2`; it is checked again here and refused when it fails.
    pub fn peer_card_v2_put(&self, card: &CardV2, now: i64) -> R<Vec<String>> {
        validate_card_v2(card, now).map_err(|_| "dm_store")?;
        let previous = self.peer_card_v2(&card.primary)?;
        if previous.as_ref().is_some_and(|p| p.issued_at >= card.issued_at) {
            return Ok(Vec::new());
        }
        let json = serde_json::to_string(card).map_err(|_| "dm_store")?;
        {
            let conn = self.lock()?;
            db(conn.execute(
                "INSERT INTO peer_cards_v2(peer_key,card_json,issued_at) VALUES(?1,?2,?3)
                 ON CONFLICT(peer_key) DO UPDATE SET card_json=excluded.card_json, issued_at=excluded.issued_at",
                params![card.primary, json, card.issued_at],
            ))?;
        }
        Ok(previous.map(|p| new_devices(&p, card)).unwrap_or_default())
    }

    pub fn peer_card_v2(&self, peer_key: &str) -> R<Option<CardV2>> {
        let raw: Option<String> = {
            let conn = self.lock()?;
            db(conn.query_row("SELECT card_json FROM peer_cards_v2 WHERE peer_key=?1", params![peer_key], |r| r.get(0)).optional())?
        };
        raw.map(|j| serde_json::from_str(&j).map_err(|_| "dm_store")).transpose()
    }
}

impl crate::dm_p2p_proto::device_link::OfferLedger for Store {
    fn consume(&self, nonce: &str, now: i64) -> R<bool> {
        self.link_consume(nonce, now)
    }
}

#[cfg(test)]
mod dm_store_tests {
    use super::*;
    use crate::dm_p2p_proto::{make_card, DmKey, MAX_CARD_LIFETIME_MS};

    fn store() -> Store {
        Store::open_memory([9u8; 32]).unwrap()
    }

    fn card(n: u8, at: i64) -> Card {
        make_card(&DmKey::from_seed(&[n; 32]), None, at, MAX_CARD_LIFETIME_MS)
    }

    #[test]
    fn dm_store_roundtrip_is_encrypted() {
        let s = store();
        let c = card(1, 1000);
        s.upsert_pin(&c, Some("p1"), Some("alice"), Some("Alice"), "ok", 1000).unwrap();
        assert!(s.insert_message("a".repeat(32).as_str(), &c.dm_key, false, 10, "こんにちは secret", None, "sent", true).unwrap());
        // duplicate id is ignored
        assert!(!s.insert_message("a".repeat(32).as_str(), &c.dm_key, false, 10, "again", None, "sent", true).unwrap());
        // the body at rest is not plaintext
        {
            let conn = s.conn.lock().unwrap();
            let blob: Vec<u8> = conn.query_row("SELECT body FROM messages", [], |r| r.get(0)).unwrap();
            assert!(!blob.windows(6).any(|w| w == "secret".as_bytes()));
            assert!(blob.len() > 12 + 16);
        }
        let thread = s.thread(&c.dm_key, None, 50).unwrap();
        assert_eq!(thread.len(), 1);
        assert_eq!(thread[0].body, "こんにちは secret");
        assert!(!thread[0].mine);
        let conversations = s.conversations().unwrap();
        assert_eq!(conversations[0].last_text, "こんにちは secret");
        assert_eq!(conversations[0].unread, 1);
        assert_eq!(conversations[0].handle.as_deref(), Some("alice"));
        assert_eq!(s.mark_read(&c.dm_key).unwrap(), vec!["a".repeat(32)]);
        assert_eq!(s.conversations().unwrap()[0].unread, 0);
    }

    #[test]
    fn dm_store_held_messages_are_read_by_state_without_changing_it() {
        let s = store();
        let (accepted, stranger) = (card(5, 1), card(6, 1));
        s.upsert_pin(&accepted, None, None, None, "ok", 1).unwrap();
        s.upsert_pin(&stranger, None, None, None, "request", 1).unwrap();
        s.insert_message(&format!("{:032x}", 1), &accepted.dm_key, false, 10, "P2P注文 from accepted", None, "sent", true).unwrap();
        s.insert_message(&format!("{:032x}", 2), &stranger.dm_key, false, 11, "P2P注文 from request", None, "sent", true).unwrap();
        s.insert_message(&format!("{:032x}", 3), &stranger.dm_key, true, 12, "P2P注文 my own line", None, "sent", false).unwrap();
        let ok = s.held_containing("P2P注文", 100, "ok").unwrap();
        assert_eq!(ok, vec![(accepted.dm_key.clone(), "P2P注文 from accepted".to_owned())]);
        let held = s.held_containing("P2P注文", 100, "request").unwrap();
        assert_eq!(held, vec![(stranger.dm_key.clone(), "P2P注文 from request".to_owned())], "a request is read, my own line is not");
        // nothing was accepted or marked read by reading it
        assert_eq!(s.get_pin(&stranger.dm_key).unwrap().unwrap().state, "request");
        assert_eq!(s.conversations().unwrap().iter().find(|c| c.peer_key == stranger.dm_key).unwrap().unread, 1);
    }

    #[test]
    fn dm_store_wrong_key_or_moved_row_fails() {
        let s = store();
        let blob = s.seal("id-one", "text").unwrap();
        assert_eq!(s.open_body("id-one", &blob).unwrap(), "text");
        assert!(s.open_body("id-two", &blob).is_err());
        let other = Store::open_memory([8u8; 32]).unwrap();
        assert!(other.open_body("id-one", &blob).is_err());
    }

    #[test]
    fn dm_store_thread_paging_and_order() {
        let s = store();
        let c = card(2, 1);
        s.upsert_pin(&c, None, None, None, "ok", 1).unwrap();
        for i in 0..5i64 {
            let id = format!("{:032x}", i);
            s.insert_message(&id, &c.dm_key, i % 2 == 0, 100 + i, &format!("m{i}"), None, "sent", false).unwrap();
        }
        let latest = s.thread(&c.dm_key, None, 2).unwrap();
        assert_eq!(latest.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(), vec!["m3", "m4"]);
        let older = s.thread(&c.dm_key, Some(latest[0].ts), 10).unwrap();
        assert_eq!(older.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(), vec!["m0", "m1", "m2"]);
    }

    #[test]
    fn dm_store_pins_keep_state_and_prefer_newer_card() {
        let s = store();
        let old = card(3, 1000);
        s.upsert_pin(&old, Some("p3"), None, None, "request", 1).unwrap();
        s.set_state(&old.dm_key, "ok").unwrap();
        let newer = card(3, 2000);
        s.upsert_pin(&newer, None, Some("h"), None, "request", 2).unwrap();
        let pin = s.get_pin(&old.dm_key).unwrap().unwrap();
        assert_eq!(pin.state, "ok");
        assert_eq!(pin.card.issued_at, 2000);
        assert_eq!(pin.profile_id.as_deref(), Some("p3"));
        assert_eq!(pin.handle.as_deref(), Some("h"));
        // an older card does not replace a newer one
        s.upsert_pin(&old, None, None, None, "request", 3).unwrap();
        assert_eq!(s.get_pin(&old.dm_key).unwrap().unwrap().card.issued_at, 2000);
        assert_eq!(s.pin_by_profile("p3").unwrap().unwrap().peer_key, old.dm_key);
    }

    #[test]
    fn dm_store_outbox_backoff_and_give_up() {
        let s = store();
        let c = card(4, 1);
        s.upsert_pin(&c, None, None, None, "ok", 1).unwrap();
        let id = "b".repeat(32);
        s.insert_message(&id, &c.dm_key, true, 5, "hello", None, "pending", false).unwrap();
        s.outbox_add(&id, 1_000).unwrap();
        assert_eq!(s.pending_count().unwrap(), 1);
        let due = s.outbox_due(1_000).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].body, "hello");
        s.outbox_failed_attempt(&id, 1_000, crate::dm_p2p_proto::backoff_ms(0)).unwrap();
        assert!(s.outbox_due(1_000 + 59_000).unwrap().is_empty());
        let again = s.outbox_due(1_000 + 60_000).unwrap();
        assert_eq!(again[0].attempts, 1);
        // 30 days later it is given up and marked failed
        assert!(s.outbox_expire(1_000 + OUTBOX_GIVE_UP_MS - 1).unwrap().is_empty());
        assert_eq!(s.outbox_expire(1_000 + OUTBOX_GIVE_UP_MS).unwrap(), vec![id.clone()]);
        assert_eq!(s.thread(&c.dm_key, None, 5).unwrap()[0].status, "failed");
        assert_eq!(s.pending_count().unwrap(), 0);
    }

    #[test]
    fn dm_store_read_marks_only_forward_on_own_messages() {
        let s = store();
        let c = card(5, 1);
        s.upsert_pin(&c, None, None, None, "ok", 1).unwrap();
        let mine = "c".repeat(32);
        let theirs = "d".repeat(32);
        s.insert_message(&mine, &c.dm_key, true, 1, "a", None, "sent", false).unwrap();
        s.insert_message(&theirs, &c.dm_key, false, 2, "b", None, "sent", true).unwrap();
        let changed = s.mark_mine_read(&c.dm_key, &[mine.clone(), theirs.clone(), "e".repeat(32)]).unwrap();
        assert_eq!(changed, vec![mine]);
        // a peer cannot mark a message that belongs to another peer
        assert!(s.mark_mine_read("someone-else", &["c".repeat(32)]).unwrap().is_empty());
    }

    #[test]
    fn dm_store_meta() {
        let s = store();
        assert_eq!(s.meta_get("visibility").unwrap(), None);
        s.meta_set("visibility", "mutuals").unwrap();
        s.meta_set("visibility", "everyone").unwrap();
        assert_eq!(s.meta_get("visibility").unwrap().as_deref(), Some("everyone"));
    }

    #[test]
    fn dm_store_call_history_migrates_from_the_id_keyed_table() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE calls(id TEXT PRIMARY KEY, peer_key TEXT NOT NULL, mine INTEGER NOT NULL, ts INTEGER NOT NULL, outcome TEXT NOT NULL);
             INSERT INTO calls VALUES('1111','pa',1,100,'ended'),('2222','pa',0,200,'missed'),('3333','pb',0,150,'missed');",
        )
        .unwrap();
        let s = Store::init(conn, [9u8; 32]).unwrap();
        assert_eq!(s.calls_of("pa", 10).unwrap().iter().map(|l| (l.id.as_str(), l.ts)).collect::<Vec<_>>(), vec![("1111", 100), ("2222", 200)]);
        assert_eq!(s.calls_of("pb", 10).unwrap().len(), 1);
        // the old table is gone, a repeated id is a new line, and opening again changes nothing
        assert!(s.insert_call("1111", "pa", true, 300, "ended").unwrap());
        assert_eq!(s.calls_of("pa", 10).unwrap().len(), 3);
        let again = s.lock().unwrap().query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='calls'", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(again, 0);
    }

    #[test]
    fn dm_store_call_history_is_one_line_per_call() {
        let s = store();
        let (a, b) = ("a".repeat(43), "b".repeat(43));
        assert!(s.insert_call(&"1".repeat(32), &a, true, 100, "ended").unwrap());
        assert!(s.insert_call(&"2".repeat(32), &a, false, 200, "missed").unwrap());
        assert!(s.insert_call(&"3".repeat(32), &b, false, 150, "missed").unwrap());
        // a made-up outcome is refused
        assert!(s.insert_call(&"4".repeat(32), &a, true, 300, "ended 00:12").is_err());
        let lines = s.calls_of(&a, 50).unwrap();
        assert_eq!(lines.iter().map(|l| (l.mine, l.ts, l.outcome.as_str())).collect::<Vec<_>>(), vec![(true, 100, "ended"), (false, 200, "missed")]);
        assert_eq!(s.calls_of(&b, 50).unwrap().len(), 1);
        assert!(s.calls_of(&"c".repeat(43), 50).unwrap().is_empty());
    }
}

#[cfg(test)]
mod dm_store_v2_tests {
    use super::*;
    use crate::dm_p2p_proto::{make_card, make_own_device_card_v2, sign_device_entry, DmKey, MAX_CARD_LIFETIME_MS};

    const NOW: i64 = 1_700_000_000_000;

    fn store() -> Store {
        Store::open_memory([9u8; 32]).unwrap()
    }

    fn key(n: u8) -> DmKey {
        DmKey::from_seed(&[n; 32])
    }

    fn entry(primary: &DmKey, n: u8) -> DeviceEntry {
        let k = key(n);
        sign_device_entry(primary, &k.public_b64(), &k.enc_public_b64(), &k.onion(), NOW)
    }

    #[test]
    fn dm_store_v1_pins_are_unchanged_next_to_v2_tables() {
        let s = store();
        let card = make_card(&key(1), None, NOW, MAX_CARD_LIFETIME_MS);
        s.upsert_pin(&card, Some("p1"), None, None, "ok", NOW).unwrap();
        assert_eq!(s.get_pin(&card.dm_key).unwrap().unwrap().card, card);
        assert!(s.own_devices().unwrap().is_empty());
        assert!(s.peer_card_v2(&card.dm_key).unwrap().is_none());
    }

    #[test]
    fn dm_store_own_devices_roundtrip() {
        let s = store();
        let a = key(1);
        let (one, two) = (entry(&a, 2), entry(&a, 3));
        s.own_device_put(&two).unwrap();
        s.own_device_put(&one).unwrap();
        s.own_device_put(&one).unwrap();
        let list = s.own_devices().unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.contains(&one) && list.contains(&two));
        assert!(s.own_device_remove(&one.dm_key).unwrap());
        assert!(!s.own_device_remove(&one.dm_key).unwrap());
        assert_eq!(s.own_devices().unwrap(), vec![two]);
    }

    #[test]
    fn dm_store_link_offer_is_burnt_once_and_remembered_for_a_day() {
        let s = store();
        assert!(s.link_consume("nonce-a", NOW).unwrap());
        assert!(!s.link_consume("nonce-a", NOW + 1).unwrap());
        assert!(s.link_consume("nonce-b", NOW + 2).unwrap());
        let day = 24 * 60 * 60 * 1000;
        assert!(!s.link_consume("nonce-a", NOW + day - 1).unwrap());
        // after a day the record is dropped; an offer that old is already refused as expired
        assert!(s.link_consume("nonce-a", NOW + day + 10).unwrap());
    }

    #[test]
    fn dm_store_history_is_encrypted_at_rest_and_read_back_in_order() {
        let s = store();
        let peer = key(5).public_b64();
        s.insert_message(&format!("{:032x}", 2), &peer, true, NOW + 20, "second secret", None, "sent", false).unwrap();
        s.insert_message(&format!("{:032x}", 1), &peer, false, NOW + 10, "first secret", Some(&format!("{:032x}", 9)), "sent", false).unwrap();
        let rows = s.messages_since(NOW, 10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].body.as_str(), rows[0].mine), ("first secret", false));
        assert_eq!(rows[0].reply_to.as_deref(), Some(format!("{:032x}", 9).as_str()));
        assert_eq!(rows[1].body, "second secret");
        assert_eq!(s.messages_since(NOW + 15, 10).unwrap().len(), 1);
        assert_eq!(s.messages_since(NOW, 1).unwrap().len(), 1);
        let conn = s.conn.lock().unwrap();
        let blob: Vec<u8> = conn.query_row("SELECT body FROM messages WHERE ts=?1", params![NOW + 10], |r| r.get(0)).unwrap();
        assert!(!blob.windows(5).any(|w| w == "first".as_bytes()));
    }

    #[test]
    fn dm_store_peer_card_v2_reports_new_devices_and_ignores_old_cards() {
        let s = store();
        let a = key(1);
        let first = make_own_device_card_v2(&a, &[], None, NOW, MAX_CARD_LIFETIME_MS);
        assert_eq!(s.peer_card_v2_put(&first, NOW).unwrap(), Vec::<String>::new());
        let second = make_own_device_card_v2(&a, &[entry(&a, 2)], None, NOW + 1000, MAX_CARD_LIFETIME_MS);
        assert_eq!(s.peer_card_v2_put(&second, NOW + 1000).unwrap(), vec![key(2).public_b64()]);
        assert_eq!(s.peer_card_v2(&a.public_b64()).unwrap().unwrap(), second);
        // an older card, or the same card again, changes nothing and reports nothing
        assert!(s.peer_card_v2_put(&first, NOW + 1000).unwrap().is_empty());
        assert!(s.peer_card_v2_put(&second, NOW + 1000).unwrap().is_empty());
        assert_eq!(s.peer_card_v2(&a.public_b64()).unwrap().unwrap(), second);
        // a card with a device the primary did not certify is never stored
        let mut forged = make_own_device_card_v2(&a, &[entry(&key(9), 3)], None, NOW + 2000, MAX_CARD_LIFETIME_MS);
        assert!(s.peer_card_v2_put(&forged, NOW + 2000).is_err());
        forged.devices.clear();
        assert!(s.peer_card_v2_put(&forged, NOW + 2000).is_err());
        assert_eq!(s.peer_card_v2(&a.public_b64()).unwrap().unwrap(), second);
    }
}
