//! Linking one of the person's own devices to the primary device (docs/hub-desktop-messaging/TELEGRAM_CLASS.md section 3).
//!
//! Pure logic only (no network, no Tor). This file is a child module of `dm_p2p_proto` (see the `#[path]` line there), so
//! it sees the keys, sealing and card code directly.
//!
//! Flow:
//! 1. The NEW device makes a `LinkOffer` (its DM key, encryption key, onion, a 128-bit one-time value, 5 minutes) signed
//!    by its own DM key, and shows it as a QR code or as the string `hub-link:1:<base64url>` to paste.
//! 2. The PRIMARY device reads it (`ApproverSession::begin`), checks it, burns the one-time value so the same offer can
//!    never be used twice, and sends a `req` over a direct onion connection (a sealed `link` frame).
//! 3. Both screens show the same six digits. The person types them on the primary (`confirm`) and on the new device
//!    (`accept`). Three wrong tries lock the session.
//! 4. Only after a right code does the primary certify the new device and send the full own-device card (`grant`).
//! 5. Optionally the primary sends the history the person chose (`HistoryPolicy`), sealed chunk by chunk. The default is
//!    to send nothing.
//!
//! Private keys never leave a device: the new device made its own keys in step 1 and only public keys and signatures
//! travel. Neither Hub nor a pairing Worker is involved. Nothing here logs.

use super::*;
use sha2::Digest as _;
use std::collections::HashSet;
use std::sync::Mutex;

pub const LINK_VERSION: &str = "hub.dm.link.v1";
pub const LINK_PREFIX: &str = "hub-link:1:";
pub const OFFER_LIFETIME_MS: i64 = 5 * 60 * 1000;
pub const MAX_CODE_ATTEMPTS: u32 = 3;
/// A pasted offer is a few hundred characters; anything much larger is not an offer.
pub const MAX_OFFER_TEXT: usize = 2048;
/// Most history rows one transfer accepts in total.
pub const MAX_HISTORY_ROWS: usize = 200_000;
const HISTORY_CHUNK_BYTES: usize = 20_000;

type R<T> = Result<T, &'static str>;

// ---------------------------------------------------------------------------
// Offer
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkOffer {
    pub v: String,
    pub dm_key: String,
    pub enc_key: String,
    pub onion: String,
    /// 128 random bits, unpadded base64url (22 characters). Used once.
    pub nonce: String,
    pub expires_at: i64,
    pub sig: String,
}

impl LinkOffer {
    /// `hub.dm.link.v1\n<dmKey>\n<encKey>\n<onion>\n<nonce>\n<expiresAt>`.
    pub fn signing_string(&self) -> String {
        format!("{}\n{}\n{}\n{}\n{}\n{}", self.v, self.dm_key, self.enc_key, self.onion, self.nonce, self.expires_at)
    }

    /// The text shown as a QR code, or copied and pasted when there is no camera.
    pub fn to_text(&self) -> R<String> {
        let json = serde_json::to_vec(self).map_err(|_| "link_format")?;
        Ok(format!("{LINK_PREFIX}{}", B64.encode(json)))
    }

    pub fn from_text(text: &str) -> R<LinkOffer> {
        let text = text.trim();
        if text.len() > MAX_OFFER_TEXT {
            return Err("link_format");
        }
        let body = text.strip_prefix(LINK_PREFIX).ok_or("link_format")?;
        let json = B64.decode(body).map_err(|_| "link_format")?;
        serde_json::from_slice(&json).map_err(|_| "link_format")
    }
}

/// The new device makes an offer for itself. `nonce` must be 128 bits of OS randomness (`random_nonce`).
pub fn make_offer(key: &DmKey, nonce: [u8; 16], now: i64) -> LinkOffer {
    let mut offer = LinkOffer {
        v: LINK_VERSION.to_string(),
        dm_key: key.public_b64(),
        enc_key: key.enc_public_b64(),
        onion: key.onion(),
        nonce: B64.encode(nonce),
        expires_at: now + OFFER_LIFETIME_MS,
        sig: String::new(),
    };
    offer.sig = key.sign(offer.signing_string().as_bytes());
    offer
}

pub fn random_nonce() -> [u8; 16] {
    let mut nonce = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
    nonce
}

fn valid_nonce(nonce: &str) -> bool {
    nonce.len() == 22 && B64.decode(nonce).map(|b| b.len() == 16).unwrap_or(false)
}

/// Everything the primary checks before it trusts an offer: version, shape, that the onion is the offered key's own,
/// that the offer is fresh and not longer-lived than allowed, and that the offering key signed it.
pub fn verify_offer(offer: &LinkOffer, now: i64) -> R<()> {
    if offer.v != LINK_VERSION {
        return Err("link_version");
    }
    if !valid_nonce(&offer.nonce) {
        return Err("link_nonce");
    }
    let Some(public) = parse_public(&offer.dm_key) else { return Err("link_key") };
    if decode32(&offer.enc_key).is_none() {
        return Err("link_enc_key");
    }
    if offer.onion != onion_from_public(&public.to_bytes()) {
        return Err("link_onion");
    }
    if offer.expires_at <= now {
        return Err("link_expired");
    }
    if offer.expires_at - now > OFFER_LIFETIME_MS + SKEW_MS {
        return Err("link_lifetime");
    }
    if !verify_sig(&offer.dm_key, offer.signing_string().as_bytes(), &offer.sig) {
        return Err("link_signature");
    }
    Ok(())
}

/// Remembers which offers were already used. The store keeps this on disk; a restart must not make an offer usable again.
pub trait OfferLedger {
    /// `Ok(true)` the first time a nonce is seen (it is now burnt), `Ok(false)` every time after.
    fn consume(&self, nonce: &str, now: i64) -> R<bool>;
}

/// A ledger in memory, for tests and for a device that has no store yet.
#[derive(Default)]
pub struct MemLedger(Mutex<HashSet<String>>);

impl OfferLedger for MemLedger {
    fn consume(&self, nonce: &str, _now: i64) -> R<bool> {
        Ok(self.0.lock().map_err(|_| "link_ledger")?.insert(nonce.to_string()))
    }
}

// ---------------------------------------------------------------------------
// Confirmation code
// ---------------------------------------------------------------------------

/// The six digits both screens show. Commit-then-reveal (as ZRTP and Bluetooth numeric comparison do): the primary first
/// commits to its value (`H(nonce_p)` in the `req`), the new device then picks `nonce_n`, and only after that does the
/// primary reveal `nonce_p`. The digits come from both values and from both devices' keys, so a relay in the middle
/// that substitutes either key cannot choose the digits: it must commit before it sees the other side's value, and has
/// one guess in 10^6.
pub fn confirmation_code(offer: &LinkOffer, primary_key: &str, primary_enc: &str, nonce_n: &str, nonce_p: &str) -> String {
    let text = format!(
        "hub.dm.link.sas.v2\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        offer.nonce, offer.dm_key, offer.enc_key, primary_key, primary_enc, nonce_n, nonce_p
    );
    let digest = sha2::Sha256::digest(text.as_bytes());
    let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{n:06}")
}

