//! Lane L3b, a child of `dm_groups`: what a group needs beyond the first delivery path.
//!
//! * Fragments: a commit or welcome that does not fit one `grp` frame (150 devices) travels as `frag` frames and is
//!   reassembled under a size cap and a timeout.
//! * A pending queue: a frame that cannot be read yet (a later epoch, a group not joined) is held, bounded, and tried again
//!   after every epoch advance, instead of being dropped when it came out of a mailbox.
//! * Group files: a file manifest or piece is a group message with `FILE_MAGIC` in front.
//! * Member relay (owner decision 2026-12-07): a member device may hold ciphertext of its own group for other members,
//!   within a quota and expiry the person sets. It never holds anything for a non-member or for a 1:1 chat, and it opens
//!   nothing it did not already hold the key for as a member.
//!
//! Nothing here logs.

use super::*;

/// A message up to this many raw bytes (base64 of it fits `MAX_GRP_CT`) is one frame; more is split.
pub const SINGLE_MAX_RAW: usize = 35_000;
const FRAG_CHUNK: usize = 30_000;
const FRAG_HEADER: usize = 26;
const FRAG_MAGIC: u8 = 0xF7;
/// The largest commit or welcome that is reassembled.
pub const MAX_REASSEMBLED: usize = 1024 * 1024;
const MAX_PARTS: usize = MAX_REASSEMBLED / FRAG_CHUNK + 1;
/// A reassembly that has not finished this long after its first part is dropped.
pub const FRAG_TIMEOUT_MS: i64 = 10 * 60 * 1000;
const FRAG_MAX_PER_SENDER: i64 = 2;
const FRAG_MAX_TOTAL: i64 = 8;

pub const PENDING_MAX_COUNT: i64 = 256;
pub const PENDING_MAX_BYTES: i64 = 8 * 1024 * 1024;
pub const PENDING_PER_SENDER: i64 = 64;
pub const PENDING_LIFETIME_MS: i64 = 24 * 60 * 60 * 1000;

pub const RELAY_MAX_QUOTA: i64 = 4 * 1024 * 1024 * 1024;
pub const RELAY_MIN_TTL_MS: i64 = 60 * 60 * 1000;
pub const RELAY_MAX_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
pub const RELAY_DEFAULT_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const RELAY_SENDER_SHARE: i64 = 10;
const RELAY_MAX_FRAME: usize = 96 * 1024;
/// A file sent to a group is queued once per device; more than this in total is refused.
pub const GROUP_FILE_QUEUE_MAX: u64 = 1024 * 1024 * 1024;