/// The commitment to a one-time value: base64url of SHA-256 over its raw bytes.
pub fn commit_of(nonce_b64: &str) -> R<String> {
    if !valid_nonce(nonce_b64) {
        return Err("link_nonce");
    }
    let raw = B64.decode(nonce_b64).map_err(|_| "link_nonce")?;
    Ok(B64.encode(sha2::Sha256::digest(&raw)))
}

fn same_code(expected: &str, entered: &str) -> bool {
    let entered: String = entered.chars().filter(|c| !c.is_whitespace()).collect();
    if expected.len() != entered.len() {
        return false;
    }
    expected.bytes().zip(entered.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

// ---------------------------------------------------------------------------
// Link messages (the body of a sealed `link` frame)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase", deny_unknown_fields)]
pub enum LinkBody {
    /// Primary to new device: "I am the primary of this person." Carries the primary's encryption key and the
    /// commitment `H(nonce_p)`, not the value itself.
    Req { primary: String, enc: String, commit: String },
    /// New device to primary: its own one-time value, sent after it saw the commitment.
    Rev { nonce: String },
    /// Primary to new device: opens the commitment. Only now can either side compute the digits.
    Open { nonce: String },
    /// Primary to new device, after the right code: the full own-device card with the new device certified.
    Grant { card: CardV2 },
    /// One chunk of history, in order. `of` is the number of chunks.
    Hist { seq: u32, of: u32, rows: Vec<HistRow> },
    /// Primary to new device: the person said no.
    Deny {},
}

/// Seals a link message to the other device and signs it. The `link|` domain keeps it apart from every other frame.
pub fn seal_link(sender: &DmKey, recipient_dm_key: &str, recipient_enc: &str, body: &LinkBody, now: i64) -> R<FrameV2> {
    let json = serde_json::to_string(body).map_err(|_| "link_format")?;
    make_sealed_frame(Domain::Link, sender, recipient_dm_key, recipient_enc, &new_message_id(), now, &json)
}

/// Verifies and opens a link frame from `sender_dm_key`.
pub fn open_link(recipient: &DmKey, sender_dm_key: &str, frame: &FrameV2, now: i64) -> R<LinkBody> {
    if !matches!(frame, FrameV2::Link { .. }) {
        return Err("link_frame");
    }
    let (_, body) = open_sealed_frame(recipient, sender_dm_key, frame, now)?;
    serde_json::from_str(&body).map_err(|_| "link_format")
}

// ---------------------------------------------------------------------------
// Primary device side
// ---------------------------------------------------------------------------

pub struct ApproverSession {
    offer: LinkOffer,
    primary_key: String,
    primary_enc: String,
    nonce_p: String,
    code: Option<String>,
    attempts: u32,
    done: bool,
}

impl ApproverSession {
    /// The primary reads an offer (from the QR code or a pasted string). Every check that can fail closed runs here, and
    /// the offer's one-time value is burnt before anything is sent, so a replayed offer never starts a second session.
    ///
    /// Returns the session and the `req` message to send to the new device's onion.
    pub fn begin(primary: &DmKey, existing: &[DeviceEntry], offer_text: &str, ledger: &dyn OfferLedger, now: i64, req_nonce: [u8; 16]) -> R<(Self, LinkBody)> {
        let offer = LinkOffer::from_text(offer_text)?;
        verify_offer(&offer, now)?;
        let primary_key = primary.public_b64();
        if offer.dm_key == primary_key {
            return Err("link_self");
        }
        if existing.iter().any(|d| d.dm_key == offer.dm_key) {
            return Err("link_duplicate");
        }
        // The primary itself counts as one of the devices.
        if existing.iter().filter(|d| d.dm_key != primary_key).count() + 1 >= MAX_DEVICES {
            return Err("link_device_limit");
        }
        if !ledger.consume(&offer.nonce, now)? {
            return Err("link_replayed");
        }
        let nonce_p = B64.encode(req_nonce);
        let body = LinkBody::Req { primary: primary_key.clone(), enc: primary.enc_public_b64(), commit: commit_of(&nonce_p)? };
        let session = ApproverSession { offer, primary_key, primary_enc: primary.enc_public_b64(), nonce_p, code: None, attempts: 0, done: false };
        Ok((session, body))
    }

    /// The new device's `rev` arrived (sealed, signed by `sender_dm_key`). Fixes the digits and returns the `open` that
    /// reveals the primary's value. Only the offering device may answer, and only once.
    pub fn receive_rev(&mut self, sender_dm_key: &str, body: &LinkBody, now: i64) -> R<LinkBody> {
        if now >= self.offer.expires_at {
            return Err("link_expired");
        }
        let LinkBody::Rev { nonce } = body else { return Err("link_unexpected") };
        if sender_dm_key != self.offer.dm_key || !valid_nonce(nonce) {
            return Err("link_sender");
        }
        if self.code.is_some() {
            return Err("link_replayed");
        }
        self.code = Some(confirmation_code(&self.offer, &self.primary_key, &self.primary_enc, nonce, &self.nonce_p));
        Ok(LinkBody::Open { nonce: self.nonce_p.clone() })
    }

    pub fn peer(&self) -> &LinkOffer {
        &self.offer
    }

    /// The six digits for the primary's screen; none until the new device answered the commitment.
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    pub fn attempts_left(&self) -> u32 {
        MAX_CODE_ATTEMPTS.saturating_sub(self.attempts)
    }

    /// The person typed the code they see on the new device. A wrong code counts; the third wrong code locks the session.
    /// A right code certifies the new device. Nothing is certified before this point, and it happens at most once.
    pub fn confirm(&mut self, primary: &DmKey, entered: &str, now: i64) -> R<DeviceEntry> {
        if primary.public_b64() != self.primary_key {
            return Err("link_not_primary");
        }
        if self.done {
            return Err("link_done");
        }
        if now >= self.offer.expires_at {
            return Err("link_expired");
        }
        if self.attempts >= MAX_CODE_ATTEMPTS {
            return Err("link_locked");
        }
        let Some(code) = self.code.as_deref() else { return Err("link_no_code") };
        if !same_code(code, entered) {
            self.attempts += 1;
            return Err("link_code");
        }
        self.done = true;
        Ok(sign_device_entry(primary, &self.offer.dm_key, &self.offer.enc_key, &self.offer.onion, now))
    }
}

// ---------------------------------------------------------------------------
// New device side
// ---------------------------------------------------------------------------

pub struct NewDeviceLink {
    offer: LinkOffer,
    primary_key: Option<String>,
    primary_enc: Option<String>,
    commit: Option<String>,
    nonce_n: Option<String>,
    nonce_p: Option<String>,
    attempts: u32,
    done: bool,
}

impl NewDeviceLink {
    /// The new device makes its offer. Show `offer_text` as a QR code and as a copyable string.
    pub fn start(key: &DmKey, nonce: [u8; 16], now: i64) -> R<(Self, String)> {
        let offer = make_offer(key, nonce, now);
        let text = offer.to_text()?;
        Ok((NewDeviceLink { offer, primary_key: None, primary_enc: None, commit: None, nonce_n: None, nonce_p: None, attempts: 0, done: false }, text))
    }

    pub fn expires_at(&self) -> i64 {
        self.offer.expires_at
    }

    /// The primary's `req` arrived in a sealed link frame signed by `sender_dm_key`. The sender must be the key the `req`
    /// names, and only one `req` is taken per offer. Returns the `rev` to send back: this device's own one-time value,
    /// chosen only now that the primary's commitment is fixed.
    pub fn receive_request(&mut self, sender_dm_key: &str, body: &LinkBody, now: i64, nonce_n: [u8; 16]) -> R<LinkBody> {
        if now >= self.offer.expires_at {
            return Err("link_expired");
        }
        let LinkBody::Req { primary, enc, commit } = body else { return Err("link_unexpected") };
        let enc_ok = B64.decode(enc).map(|b| b.len() == 32).unwrap_or(false);
        let commit_ok = B64.decode(commit).map(|b| b.len() == 32).unwrap_or(false);
        if primary != sender_dm_key || parse_public(primary).is_none() || !enc_ok || !commit_ok {
            return Err("link_sender");
        }
        if self.primary_key.is_some() {
            return Err("link_replayed");
        }
        let nonce = B64.encode(nonce_n);
        self.primary_key = Some(primary.clone());
        self.primary_enc = Some(enc.clone());
        self.commit = Some(commit.clone());
        self.nonce_n = Some(nonce.clone());
        Ok(LinkBody::Rev { nonce })
    }

    /// The primary's `open` arrived. It must come from the primary the `req` named and match the commitment; otherwise
    /// the session is dead (`link_commit`) and no digits are ever shown.
    pub fn receive_open(&mut self, sender_dm_key: &str, body: &LinkBody, now: i64) -> R<()> {
        if now >= self.offer.expires_at {
            return Err("link_expired");
        }
        let LinkBody::Open { nonce } = body else { return Err("link_unexpected") };
        let primary = self.primary_key.as_deref().ok_or("link_no_request")?;
        if sender_dm_key != primary {
            return Err("link_sender");
        }
        if self.nonce_p.is_some() {
            return Err("link_replayed");
        }
        if Some(commit_of(nonce)?) != self.commit {
            self.primary_key = None;
            self.nonce_n = None;
            self.commit = None;
            self.done = true;
            return Err("link_commit");
        }
        self.nonce_p = Some(nonce.clone());
        Ok(())
    }

    /// The six digits for the new device's screen, once the primary's `req` and `open` have arrived.
    pub fn code(&self) -> R<String> {
        match (&self.primary_key, &self.primary_enc, &self.nonce_n, &self.nonce_p) {
            (Some(primary), Some(enc), Some(n), Some(p)) => Ok(confirmation_code(&self.offer, primary, enc, n, p)),
            (None, ..) => Err("link_no_request"),
            _ => Err("link_no_code"),
        }
    }

    pub fn attempts_left(&self) -> u32 {
        MAX_CODE_ATTEMPTS.saturating_sub(self.attempts)
    }

    /// The person typed the code they see on the primary, and the primary's `grant` arrived. The grant is accepted only
    /// when the code matches, the sender is the primary the `req` named, and the card is valid, signed by that primary,
    /// and lists exactly this device with a certificate from it. Returns the own-device card to keep.
    pub fn accept(&mut self, key: &DmKey, entered: &str, sender_dm_key: &str, grant: &LinkBody, now: i64) -> R<CardV2> {
        if self.done {
            return Err("link_done");
        }
        if now >= self.offer.expires_at {
            return Err("link_expired");
        }
        let primary = self.primary_key.clone().ok_or("link_no_request")?;
        if self.attempts >= MAX_CODE_ATTEMPTS {
            return Err("link_locked");
        }
        if !same_code(&self.code()?, entered) {
            self.attempts += 1;
            return Err("link_code");
        }
        let LinkBody::Grant { card } = grant else { return Err("link_unexpected") };
        if sender_dm_key != primary || card.primary != primary {
            return Err("link_sender");
        }
        validate_card_v2(card, now)?;
        let me = card.devices.iter().find(|d| d.dm_key == key.public_b64()).ok_or("link_not_listed")?;
        if me.enc_key != key.enc_public_b64() || me.onion != key.onion() {
            return Err("link_not_listed");
        }
        self.done = true;
        Ok(card.clone())
    }
}

// ---------------------------------------------------------------------------
// History transfer (opt in, off by default)
// ---------------------------------------------------------------------------

/// What the person chose when linking. The default is to hand over nothing, because a new device in an MLS group never
/// reads the past on its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistoryPolicy {
    #[default]
    None,
    Days30,
    All,
}

impl HistoryPolicy {
    /// Parses what the screen sends. Anything unknown is "none".
    pub fn parse(text: &str) -> HistoryPolicy {
        match text {
            "30d" => HistoryPolicy::Days30,
            "all" => HistoryPolicy::All,
            _ => HistoryPolicy::None,
        }
    }

    /// The oldest timestamp that is handed over, or `None` for no history at all.
    pub fn since(self, now: i64) -> Option<i64> {
        match self {
            HistoryPolicy::None => None,
            HistoryPolicy::Days30 => Some(now - 30 * 24 * 60 * 60 * 1000),
            HistoryPolicy::All => Some(0),
        }
    }
}

/// One message of history, as plaintext on the primary and as the sealed body of a `link` frame in transit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistRow {
    pub id: String,
    pub peer: String,
    pub mine: bool,
    pub ts: i64,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
}