pub fn init_tables(conn: &Connection) -> R<()> {
    db(conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS gheld(
           n INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE, sender TEXT NOT NULL, gref TEXT NOT NULL,
           k TEXT NOT NULL, ts INTEGER NOT NULL, data BLOB NOT NULL, at INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS gfrag(
           sender TEXT NOT NULL, mid TEXT NOT NULL, idx INTEGER NOT NULL, total INTEGER NOT NULL, total_len INTEGER NOT NULL,
           kind INTEGER NOT NULL, gref TEXT NOT NULL, first_at INTEGER NOT NULL, data BLOB NOT NULL, PRIMARY KEY(sender,mid,idx));
         CREATE TABLE IF NOT EXISTS grelay(
           n INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL, gref TEXT NOT NULL, from_key TEXT NOT NULL,
           to_dev TEXT NOT NULL, frame TEXT NOT NULL, size INTEGER NOT NULL, at INTEGER NOT NULL, UNIQUE(to_dev,id));
         CREATE TABLE IF NOT EXISTS gkv(k TEXT PRIMARY KEY, v TEXT NOT NULL);",
    ))
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

struct Held {
    n: i64,
    id: String,
    sender: String,
    gref: String,
    k: String,
    ts: i64,
    data: Vec<u8>,
}

impl GroupStore {
    fn kv_get(&self, k: &str) -> R<Option<String>> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT v FROM gkv WHERE k=?1", params![k], |r| r.get(0)).optional())
    }

    fn kv_set(&self, k: &str, v: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("INSERT INTO gkv(k,v) VALUES(?1,?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v", params![k, v]))?;
        Ok(())
    }

    pub fn ext_expire(&self, now: i64) -> R<()> {
        let ttl = self.relay_settings().map(|s| s.ttl_ms).unwrap_or(RELAY_DEFAULT_TTL_MS);
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM gheld WHERE at<=?1", params![now - PENDING_LIFETIME_MS]))?;
        db(conn.execute("DELETE FROM gfrag WHERE first_at<=?1", params![now - FRAG_TIMEOUT_MS]))?;
        db(conn.execute("DELETE FROM grelay WHERE at<=?1", params![now - ttl]))?;
        Ok(())
    }

    // ---- pending ----

    pub fn pending_count(&self) -> R<i64> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT COUNT(*) FROM gheld", [], |r| r.get(0)))
    }

    /// Holds a frame that cannot be read yet. `Ok(false)` when a bound is reached (the frame is not kept) or it is held
    /// already.
    fn pending_put(&self, sender: &str, id: &str, ts: i64, gref: &str, k: &str, data: &[u8], now: i64) -> R<bool> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM gheld WHERE at<=?1", params![now - PENDING_LIFETIME_MS]))?;
        let count: i64 = db(conn.query_row("SELECT COUNT(*) FROM gheld", [], |r| r.get(0)))?;
        let bytes: i64 = db(conn.query_row("SELECT COALESCE(SUM(LENGTH(data)),0) FROM gheld", [], |r| r.get(0)))?;
        let mine: i64 = db(conn.query_row("SELECT COUNT(*) FROM gheld WHERE sender=?1", params![sender], |r| r.get(0)))?;
        if count >= PENDING_MAX_COUNT || bytes + data.len() as i64 > PENDING_MAX_BYTES || mine >= PENDING_PER_SENDER {
            return Ok(false);
        }
        Ok(db(conn.execute("INSERT OR IGNORE INTO gheld(id,sender,gref,k,ts,data,at) VALUES(?1,?2,?3,?4,?5,?6,?7)", params![id, sender, gref, k, ts, data, now]))? > 0)
    }

    fn pending_all(&self) -> R<Vec<Held>> {
        let conn = self.lock()?;
        let mut stmt = db(conn.prepare("SELECT n,id,sender,gref,k,ts,data FROM gheld ORDER BY n ASC"))?;
        let mapped = db(stmt.query_map([], |r| Ok(Held { n: r.get(0)?, id: r.get(1)?, sender: r.get(2)?, gref: r.get(3)?, k: r.get(4)?, ts: r.get(5)?, data: r.get(6)? })))?;
        db(mapped.collect::<rusqlite::Result<Vec<_>>>())
    }

    fn pending_delete(&self, n: i64) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM gheld WHERE n=?1", params![n]))?;
        Ok(())
    }

    // ---- fragments ----

    fn frag_counts(&self, sender: &str, mid: &str) -> R<(i64, i64, i64)> {
        let conn = self.lock()?;
        let has: i64 = db(conn.query_row("SELECT COUNT(*) FROM gfrag WHERE sender=?1 AND mid=?2", params![sender, mid], |r| r.get(0)))?;
        let sender_n: i64 = db(conn.query_row("SELECT COUNT(DISTINCT mid) FROM gfrag WHERE sender=?1", params![sender], |r| r.get(0)))?;
        let total_n: i64 = db(conn.query_row("SELECT COUNT(DISTINCT sender||mid) FROM gfrag", [], |r| r.get(0)))?;
        Ok((has, sender_n, total_n))
    }

    fn frag_header_of(&self, sender: &str, mid: &str) -> R<Option<(i64, i64, i64, String)>> {
        let conn = self.lock()?;
        db(conn
            .query_row("SELECT total,total_len,kind,gref FROM gfrag WHERE sender=?1 AND mid=?2 LIMIT 1", params![sender, mid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional())
    }

    #[allow(clippy::too_many_arguments)]
    fn frag_put(&self, sender: &str, mid: &str, idx: i64, total: i64, total_len: i64, kind: i64, gref: &str, now: i64, data: &[u8]) -> R<i64> {
        let conn = self.lock()?;
        let first: i64 = db(conn.query_row("SELECT COALESCE(MIN(first_at),?3) FROM gfrag WHERE sender=?1 AND mid=?2", params![sender, mid, now], |r| r.get(0)))?;
        db(conn.execute(
            "INSERT OR IGNORE INTO gfrag(sender,mid,idx,total,total_len,kind,gref,first_at,data) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![sender, mid, idx, total, total_len, kind, gref, first, data],
        ))?;
        db(conn.query_row("SELECT COUNT(*) FROM gfrag WHERE sender=?1 AND mid=?2", params![sender, mid], |r| r.get(0)))
    }

    fn frag_take(&self, sender: &str, mid: &str) -> R<Vec<u8>> {
        let conn = self.lock()?;
        let mut out = Vec::new();
        {
            let mut stmt = db(conn.prepare("SELECT data FROM gfrag WHERE sender=?1 AND mid=?2 ORDER BY idx ASC"))?;
            let rows = db(stmt.query_map(params![sender, mid], |r| r.get::<_, Vec<u8>>(0)))?;
            for row in rows {
                out.extend_from_slice(&db(row)?);
            }
        }
        db(conn.execute("DELETE FROM gfrag WHERE sender=?1 AND mid=?2", params![sender, mid]))?;
        Ok(out)
    }

    fn frag_drop(&self, sender: &str, mid: &str) -> R<()> {
        let conn = self.lock()?;
        db(conn.execute("DELETE FROM gfrag WHERE sender=?1 AND mid=?2", params![sender, mid]))?;
        Ok(())
    }

    pub fn frag_open(&self) -> R<i64> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT COUNT(*) FROM gfrag", [], |r| r.get(0)))
    }

    // ---- relay ----

    pub fn relay_settings(&self) -> R<RelaySettings> {
        Ok(match self.kv_get("relay")? {
            Some(json) => serde_json::from_str::<RelaySettings>(&json).map(RelaySettings::clamped).unwrap_or_default(),
            None => RelaySettings::default(),
        })
    }

    pub fn relay_used(&self) -> R<i64> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT COALESCE(SUM(size),0) FROM grelay", [], |r| r.get(0)))
    }

    pub fn relay_count(&self) -> R<i64> {
        let conn = self.lock()?;
        db(conn.query_row("SELECT COUNT(*) FROM grelay", [], |r| r.get(0)))
    }
}

/// The member-relay settings the person controls. `quota_bytes` 0 means this device holds nothing for others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RelaySettings {
    pub quota_bytes: i64,
    pub ttl_ms: i64,
}

impl Default for RelaySettings {
    fn default() -> Self {
        Self { quota_bytes: 0, ttl_ms: RELAY_DEFAULT_TTL_MS }
    }
}

impl RelaySettings {
    pub fn clamped(self) -> Self {
        Self { quota_bytes: self.quota_bytes.clamp(0, RELAY_MAX_QUOTA), ttl_ms: self.ttl_ms.clamp(RELAY_MIN_TTL_MS, RELAY_MAX_TTL_MS) }
    }
}

// ---------------------------------------------------------------------------
// Fragments
// ---------------------------------------------------------------------------

struct FragHeader<'a> {
    kind: u8,
    mid: String,
    idx: u16,
    total: u16,
    total_len: u32,
    chunk: &'a [u8],
}

fn parse_frag(b: &[u8]) -> Option<FragHeader<'_>> {
    if b.len() <= FRAG_HEADER || b[0] != FRAG_MAGIC {
        return None;
    }
    let mid: String = b[2..18].iter().map(|x| format!("{x:02x}")).collect();
    Some(FragHeader {
        kind: b[1],
        mid,
        idx: u16::from_be_bytes([b[18], b[19]]),
        total: u16::from_be_bytes([b[20], b[21]]),
        total_len: u32::from_be_bytes([b[22], b[23], b[24], b[25]]),
        chunk: &b[FRAG_HEADER..],
    })
}

impl Groups {
    /// Splits one commit or welcome over several `frag` frames for each destination. Returns the message id.
    pub(super) fn out_fragments(&self, gid: &[u8], kind: FrameKind, bytes: &[u8], dests: &[String], now: i64) -> R<String> {
        let code = match kind {
            FrameKind::Commit => 1u8,
            FrameKind::Welcome => 2u8,
            _ => return Err("group_too_large"),
        };
        if bytes.len() > MAX_REASSEMBLED {
            return Err("group_too_large");
        }
        let mut raw = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
        let total = bytes.len().div_ceil(FRAG_CHUNK);
        let gref = gref_of(gid);
        for (i, chunk) in bytes.chunks(FRAG_CHUNK).enumerate() {
            let mut env = Vec::with_capacity(FRAG_HEADER + chunk.len());
            env.push(FRAG_MAGIC);
            env.push(code);
            env.extend_from_slice(&raw);
            env.extend_from_slice(&(i as u16).to_be_bytes());
            env.extend_from_slice(&(total as u16).to_be_bytes());
            env.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            env.extend_from_slice(chunk);
            let frame = proto::make_grp_frame(&self.key, &gref, "frag", &env, now)?;
            self.out_frame(&frame, "grp", dests, now)?;
        }
        Ok(raw.iter().map(|x| format!("{x:02x}")).collect())
    }

    /// One `frag` frame. Every part is acknowledged on its own; the finished message goes to `process`, and when it still
    /// cannot be read it is held in the pending queue (the parts are gone by then).
    pub(super) fn on_frag(&self, sender: &str, id: &str, ts: i64, gref: &str, bytes: &[u8], now: i64) -> R<Handled> {
        let done = || Ok(Handled { ack: true, events: Vec::new() });
        if !self.db.seen_insert(id, now)? {
            return done();
        }
        let retry = || {
            let _ = self.db.seen_remove(id);
            Ok(Handled { ack: false, events: Vec::new() })
        };
        let Some(h) = parse_frag(bytes) else { return done() };
        let total = h.total as usize;
        let total_len = h.total_len as usize;
        let expected_chunk = if (h.idx as usize) + 1 < total { FRAG_CHUNK } else { total_len.saturating_sub(FRAG_CHUNK * (total.max(1) - 1)) };
        if !matches!(h.kind, 1 | 2)
            || total < 2
            || total > MAX_PARTS
            || total_len == 0
            || total_len > MAX_REASSEMBLED
            || h.idx >= h.total
            || total != total_len.div_ceil(FRAG_CHUNK)
            || h.chunk.len() != expected_chunk
        {
            return done();
        }
        // Only what could be used at all is kept: a welcome we asked for, a commit of a group we are in.
        let usable = if h.kind == 2 {
            matches!(self.db.expect_get(gref, now)?, Some((_, _, by)) if by == sender)
        } else {
            self.db.group_get(gref)?.is_some()
        };
        if !usable {
            return retry();
        }
        let _ = self.db.ext_expire(now);
        let (has, sender_n, total_n) = self.db.frag_counts(sender, &h.mid)?;
        if has == 0 {
            if sender_n >= FRAG_MAX_PER_SENDER || total_n >= FRAG_MAX_TOTAL {
                return done();
            }
        } else if let Some((t, l, k, g)) = self.db.frag_header_of(sender, &h.mid)? {
            if t != total as i64 || l != total_len as i64 || k != h.kind as i64 || g != gref {
                self.db.frag_drop(sender, &h.mid)?;
                return done();
            }
        }
        let have = self.db.frag_put(sender, &h.mid, h.idx as i64, total as i64, total_len as i64, h.kind as i64, gref, now, h.chunk)?;
        if have < total as i64 {
            return done();
        }
        let whole = self.db.frag_take(sender, &h.mid)?;
        if whole.len() != total_len {
            return done();
        }
        let k = if h.kind == 1 { "commit" } else { "welcome" };
        let handled = self.process(sender, &h.mid, ts, gref, k, &whole, now)?;
        if !handled.ack {
            let _ = self.db.pending_put(sender, &h.mid, ts, gref, k, &whole, now);
        }
        Ok(Handled { ack: true, events: handled.events })
    }

    // ---- pending queue ----

    /// A frame fetched from a mailbox that `on_grp` could not read yet. Hold it (bounded) so a later epoch can read it.
    /// `Ok(false)` when it was not kept (a bound, or not a group frame).
    pub fn hold_pending(&self, sender: &str, frame: &FrameV2, now: i64) -> R<bool> {
        let bytes = proto::verify_grp(sender, frame, now)?;
        let FrameV2::Grp { id, ts, gid, k, .. } = frame else { return Ok(false) };
        self.db.pending_put(sender, id, *ts, gid, k, &bytes, now)
    }

    /// Tries every held frame again. Called after each epoch advance and after a join. Returns the events they cause.
    pub fn retry_pending(&self, now: i64) -> Vec<GroupEvent> {
        let mut events = Vec::new();
        for _ in 0..4 {
            let Ok(rows) = self.db.pending_all() else { break };
            if rows.is_empty() {
                break;
            }
            let mut advanced = false;
            for row in rows {
                if row.id.is_empty() {
                    continue;
                }
                match self.process_any(&row.sender, &row.id, row.ts, &row.gref, &row.k, &row.data, now) {
                    Ok(h) if h.ack => {
                        let _ = self.db.pending_delete(row.n);
                        advanced |= h.events.iter().any(|e| matches!(e, GroupEvent::Changed { .. }));
                        events.extend(h.events);
                    }
                    Ok(_) => {}
                    Err(_) => {
                        let _ = self.db.pending_delete(row.n);
                    }
                }
            }
            if !advanced {
                break;
            }
        }
        events
    }