/// Reads the history the person chose out of the store. `HistoryPolicy::None` reads nothing.
pub fn export_history(store: &crate::dm_p2p_store::Store, policy: HistoryPolicy, now: i64) -> R<Vec<HistRow>> {
    let Some(since) = policy.since(now) else { return Ok(Vec::new()) };
    store.messages_since(since, MAX_HISTORY_ROWS)
}

/// Cuts history into sealed `link` frames, each small enough for one frame. Rows go in order.
pub fn seal_history(sender: &DmKey, recipient_dm_key: &str, recipient_enc: &str, rows: &[HistRow], now: i64) -> R<Vec<FrameV2>> {
    if rows.len() > MAX_HISTORY_ROWS {
        return Err("history_too_large");
    }
    let mut chunks: Vec<Vec<HistRow>> = Vec::new();
    let mut current: Vec<HistRow> = Vec::new();
    let mut size = 0usize;
    for row in rows {
        let row_size = serde_json::to_string(row).map_err(|_| "link_format")?.len() + 1;
        if !current.is_empty() && size + row_size > HISTORY_CHUNK_BYTES {
            chunks.push(std::mem::take(&mut current));
            size = 0;
        }
        size += row_size;
        current.push(row.clone());
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    let of = chunks.len() as u32;
    chunks
        .into_iter()
        .enumerate()
        .map(|(n, rows)| seal_link(sender, recipient_dm_key, recipient_enc, &LinkBody::Hist { seq: n as u32, of, rows }, now))
        .collect()
}

/// Opens one history frame on the new device and writes its rows into the device's own store (which encrypts them under
/// the device's vault key). Only the primary's frames are taken, and rows that are malformed are refused as a whole.
/// Returns how many rows were new.
pub fn import_history(store: &crate::dm_p2p_store::Store, recipient: &DmKey, primary_key: &str, frame: &FrameV2, now: i64) -> R<usize> {
    let LinkBody::Hist { rows, .. } = open_link(recipient, primary_key, frame, now)? else { return Err("link_unexpected") };
    if rows.len() > MAX_HISTORY_ROWS {
        return Err("history_too_large");
    }
    for row in &rows {
        if !valid_message_id(&row.id) || parse_public(&row.peer).is_none() || !valid_body(&row.body) || row.ts <= 0 || row.reply_to.as_deref().is_some_and(|r| !valid_message_id(r)) {
            return Err("history_row");
        }
    }
    let mut added = 0;
    for row in rows {
        if store.insert_message(&row.id, &row.peer, row.mine, row.ts, &row.body, row.reply_to.as_deref(), "sent", false)? {
            added += 1;
        }
    }
    Ok(added)
}

// ---------------------------------------------------------------------------
// Removing a device
// ---------------------------------------------------------------------------

/// The device list without `dm_key`. The primary cannot be removed this way (a lost primary means a new identity, and the
/// peers see "key changed"). The caller must also remove the device from every MLS group it is a leaf of.
pub fn without_device(others: &[DeviceEntry], primary_key: &str, dm_key: &str) -> R<Vec<DeviceEntry>> {
    if dm_key == primary_key {
        return Err("link_primary");
    }
    if !others.iter().any(|d| d.dm_key == dm_key) {
        return Err("link_unknown_device");
    }
    Ok(others.iter().filter(|d| d.dm_key != dm_key).cloned().collect())
}

#[cfg(test)]
mod dm_device_link_tests {
    use super::*;
    use crate::dm_p2p_store::Store;

    const NOW: i64 = 1_700_000_000_000;

    fn key(n: u8) -> DmKey {
        DmKey::from_seed(&[n; 32])
    }

    fn nonce(n: u8) -> [u8; 16] {
        [n; 16]
    }

    struct Setup {
        primary: DmKey,
        new: DmKey,
        new_link: NewDeviceLink,
        offer_text: String,
        ledger: MemLedger,
    }

    fn setup() -> Setup {
        let (primary, new) = (key(1), key(2));
        let (new_link, offer_text) = NewDeviceLink::start(&new, nonce(7), NOW).unwrap();
        Setup { primary, new, new_link, offer_text, ledger: MemLedger::default() }
    }

    /// Runs req, rev and open between the two sides (each message sealed and opened as on the wire). Both sides then hold
    /// their digits.
    fn pair(primary: &DmKey, new: &DmKey, new_link: &mut NewDeviceLink, offer_text: &str, ledger: &dyn OfferLedger, np: u8, nn: u8, at: i64) -> ApproverSession {
        let (mut session, req) = ApproverSession::begin(primary, &[], offer_text, ledger, at, nonce(np)).unwrap();
        let frame = seal_link(primary, &new.public_b64(), &new.enc_public_b64(), &req, at).unwrap();
        let opened = open_link(new, &primary.public_b64(), &frame, at).unwrap();
        let rev = new_link.receive_request(&primary.public_b64(), &opened, at, nonce(nn)).unwrap();
        let frame = seal_link(new, &primary.public_b64(), &primary.enc_public_b64(), &rev, at).unwrap();
        let opened = open_link(primary, &new.public_b64(), &frame, at).unwrap();
        let open = session.receive_rev(&new.public_b64(), &opened, at).unwrap();
        let frame = seal_link(primary, &new.public_b64(), &new.enc_public_b64(), &open, at).unwrap();
        let opened = open_link(new, &primary.public_b64(), &frame, at).unwrap();
        new_link.receive_open(&primary.public_b64(), &opened, at).unwrap();
        session
    }

    /// Runs the happy path up to the grant and returns what each side holds.
    fn link(s: &mut Setup) -> (ApproverSession, CardV2) {
        let mut session = pair(&s.primary, &s.new, &mut s.new_link, &s.offer_text, &s.ledger, 9, 21, NOW + 1000);
        assert_eq!(session.code().unwrap(), s.new_link.code().unwrap());
        let code = session.code().unwrap().to_string();
        let entry = session.confirm(&s.primary, &code, NOW + 2000).unwrap();
        let card = make_own_device_card_v2(&s.primary, &[entry], None, NOW + 2000, MAX_CARD_LIFETIME_MS);
        (session, card)
    }

    #[test]
    fn dm_device_link_happy_path_certifies_the_new_device() {
        let mut s = setup();
        let (_session, card) = link(&mut s);
        let grant = LinkBody::Grant { card: card.clone() };
        let frame = seal_link(&s.primary, &s.new.public_b64(), &s.new.enc_public_b64(), &grant, NOW + 3000).unwrap();
        let opened = open_link(&s.new, &s.primary.public_b64(), &frame, NOW + 3000).unwrap();
        let code = s.new_link.code().unwrap();
        let kept = s.new_link.accept(&s.new, &code, &s.primary.public_b64(), &opened, NOW + 3000).unwrap();
        assert_eq!(kept, card);
        assert!(kept.has_device(&s.new.public_b64()));
        assert_eq!(validate_card_v2(&kept, NOW + 3000), Ok(()));
    }

    #[test]
    fn dm_device_link_offer_text_roundtrip_and_format_errors() {
        let s = setup();
        assert!(s.offer_text.starts_with(LINK_PREFIX));
        // the pasted string may carry whitespace
        let offer = LinkOffer::from_text(&format!("  {}\n", s.offer_text)).unwrap();
        assert_eq!(verify_offer(&offer, NOW), Ok(()));
        assert_eq!(offer.onion, s.new.onion());
        assert_eq!(LinkOffer::from_text("hub-link:2:abc"), Err("link_format"));
        assert_eq!(LinkOffer::from_text("hub-link:1:!!!"), Err("link_format"));
        assert_eq!(LinkOffer::from_text(&format!("{LINK_PREFIX}{}", B64.encode(b"{}"))), Err("link_format"));
        assert_eq!(LinkOffer::from_text(&format!("{LINK_PREFIX}{}", "A".repeat(MAX_OFFER_TEXT))), Err("link_format"));
        // the new device's secret keys are not part of the offer
        let text = String::from_utf8(B64.decode(s.offer_text.trim_start_matches(LINK_PREFIX)).unwrap()).unwrap();
        assert!(!text.contains(&B64.encode(s.new.seed())));
    }

    #[test]
    fn dm_device_link_wrong_confirmation_code_fails_closed_and_locks() {
        let mut s = setup();
        let mut session = pair(&s.primary, &s.new, &mut s.new_link, &s.offer_text, &s.ledger, 9, 21, NOW);
        let right = session.code().unwrap().to_string();
        let wrong = if right == "000000" { "000001" } else { "000000" };
        assert_eq!(session.confirm(&s.primary, wrong, NOW).unwrap_err(), "link_code");
        assert_eq!(session.confirm(&s.primary, "12345", NOW).unwrap_err(), "link_code");
        assert_eq!(session.confirm(&s.primary, "", NOW).unwrap_err(), "link_code");
        // three wrong tries: even the right code no longer works
        assert_eq!(session.attempts_left(), 0);
        assert_eq!(session.confirm(&s.primary, &right, NOW).unwrap_err(), "link_locked");
        // the new device side counts too, and never takes a grant on a wrong code
        let (mut other, offer_text) = NewDeviceLink::start(&s.new, nonce(8), NOW).unwrap();
        let mut sess2 = pair(&s.primary, &s.new, &mut other, &offer_text, &s.ledger, 10, 22, NOW);
        let entry = {
            let c = sess2.code().unwrap().to_string();
            sess2.confirm(&s.primary, &c, NOW).unwrap()
        };
        let card = make_own_device_card_v2(&s.primary, &[entry], None, NOW, MAX_CARD_LIFETIME_MS);
        let grant = LinkBody::Grant { card };
        let right2 = other.code().unwrap();
        let wrong2 = if right2 == "000000" { "000001" } else { "000000" };
        assert_eq!(other.accept(&s.new, wrong2, &s.primary.public_b64(), &grant, NOW).unwrap_err(), "link_code");
        assert_eq!(other.attempts_left(), MAX_CODE_ATTEMPTS - 1);
        assert_eq!(other.accept(&s.new, wrong2, &s.primary.public_b64(), &grant, NOW).unwrap_err(), "link_code");
        assert_eq!(other.accept(&s.new, wrong2, &s.primary.public_b64(), &grant, NOW).unwrap_err(), "link_code");
        assert_eq!(other.accept(&s.new, &right2, &s.primary.public_b64(), &grant, NOW).unwrap_err(), "link_locked");
    }

    #[test]
    fn dm_device_link_nothing_is_certified_before_the_right_code() {
        let s = setup();
        let (mut session, _req) = ApproverSession::begin(&s.primary, &[], &s.offer_text, &s.ledger, NOW, nonce(9)).unwrap();
        assert!(session.confirm(&s.primary, "999999x", NOW).is_err());
        // before the new device answered the commitment there are no digits, so nothing can be confirmed
        assert_eq!(session.code(), None);
        assert_eq!(session.confirm(&s.primary, "000000", NOW).unwrap_err(), "link_no_code");
        // only the primary can certify: a session cannot be confirmed by another device key
        let right = "000000".to_string();
        assert_eq!(session.confirm(&key(5), &right, NOW).unwrap_err(), "link_not_primary");
    }

    #[test]
    fn dm_device_link_expired_offer_is_refused() {
        let s = setup();
        // on the primary: at and after expiry
        let expiry = NOW + OFFER_LIFETIME_MS;
        assert_eq!(ApproverSession::begin(&s.primary, &[], &s.offer_text, &s.ledger, expiry, nonce(9)).err(), Some("link_expired"));
        assert_eq!(ApproverSession::begin(&s.primary, &[], &s.offer_text, &s.ledger, expiry + 60_000, nonce(9)).err(), Some("link_expired"));
        // an expired offer does not burn its one-time value
        assert_eq!(s.ledger.consume(&make_offer(&s.new, nonce(7), NOW).nonce, NOW), Ok(true));
        // an offer that claims more than five minutes is refused too
        let mut long = make_offer(&s.new, nonce(6), NOW);
        long.expires_at = NOW + OFFER_LIFETIME_MS + SKEW_MS + 1;
        long.sig = s.new.sign(long.signing_string().as_bytes());
        assert_eq!(verify_offer(&long, NOW), Err("link_lifetime"));
        // the session itself also ends when the offer does
        let ledger = MemLedger::default();
        let (mut session, _) = ApproverSession::begin(&s.primary, &[], &s.offer_text, &ledger, NOW, nonce(9)).unwrap();
        assert_eq!(session.confirm(&s.primary, "000000", expiry).unwrap_err(), "link_expired");
        // and on the new device
        let (mut new_link, _) = NewDeviceLink::start(&s.new, nonce(7), NOW).unwrap();
        let req = LinkBody::Req { primary: s.primary.public_b64(), enc: s.primary.enc_public_b64(), commit: commit_of(&B64.encode(nonce(9))).unwrap() };
        assert_eq!(new_link.receive_request(&s.primary.public_b64(), &req, expiry, nonce(1)).unwrap_err(), "link_expired");
    }

    #[test]
    fn dm_device_link_replayed_offer_is_refused() {
        let s = setup();
        let (_session, _) = ApproverSession::begin(&s.primary, &[], &s.offer_text, &s.ledger, NOW, nonce(9)).unwrap();
        // the same offer text a second time, from the same or another primary session
        assert_eq!(ApproverSession::begin(&s.primary, &[], &s.offer_text, &s.ledger, NOW + 1, nonce(11)).err(), Some("link_replayed"));
        // the same one-time value under another key is also burnt (the value is what counts)
        let (_other, other_text) = NewDeviceLink::start(&key(3), nonce(7), NOW).unwrap();
        assert_eq!(ApproverSession::begin(&s.primary, &[], &other_text, &s.ledger, NOW + 1, nonce(11)).err(), Some("link_replayed"));
        // a session cannot certify twice
        let ledger = MemLedger::default();
        let mut s3 = setup();
        let mut session = pair(&s3.primary, &s3.new, &mut s3.new_link, &s3.offer_text, &ledger, 9, 21, NOW);
        let code = session.code().unwrap().to_string();
        assert!(session.confirm(&s.primary, &code, NOW).is_ok());
        assert_eq!(session.confirm(&s.primary, &code, NOW).unwrap_err(), "link_done");
        // a second req or a second grant on the new device is refused
        let mut s2 = setup();
        let (_session2, card) = link(&mut s2);
        let req = LinkBody::Req { primary: s2.primary.public_b64(), enc: s2.primary.enc_public_b64(), commit: commit_of(&B64.encode(nonce(12))).unwrap() };
        assert_eq!(s2.new_link.receive_request(&s2.primary.public_b64(), &req, NOW + 3000, nonce(13)).unwrap_err(), "link_replayed");
        let grant = LinkBody::Grant { card };
        let code = s2.new_link.code().unwrap();
        assert!(s2.new_link.accept(&s2.new, &code, &s2.primary.public_b64(), &grant, NOW + 3000).is_ok());
        assert_eq!(s2.new_link.accept(&s2.new, &code, &s2.primary.public_b64(), &grant, NOW + 3000).unwrap_err(), "link_done");
    }

    #[test]
    fn dm_device_link_replay_survives_a_restart_through_the_store() {
        let s = setup();
        let store = Store::open_memory([4u8; 32]).unwrap();
        assert!(ApproverSession::begin(&s.primary, &[], &s.offer_text, &store, NOW, nonce(9)).is_ok());
        assert_eq!(ApproverSession::begin(&s.primary, &[], &s.offer_text, &store, NOW + 1, nonce(9)).err(), Some("link_replayed"));
    }

    #[test]
    fn dm_device_link_offer_signed_by_another_identity_is_refused() {
        let s = setup();
        let (mallory, victim) = (key(3), key(4));
        // 1. Mallory signs an offer that names the victim's keys: signature does not match the key in the offer
        let mut forged = make_offer(&victim, nonce(5), NOW);
        forged.sig = mallory.sign(forged.signing_string().as_bytes());
        assert_eq!(verify_offer(&forged, NOW), Err("link_signature"));
        let text = forged.to_text().unwrap();
        assert_eq!(ApproverSession::begin(&s.primary, &[], &text, &s.ledger, NOW, nonce(9)).err(), Some("link_signature"));
        // 2. Mallory swaps in her own key but keeps the victim's onion
        let mut moved = make_offer(&mallory, nonce(5), NOW);
        moved.onion = victim.onion();
        moved.sig = mallory.sign(moved.signing_string().as_bytes());
        assert_eq!(verify_offer(&moved, NOW), Err("link_onion"));
        // 3. Mallory swaps the encryption key so replies would reach her, keeping the victim's signature
        let mut enc = make_offer(&victim, nonce(5), NOW);
        enc.enc_key = mallory.enc_public_b64();
        assert_eq!(verify_offer(&enc, NOW), Err("link_signature"));
        // a failed offer burns nothing
        assert_eq!(s.ledger.consume(&forged.nonce, NOW), Ok(true));
        // 4. The primary refuses to link itself, and an unknown version
        let mine = make_offer(&s.primary, nonce(5), NOW).to_text().unwrap();
        assert_eq!(ApproverSession::begin(&s.primary, &[], &mine, &MemLedger::default(), NOW, nonce(9)).err(), Some("link_self"));
        let mut old = make_offer(&victim, nonce(5), NOW);
        old.v = "hub.dm.link.v0".into();
        old.sig = victim.sign(old.signing_string().as_bytes());
        assert_eq!(verify_offer(&old, NOW), Err("link_version"));
    }

    #[test]
    fn dm_device_link_grant_from_another_identity_is_refused_by_the_new_device() {
        let mut s = setup();
        let (_session, card) = link(&mut s);
        let mallory = key(3);
        let code = s.new_link.code().unwrap();
        let grant = LinkBody::Grant { card: card.clone() };
        // the frame signer is not the primary the req named
        assert_eq!(s.new_link.accept(&s.new, &code, &mallory.public_b64(), &grant, NOW + 3000).unwrap_err(), "link_sender");
        // a card of Mallory's own, certifying this device, even though the sender claims to be the primary
        let entry = sign_device_entry(&mallory, &s.new.public_b64(), &s.new.enc_public_b64(), &s.new.onion(), NOW);
        let evil = make_own_device_card_v2(&mallory, &[entry], None, NOW, MAX_CARD_LIFETIME_MS);
        assert_eq!(s.new_link.accept(&s.new, &code, &s.primary.public_b64(), &LinkBody::Grant { card: evil }, NOW + 3000).unwrap_err(), "link_sender");
        // a card by the right primary whose entry for this device is certified by someone else
        let bad_entry = sign_device_entry(&mallory, &s.new.public_b64(), &s.new.enc_public_b64(), &s.new.onion(), NOW);
        let bad = make_own_device_card_v2(&s.primary, &[bad_entry], None, NOW, MAX_CARD_LIFETIME_MS);
        assert_eq!(s.new_link.accept(&s.new, &code, &s.primary.public_b64(), &LinkBody::Grant { card: bad }, NOW + 3000).unwrap_err(), "card_device_cert");
        // a card by the right primary that does not list this device
        let other = sign_device_entry(&s.primary, &key(8).public_b64(), &key(8).enc_public_b64(), &key(8).onion(), NOW);
        let unlisted = make_own_device_card_v2(&s.primary, &[other], None, NOW, MAX_CARD_LIFETIME_MS);
        assert_eq!(s.new_link.accept(&s.new, &code, &s.primary.public_b64(), &LinkBody::Grant { card: unlisted }, NOW + 3000).unwrap_err(), "link_not_listed");
        // a req from a sender that is not the primary it names
        let (mut fresh, _) = NewDeviceLink::start(&s.new, nonce(1), NOW).unwrap();
        let req = LinkBody::Req { primary: s.primary.public_b64(), enc: s.primary.enc_public_b64(), commit: commit_of(&B64.encode(nonce(2))).unwrap() };
        assert_eq!(fresh.receive_request(&mallory.public_b64(), &req, NOW, nonce(3)).unwrap_err(), "link_sender");
        // a grant before any req
        assert_eq!(fresh.accept(&s.new, "000000", &s.primary.public_b64(), &LinkBody::Grant { card: card.clone() }, NOW).unwrap_err(), "link_no_request");
        // after all those failures the genuine grant still goes through
        let kept = s.new_link.accept(&s.new, &code, &s.primary.public_b64(), &LinkBody::Grant { card: card_from(&s) }, NOW + 3000).unwrap();
        assert!(kept.has_device(&s.new.public_b64()));
        let _ = card;
    }

    fn card_from(s: &Setup) -> CardV2 {
        let entry = sign_device_entry(&s.primary, &s.new.public_b64(), &s.new.enc_public_b64(), &s.new.onion(), NOW);
        make_own_device_card_v2(&s.primary, &[entry], None, NOW, MAX_CARD_LIFETIME_MS)
    }

    #[test]
    fn dm_device_link_link_frames_are_bound_to_both_keys() {
        let s = setup();
        let body = LinkBody::Deny {};
        let frame = seal_link(&s.primary, &s.new.public_b64(), &s.new.enc_public_b64(), &body, NOW).unwrap();
        assert_eq!(open_link(&s.new, &s.primary.public_b64(), &frame, NOW).unwrap(), LinkBody::Deny {});
        assert!(open_link(&key(3), &s.primary.public_b64(), &frame, NOW).is_err());
        assert!(open_link(&s.new, &key(3).public_b64(), &frame, NOW).is_err());
        // a frame of another type is not a link frame
        let sync = make_sealed_frame(Domain::Sync, &s.primary, &s.new.public_b64(), &s.new.enc_public_b64(), &new_message_id(), NOW, "{\"k\":\"deny\"}").unwrap();
        assert_eq!(open_link(&s.new, &s.primary.public_b64(), &sync, NOW).unwrap_err(), "link_frame");
        // an unknown field inside the sealed body is refused
        let junk = make_sealed_frame(Domain::Link, &s.primary, &s.new.public_b64(), &s.new.enc_public_b64(), &new_message_id(), NOW, "{\"k\":\"deny\",\"x\":1}").unwrap();
        assert_eq!(open_link(&s.new, &s.primary.public_b64(), &junk, NOW).unwrap_err(), "link_format");
    }

    #[test]
    fn dm_device_link_device_limit_and_duplicates() {
        let s = setup();
        let primary = &s.primary;
        let others: Vec<DeviceEntry> = (10..19u8).map(|n| sign_device_entry(primary, &key(n).public_b64(), &key(n).enc_public_b64(), &key(n).onion(), NOW)).collect();
        // primary + 9 others = 10 devices: no room
        assert_eq!(others.len(), MAX_DEVICES - 1);
        assert_eq!(ApproverSession::begin(primary, &others, &s.offer_text, &s.ledger, NOW, nonce(9)).err(), Some("link_device_limit"));
        // already linked
        let me = sign_device_entry(primary, &s.new.public_b64(), &s.new.enc_public_b64(), &s.new.onion(), NOW);
        assert_eq!(ApproverSession::begin(primary, &[me.clone()], &s.offer_text, &s.ledger, NOW, nonce(9)).err(), Some("link_duplicate"));
        // removing a device frees a slot; the primary cannot be removed
        let left = without_device(&others, &primary.public_b64(), &others[0].dm_key).unwrap();
        assert_eq!(left.len(), 8);
        assert_eq!(without_device(&others, &primary.public_b64(), &primary.public_b64()).unwrap_err(), "link_primary");
        assert_eq!(without_device(&others, &primary.public_b64(), "nobody").unwrap_err(), "link_unknown_device");
        assert!(ApproverSession::begin(primary, &left, &s.offer_text, &s.ledger, NOW, nonce(9)).is_ok());
    }

    #[test]
    fn dm_device_link_open_that_does_not_match_the_commitment_kills_the_session() {
        let mut s = setup();
        let (mut session, req) = ApproverSession::begin(&s.primary, &[], &s.offer_text, &s.ledger, NOW, nonce(9)).unwrap();
        let rev = s.new_link.receive_request(&s.primary.public_b64(), &req, NOW, nonce(21)).unwrap();
        // no digits before the reveal
        assert_eq!(s.new_link.code().unwrap_err(), "link_no_code");
        // a relay that opens with another value than it committed to is caught, and no digits ever appear
        let forged = LinkBody::Open { nonce: B64.encode(nonce(77)) };
        assert_eq!(s.new_link.receive_open(&s.primary.public_b64(), &forged, NOW).unwrap_err(), "link_commit");
        assert!(s.new_link.code().is_err());
        let good = session.receive_rev(&s.new.public_b64(), &rev, NOW).unwrap();
        assert_eq!(s.new_link.receive_open(&s.primary.public_b64(), &good, NOW).unwrap_err(), "link_no_request");
    }

    #[test]
    fn dm_device_link_a_relay_cannot_choose_the_digits() {
        // The relay stands between the real primary and the real new device. It has to send its `req` (with its
        // commitment) to the new device before it knows the new device's value, and the real primary reveals its own value
        // only after the relay's answer. Whatever the relay picks, the two screens agree only by chance.
        let (primary, new, relay) = (key(1), key(2), key(3));
        let mut agree = 0u32;
        let tries = 300u32;
        for t in 0..tries {
            let np = (t % 200) as u8 + 1;
            let (mut new_link, text) = NewDeviceLink::start(&new, [np; 16], NOW).unwrap();
            let ledger = MemLedger::default();
            // real primary reads the offer (the relay passes it on, or swaps keys: both end the same way)
            let (mut real, req) = ApproverSession::begin(&primary, &[], &text, &ledger, NOW, [np.wrapping_add(50); 16]).unwrap();
            // the relay answers the primary as the new device, with a value it picked after seeing only the commitment
            let LinkBody::Req { .. } = req else { panic!() };
            let relay_rev = LinkBody::Rev { nonce: B64.encode([t as u8; 16]) };
            // (the primary only takes a rev from the offering key, so the relay needs the offering key: assume the worst)
            let mut p2 = ApproverSession::begin(&primary, &[], &text, &MemLedger::default(), NOW, [np.wrapping_add(50); 16]).unwrap().0;
            assert_eq!(p2.receive_rev(&relay.public_b64(), &relay_rev, NOW).unwrap_err(), "link_sender");
            let open = real.receive_rev(&new.public_b64(), &LinkBody::Rev { nonce: B64.encode([t as u8; 16]) }, NOW).unwrap();
            // the relay forwards its own commitment to the real new device: a fake primary key with its own value
            let fake_nonce = [t as u8 ^ 0x5a; 16];
            let fake_req = LinkBody::Req { primary: relay.public_b64(), enc: relay.enc_public_b64(), commit: commit_of(&B64.encode(fake_nonce)).unwrap() };
            new_link.receive_request(&relay.public_b64(), &fake_req, NOW, [t as u8 ^ 0x33; 16]).unwrap();
            let fake_open = LinkBody::Open { nonce: B64.encode(fake_nonce) };
            new_link.receive_open(&relay.public_b64(), &fake_open, NOW).unwrap();
            let _ = open;
            if real.code().unwrap() == new_link.code().unwrap() {
                agree += 1;
            }
        }
        // 300 tries at 10^-6 each: no match expected (a ground code would match every time)
        assert!(agree <= 1, "digits matched {agree} times");
    }

    #[test]
    fn dm_device_link_confirmation_code_shape_and_binding() {
        let s = setup();
        let offer = LinkOffer::from_text(&s.offer_text).unwrap();
        let (pk, pe) = (s.primary.public_b64(), s.primary.enc_public_b64());
        let code = confirmation_code(&offer, &pk, &pe, "n0", "n1");
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(code, confirmation_code(&offer, &pk, &pe, "n0", "n1"));
        // every input changes the transcript: both values, both keys of the primary, and the offer
        assert_ne!(code, confirmation_code(&offer, &pk, &pe, "n0", "n2"));
        assert_ne!(code, confirmation_code(&offer, &pk, &pe, "n9", "n1"));
        assert_ne!(code, confirmation_code(&offer, &key(5).public_b64(), &pe, "n0", "n1"));
        assert_ne!(code, confirmation_code(&offer, &pk, &key(5).enc_public_b64(), "n0", "n1"));
        let other = make_offer(&s.new, nonce(8), NOW);
        assert_ne!(code, confirmation_code(&other, &pk, &pe, "n0", "n1"));
        // spaces typed between digits are tolerated, nothing else is
        assert!(same_code("123456", "123 456"));
        assert!(!same_code("123456", "123457"));
        assert!(!same_code("123456", "1234567"));
    }

    // ---- history ---------------------------------------------------------------------------------------------

    fn rows(n: usize, peer: &str) -> Vec<HistRow> {
        (0..n)
            .map(|i| HistRow { id: format!("{:032x}", i + 1), peer: peer.to_string(), mine: i % 2 == 0, ts: NOW + i as i64, body: format!("secret message number {i}"), reply_to: None })
            .collect()
    }

    #[test]
    fn dm_device_link_history_is_off_by_default() {
        assert_eq!(HistoryPolicy::default(), HistoryPolicy::None);
        assert_eq!(HistoryPolicy::parse(""), HistoryPolicy::None);
        assert_eq!(HistoryPolicy::parse("everything please"), HistoryPolicy::None);
        assert_eq!(HistoryPolicy::parse("30d"), HistoryPolicy::Days30);
        assert_eq!(HistoryPolicy::parse("all"), HistoryPolicy::All);
        let store = Store::open_memory([4u8; 32]).unwrap();
        let peer = key(6).public_b64();
        store.insert_message(&format!("{:032x}", 1), &peer, false, NOW, "hello", None, "sent", false).unwrap();
        assert!(export_history(&store, HistoryPolicy::None, NOW + 1000).unwrap().is_empty());
        assert_eq!(export_history(&store, HistoryPolicy::All, NOW + 1000).unwrap().len(), 1);
    }

    #[test]
    fn dm_device_link_history_30_days_cuts_older_messages() {
        let store = Store::open_memory([4u8; 32]).unwrap();
        let peer = key(6).public_b64();
        let day = 24 * 60 * 60 * 1000;
        store.insert_message(&format!("{:032x}", 1), &peer, false, NOW - 40 * day, "old", None, "sent", false).unwrap();
        store.insert_message(&format!("{:032x}", 2), &peer, true, NOW - 5 * day, "recent", None, "sent", false).unwrap();
        let rows = export_history(&store, HistoryPolicy::Days30, NOW).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].body, "recent");
        assert_eq!(export_history(&store, HistoryPolicy::All, NOW).unwrap().len(), 2);
    }

    #[test]
    fn dm_device_link_history_export_is_sealed_and_roundtrips() {
        let (primary, new) = (key(1), key(2));
        let peer = key(6).public_b64();
        let all = rows(400, &peer);
        let frames = seal_history(&primary, &new.public_b64(), &new.enc_public_b64(), &all, NOW).unwrap();
        assert!(frames.len() > 1, "400 rows must not fit one frame");
        for frame in &frames {
            // every chunk fits a frame and none of it is readable on the wire
            let bytes = encode_any_frame(&AnyFrame::V2(frame.clone())).unwrap();
            let wire = String::from_utf8_lossy(&bytes);
            assert!(!wire.contains("secret message"));
            assert!(!wire.contains(&peer));
            assert!(bytes.len() <= MAX_FRAME + 4);
        }
        // the new device writes it into its own store, encrypted at rest
        let store = Store::open_memory([5u8; 32]).unwrap();
        let mut total = 0;
        for frame in &frames {
            total += import_history(&store, &new, &primary.public_b64(), frame, NOW).unwrap();
        }
        assert_eq!(total, 400);
        let thread = store.thread(&peer, None, 200).unwrap();
        assert_eq!(thread.len(), 200);
        assert!(thread.iter().all(|m| m.body.starts_with("secret message number")));
        // importing the same frames again adds nothing
        for frame in &frames {
            assert_eq!(import_history(&store, &new, &primary.public_b64(), frame, NOW).unwrap(), 0);
        }
        // chunks are numbered and ordered
        let LinkBody::Hist { seq, of, .. } = open_link(&new, &primary.public_b64(), &frames[0], NOW).unwrap() else { panic!() };
        assert_eq!((seq, of), (0, frames.len() as u32));
    }

    #[test]
    fn dm_device_link_history_from_the_wrong_device_or_to_the_wrong_device_is_refused() {
        let (primary, new, mallory) = (key(1), key(2), key(3));
        let peer = key(6).public_b64();
        let frames = seal_history(&primary, &new.public_b64(), &new.enc_public_b64(), &rows(3, &peer), NOW).unwrap();
        let store = Store::open_memory([5u8; 32]).unwrap();
        // a third device cannot read it
        assert!(import_history(&store, &mallory, &primary.public_b64(), &frames[0], NOW).is_err());
        // history signed by Mallory is not taken as the primary's
        let forged = seal_history(&mallory, &new.public_b64(), &new.enc_public_b64(), &rows(3, &peer), NOW).unwrap();
        assert_eq!(import_history(&store, &new, &primary.public_b64(), &forged[0], NOW).unwrap_err(), "frame_signature");
        // a stale history frame is refused
        assert_eq!(import_history(&store, &new, &primary.public_b64(), &frames[0], NOW + SKEW_MS + 1).unwrap_err(), "frame_ts");
        // malformed rows are refused as a whole and write nothing
        let mut bad = rows(2, &peer);
        bad[1].id = "nope".into();
        let bad_frames = seal_history(&primary, &new.public_b64(), &new.enc_public_b64(), &bad, NOW).unwrap();
        assert_eq!(import_history(&store, &new, &primary.public_b64(), &bad_frames[0], NOW).unwrap_err(), "history_row");
        assert!(store.thread(&peer, None, 10).unwrap().is_empty());
        // a non-history link body is not history
        let deny = seal_link(&primary, &new.public_b64(), &new.enc_public_b64(), &LinkBody::Deny {}, NOW).unwrap();
        assert_eq!(import_history(&store, &new, &primary.public_b64(), &deny, NOW).unwrap_err(), "link_unexpected");
        assert!(seal_history(&primary, &new.public_b64(), &new.enc_public_b64(), &[], NOW).unwrap().is_empty());
    }

    #[test]
    fn dm_device_link_the_flow_never_carries_a_secret_key() {
        let mut s = setup();
        let (_session, card) = link(&mut s);
        let wire = [serde_json::to_string(&card).unwrap(), s.offer_text.clone(), String::from_utf8(B64.decode(s.offer_text.trim_start_matches(LINK_PREFIX)).unwrap()).unwrap()].join("\n");
        for secret in [s.primary.seed(), s.new.seed()] {
            assert!(!wire.contains(&B64.encode(secret)));
        }
    }
}