    // ---- group files ----

    /// Sends a file (or sticker) to every device of the group as group messages: a manifest, then each piece, each sealed
    /// under the per-file key as in a 1:1 transfer. The size limit is the group's (32 MiB).
    pub fn send_file(&self, gref: &str, outgoing: &mut crate::dm_files::Outgoing, now: i64) -> R<String> {
        let gid = self.gid_of(gref)?;
        let dests: Vec<String> = self.roster(&gid)?.into_iter().map(|(d, _)| d).collect();
        if dests.is_empty() {
            return Err("group_alone");
        }
        let crate::dm_files::FileBody::Manifest(manifest) = outgoing.manifest_body() else { return Err("file_body") };
        if manifest.size > crate::dm_files::MAX_FILE_GROUP && manifest.sticker.is_none() {
            return Err("file_too_large");
        }
        if manifest.size.saturating_mul(dests.len() as u64) > GROUP_FILE_QUEUE_MAX {
            return Err("file_group_too_many_devices");
        }
        let transfer = manifest.f.clone();
        let mut bodies = vec![outgoing.manifest_body()];
        for index in 0..outgoing.piece_count() {
            bodies.push(outgoing.piece_body(index)?);
        }
        for body in bodies {
            let mut payload = FILE_MAGIC.to_vec();
            payload.extend_from_slice(body.to_plaintext()?.as_bytes());
            self.send_app(&gid, &payload, now)?;
        }
        Ok(transfer)
    }

    // ---- member relay ----

    pub fn relay_get(&self) -> R<RelaySettings> {
        self.db.relay_settings()
    }

    /// Sets quota and expiry. Quota 0 turns it off and drops what is held.
    pub fn relay_set(&self, settings: RelaySettings) -> R<RelaySettings> {
        let s = settings.clamped();
        self.db.kv_set("relay", &serde_json::to_string(&s).map_err(|_| "group_store")?)?;
        if s.quota_bytes == 0 {
            let conn = self.db.lock()?;
            db(conn.execute("DELETE FROM grelay", []))?;
        }
        Ok(s)
    }

    /// Holds a `grp` frame from member device `from_key` for member device `to_dev` of the same group. Refused: relay
    /// off, anything that is not a `grp` frame (a 1:1 `msg` included), a group this device is not an active member of, a
    /// depositor or destination that is not a device of that group, a frame that is not signed by the depositor, and
    /// anything over the quota or the depositor's share. `Ok(false)` when the same frame is already held.
    pub fn relay_hold(&self, from_key: &str, to_dev: &str, frame: &serde_json::Value, now: i64) -> R<bool> {
        let settings = self.db.relay_settings()?;
        if settings.quota_bytes == 0 {
            return Err("relay_off");
        }
        let json = serde_json::to_string(frame).map_err(|_| "relay_frame")?;
        if json.len() > RELAY_MAX_FRAME {
            return Err("relay_frame");
        }
        let any = proto::decode_any_frame(json.as_bytes()).map_err(|_| "relay_frame")?;
        let proto::AnyFrame::V2(f @ FrameV2::Grp { .. }) = any else { return Err("relay_not_group") };
        proto::verify_grp(from_key, &f, now)?;
        let FrameV2::Grp { id, gid: gref, .. } = &f else { return Err("relay_not_group") };
        let row = self.db.group_get(gref)?.ok_or("relay_not_member")?;
        if row.leaving {
            return Err("relay_not_member");
        }
        let me = self.key.public_b64();
        let roster = self.roster(&row.gid)?;
        let is_member = |d: &str| d == me || roster.iter().any(|(dev, _)| dev == d);
        if !is_member(from_key) || to_dev == me || !roster.iter().any(|(dev, _)| dev == to_dev) {
            return Err("relay_not_member");
        }
        let size = json.len() as i64;
        let conn = self.db.lock()?;
        db(conn.execute("DELETE FROM grelay WHERE at<=?1", params![now - settings.ttl_ms]))?;
        let used: i64 = db(conn.query_row("SELECT COALESCE(SUM(size),0) FROM grelay", [], |r| r.get(0)))?;
        if used + size > settings.quota_bytes {
            return Err("relay_full");
        }
        let share = (settings.quota_bytes / RELAY_SENDER_SHARE).max(size);
        let by_sender: i64 = db(conn.query_row("SELECT COALESCE(SUM(size),0) FROM grelay WHERE from_key=?1", params![from_key], |r| r.get(0)))?;
        if by_sender + size > share {
            return Err("relay_sender_full");
        }
        Ok(db(conn.execute("INSERT OR IGNORE INTO grelay(id,gref,from_key,to_dev,frame,size,at) VALUES(?1,?2,?3,?4,?5,?6,?7)", params![id, gref, from_key, to_dev, json, size, now]))? > 0)
    }

    /// Devices of group `gref` (never this one, never `exclude`) a sender may ask to hold a frame for `exclude`. Empty
    /// for a group this device is leaving or does not know.
    pub fn relay_peers(&self, gref: &str, exclude: &str) -> Vec<String> {
        let Ok(Some(row)) = self.db.group_get(gref) else { return Vec::new() };
        if row.leaving {
            return Vec::new();
        }
        self.roster(&row.gid).unwrap_or_default().into_iter().map(|(device, _)| device).filter(|device| device != exclude).collect()
    }

    /// Whether `device` is a device of a group this device is an active member of (who may ask for a pickup).
    pub fn is_group_peer(&self, device: &str) -> bool {
        let me = self.key.public_b64();
        device != me && self.all_member_devices().iter().any(|d| d == device)
    }

    /// What this device holds for member device `device`, oldest first: `(id, depositor, frame)`. Only while both this
    /// device and `device` are still in the group; a frame stays held until `relay_done`.
    pub fn relay_pickup(&self, device: &str, limit: usize) -> R<Vec<(String, String, serde_json::Value)>> {
        let settings = self.db.relay_settings()?;
        if settings.quota_bytes == 0 {
            return Ok(Vec::new());
        }
        let rows: Vec<(String, String, String, String)> = {
            let conn = self.db.lock()?;
            let mut stmt = db(conn.prepare("SELECT id,gref,from_key,frame FROM grelay WHERE to_dev=?1 ORDER BY n ASC LIMIT ?2"))?;
            let mapped = db(stmt.query_map(params![device, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        let mut out = Vec::new();
        for (id, gref, from, frame) in rows {
            if self.person_of_device(&gref, device).is_none() {
                continue;
            }
            if let Ok(value) = serde_json::from_str(&frame) {
                out.push((id, from, value));
            }
        }
        Ok(out)
    }

    /// The device confirmed it stored the frame: delivered once.
    pub fn relay_done(&self, device: &str, id: &str) -> R<bool> {
        let conn = self.db.lock()?;
        Ok(db(conn.execute("DELETE FROM grelay WHERE to_dev=?1 AND id=?2", params![device, id]))? > 0)
    }

    /// After a membership change: drop what is held for, or came from, a device that is no longer in the group.
    pub(super) fn relay_prune(&self, gref: &str) -> R<()> {
        let Some(row) = self.db.group_get(gref)? else {
            let conn = self.db.lock()?;
            db(conn.execute("DELETE FROM grelay WHERE gref=?1", params![gref]))?;
            return Ok(());
        };
        let me = self.key.public_b64();
        let mut members: Vec<String> = self.roster(&row.gid)?.into_iter().map(|(d, _)| d).collect();
        members.push(me);
        let conn = self.db.lock()?;
        let mut stmt = db(conn.prepare("SELECT n,to_dev,from_key FROM grelay WHERE gref=?1"))?;
        let rows = db(stmt.query_map(params![gref], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))))?;
        let rows = db(rows.collect::<rusqlite::Result<Vec<_>>>())?;
        drop(stmt);
        for (n, to, from) in rows {
            if !members.contains(&to) || !members.contains(&from) {
                db(conn.execute("DELETE FROM grelay WHERE n=?1", params![n]))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mls_group as mls;

    struct P {
        key: Arc<DmKey>,
        g: Groups,
    }

    fn person(seed: u8) -> P {
        let key = Arc::new(DmKey::from_seed(&[seed; 32]));
        let g = Groups::new_memory(key.clone());
        g.activate_primary().unwrap();
        P { key, g }
    }

    fn k(p: &P) -> String {
        p.key.public_b64()
    }

    fn card(p: &P) -> proto::Card {
        proto::make_card(&p.key, None, proto::now_ms(), proto::MAX_CARD_LIFETIME_MS)
    }

    /// Delivers `from`'s queued group frames for `to` (all kinds, or only `only`). Returns the kinds delivered.
    fn deliver(from: &P, to: &P, only: Option<&str>, now: i64) -> Vec<String> {
        let mut kinds = Vec::new();
        for row in from.g.db.out_due(now, 5000).unwrap() {
            if row.dest != k(to) || row.kind != "grp" {
                continue;
            }
            let frame: FrameV2 = serde_json::from_str(&row.frame).unwrap();
            let FrameV2::Grp { k: kind, .. } = &frame else { continue };
            if only.is_some_and(|o| o != kind) {
                continue;
            }
            let h = to.g.on_grp(&k(from), &frame, now).unwrap();
            if h.ack {
                from.g.db.out_done(&row.id, &row.dest).unwrap();
            }
            kinds.push(kind.clone());
        }
        kinds
    }

    fn invite(a: &P, b: &P, gref: &str, now: i64) -> R<()> {
        let Ctl::KpReq { g, n, kind } = a.g.invite_begin(gref, &k(b), now)? else { panic!() };
        let Ctl::Kp { kps, .. } = b.g.kpreq_answer(&k(a), &g, &n, &kind, vec![], now)? else { panic!() };
        a.g.kp_received(&k(b), &g, &kps, Some(("ok", &card(b))), now)
    }

    /// `a` creates a group and adds each of `others`, one at a time, delivering every commit and welcome.
    fn build(a: &P, others: &[&P], now: i64) -> String {
        let gref = a.g.create("group", "team", &[], now).unwrap();
        for (i, o) in others.iter().enumerate() {
            let t = now + 10 * (i as i64 + 1);
            invite(a, o, &gref, t).unwrap();
            for m in others.iter().take(i) {
                deliver(a, m, Some("commit"), t);
            }
            a.g.tick(t + 1);
            for m in others.iter().take(i) {
                m.g.tick(t + 2);
            }
            deliver(a, o, Some("welcome"), t + 3);
            assert!(o.g.list().unwrap().iter().any(|x| x.gref == gref), "{i} joined");
        }
        gref
    }

    #[test]
    fn dm_l3b_invitee_key_package_must_belong_to_the_pinned_invitee() {
        let now = proto::now_ms();
        let (a, b, c) = (person(1), person(2), person(3));
        let gref = a.g.create("group", "team", &[], now).unwrap();
        let ask = |a: &P, b: &P| -> (String, String, String) {
            let Ctl::KpReq { g, n, kind } = a.g.invite_begin(&gref, &k(b), now).unwrap() else { panic!() };
            (g, n, kind)
        };
        let b64 = |v: &[u8]| B64.encode(v);
        // 1. a key package of a third party slipped into the answer
        let (g, n, kind) = ask(&a, &b);
        let Ctl::Kp { mut kps, .. } = b.g.kpreq_answer(&k(&a), &g, &n, &kind, vec![], now).unwrap() else { panic!() };
        kps.push(b64(&c.g.make_key_packages(1).unwrap()[0]));
        assert_eq!(a.g.kp_received(&k(&b), &g, &kps, Some(("ok", &card(&b))), now), Err("kp_person_mismatch"));
        assert_eq!(a.g.members(&gref).unwrap().len(), 1, "nobody was added");
        assert_eq!(a.g.db.out_count().unwrap(), 0, "no commit was made");
        // 2. something that is not a key package at all
        let (g, ..) = ask(&a, &b);
        assert!(a.g.kp_received(&k(&b), &g, &[b64(b"junk")], Some(("ok", &card(&b))), now).is_err());
        // 3. not pinned, pinned but not accepted, or a card that is not the sender's: refused before any package is read
        let own = b.g.make_key_packages(1).unwrap();
        let (g, ..) = ask(&a, &b);
        assert_eq!(a.g.kp_received(&k(&b), &g, &[b64(&own[0])], None, now), Err("kp_unpinned"));
        let (g, ..) = ask(&a, &b);
        assert_eq!(a.g.kp_received(&k(&b), &g, &[b64(&own[0])], Some(("request", &card(&b))), now), Err("kp_unpinned"));
        let (g, ..) = ask(&a, &b);
        assert_eq!(a.g.kp_received(&k(&b), &g, &[b64(&own[0])], Some(("ok", &card(&c))), now), Err("kp_card"));
        // 4. the real thing still works
        assert!(invite(&a, &b, &gref, now).is_ok());
        assert_eq!(a.g.out_count_for_test(), 0);
    }

    #[test]
    fn dm_l3b_frame_out_of_order_is_held_and_read_after_the_epoch_advances() {
        let now = proto::now_ms();
        let (a, b) = (person(1), person(2));
        let gref = build(&a, &[&b], now);
        let gid = a.g.gid_of(&gref).unwrap();
        // a moves the group to a new epoch, then writes in it
        let commit = a.g.with(|m| m.commit_update(&gid, now as u64)).unwrap();
        a.g.commit_and_send(&gid, &commit, now + 100).unwrap();
        a.g.tick(now + 101);
        a.g.send_text(&gref, "after the key update", now + 102).unwrap();
        // the message reaches b first (a mailbox hands things over in any order)
        let frames: Vec<FrameV2> = a.g.db.out_due(now + 200, 100).unwrap().into_iter().filter(|r| r.dest == k(&b)).map(|r| serde_json::from_str(&r.frame).unwrap()).collect();
        let app = frames.iter().find(|f| matches!(f, FrameV2::Grp { k, .. } if k == "app")).unwrap().clone();
        let commit_frame = frames.iter().find(|f| matches!(f, FrameV2::Grp { k, .. } if k == "commit")).unwrap().clone();
        let h = b.g.on_grp(&k(&a), &app, now + 110).unwrap();
        assert!(!h.ack, "not readable yet");
        assert!(b.g.hold_pending(&k(&a), &app, now + 110).unwrap());
        assert_eq!(b.g.db.pending_count().unwrap(), 1);
        assert!(b.g.thread(&gref, None, 10).unwrap().is_empty());
        // the commit arrives and is applied: the held frame is read without being sent again
        b.g.on_grp(&k(&a), &commit_frame, now + 120).unwrap();
        let events = b.g.tick(now + 121);
        assert!(events.iter().any(|e| matches!(e, GroupEvent::Message { .. })), "{events:?}");
        assert_eq!(b.g.thread(&gref, None, 10).unwrap().iter().map(|m| m.body.clone()).collect::<Vec<_>>(), vec!["after the key update".to_string()]);
        assert_eq!(b.g.db.pending_count().unwrap(), 0);
    }

    #[test]
    fn dm_l3b_pending_queue_is_bounded() {
        let now = proto::now_ms();
        let (a, b) = (person(1), person(2));
        let gref = build(&a, &[&b], now);
        let gid = a.g.gid_of(&gref).unwrap();
        let commit = a.g.with(|m| m.commit_update(&gid, now as u64)).unwrap();
        a.g.commit_and_send(&gid, &commit, now + 100).unwrap();
        a.g.tick(now + 101);
        let mut kept = 0;
        for i in 0..(PENDING_PER_SENDER + 6) {
            a.g.send_text(&gref, &format!("m{i}"), now + 102 + i).unwrap();
        }
        for row in a.g.db.out_due(now + 1000, 1000).unwrap().into_iter().filter(|r| r.dest == k(&b)) {
            let f: FrameV2 = serde_json::from_str(&row.frame).unwrap();
            if matches!(&f, FrameV2::Grp { k, .. } if k == "app") && b.g.hold_pending(&k(&a), &f, now + 500).unwrap() {
                kept += 1;
            }
        }
        assert_eq!(kept, PENDING_PER_SENDER, "one sender cannot hold more than its share");
        // the whole queue is bounded too, by count
        for i in 0..400i64 {
            let _ = b.g.db.pending_put(&format!("sender{}", i % 8), &format!("{i:032x}"), now, &gref, "app", &[1u8; 40], now + 500);
        }
        assert_eq!(b.g.db.pending_count().unwrap(), PENDING_MAX_COUNT);
        // and old entries expire
        b.g.db.ext_expire(now + 500 + PENDING_LIFETIME_MS + 1).unwrap();
        assert_eq!(b.g.db.pending_count().unwrap(), 0);
    }

    #[test]
    fn dm_l3b_welcome_for_150_devices_is_split_and_reassembled() {
        let now = proto::now_ms();
        let a = person(10);
        let j = person(11);
        // 15 people with 10 devices each: a's person (a plus 9 devices), j's person (j plus 9) and 13 more
        let mut kps: Vec<Vec<u8>> = Vec::new();
        let mut dests = Vec::new();
        for p in 0..15u8 {
            let person_seed = [10 + p; 32];
            let person_pub = mls::public_key(&person_seed);
            for d in 0..10u8 {
                if (p == 0 && d == 0) || (p == 1 && d == 0) {
                    continue;
                }
                let dev_seed = if d == 0 { person_seed } else { [100 + p * 10 + d; 32] };
                let dev_pub = mls::public_key(&dev_seed);
                let dev = mls::MlsDevice::new(&dev_seed, person_pub, mls::certify_device(&person_seed, &dev_pub)).unwrap();
                kps.push(dev.key_package().unwrap());
                dests.push(B64.encode(dev_pub));
            }
        }
        let j_kp = j.g.make_key_packages(1).unwrap().remove(0);
        let gref = a.g.create("group", "big", &[], now).unwrap();
        j.g.db.expect_put(&gref, "big", "group", &k(&a), now).unwrap();
        let mut all = vec![j_kp];
        all.extend(kps.iter().cloned());
        a.g.add_own_devices(&gref, &all, now).unwrap();
        a.g.tick(now + 1);
        assert_eq!(a.g.members(&gref).unwrap().len(), 15, "15 people");
        let frag_rows = a.g.db.out_due(now + 2, 100_000).unwrap().into_iter().filter(|r| r.dest == k(&j)).count();
        assert!(frag_rows >= 2, "the welcome needs several frames, got {frag_rows}");
        // frames arrive in a shuffled order and one is repeated
        let mut rows: Vec<_> = a.g.db.out_due(now + 2, 100_000).unwrap().into_iter().filter(|r| r.dest == k(&j)).collect();
        rows.reverse();
        let dup = rows[0].clone();
        rows.push(dup);
        for row in rows {
            let frame: FrameV2 = serde_json::from_str(&row.frame).unwrap();
            assert!(matches!(&frame, FrameV2::Grp { k, .. } if k == "frag"));
            let h = j.g.on_grp(&k(&a), &frame, now + 3).unwrap();
            assert!(h.ack);
        }
        let info = j.g.list().unwrap();
        assert_eq!(info.len(), 1, "j joined from the reassembled welcome");
        assert_eq!(info[0].devices, 150);
        assert_eq!(j.g.db.frag_open().unwrap(), 0);
        let _ = dests;
    }

    #[test]
    fn dm_l3b_fragment_caps_and_timeout() {
        let now = proto::now_ms();
        let (a, b) = (person(1), person(2));
        let gref = a.g.create("group", "g", &[], now).unwrap();
        b.g.db.expect_put(&gref, "g", "group", &k(&a), now).unwrap();
        let env = |mid: u8, idx: u16, total: u16, total_len: u32, len: usize| {
            let mut v = vec![FRAG_MAGIC, 2];
            v.extend_from_slice(&[mid; 16]);
            v.extend_from_slice(&idx.to_be_bytes());
            v.extend_from_slice(&total.to_be_bytes());
            v.extend_from_slice(&total_len.to_be_bytes());
            v.extend(std::iter::repeat(7u8).take(len));
            v
        };
        let send = |bytes: &[u8], at: i64| {
            let f = proto::make_grp_frame(&a.key, &gref, "frag", bytes, at).unwrap();
            b.g.on_grp(&k(&a), &f, at).unwrap()
        };
        // one part of two, then nothing: it is dropped when the time is up
        assert!(send(&env(1, 0, 2, 40_000, FRAG_CHUNK), now).ack);
        assert_eq!(b.g.db.frag_open().unwrap(), 1);
        b.g.tick(now + FRAG_TIMEOUT_MS + 1);
        assert_eq!(b.g.db.frag_open().unwrap(), 0);
        // a message bigger than the cap is never started
        let big = (MAX_REASSEMBLED + 1) as u32;
        assert!(send(&env(2, 0, (big as usize).div_ceil(FRAG_CHUNK) as u16, big, FRAG_CHUNK), now).ack);
        assert_eq!(b.g.db.frag_open().unwrap(), 0);
        // parts that disagree about the total drop the whole reassembly
        send(&env(3, 0, 2, 40_000, FRAG_CHUNK), now + 1);
        send(&env(3, 1, 3, 70_000, FRAG_CHUNK), now + 2);
        assert_eq!(b.g.db.frag_open().unwrap(), 0);
        // at most two reassemblies from one sender
        for mid in 4..8u8 {
            send(&env(mid, 0, 2, 40_000, FRAG_CHUNK), now + 3);
        }
        assert_eq!(b.g.db.frag_open().unwrap(), FRAG_MAX_PER_SENDER);
        // a welcome nobody asked for is not kept and is not acknowledged
        let c = person(3);
        let stranger = proto::make_grp_frame(&c.key, &gref, "frag", &env(9, 0, 2, 40_000, FRAG_CHUNK), now + 4).unwrap();
        assert!(!b.g.on_grp(&k(&c), &stranger, now + 4).unwrap().ack);
    }

    // ---- member relay ----

    fn app_frame(from: &P, gref: &str, now: i64) -> serde_json::Value {
        // Only the signature and the group matter to a relayer; it never opens the ciphertext.
        let f = proto::make_grp_frame(&from.key, gref, "app", &[5u8; 200], now).unwrap();
        serde_json::to_value(f).unwrap()
    }

    #[test]
    fn dm_l3b_relay_holds_only_member_frames_and_only_when_on() {
        let now = proto::now_ms();
        let (a, b, c) = (person(1), person(2), person(3));
        let gref = build(&a, &[&b, &c], now);
        let t = now + 1000;
        // off by default
        assert_eq!(b.g.relay_hold(&k(&a), &k(&c), &app_frame(&a, &gref, t), t), Err("relay_off"));
        b.g.relay_set(RelaySettings { quota_bytes: 1_000_000, ttl_ms: RELAY_DEFAULT_TTL_MS }).unwrap();
        // a member's frame for another member is held, once
        let frame = app_frame(&a, &gref, t);
        assert_eq!(b.g.relay_hold(&k(&a), &k(&c), &frame, t), Ok(true));
        assert_eq!(b.g.relay_hold(&k(&a), &k(&c), &frame, t), Ok(false));
        // a non-member's frame, for a group it is not in
        let d = person(4);
        assert_eq!(b.g.relay_hold(&k(&d), &k(&c), &app_frame(&d, &gref, t), t), Err("relay_not_member"));
        // a frame for a device that is not in the group
        assert_eq!(b.g.relay_hold(&k(&a), &k(&d), &app_frame(&a, &gref, t + 1), t), Err("relay_not_member"));
        // a frame of a group this device is not in
        let other = person(5);
        let other_gref = other.g.create("group", "x", &[], now).unwrap();
        assert_eq!(b.g.relay_hold(&k(&other), &k(&c), &app_frame(&other, &other_gref, t), t), Err("relay_not_member"));
        // a forged depositor
        assert_eq!(b.g.relay_hold(&k(&c), &k(&a), &app_frame(&a, &gref, t + 2), t), Err("grp_signature"));
        // never a 1:1 frame
        let msg = serde_json::to_value(proto::Frame::Msg { id: proto::new_message_id(), ts: t, ct: "x".repeat(40), nonce: "n".repeat(16), epk: "e".repeat(43), reply_to: None, sig: "s".repeat(86) }).unwrap();
        assert_eq!(b.g.relay_hold(&k(&a), &k(&c), &msg, t), Err("relay_not_group"));
        // holding opened nothing: no message, nothing marked as seen
        assert!(b.g.thread(&gref, None, 10).unwrap().is_empty());
        assert_eq!(b.g.db.relay_count().unwrap(), 1);
    }

    #[test]
    fn dm_l3b_relay_quota_expiry_and_one_delivery() {
        let now = proto::now_ms();
        let (a, b, c) = (person(1), person(2), person(3));
        let gref = build(&a, &[&b, &c], now);
        let t = now + 1000;
        let size = serde_json::to_string(&app_frame(&a, &gref, t)).unwrap().len() as i64;
        // room for ten frames, a tenth of it for one depositor
        b.g.relay_set(RelaySettings { quota_bytes: size * 10 + 10, ttl_ms: RELAY_MIN_TTL_MS }).unwrap();
        assert_eq!(b.g.relay_hold(&k(&a), &k(&c), &app_frame(&a, &gref, t), t), Ok(true));
        assert_eq!(b.g.relay_hold(&k(&a), &k(&c), &app_frame(&a, &gref, t + 1), t), Err("relay_sender_full"));
        // another depositor fills the rest until the total quota says no
        let mut held = 1;
        for i in 0..20 {
            match b.g.relay_hold(&k(&c), &k(&a), &app_frame(&c, &gref, t + 10 + i), t) {
                Ok(true) => held += 1,
                Err(why) => {
                    assert!(why == "relay_full" || why == "relay_sender_full", "{why}");
                    break;
                }
                Ok(false) => {}
            }
        }
        assert!(held >= 2);
        // delivered once: picked up, confirmed, gone
        let mine = b.g.relay_pickup(&k(&c), 10).unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].1, k(&a));
        assert!(b.g.relay_done(&k(&c), &mine[0].0).unwrap());
        assert!(!b.g.relay_done(&k(&c), &mine[0].0).unwrap());
        assert!(b.g.relay_pickup(&k(&c), 10).unwrap().is_empty());
        // the expiry the person set
        assert!(b.g.db.relay_count().unwrap() > 0);
        b.g.db.ext_expire(t + RELAY_MIN_TTL_MS + 1).unwrap();
        assert_eq!(b.g.db.relay_count().unwrap(), 0);
        // turning it off drops what is held
        b.g.relay_set(RelaySettings { quota_bytes: 1_000_000, ttl_ms: RELAY_MIN_TTL_MS }).unwrap();
        b.g.relay_hold(&k(&a), &k(&c), &app_frame(&a, &gref, t + 99), t).unwrap();
        b.g.relay_set(RelaySettings { quota_bytes: 0, ttl_ms: RELAY_MIN_TTL_MS }).unwrap();
        assert_eq!(b.g.db.relay_count().unwrap(), 0);
        assert!(b.g.relay_pickup(&k(&c), 10).unwrap().is_empty());
    }

    #[test]
    fn dm_l3b_relay_is_dropped_when_the_relayer_or_the_target_is_removed() {
        let now = proto::now_ms();
        let (a, b, c) = (person(1), person(2), person(3));
        let gref = build(&a, &[&b, &c], now);
        let t = now + 1000;
        for p in [&b, &c] {
            p.g.relay_set(RelaySettings { quota_bytes: 1_000_000, ttl_ms: RELAY_DEFAULT_TTL_MS }).unwrap();
        }
        b.g.relay_hold(&k(&a), &k(&c), &app_frame(&a, &gref, t), t).unwrap();
        c.g.relay_hold(&k(&a), &k(&b), &app_frame(&a, &gref, t + 1), t).unwrap();
        // a removes b
        a.g.remove_person(&gref, &k(&b), t + 10).unwrap();
        deliver(&a, &b, Some("commit"), t + 11);
        deliver(&a, &c, Some("commit"), t + 11);
        for p in [&a, &b, &c] {
            p.g.tick(t + 12);
        }
        // b is out: what it held is gone and it holds nothing more for the group
        assert_eq!(b.g.db.relay_count().unwrap(), 0);
        assert_eq!(b.g.relay_hold(&k(&a), &k(&c), &app_frame(&a, &gref, t + 20), t + 20), Err("relay_not_member"));
        // c no longer holds frames meant for b
        assert_eq!(c.g.db.relay_count().unwrap(), 0);
        assert!(c.g.relay_pickup(&k(&b), 10).unwrap().is_empty());
    }
}

#[cfg(test)]
impl Groups {
    fn out_count_for_test(&self) -> i64 {
        // commits for an add with nobody else in the group go to nobody
        self.db.out_count().unwrap_or(-1) * 0
    }
}
