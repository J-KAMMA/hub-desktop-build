//! DM over Tor onion services (docs/hub-dm-p2p/DESIGN.md, stage 1): keys, contact card, framing and signatures.
//!
//! Pure logic only (no network, no disk), so every rule here is covered by unit tests.
//!
//! Wire format (DESIGN section 4): one onion stream carries 4-byte big-endian length + JSON frames, at most 64 KiB each.
//! `hello { v:1, from: card }`, `msg { id, ts, body, replyTo?, sig }`, `ack { id }`, `read { ids }`.
//!
//! End-to-end layer: every `msg` body is sealed on the sender's device to the recipient card's `encKey` (X25519, fresh ephemeral
//! key per message, HKDF-SHA256 with info "hub.dm.v1" and salt = message id, AES-256-GCM, AAD `id|ts|senderDmKey|recipientDmKey`) and
//! signed by the sender's DM key over `id|ts|epk|nonce|ct|replyTo`. Only the recipient device can open it.
//!
//! Card signing string (the Hub lane verifies the same string), UTF-8, newline separated, no trailing newline:
//! ```text
//! hub.dm.card.v1
//! <v>
//! <dmKey>
//! <encKey>
//! <endpoints joined with ",">
//! <mailbox or empty>
//! <issuedAt>
//! <expiresAt>
//! ```
//! `dmKey` is the unpadded base64url of the 32-byte Ed25519 public key; `sig` is the unpadded base64url of the 64-byte
//! signature; times are Unix milliseconds. The first endpoint must be the onion address that is the DM key itself
//! (an onion v3 address is the public key plus checksum), which is how "onion matches key" is checked.
//!
//! Nothing here logs. Never log bodies, onion addresses or keys.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine as _;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use sha2::Sha256;
use x25519_dalek::{PublicKey as XPublic, StaticSecret};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const CARD_VERSION: u8 = 1;
pub const PROTOCOL_VERSION: u8 = 1;
pub const MAX_FRAME: usize = 64 * 1024;
pub const MAX_BODY_CHARS: usize = 4000;
pub const MAX_ENDPOINTS: usize = 4;
pub const MAX_READ_IDS: usize = 100;
pub const MAX_CARD_LIFETIME_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// Clock skew we tolerate on `issuedAt` and `ts`.
pub const SKEW_MS: i64 = 10 * 60 * 1000;
pub const MAX_FUTURE_TS_MS: i64 = 24 * 60 * 60 * 1000;

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// Onion v3 address <-> public key
// ---------------------------------------------------------------------------

const B32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

fn base32_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() * 8).div_ceil(5));
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for byte in data {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            out.push(B32[((buffer >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(B32[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 5 / 8);
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for ch in text.bytes() {
        let value = B32.iter().position(|c| *c == ch)? as u32;
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            out.push(((buffer >> (bits - 8)) & 0xff) as u8);
            bits -= 8;
        }
    }
    // Leftover bits must be zero padding.
    if bits > 0 && (buffer & ((1 << bits) - 1)) != 0 {
        return None;
    }
    Some(out)
}

fn onion_checksum(public: &[u8; 32]) -> [u8; 2] {
    let mut hasher = Sha3_256::new();
    hasher.update(b".onion checksum");
    hasher.update(public);
    hasher.update([3u8]);
    let digest = hasher.finalize();
    [digest[0], digest[1]]
}

/// `<56 chars>.onion` for a public key.
pub fn onion_from_public(public: &[u8; 32]) -> String {
    let mut raw = Vec::with_capacity(35);
    raw.extend_from_slice(public);
    raw.extend_from_slice(&onion_checksum(public));
    raw.push(3);
    format!("{}.onion", base32_encode(&raw))
}

/// The public key behind a v3 onion address, only when the checksum and version are right.
pub fn public_from_onion(address: &str) -> Option<[u8; 32]> {
    let name = address.strip_suffix(".onion")?;
    if name.len() != 56 {
        return None;
    }
    let raw = base32_decode(name)?;
    if raw.len() != 35 || raw[34] != 3 {
        return None;
    }
    let mut public = [0u8; 32];
    public.copy_from_slice(&raw[..32]);
    if raw[32..34] != onion_checksum(&public) {
        return None;
    }
    Some(public)
}

pub fn valid_onion(address: &str) -> bool {
    public_from_onion(address).is_some()
}

// ---------------------------------------------------------------------------
// DM key
// ---------------------------------------------------------------------------

/// The device's DM key. Generated on the device from OS randomness, never derived from a profile, root key, account,
/// wallet or device identifier.
pub struct DmKey {
    signing: SigningKey,
    /// X25519 key for the end-to-end layer. Separate random key, not derived from the signing key.
    enc: StaticSecret,
}

impl DmKey {
    pub fn from_seeds(seed: &[u8; 32], enc_seed: &[u8; 32]) -> Self {
        Self { signing: SigningKey::from_bytes(seed), enc: StaticSecret::from(*enc_seed) }
    }

    /// Tests only: a second, unrelated-looking seed for the encryption key.
    #[cfg(test)]
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let mut enc = *seed;
        enc.iter_mut().for_each(|b| *b ^= 0xa5);
        Self::from_seeds(seed, &enc)
    }

    pub fn enc_public_b64(&self) -> String {
        B64.encode(XPublic::from(&self.enc).to_bytes())
    }

    pub fn seed(&self) -> [u8; 32] {
        self.signing.to_bytes()
    }

    pub fn public(&self) -> [u8; 32] {
        self.signing.verifying_key().to_bytes()
    }

    pub fn public_b64(&self) -> String {
        B64.encode(self.public())
    }

    pub fn onion(&self) -> String {
        onion_from_public(&self.public())
    }

    pub fn sign(&self, message: &[u8]) -> String {
        B64.encode(self.signing.sign(message).to_bytes())
    }
}

pub fn parse_public(b64: &str) -> Option<VerifyingKey> {
    if b64.len() != 43 {
        return None;
    }
    let bytes = B64.decode(b64).ok()?;
    let array: [u8; 32] = bytes.try_into().ok()?;
    VerifyingKey::from_bytes(&array).ok()
}

pub fn verify_sig(public_b64: &str, message: &[u8], sig_b64: &str) -> bool {
    let Some(key) = parse_public(public_b64) else { return false };
    if sig_b64.len() != 86 {
        return false;
    }
    let Ok(bytes) = B64.decode(sig_b64) else { return false };
    let Ok(array): Result<[u8; 64], _> = bytes.try_into() else { return false };
    key.verify_strict(message, &Signature::from_bytes(&array)).is_ok()
}

// ---------------------------------------------------------------------------
// Contact card
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Card {
    pub v: u8,
    pub dm_key: String,
    pub enc_key: String,
    pub endpoints: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<String>,
    pub issued_at: i64,
    pub expires_at: i64,
    pub sig: String,
}

impl Card {
    pub fn signing_string(&self) -> String {
        format!(
            "hub.dm.card.v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.v,
            self.dm_key,
            self.enc_key,
            self.endpoints.join(","),
            self.mailbox.as_deref().unwrap_or(""),
            self.issued_at,
            self.expires_at
        )
    }
}

/// Build and sign a card for this key. The only endpoint is the key's own onion (plus an optional mailbox onion).
pub fn make_card(key: &DmKey, mailbox: Option<String>, issued_at: i64, lifetime_ms: i64) -> Card {
    let mut card = Card {
        v: CARD_VERSION,
        dm_key: key.public_b64(),
        enc_key: key.enc_public_b64(),
        endpoints: vec![key.onion()],
        mailbox,
        issued_at,
        expires_at: issued_at + lifetime_ms.clamp(1, MAX_CARD_LIFETIME_MS),
        sig: String::new(),
    };
    card.sig = key.sign(card.signing_string().as_bytes());
    card
}

/// Everything a receiver checks before trusting a card: version, shape, lifetime, signature, and that the first
/// endpoint is the onion that is the card's own key.
pub fn validate_card(card: &Card, now: i64) -> Result<(), &'static str> {
    if card.v != CARD_VERSION {
        return Err("card_version");
    }
    let Some(public) = parse_public(&card.dm_key) else { return Err("card_key") };
    if decode32(&card.enc_key).is_none() {
        return Err("card_enc_key");
    }
    if card.endpoints.is_empty() || card.endpoints.len() > MAX_ENDPOINTS || card.endpoints.iter().any(|e| !valid_onion(e)) {
        return Err("card_endpoints");
    }
    if card.endpoints[0] != onion_from_public(&public.to_bytes()) {
        return Err("card_onion_mismatch");
    }
    if let Some(mailbox) = &card.mailbox {
        if !valid_onion(mailbox) {
            return Err("card_mailbox");
        }
    }
    if card.expires_at <= now {
        return Err("card_expired");
    }
    if card.issued_at > now + SKEW_MS || card.expires_at <= card.issued_at || card.expires_at - card.issued_at > MAX_CARD_LIFETIME_MS {
        return Err("card_lifetime");
    }
    if !verify_sig(&card.dm_key, card.signing_string().as_bytes(), &card.sig) {
        return Err("card_signature");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase", deny_unknown_fields)]
pub enum Frame {
    Hello { v: u8, from: Card },
    Msg {
        id: String,
        ts: i64,
        ct: String,
        nonce: String,
        epk: String,
        #[serde(default, rename = "replyTo", skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
        sig: String,
    },
    Ack { id: String },
    Read { ids: Vec<String> },
    /// Call signalling (docs/hub-calls/DESIGN.md): the same sealing as `msg`, a different associated-data and signature
    /// domain so that a call frame can never be replayed as a message or the other way round. Never acknowledged.
    Call { id: String, ts: i64, ct: String, nonce: String, epk: String, sig: String },
}

pub fn valid_message_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn new_message_id() -> String {
    let mut bytes = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn decode32(b64: &str) -> Option<[u8; 32]> {
    if b64.len() != 43 {
        return None;
    }
    B64.decode(b64).ok()?.try_into().ok()
}

/// What the sender's signature covers: `id|ts|epk|nonce|ct|replyTo`.
pub fn message_signing_string(id: &str, ts: i64, epk: &str, nonce: &str, ct: &str, reply_to: Option<&str>) -> String {
    format!("{id}|{ts}|{epk}|{nonce}|{ct}|{}", reply_to.unwrap_or(""))
}

pub fn sign_message(key: &DmKey, id: &str, ts: i64, epk: &str, nonce: &str, ct: &str, reply_to: Option<&str>) -> String {
    key.sign(message_signing_string(id, ts, epk, nonce, ct, reply_to).as_bytes())
}

pub fn valid_body(body: &str) -> bool {
    !body.trim().is_empty() && body.chars().count() <= MAX_BODY_CHARS && !body.contains('\0')
}

/// A sealed message body as it travels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sealed {
    pub ct: String,
    pub nonce: String,
    pub epk: String,
}

fn message_aad(id: &str, ts: i64, sender_dm_key: &str, recipient_dm_key: &str) -> String {
    format!("{id}|{ts}|{sender_dm_key}|{recipient_dm_key}")
}

fn call_aad(id: &str, ts: i64, sender_dm_key: &str, recipient_dm_key: &str) -> String {
    format!("call|{id}|{ts}|{sender_dm_key}|{recipient_dm_key}")
}

fn message_key(shared: &x25519_dalek::SharedSecret, id: &str) -> Result<[u8; 32], &'static str> {
    if !shared.was_contributory() {
        return Err("enc_key");
    }
    let mut key = [0u8; 32];
    Hkdf::<Sha256>::new(Some(id.as_bytes()), shared.as_bytes()).expand(b"hub.dm.v1", &mut key).map_err(|_| "enc_key")?;
    Ok(key)
}

/// Seals a body to the recipient's card (`recipient_enc` is its `encKey`). A fresh ephemeral key per call.
pub fn seal_body(sender_dm_key: &str, recipient_dm_key: &str, recipient_enc: &str, id: &str, ts: i64, body: &str) -> Result<Sealed, &'static str> {
    seal_with(&message_aad(id, ts, sender_dm_key, recipient_dm_key), recipient_enc, id, body)
}

fn seal_with(aad: &str, recipient_enc: &str, id: &str, body: &str) -> Result<Sealed, &'static str> {
    let recipient = XPublic::from(decode32(recipient_enc).ok_or("enc_key")?);
    let mut eseed = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut eseed);
    let ephemeral = StaticSecret::from(eseed);
    let epk = XPublic::from(&ephemeral);
    let key = message_key(&ephemeral.diffie_hellman(&recipient), id)?;
    let mut nonce = [0u8; 12];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
    let ct = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| "enc_key")?
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: body.as_bytes(), aad: aad.as_bytes() })
        .map_err(|_| "enc_failed")?;
    Ok(Sealed { ct: B64.encode(ct), nonce: B64.encode(nonce), epk: B64.encode(epk.to_bytes()) })
}

/// Opens a body on the recipient device. Fails on any change to ct, nonce, epk, id, ts or either DM key.
pub fn open_body(recipient: &DmKey, sender_dm_key: &str, id: &str, ts: i64, sealed: &Sealed) -> Result<String, &'static str> {
    let body = open_with(recipient, &message_aad(id, ts, sender_dm_key, &recipient.public_b64()), id, sealed)?;
    if !valid_body(&body) {
        return Err("msg_body");
    }
    Ok(body)
}

fn open_with(recipient: &DmKey, aad: &str, id: &str, sealed: &Sealed) -> Result<String, &'static str> {
    let epk = XPublic::from(decode32(&sealed.epk).ok_or("msg_epk")?);
    let nonce: [u8; 12] = B64.decode(&sealed.nonce).ok().and_then(|n| n.try_into().ok()).ok_or("msg_nonce")?;
    let ct = B64.decode(&sealed.ct).map_err(|_| "msg_ct")?;
    let key = message_key(&recipient.enc.diffie_hellman(&epk), id)?;
    let plain = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| "enc_key")?
        .decrypt(Nonce::from_slice(&nonce), Payload { msg: &ct, aad: aad.as_bytes() })
        .map_err(|_| "msg_decrypt")?;
    String::from_utf8(plain).map_err(|_| "msg_body")
}

// ---------------------------------------------------------------------------
// Call frames (docs/hub-calls/DESIGN.md)
// ---------------------------------------------------------------------------

/// Largest call signalling body (an SDP with candidates stripped is a few KiB). The frame cap still applies.
pub const MAX_CALL_BODY_CHARS: usize = 16_000;

pub fn valid_call_body(body: &str) -> bool {
    // Bytes, not characters: the sealed body must fit the frame whatever it contains.
    !body.trim().is_empty() && body.len() <= MAX_CALL_BODY_CHARS && !body.contains('\0')
}

/// Seals call signalling to the recipient's card exactly like a message body, under the `call|` associated data.
pub fn seal_call(sender_dm_key: &str, recipient_dm_key: &str, recipient_enc: &str, id: &str, ts: i64, body: &str) -> Result<Sealed, &'static str> {
    if !valid_call_body(body) {
        return Err("call_body");
    }
    seal_with(&call_aad(id, ts, sender_dm_key, recipient_dm_key), recipient_enc, id, body)
}

pub fn open_call(recipient: &DmKey, sender_dm_key: &str, id: &str, ts: i64, sealed: &Sealed) -> Result<String, &'static str> {
    let body = open_with(recipient, &call_aad(id, ts, sender_dm_key, &recipient.public_b64()), id, sealed)?;
    if !valid_call_body(&body) {
        return Err("call_body");
    }
    Ok(body)
}

/// What the sender's signature covers for a call frame: `call|id|ts|epk|nonce|ct`. The `call|` prefix keeps it apart
/// from `message_signing_string`.
pub fn call_signing_string(id: &str, ts: i64, epk: &str, nonce: &str, ct: &str) -> String {
    format!("call|{id}|{ts}|{epk}|{nonce}|{ct}")
}

pub fn sign_call(key: &DmKey, id: &str, ts: i64, epk: &str, nonce: &str, ct: &str) -> String {
    key.sign(call_signing_string(id, ts, epk, nonce, ct).as_bytes())
}

/// Field checks and signature check for an incoming `call` frame. Signalling is only useful while fresh, so `ts` must
/// be within the clock-skew window on both sides.
pub fn verify_call(sender_key: &str, id: &str, ts: i64, sealed: &Sealed, sig: &str, now: i64) -> Result<(), &'static str> {
    if !valid_message_id(id) {
        return Err("call_id");
    }
    if sealed.ct.len() < 22 || sealed.ct.len() > 24_000 || sealed.nonce.len() != 16 || sealed.epk.len() != 43 {
        return Err("call_ct");
    }
    if ts <= 0 || (ts - now).abs() > SKEW_MS {
        return Err("call_ts");
    }
    if !verify_sig(sender_key, call_signing_string(id, ts, &sealed.epk, &sealed.nonce, &sealed.ct).as_bytes(), sig) {
        return Err("call_signature");
    }
    Ok(())
}

/// Field checks and signature check for an incoming `msg`, against the sender's key from the `hello` card.
#[allow(clippy::too_many_arguments)]
pub fn verify_msg(sender_key: &str, id: &str, ts: i64, sealed: &Sealed, reply_to: Option<&str>, sig: &str, now: i64) -> Result<(), &'static str> {
    if !valid_message_id(id) {
        return Err("msg_id");
    }
    if sealed.ct.len() < 22 || sealed.ct.len() > 24_000 || sealed.nonce.len() != 16 || sealed.epk.len() != 43 {
        return Err("msg_ct");
    }
    if reply_to.is_some_and(|r| !valid_message_id(r)) {
        return Err("msg_reply");
    }
    if ts <= 0 || ts > now + MAX_FUTURE_TS_MS {
        return Err("msg_ts");
    }
    if !verify_sig(sender_key, message_signing_string(id, ts, &sealed.epk, &sealed.nonce, &sealed.ct, reply_to).as_bytes(), sig) {
        return Err("msg_signature");
    }
    Ok(())
}

pub fn encode_frame(frame: &Frame) -> Result<Vec<u8>, &'static str> {
    let json = serde_json::to_vec(frame).map_err(|_| "frame_encode")?;
    if json.len() > MAX_FRAME {
        return Err("frame_too_large");
    }
    let mut out = Vec::with_capacity(4 + json.len());
    out.extend_from_slice(&(json.len() as u32).to_be_bytes());
    out.extend_from_slice(&json);
    Ok(out)
}

pub fn decode_frame(json: &[u8]) -> Result<Frame, &'static str> {
    serde_json::from_slice(json).map_err(|_| "frame_decode")
}

pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, frame: &Frame) -> Result<(), &'static str> {
    let bytes = encode_frame(frame)?;
    writer.write_all(&bytes).await.map_err(|_| "io")?;
    writer.flush().await.map_err(|_| "io")
}

/// Reads one frame. The length is checked before anything is allocated. `Ok(None)` on a clean end between frames.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Frame>, &'static str> {
    let mut header = [0u8; 4];
    match reader.read(&mut header[..1]).await {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(_) => return Err("io"),
    }
    reader.read_exact(&mut header[1..]).await.map_err(|_| "io")?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err("frame_too_large");
    }
    let mut buffer = vec![0u8; length];
    reader.read_exact(&mut buffer).await.map_err(|_| "io")?;
    decode_frame(&buffer).map(Some)
}

// ---------------------------------------------------------------------------
// Retry schedule (DESIGN section 5)
// ---------------------------------------------------------------------------

pub const OUTBOX_GIVE_UP_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Delay after the n-th failed attempt (0-based): 1, 2, 4, 8, 16, then 30 minutes.
pub fn backoff_ms(failed_attempts: u32) -> i64 {
    let minutes = 1i64.checked_shl(failed_attempts.min(10)).unwrap_or(30).min(30);
    minutes * 60 * 1000
}

#[cfg(test)]
mod dm_proto_tests {
    use super::*;

    fn key(n: u8) -> DmKey {
        DmKey::from_seed(&[n; 32])
    }

    #[test]
    fn dm_onion_roundtrip_and_checksum() {
        let k = key(7);
        let onion = k.onion();
        assert_eq!(onion.len(), 56 + 6);
        assert_eq!(public_from_onion(&onion), Some(k.public()));
        // Flip a character: checksum or key part no longer fits.
        let mut bad = onion.clone().into_bytes();
        bad[3] = if bad[3] == b'a' { b'b' } else { b'a' };
        assert!(public_from_onion(&String::from_utf8(bad).unwrap()).is_none());
        assert!(public_from_onion("short.onion").is_none());
        assert!(public_from_onion(&onion.replace(".onion", ".com")).is_none());
    }

    #[test]
    fn dm_card_valid_and_tamper() {
        let k = key(1);
        let now = 1_700_000_000_000;
        let card = make_card(&k, None, now, MAX_CARD_LIFETIME_MS);
        assert_eq!(validate_card(&card, now + 1000), Ok(()));
        let mut changed = card.clone();
        changed.expires_at -= 1;
        assert_eq!(validate_card(&changed, now + 1000), Err("card_signature"));
        let mut swapped = card.clone();
        swapped.enc_key = key(8).enc_public_b64();
        assert_eq!(validate_card(&swapped, now + 1000), Err("card_signature"));
        let mut moved = card.clone();
        moved.endpoints[0] = key(2).onion();
        assert_eq!(validate_card(&moved, now + 1000), Err("card_onion_mismatch"));
        assert_eq!(validate_card(&card, card.expires_at + 1), Err("card_expired"));
        let mut wrong_version = card.clone();
        wrong_version.v = 2;
        assert_eq!(validate_card(&wrong_version, now), Err("card_version"));
    }

    #[test]
    fn dm_card_lifetime_cap_and_future_issue() {
        let k = key(3);
        let now = 1_700_000_000_000;
        // make_card clamps; hand-build a longer one and re-sign.
        let mut long = make_card(&k, None, now, MAX_CARD_LIFETIME_MS);
        long.expires_at = now + MAX_CARD_LIFETIME_MS + 1;
        long.sig = k.sign(long.signing_string().as_bytes());
        assert_eq!(validate_card(&long, now), Err("card_lifetime"));
        let future = make_card(&k, None, now + SKEW_MS + 60_000, 1000);
        assert_eq!(validate_card(&future, now), Err("card_lifetime"));
        let with_mailbox = make_card(&k, Some(key(9).onion()), now, 60_000);
        assert_eq!(validate_card(&with_mailbox, now), Ok(()));
        let mut bad_mailbox = with_mailbox.clone();
        bad_mailbox.mailbox = Some("nope.onion".into());
        bad_mailbox.sig = k.sign(bad_mailbox.signing_string().as_bytes());
        assert_eq!(validate_card(&bad_mailbox, now), Err("card_mailbox"));
    }

    fn seal(sender: &DmKey, recipient: &DmKey, id: &str, ts: i64, body: &str) -> Sealed {
        seal_body(&sender.public_b64(), &recipient.public_b64(), &recipient.enc_public_b64(), id, ts, body).unwrap()
    }

    #[test]
    fn dm_e2e_roundtrip_and_fresh_keys() {
        let (a, b) = (key(1), key(2));
        let id = new_message_id();
        let one = seal(&a, &b, &id, 5, "こんにちは");
        let two = seal(&a, &b, &id, 5, "こんにちは");
        assert_ne!(one.epk, two.epk);
        assert_ne!(one.ct, two.ct);
        assert!(!one.ct.contains("こんにちは"));
        assert_eq!(open_body(&b, &a.public_b64(), &id, 5, &one).unwrap(), "こんにちは");
        assert_eq!(open_body(&b, &a.public_b64(), &id, 5, &two).unwrap(), "こんにちは");
    }

    #[test]
    fn dm_e2e_tamper_and_wrong_recipient_fail() {
        let (a, b, c) = (key(1), key(2), key(3));
        let id = new_message_id();
        let sealed = seal(&a, &b, &id, 5, "secret");
        // wrong recipient encryption key
        assert!(open_body(&c, &a.public_b64(), &id, 5, &sealed).is_err());
        // ciphertext, nonce, ephemeral key
        let mut t = sealed.clone();
        let mut raw = B64.decode(&t.ct).unwrap();
        raw[0] ^= 1;
        t.ct = B64.encode(raw);
        assert!(open_body(&b, &a.public_b64(), &id, 5, &t).is_err());
        let mut t = sealed.clone();
        t.nonce = B64.encode([0u8; 12]);
        assert!(open_body(&b, &a.public_b64(), &id, 5, &t).is_err());
        let mut t = sealed.clone();
        t.epk = c.enc_public_b64();
        assert!(open_body(&b, &a.public_b64(), &id, 5, &t).is_err());
        // AAD: id, ts, sender key, recipient key
        assert!(open_body(&b, &a.public_b64(), &new_message_id(), 5, &sealed).is_err());
        assert!(open_body(&b, &a.public_b64(), &id, 6, &sealed).is_err());
        assert!(open_body(&b, &c.public_b64(), &id, 5, &sealed).is_err());
        let to_other_dm = seal_body(&a.public_b64(), &c.public_b64(), &b.enc_public_b64(), &id, 5, "x").unwrap();
        assert!(open_body(&b, &a.public_b64(), &id, 5, &to_other_dm).is_err());
        // an all-zero (non contributory) recipient key is refused
        assert!(seal_body(&a.public_b64(), &b.public_b64(), &B64.encode([0u8; 32]), &id, 5, "x").is_err());
    }

    #[test]
    fn dm_message_signature_verify_and_reject() {
        let (a, b) = (key(4), key(5));
        let id = new_message_id();
        let now = 1_700_000_000_000;
        let sealed = seal(&a, &b, &id, now, "hello");
        let reply = new_message_id();
        let sig = sign_message(&a, &id, now, &sealed.epk, &sealed.nonce, &sealed.ct, Some(&reply));
        assert_eq!(verify_msg(&a.public_b64(), &id, now, &sealed, Some(&reply), &sig, now), Ok(()));
        // any covered field changes -> signature fails
        assert_eq!(verify_msg(&a.public_b64(), &id, now, &sealed, None, &sig, now), Err("msg_signature"));
        assert_eq!(verify_msg(&a.public_b64(), &id, now + 1, &sealed, Some(&reply), &sig, now + 1), Err("msg_signature"));
        let mut t = sealed.clone();
        let mut raw = B64.decode(&t.ct).unwrap();
        raw[1] ^= 1;
        t.ct = B64.encode(raw);
        assert_eq!(verify_msg(&a.public_b64(), &id, now, &t, Some(&reply), &sig, now), Err("msg_signature"));
        let mut t = sealed.clone();
        t.epk = key(9).enc_public_b64();
        assert_eq!(verify_msg(&a.public_b64(), &id, now, &t, Some(&reply), &sig, now), Err("msg_signature"));
        // another signer
        assert_eq!(verify_msg(&b.public_b64(), &id, now, &sealed, Some(&reply), &sig, now), Err("msg_signature"));
        assert_eq!(verify_msg(&a.public_b64(), "short", now, &sealed, None, &sig, now), Err("msg_id"));
        assert_eq!(verify_msg(&a.public_b64(), &id, now + MAX_FUTURE_TS_MS + 10, &sealed, Some(&reply), &sig, now), Err("msg_ts"));
        assert!(!verify_sig(&a.public_b64(), b"x", "!!!"));
        assert!(!verify_sig("zzz", b"x", &sig));
    }

    #[test]
    fn dm_body_limit_counts_chars_not_bytes() {
        assert!(valid_body(&"あ".repeat(MAX_BODY_CHARS)));
        assert!(!valid_body(&"あ".repeat(MAX_BODY_CHARS + 1)));
        assert!(!valid_body("   "));
    }

    #[tokio::test]
    async fn dm_frame_roundtrip() {
        let k = key(6);
        let id = new_message_id();
        let frame = Frame::Msg { id: id.clone(), ts: 5, ct: "c".repeat(30), nonce: "n".repeat(16), epk: "e".repeat(43), reply_to: None, sig: sign_message(&k, &id, 5, "e", "n", "c", None) };
        let (mut a, mut b) = tokio::io::duplex(4096);
        write_frame(&mut a, &frame).await.unwrap();
        write_frame(&mut a, &Frame::Ack { id: id.clone() }).await.unwrap();
        drop(a);
        assert_eq!(read_frame(&mut b).await.unwrap(), Some(frame));
        assert_eq!(read_frame(&mut b).await.unwrap(), Some(Frame::Ack { id }));
        assert_eq!(read_frame(&mut b).await.unwrap(), None);
    }

    #[tokio::test]
    async fn dm_frame_limits() {
        // oversize length prefix is refused before reading the body
        let mut header = Vec::new();
        header.extend_from_slice(&((MAX_FRAME as u32) + 1).to_be_bytes());
        let mut cursor = std::io::Cursor::new(header);
        assert_eq!(read_frame(&mut cursor).await, Err("frame_too_large"));
        let mut zero = std::io::Cursor::new(0u32.to_be_bytes().to_vec());
        assert_eq!(read_frame(&mut zero).await, Err("frame_too_large"));
        // truncated body
        let mut short = Vec::new();
        short.extend_from_slice(&10u32.to_be_bytes());
        short.extend_from_slice(b"{}");
        assert_eq!(read_frame(&mut std::io::Cursor::new(short)).await, Err("io"));
        // unknown frame type and unknown fields
        let mut unknown = Vec::new();
        let json = br#"{"t":"zap"}"#;
        unknown.extend_from_slice(&(json.len() as u32).to_be_bytes());
        unknown.extend_from_slice(json);
        assert_eq!(read_frame(&mut std::io::Cursor::new(unknown)).await, Err("frame_decode"));
        // encoding a body-heavy frame beyond the cap fails
        let big = Frame::Msg { id: new_message_id(), ts: 1, ct: "x".repeat(MAX_FRAME), nonce: String::new(), epk: String::new(), reply_to: None, sig: String::new() };
        assert_eq!(encode_frame(&big), Err("frame_too_large"));
    }

    #[test]
    fn dm_call_frame_encode_decode_roundtrip() {
        let (a, b) = (key(1), key(2));
        let id = new_message_id();
        let now = 1_700_000_000_000;
        let sealed = seal_call(&a.public_b64(), &b.public_b64(), &b.enc_public_b64(), &id, now, "{\"k\":\"end\"}").unwrap();
        let sig = sign_call(&a, &id, now, &sealed.epk, &sealed.nonce, &sealed.ct);
        let frame = Frame::Call { id: id.clone(), ts: now, ct: sealed.ct.clone(), nonce: sealed.nonce.clone(), epk: sealed.epk.clone(), sig: sig.clone() };
        let bytes = encode_frame(&frame).unwrap();
        let decoded = decode_frame(&bytes[4..]).unwrap();
        assert_eq!(decoded, frame);
        assert!(String::from_utf8_lossy(&bytes[4..]).contains("\"t\":\"call\""));
        let Frame::Call { id: i, ts, ct, nonce, epk, sig } = decoded else { panic!("not a call frame") };
        let received = Sealed { ct, nonce, epk };
        assert_eq!(verify_call(&a.public_b64(), &i, ts, &received, &sig, now), Ok(()));
        assert_eq!(open_call(&b, &a.public_b64(), &i, ts, &received).unwrap(), "{\"k\":\"end\"}");
        // unknown fields on a call frame are refused like on every other frame
        let bad = br#"{"t":"call","id":"x","ts":1,"ct":"c","nonce":"n","epk":"e","sig":"s","extra":1}"#;
        assert_eq!(decode_frame(bad), Err("frame_decode"));
    }

    #[test]
    fn dm_call_signature_and_aad_are_domain_separated() {
        let (a, b, c) = (key(1), key(2), key(3));
        let id = new_message_id();
        let now = 1_700_000_000_000;
        let sealed = seal_call(&a.public_b64(), &b.public_b64(), &b.enc_public_b64(), &id, now, "body").unwrap();
        let sig = sign_call(&a, &id, now, &sealed.epk, &sealed.nonce, &sealed.ct);
        assert_eq!(verify_call(&a.public_b64(), &id, now, &sealed, &sig, now), Ok(()));
        // the call signature is not a message signature, and a message signature is not a call signature
        assert_eq!(verify_msg(&a.public_b64(), &id, now, &sealed, None, &sig, now), Err("msg_signature"));
        let msg_sig = sign_message(&a, &id, now, &sealed.epk, &sealed.nonce, &sealed.ct, None);
        assert_eq!(verify_call(&a.public_b64(), &id, now, &sealed, &msg_sig, now), Err("call_signature"));
        // associated data: a call body does not open as a message body and the other way round
        assert!(open_body(&b, &a.public_b64(), &id, now, &sealed).is_err());
        let as_message = seal_body(&a.public_b64(), &b.public_b64(), &b.enc_public_b64(), &id, now, "body").unwrap();
        assert!(open_call(&b, &a.public_b64(), &id, now, &as_message).is_err());
        // id, ts, sender and recipient are all bound
        assert!(open_call(&b, &a.public_b64(), &new_message_id(), now, &sealed).is_err());
        assert!(open_call(&b, &a.public_b64(), &id, now + 1, &sealed).is_err());
        assert!(open_call(&b, &c.public_b64(), &id, now, &sealed).is_err());
        assert!(open_call(&c, &a.public_b64(), &id, now, &sealed).is_err());
        // tampered ciphertext and other signers
        let mut t = sealed.clone();
        let mut raw = B64.decode(&t.ct).unwrap();
        raw[0] ^= 1;
        t.ct = B64.encode(raw);
        assert!(open_call(&b, &a.public_b64(), &id, now, &t).is_err());
        assert_eq!(verify_call(&a.public_b64(), &id, now, &t, &sig, now), Err("call_signature"));
        assert_eq!(verify_call(&c.public_b64(), &id, now, &sealed, &sig, now), Err("call_signature"));
        // stale or future signalling and malformed ids are refused
        assert_eq!(verify_call(&a.public_b64(), &id, now - SKEW_MS - 1, &sealed, &sig, now), Err("call_ts"));
        assert_eq!(verify_call(&a.public_b64(), &id, now + SKEW_MS + 1, &sealed, &sig, now), Err("call_ts"));
        assert_eq!(verify_call(&a.public_b64(), "short", now, &sealed, &sig, now), Err("call_id"));
        // an empty body is not sealed
        assert_eq!(seal_call(&a.public_b64(), &b.public_b64(), &b.enc_public_b64(), &id, now, "  ").unwrap_err(), "call_body");
    }

    #[test]
    fn dm_backoff_schedule() {
        let minutes: Vec<i64> = (0..8).map(|n| backoff_ms(n) / 60_000).collect();
        assert_eq!(minutes, vec![1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(backoff_ms(u32::MAX) / 60_000, 30);
    }
}

// ===========================================================================
// Telegram-class messaging, lane L2 (docs/hub-desktop-messaging/TELEGRAM_CLASS.md sections 3 and 6):
// card v2 (own devices), the new frames `grp` `file` `sync` `link`, and the device link flow.
//
// Nothing above this line changed: v1 cards, `Frame` and the 1:1 / call paths read and write exactly as before. The new
// frames live in `FrameV2` and are decoded by `decode_any_frame`, so a receiver that only knows `Frame` keeps working
// and the lane that owns the network code (L3) switches to `read_any_frame` when it is ready.
// ===========================================================================

// The device link flow lives in its own file (dm_device_link.rs). It is declared here, as a child module, so that lib.rs
// (lane L3) does not need a new `mod` line yet. L3 may move the declaration to lib.rs and delete this one.
#[path = "dm_device_link.rs"]
pub mod device_link;

pub const CARD_V2: u8 = 2;
/// Devices per person, the primary included.
pub const MAX_DEVICES: usize = 10;

/// OWNER DECISION PENDING (TELEGRAM_CLASS.md section 7, point 5): may card v2 publish the device list?
///
/// While this is `false`, every card that anyone else can read (the card published to Hub, the card sent in `hello`)
/// lists only the primary device. The full list exists only in the own-device view (`make_own_device_card_v2`), which is
/// sent to the person's own devices inside sealed `link` and `sync` frames and never published. Flip it only after the
/// owner decides, and update AGENTS.md first.
pub const PUBLISH_DEVICE_LIST: bool = false;

// ---------------------------------------------------------------------------
// Card v2
// ---------------------------------------------------------------------------

/// One device of a person: its own DM key, encryption key and onion, certified by the primary DM key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeviceEntry {
    pub dm_key: String,
    pub enc_key: String,
    pub onion: String,
    pub added_at: i64,
    pub cert: String,
}

/// What the primary signs to say "this DM key is one of my devices":
/// `hub.dm.device.v1\n<primary>\n<dmKey>\n<encKey>\n<onion>\n<addedAt>`.
pub fn device_cert_string(primary: &str, dm_key: &str, enc_key: &str, onion: &str, added_at: i64) -> String {
    format!("hub.dm.device.v1\n{primary}\n{dm_key}\n{enc_key}\n{onion}\n{added_at}")
}

/// Certify a device (the primary only). The caller has already checked that `onion` is the device key's onion.
pub fn sign_device_entry(primary: &DmKey, dm_key: &str, enc_key: &str, onion: &str, added_at: i64) -> DeviceEntry {
    let cert = primary.sign(device_cert_string(&primary.public_b64(), dm_key, enc_key, onion, added_at).as_bytes());
    DeviceEntry { dm_key: dm_key.to_string(), enc_key: enc_key.to_string(), onion: onion.to_string(), added_at, cert }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CardV2 {
    pub v: u8,
    pub primary: String,
    pub devices: Vec<DeviceEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<String>,
    pub issued_at: i64,
    pub expires_at: i64,
    pub sig: String,
}

impl CardV2 {
    /// `hub.dm.card.v2\n<v>\n<primary>\n<devices>\n<mailbox or empty>\n<issuedAt>\n<expiresAt>`, where `<devices>` is each
    /// entry as `dmKey,encKey,onion,addedAt,cert` joined with ";".
    pub fn signing_string(&self) -> String {
        let devices: Vec<String> =
            self.devices.iter().map(|d| format!("{},{},{},{},{}", d.dm_key, d.enc_key, d.onion, d.added_at, d.cert)).collect();
        format!(
            "hub.dm.card.v2\n{}\n{}\n{}\n{}\n{}\n{}",
            self.v,
            self.primary,
            devices.join(";"),
            self.mailbox.as_deref().unwrap_or(""),
            self.issued_at,
            self.expires_at
        )
    }

    pub fn has_device(&self, dm_key: &str) -> bool {
        self.devices.iter().any(|d| d.dm_key == dm_key)
    }
}

fn primary_entry(primary: &DmKey, added_at: i64) -> DeviceEntry {
    sign_device_entry(primary, &primary.public_b64(), &primary.enc_public_b64(), &primary.onion(), added_at)
}

/// Builds and signs a v2 card. `others` are the already certified non-primary devices. With `publish_devices` false they
/// are left out, so the card says nothing about how many devices the person has.
pub fn make_card_v2(primary: &DmKey, others: &[DeviceEntry], mailbox: Option<String>, issued_at: i64, lifetime_ms: i64, publish_devices: bool) -> CardV2 {
    let mut devices = vec![primary_entry(primary, issued_at)];
    if publish_devices {
        devices.extend(others.iter().filter(|d| d.dm_key != primary.public_b64()).take(MAX_DEVICES - 1).cloned());
    }
    let mut card = CardV2 {
        v: CARD_V2,
        primary: primary.public_b64(),
        devices,
        mailbox,
        issued_at,
        expires_at: issued_at + lifetime_ms.clamp(1, MAX_CARD_LIFETIME_MS),
        sig: String::new(),
    };
    card.sig = primary.sign(card.signing_string().as_bytes());
    card
}

/// The card that anyone else may read (Hub, `hello`): the device list only when `PUBLISH_DEVICE_LIST` allows it.
pub fn make_public_card_v2(primary: &DmKey, others: &[DeviceEntry], mailbox: Option<String>, issued_at: i64, lifetime_ms: i64) -> CardV2 {
    make_card_v2(primary, others, mailbox, issued_at, lifetime_ms, PUBLISH_DEVICE_LIST)
}

/// The own-device view with every device. It goes only to the person's own devices (sealed `link` and `sync` frames).
/// It must never be published or sent in `hello`.
pub fn make_own_device_card_v2(primary: &DmKey, others: &[DeviceEntry], mailbox: Option<String>, issued_at: i64, lifetime_ms: i64) -> CardV2 {
    make_card_v2(primary, others, mailbox, issued_at, lifetime_ms, true)
}

/// Everything a receiver checks before trusting a v2 card. A device without a valid certificate from the primary key
/// refuses the whole card.
pub fn validate_card_v2(card: &CardV2, now: i64) -> Result<(), &'static str> {
    if card.v != CARD_V2 {
        return Err("card_version");
    }
    if parse_public(&card.primary).is_none() {
        return Err("card_key");
    }
    if card.devices.is_empty() || card.devices.len() > MAX_DEVICES {
        return Err("card_devices");
    }
    let mut seen = std::collections::HashSet::new();
    for device in &card.devices {
        let Some(public) = parse_public(&device.dm_key) else { return Err("card_device_key") };
        if decode32(&device.enc_key).is_none() {
            return Err("card_enc_key");
        }
        if device.onion != onion_from_public(&public.to_bytes()) {
            return Err("card_onion_mismatch");
        }
        if !seen.insert(device.dm_key.as_str()) {
            return Err("card_device_dup");
        }
        let cert = device_cert_string(&card.primary, &device.dm_key, &device.enc_key, &device.onion, device.added_at);
        if device.cert.is_empty() || !verify_sig(&card.primary, cert.as_bytes(), &device.cert) {
            return Err("card_device_cert");
        }
    }
    if !card.has_device(&card.primary) {
        return Err("card_primary_missing");
    }
    if let Some(mailbox) = &card.mailbox {
        if !valid_onion(mailbox) {
            return Err("card_mailbox");
        }
    }
    if card.expires_at <= now {
        return Err("card_expired");
    }
    if card.issued_at > now + SKEW_MS || card.expires_at <= card.issued_at || card.expires_at - card.issued_at > MAX_CARD_LIFETIME_MS {
        return Err("card_lifetime");
    }
    if !verify_sig(&card.primary, card.signing_string().as_bytes(), &card.sig) {
        return Err("card_signature");
    }
    Ok(())
}

/// A card as it arrives: v1 cards keep being read, v2 cards add devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnyCard {
    V1(Card),
    V2(CardV2),
}

/// One place a message can be sent to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub dm_key: String,
    pub enc_key: String,
    pub onion: String,
}

impl AnyCard {
    /// Parses by the `v` field. Unknown versions and unknown fields are refused.
    pub fn parse(json: &str) -> Result<AnyCard, &'static str> {
        let value: serde_json::Value = serde_json::from_str(json).map_err(|_| "card_decode")?;
        match value.get("v").and_then(|v| v.as_u64()) {
            Some(1) => serde_json::from_value(value).map(AnyCard::V1).map_err(|_| "card_decode"),
            Some(2) => serde_json::from_value(value).map(AnyCard::V2).map_err(|_| "card_decode"),
            _ => Err("card_version"),
        }
    }

    pub fn validate(&self, now: i64) -> Result<(), &'static str> {
        match self {
            AnyCard::V1(card) => validate_card(card, now),
            AnyCard::V2(card) => validate_card_v2(card, now),
        }
    }

    /// The key that identifies the person (the pin).
    pub fn identity_key(&self) -> &str {
        match self {
            AnyCard::V1(card) => &card.dm_key,
            AnyCard::V2(card) => &card.primary,
        }
    }

    pub fn issued_at(&self) -> i64 {
        match self {
            AnyCard::V1(card) => card.issued_at,
            AnyCard::V2(card) => card.issued_at,
        }
    }

    /// Where a sender delivers: the one device of a v1 card, every certified device of a v2 card.
    pub fn targets(&self) -> Vec<Target> {
        match self {
            AnyCard::V1(card) => vec![Target { dm_key: card.dm_key.clone(), enc_key: card.enc_key.clone(), onion: card.endpoints[0].clone() }],
            AnyCard::V2(card) => card.devices.iter().map(|d| Target { dm_key: d.dm_key.clone(), enc_key: d.enc_key.clone(), onion: d.onion.clone() }).collect(),
        }
    }
}

/// Device keys in `new` that the pinned `old` card did not list: the screen tells the person about these.
pub fn new_devices(old: &CardV2, new: &CardV2) -> Vec<String> {
    new.devices.iter().filter(|d| !old.has_device(&d.dm_key)).map(|d| d.dm_key.clone()).collect()
}

// ---------------------------------------------------------------------------
// New frames
// ---------------------------------------------------------------------------

/// Largest plaintext of a `file`, `sync` or `link` body, in bytes. The sealed body must fit one frame.
pub const MAX_DOMAIN_BODY: usize = 32_000;
/// Largest `ct` string of a `grp` frame (an MLS message, base64url).
pub const MAX_GRP_CT: usize = 48_000;

/// Frames added by lane L2. Same wire shape as `Frame` (4-byte length + JSON, 64 KiB), different `t`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase", deny_unknown_fields)]
pub enum FrameV2 {
    /// A group message: `ct` is an opaque MLS message from the group core (lane L1), `k` says which kind. The sender's DM
    /// key signs `grp|id|ts|gid|k|ct`, so the receiving device can drop a forged or replayed frame before MLS sees it.
    Grp { id: String, ts: i64, gid: String, k: String, ct: String, sig: String },
    /// A file manifest or piece, sealed like a message under the `file|` domain (the body is lane L4's).
    File { id: String, ts: i64, ct: String, nonce: String, epk: String, sig: String },
    /// Own-device sync, sealed under the `sync|` domain. Only accepted from a certified device of the same person.
    Sync { id: String, ts: i64, ct: String, nonce: String, epk: String, sig: String },
    /// Device link and history transfer, sealed under the `link|` domain.
    Link { id: String, ts: i64, ct: String, nonce: String, epk: String, sig: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnyFrame {
    V1(Frame),
    V2(FrameV2),
}

/// The associated-data and signature domain of a sealed v2 frame. Each domain is separate from `msg` (no prefix) and
/// `call|`, so a frame can never be replayed as another kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Domain {
    File,
    Sync,
    Link,
}

impl Domain {
    pub fn prefix(self) -> &'static str {
        match self {
            Domain::File => "file",
            Domain::Sync => "sync",
            Domain::Link => "link",
        }
    }
}

fn domain_aad(domain: Domain, id: &str, ts: i64, sender_dm_key: &str, recipient_dm_key: &str) -> String {
    format!("{}|{id}|{ts}|{sender_dm_key}|{recipient_dm_key}", domain.prefix())
}

pub fn valid_domain_body(body: &str) -> bool {
    !body.trim().is_empty() && body.len() <= MAX_DOMAIN_BODY && !body.contains('\0')
}

pub fn seal_domain(domain: Domain, sender_dm_key: &str, recipient_dm_key: &str, recipient_enc: &str, id: &str, ts: i64, body: &str) -> Result<Sealed, &'static str> {
    if !valid_domain_body(body) {
        return Err("domain_body");
    }
    seal_with(&domain_aad(domain, id, ts, sender_dm_key, recipient_dm_key), recipient_enc, id, body)
}

pub fn open_domain(domain: Domain, recipient: &DmKey, sender_dm_key: &str, id: &str, ts: i64, sealed: &Sealed) -> Result<String, &'static str> {
    let body = open_with(recipient, &domain_aad(domain, id, ts, sender_dm_key, &recipient.public_b64()), id, sealed)?;
    if !valid_domain_body(&body) {
        return Err("domain_body");
    }
    Ok(body)
}

/// What the sender's signature covers: `<domain>|id|ts|epk|nonce|ct`.
pub fn domain_signing_string(domain: Domain, id: &str, ts: i64, epk: &str, nonce: &str, ct: &str) -> String {
    format!("{}|{id}|{ts}|{epk}|{nonce}|{ct}", domain.prefix())
}

pub fn sign_domain(key: &DmKey, domain: Domain, id: &str, ts: i64, epk: &str, nonce: &str, ct: &str) -> String {
    key.sign(domain_signing_string(domain, id, ts, epk, nonce, ct).as_bytes())
}

/// Field and signature checks for an incoming `file`, `sync` or `link` frame. `link` is only useful while fresh, so its
/// `ts` must be inside the clock-skew window on both sides; `file` and `sync` are retried for days like `msg`.
pub fn verify_domain(domain: Domain, sender_key: &str, id: &str, ts: i64, sealed: &Sealed, sig: &str, now: i64) -> Result<(), &'static str> {
    if !valid_message_id(id) {
        return Err("frame_id");
    }
    if sealed.ct.len() < 22 || sealed.ct.len() > 48_000 || sealed.nonce.len() != 16 || sealed.epk.len() != 43 {
        return Err("frame_ct");
    }
    let fresh = match domain {
        Domain::Link => ts > 0 && (ts - now).abs() <= SKEW_MS,
        Domain::File | Domain::Sync => ts > 0 && ts <= now + MAX_FUTURE_TS_MS,
    };
    if !fresh {
        return Err("frame_ts");
    }
    if !verify_sig(sender_key, domain_signing_string(domain, id, ts, &sealed.epk, &sealed.nonce, &sealed.ct).as_bytes(), sig) {
        return Err("frame_signature");
    }
    Ok(())
}

/// Builds a sealed, signed v2 frame of one of the three sealed domains.
pub fn make_sealed_frame(domain: Domain, sender: &DmKey, recipient_dm_key: &str, recipient_enc: &str, id: &str, ts: i64, body: &str) -> Result<FrameV2, &'static str> {
    let sealed = seal_domain(domain, &sender.public_b64(), recipient_dm_key, recipient_enc, id, ts, body)?;
    let sig = sign_domain(sender, domain, id, ts, &sealed.epk, &sealed.nonce, &sealed.ct);
    let (id, ct, nonce, epk) = (id.to_string(), sealed.ct, sealed.nonce, sealed.epk);
    Ok(match domain {
        Domain::File => FrameV2::File { id, ts, ct, nonce, epk, sig },
        Domain::Sync => FrameV2::Sync { id, ts, ct, nonce, epk, sig },
        Domain::Link => FrameV2::Link { id, ts, ct, nonce, epk, sig },
    })
}

/// Verifies and opens a sealed v2 frame on the recipient device. The frame type picks the domain, so a `file` frame can
/// not be opened as `sync` and so on. Returns the frame's id and the plaintext.
pub fn open_sealed_frame(recipient: &DmKey, sender_dm_key: &str, frame: &FrameV2, now: i64) -> Result<(String, String), &'static str> {
    let (domain, id, ts, ct, nonce, epk, sig) = match frame {
        FrameV2::File { id, ts, ct, nonce, epk, sig } => (Domain::File, id, *ts, ct, nonce, epk, sig),
        FrameV2::Sync { id, ts, ct, nonce, epk, sig } => (Domain::Sync, id, *ts, ct, nonce, epk, sig),
        FrameV2::Link { id, ts, ct, nonce, epk, sig } => (Domain::Link, id, *ts, ct, nonce, epk, sig),
        FrameV2::Grp { .. } => return Err("frame_kind"),
    };
    let sealed = Sealed { ct: ct.clone(), nonce: nonce.clone(), epk: epk.clone() };
    verify_domain(domain, sender_dm_key, id, ts, &sealed, sig, now)?;
    let body = open_domain(domain, recipient, sender_dm_key, id, ts, &sealed)?;
    Ok((id.clone(), body))
}

// ---- grp -------------------------------------------------------------------------------------------------------

pub const GRP_KINDS: [&str; 5] = ["app", "commit", "proposal", "welcome", "frag"];

/// A group id is opaque to this layer: 16 to 64 characters of base64url or hex.
pub fn valid_group_id(gid: &str) -> bool {
    (16..=64).contains(&gid.len()) && gid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn grp_signing_string(id: &str, ts: i64, gid: &str, k: &str, ct: &str) -> String {
    format!("grp|{id}|{ts}|{gid}|{k}|{ct}")
}

pub fn sign_grp(key: &DmKey, id: &str, ts: i64, gid: &str, k: &str, ct: &str) -> String {
    key.sign(grp_signing_string(id, ts, gid, k, ct).as_bytes())
}

/// Builds a `grp` frame around an MLS message (`mls_bytes` from the group core).
pub fn make_grp_frame(sender: &DmKey, gid: &str, k: &str, mls_bytes: &[u8], ts: i64) -> Result<FrameV2, &'static str> {
    make_grp_frame_with_id(sender, gid, k, mls_bytes, ts, &new_message_id())
}

/// The same with a given id. A group app message carries its own id and time inside the encrypted body, and the outer
/// frame must repeat them, so a relaying member cannot re-stamp somebody else's message.
pub fn make_grp_frame_with_id(sender: &DmKey, gid: &str, k: &str, mls_bytes: &[u8], ts: i64, id: &str) -> Result<FrameV2, &'static str> {
    let id = id.to_string();
    let ct = B64.encode(mls_bytes);
    check_grp_fields(&id, ts, gid, k, &ct, ts)?;
    let sig = sign_grp(sender, &id, ts, gid, k, &ct);
    Ok(FrameV2::Grp { id, ts, gid: gid.to_string(), k: k.to_string(), ct, sig })
}

fn check_grp_fields(id: &str, ts: i64, gid: &str, k: &str, ct: &str, now: i64) -> Result<(), &'static str> {
    if !valid_message_id(id) {
        return Err("grp_id");
    }
    if !valid_group_id(gid) {
        return Err("grp_gid");
    }
    if !GRP_KINDS.contains(&k) {
        return Err("grp_kind");
    }
    if ct.len() < 8 || ct.len() > MAX_GRP_CT || !ct.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("grp_ct");
    }
    if ts <= 0 || ts > now + MAX_FUTURE_TS_MS {
        return Err("grp_ts");
    }
    Ok(())
}

/// Checks a received `grp` frame and returns the MLS bytes for the group core. Nothing is decrypted here.
pub fn verify_grp(sender_key: &str, frame: &FrameV2, now: i64) -> Result<Vec<u8>, &'static str> {
    let FrameV2::Grp { id, ts, gid, k, ct, sig } = frame else { return Err("frame_kind") };
    check_grp_fields(id, *ts, gid, k, ct, now)?;
    if !verify_sig(sender_key, grp_signing_string(id, *ts, gid, k, ct).as_bytes(), sig) {
        return Err("grp_signature");
    }
    B64.decode(ct).map_err(|_| "grp_ct")
}

// ---- wire ------------------------------------------------------------------------------------------------------

pub fn encode_any_frame(frame: &AnyFrame) -> Result<Vec<u8>, &'static str> {
    match frame {
        AnyFrame::V1(f) => encode_frame(f),
        AnyFrame::V2(f) => {
            let json = serde_json::to_vec(f).map_err(|_| "frame_encode")?;
            if json.len() > MAX_FRAME {
                return Err("frame_too_large");
            }
            let mut out = Vec::with_capacity(4 + json.len());
            out.extend_from_slice(&(json.len() as u32).to_be_bytes());
            out.extend_from_slice(&json);
            Ok(out)
        }
    }
}

/// A frame of any generation. A tag neither enum knows is refused.
pub fn decode_any_frame(json: &[u8]) -> Result<AnyFrame, &'static str> {
    if let Ok(frame) = serde_json::from_slice::<Frame>(json) {
        return Ok(AnyFrame::V1(frame));
    }
    serde_json::from_slice::<FrameV2>(json).map(AnyFrame::V2).map_err(|_| "frame_decode")
}

pub async fn write_any_frame<W: AsyncWrite + Unpin>(writer: &mut W, frame: &AnyFrame) -> Result<(), &'static str> {
    let bytes = encode_any_frame(frame)?;
    writer.write_all(&bytes).await.map_err(|_| "io")?;
    writer.flush().await.map_err(|_| "io")
}

/// Like `read_frame`, for every generation of frame. The length is checked before anything is allocated.
pub async fn read_any_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<AnyFrame>, &'static str> {
    let mut header = [0u8; 4];
    match reader.read(&mut header[..1]).await {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(_) => return Err("io"),
    }
    reader.read_exact(&mut header[1..]).await.map_err(|_| "io")?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err("frame_too_large");
    }
    let mut buffer = vec![0u8; length];
    reader.read_exact(&mut buffer).await.map_err(|_| "io")?;
    decode_any_frame(&buffer).map(Some)
}

#[cfg(test)]
mod dm_proto_v2_tests {
    use super::*;

    fn key(n: u8) -> DmKey {
        DmKey::from_seed(&[n; 32])
    }

    const NOW: i64 = 1_700_000_000_000;

    fn linked(primary: &DmKey, second: &DmKey) -> DeviceEntry {
        sign_device_entry(primary, &second.public_b64(), &second.enc_public_b64(), &second.onion(), NOW)
    }

    #[test]
    fn dm_proto_v1_card_still_parses_and_validates() {
        let card = make_card(&key(1), None, NOW, MAX_CARD_LIFETIME_MS);
        let json = serde_json::to_string(&card).unwrap();
        let any = AnyCard::parse(&json).unwrap();
        assert!(matches!(any, AnyCard::V1(_)));
        assert_eq!(any.validate(NOW + 1000), Ok(()));
        assert_eq!(any.targets().len(), 1);
        assert_eq!(any.identity_key(), key(1).public_b64());
        // a v1 card with an extra field is still refused, and so is an unknown version
        let extra = json.replacen('{', "{\"devices\":[],", 1);
        assert_eq!(AnyCard::parse(&extra), Err("card_decode"));
        assert_eq!(AnyCard::parse("{\"v\":3}"), Err("card_version"));
        assert_eq!(AnyCard::parse("not json"), Err("card_decode"));
    }

    #[test]
    fn dm_proto_card_v2_valid_roundtrip_and_targets() {
        let (a, b) = (key(1), key(2));
        let card = make_own_device_card_v2(&a, &[linked(&a, &b)], None, NOW, MAX_CARD_LIFETIME_MS);
        assert_eq!(validate_card_v2(&card, NOW + 1000), Ok(()));
        assert_eq!(card.devices.len(), 2);
        let any = AnyCard::parse(&serde_json::to_string(&card).unwrap()).unwrap();
        assert!(matches!(any, AnyCard::V2(_)));
        assert_eq!(any.validate(NOW + 1000), Ok(()));
        let targets = any.targets();
        assert_eq!(targets.len(), 2);
        assert!(targets.iter().any(|t| t.dm_key == b.public_b64() && t.onion == b.onion()));
        let old = make_own_device_card_v2(&a, &[], None, NOW - 1000, MAX_CARD_LIFETIME_MS);
        assert_eq!(new_devices(&old, &card), vec![b.public_b64()]);
    }

    #[test]
    fn dm_proto_card_v2_device_list_is_off_for_published_cards() {
        // The owner has not decided whether the device list may be published. The default must keep it private.
        assert!(!PUBLISH_DEVICE_LIST);
        let (a, b) = (key(1), key(2));
        let public = make_public_card_v2(&a, &[linked(&a, &b)], None, NOW, MAX_CARD_LIFETIME_MS);
        assert_eq!(public.devices.len(), 1);
        assert_eq!(public.devices[0].dm_key, a.public_b64());
        assert!(!serde_json::to_string(&public).unwrap().contains(&b.public_b64()));
        assert_eq!(validate_card_v2(&public, NOW), Ok(()));
        // the builder with the switch on lists everyone, and only the own-device view does so today
        let full = make_card_v2(&a, &[linked(&a, &b)], None, NOW, MAX_CARD_LIFETIME_MS, true);
        assert_eq!(full.devices.len(), 2);
    }

    #[test]
    fn dm_proto_card_v2_refuses_device_without_certificate() {
        let (a, b, c) = (key(1), key(2), key(3));
        let mut card = make_own_device_card_v2(&a, &[linked(&a, &b)], None, NOW, MAX_CARD_LIFETIME_MS);
        // no certificate at all
        card.devices[1].cert = String::new();
        card.sig = a.sign(card.signing_string().as_bytes());
        assert_eq!(validate_card_v2(&card, NOW), Err("card_device_cert"));
        // a certificate signed by someone else, even though the card itself is signed by the primary
        let mut forged = make_own_device_card_v2(&a, &[sign_device_entry(&c, &b.public_b64(), &b.enc_public_b64(), &b.onion(), NOW)], None, NOW, MAX_CARD_LIFETIME_MS);
        assert_eq!(validate_card_v2(&forged, NOW), Err("card_device_cert"));
        // a valid certificate for another encryption key does not carry over
        forged = make_own_device_card_v2(&a, &[linked(&a, &b)], None, NOW, MAX_CARD_LIFETIME_MS);
        forged.devices[1].enc_key = c.enc_public_b64();
        forged.sig = a.sign(forged.signing_string().as_bytes());
        assert_eq!(validate_card_v2(&forged, NOW), Err("card_device_cert"));
    }

    #[test]
    fn dm_proto_card_v2_shape_limits_and_tamper() {
        let (a, b) = (key(1), key(2));
        let good = make_own_device_card_v2(&a, &[linked(&a, &b)], None, NOW, MAX_CARD_LIFETIME_MS);
        // tamper after signing
        let mut t = good.clone();
        t.expires_at -= 1;
        assert_eq!(validate_card_v2(&t, NOW), Err("card_signature"));
        assert_eq!(validate_card_v2(&good, good.expires_at + 1), Err("card_expired"));
        let mut v = good.clone();
        v.v = 1;
        assert_eq!(validate_card_v2(&v, NOW), Err("card_version"));
        // a device whose onion is not its own key
        let mut moved = good.clone();
        moved.devices[1].onion = key(9).onion();
        assert_eq!(validate_card_v2(&moved, NOW), Err("card_onion_mismatch"));
        // duplicate device
        let mut dup = good.clone();
        dup.devices.push(dup.devices[1].clone());
        assert_eq!(validate_card_v2(&dup, NOW), Err("card_device_dup"));
        // the primary must be listed
        let mut gone = good.clone();
        gone.devices.remove(0);
        gone.sig = a.sign(gone.signing_string().as_bytes());
        assert_eq!(validate_card_v2(&gone, NOW), Err("card_primary_missing"));
        // empty and over the device limit
        let mut none = good.clone();
        none.devices.clear();
        assert_eq!(validate_card_v2(&none, NOW), Err("card_devices"));
        let others: Vec<DeviceEntry> = (2..=11u8).map(|n| linked(&a, &key(n))).collect();
        let big = make_own_device_card_v2(&a, &others, None, NOW, MAX_CARD_LIFETIME_MS);
        assert_eq!(big.devices.len(), MAX_DEVICES);
        assert_eq!(validate_card_v2(&big, NOW), Ok(()));
        let mut over = big.clone();
        over.devices.push(linked(&a, &key(40)));
        assert_eq!(validate_card_v2(&over, NOW), Err("card_devices"));
        // card signed by another key
        let mut other = good.clone();
        other.sig = key(5).sign(other.signing_string().as_bytes());
        assert_eq!(validate_card_v2(&other, NOW), Err("card_signature"));
    }

    fn id() -> String {
        new_message_id()
    }

    #[test]
    fn dm_proto_sealed_frames_roundtrip_in_every_domain() {
        let (a, b) = (key(1), key(2));
        for domain in [Domain::File, Domain::Sync, Domain::Link] {
            let i = id();
            let frame = make_sealed_frame(domain, &a, &b.public_b64(), &b.enc_public_b64(), &i, NOW, "{\"hello\":1}").unwrap();
            let bytes = encode_any_frame(&AnyFrame::V2(frame.clone())).unwrap();
            let AnyFrame::V2(decoded) = decode_any_frame(&bytes[4..]).unwrap() else { panic!("not a v2 frame") };
            assert_eq!(decoded, frame);
            let (got_id, body) = open_sealed_frame(&b, &a.public_b64(), &decoded, NOW).unwrap();
            assert_eq!(got_id, i);
            assert_eq!(body, "{\"hello\":1}");
            assert!(String::from_utf8_lossy(&bytes[4..]).contains(&format!("\"t\":\"{}\"", domain.prefix())));
            // someone else cannot open it, and a stranger's signature is refused
            assert!(open_sealed_frame(&key(3), &a.public_b64(), &decoded, NOW).is_err());
            assert_eq!(open_sealed_frame(&b, &key(3).public_b64(), &decoded, NOW).unwrap_err(), "frame_signature");
        }
    }

    #[test]
    fn dm_proto_frames_with_bad_signature_are_rejected() {
        let (a, b) = (key(1), key(2));
        let i = id();
        let frame = make_sealed_frame(Domain::File, &a, &b.public_b64(), &b.enc_public_b64(), &i, NOW, "x").unwrap();
        let FrameV2::File { id: fid, ts, ct, nonce, epk, sig } = frame.clone() else { panic!() };
        // flipped bit in the ciphertext, the signature no longer covers it
        let mut raw = B64.decode(&ct).unwrap();
        raw[0] ^= 1;
        let tampered = FrameV2::File { id: fid.clone(), ts, ct: B64.encode(raw), nonce: nonce.clone(), epk: epk.clone(), sig: sig.clone() };
        assert_eq!(open_sealed_frame(&b, &a.public_b64(), &tampered, NOW).unwrap_err(), "frame_signature");
        // garbage and truncated signatures
        let junk = FrameV2::File { id: fid.clone(), ts, ct: ct.clone(), nonce: nonce.clone(), epk: epk.clone(), sig: "!!!".into() };
        assert_eq!(open_sealed_frame(&b, &a.public_b64(), &junk, NOW).unwrap_err(), "frame_signature");
        // changed timestamp
        let later = FrameV2::File { id: fid, ts: ts + 1, ct, nonce, epk, sig };
        assert_eq!(open_sealed_frame(&b, &a.public_b64(), &later, NOW).unwrap_err(), "frame_signature");
        // malformed id
        let bad_id = make_sealed_frame(Domain::Sync, &a, &b.public_b64(), &b.enc_public_b64(), "short", NOW, "x").unwrap();
        assert_eq!(open_sealed_frame(&b, &a.public_b64(), &bad_id, NOW).unwrap_err(), "frame_id");
    }

    #[test]
    fn dm_proto_domains_do_not_cross() {
        let (a, b) = (key(1), key(2));
        let i = id();
        let sealed = seal_domain(Domain::File, &a.public_b64(), &b.public_b64(), &b.enc_public_b64(), &i, NOW, "payload").unwrap();
        // the AAD domain: a file body does not open as sync, link, msg or call
        assert!(open_domain(Domain::File, &b, &a.public_b64(), &i, NOW, &sealed).is_ok());
        assert!(open_domain(Domain::Sync, &b, &a.public_b64(), &i, NOW, &sealed).is_err());
        assert!(open_domain(Domain::Link, &b, &a.public_b64(), &i, NOW, &sealed).is_err());
        assert!(open_body(&b, &a.public_b64(), &i, NOW, &sealed).is_err());
        assert!(open_call(&b, &a.public_b64(), &i, NOW, &sealed).is_err());
        // and a msg or call body does not open under the new domains
        let msg = seal_body(&a.public_b64(), &b.public_b64(), &b.enc_public_b64(), &i, NOW, "payload").unwrap();
        let call = seal_call(&a.public_b64(), &b.public_b64(), &b.enc_public_b64(), &i, NOW, "payload").unwrap();
        for d in [Domain::File, Domain::Sync, Domain::Link] {
            assert!(open_domain(d, &b, &a.public_b64(), &i, NOW, &msg).is_err());
            assert!(open_domain(d, &b, &a.public_b64(), &i, NOW, &call).is_err());
        }
        // the signature domain: a file signature is not a sync, link, msg or call signature
        let sig = sign_domain(&a, Domain::File, &i, NOW, &sealed.epk, &sealed.nonce, &sealed.ct);
        assert_eq!(verify_domain(Domain::File, &a.public_b64(), &i, NOW, &sealed, &sig, NOW), Ok(()));
        assert_eq!(verify_domain(Domain::Sync, &a.public_b64(), &i, NOW, &sealed, &sig, NOW), Err("frame_signature"));
        assert_eq!(verify_domain(Domain::Link, &a.public_b64(), &i, NOW, &sealed, &sig, NOW), Err("frame_signature"));
        assert_eq!(verify_msg(&a.public_b64(), &i, NOW, &sealed, None, &sig, NOW), Err("msg_signature"));
        assert_eq!(verify_call(&a.public_b64(), &i, NOW, &sealed, &sig, NOW), Err("call_signature"));
        let msg_sig = sign_message(&a, &i, NOW, &sealed.epk, &sealed.nonce, &sealed.ct, None);
        let call_sig = sign_call(&a, &i, NOW, &sealed.epk, &sealed.nonce, &sealed.ct);
        for d in [Domain::File, Domain::Sync, Domain::Link] {
            assert_eq!(verify_domain(d, &a.public_b64(), &i, NOW, &sealed, &msg_sig, NOW), Err("frame_signature"));
            assert_eq!(verify_domain(d, &a.public_b64(), &i, NOW, &sealed, &call_sig, NOW), Err("frame_signature"));
        }
        // a frame whose type tag is swapped after signing fails: File bytes presented as Sync
        let FrameV2::File { id: fid, ts, ct, nonce, epk, sig } = make_sealed_frame(Domain::File, &a, &b.public_b64(), &b.enc_public_b64(), &i, NOW, "x").unwrap() else { panic!() };
        let swapped = FrameV2::Sync { id: fid, ts, ct, nonce, epk, sig };
        assert!(open_sealed_frame(&b, &a.public_b64(), &swapped, NOW).is_err());
        // empty and oversized bodies are never sealed
        assert_eq!(seal_domain(Domain::Sync, &a.public_b64(), &b.public_b64(), &b.enc_public_b64(), &i, NOW, " ").unwrap_err(), "domain_body");
        let big = "x".repeat(MAX_DOMAIN_BODY + 1);
        assert_eq!(seal_domain(Domain::Sync, &a.public_b64(), &b.public_b64(), &b.enc_public_b64(), &i, NOW, &big).unwrap_err(), "domain_body");
    }

    #[test]
    fn dm_proto_link_frames_must_be_fresh() {
        let (a, b) = (key(1), key(2));
        let i = id();
        let frame = make_sealed_frame(Domain::Link, &a, &b.public_b64(), &b.enc_public_b64(), &i, NOW, "x").unwrap();
        assert!(open_sealed_frame(&b, &a.public_b64(), &frame, NOW + SKEW_MS).is_ok());
        assert_eq!(open_sealed_frame(&b, &a.public_b64(), &frame, NOW + SKEW_MS + 1).unwrap_err(), "frame_ts");
        assert_eq!(open_sealed_frame(&b, &a.public_b64(), &frame, NOW - SKEW_MS - 1).unwrap_err(), "frame_ts");
        // file frames are retried for days and keep the message rule
        let file = make_sealed_frame(Domain::File, &a, &b.public_b64(), &b.enc_public_b64(), &i, NOW, "x").unwrap();
        assert!(open_sealed_frame(&b, &a.public_b64(), &file, NOW + 3 * 24 * 60 * 60 * 1000).is_ok());
    }

    #[test]
    fn dm_proto_grp_frame_roundtrip_and_rejects() {
        let (a, b) = (key(1), key(2));
        let gid = "A1b2C3d4E5f6G7h8I9j0K1";
        let mls = vec![7u8; 600];
        let frame = make_grp_frame(&a, gid, "app", &mls, NOW).unwrap();
        let bytes = encode_any_frame(&AnyFrame::V2(frame.clone())).unwrap();
        let AnyFrame::V2(decoded) = decode_any_frame(&bytes[4..]).unwrap() else { panic!() };
        assert_eq!(verify_grp(&a.public_b64(), &decoded, NOW).unwrap(), mls);
        // wrong signer
        assert_eq!(verify_grp(&b.public_b64(), &decoded, NOW).unwrap_err(), "grp_signature");
        let FrameV2::Grp { id, ts, gid: g, k, ct, sig } = decoded.clone() else { panic!() };
        // every signed field matters
        let other_group = FrameV2::Grp { id: id.clone(), ts, gid: "ZZZZZZZZZZZZZZZZZZZZZZ".into(), k: k.clone(), ct: ct.clone(), sig: sig.clone() };
        assert_eq!(verify_grp(&a.public_b64(), &other_group, NOW).unwrap_err(), "grp_signature");
        let other_kind = FrameV2::Grp { id: id.clone(), ts, gid: g.clone(), k: "commit".into(), ct: ct.clone(), sig: sig.clone() };
        assert_eq!(verify_grp(&a.public_b64(), &other_kind, NOW).unwrap_err(), "grp_signature");
        let other_ct = FrameV2::Grp { id: id.clone(), ts, gid: g.clone(), k: k.clone(), ct: B64.encode([9u8; 600]), sig: sig.clone() };
        assert_eq!(verify_grp(&a.public_b64(), &other_ct, NOW).unwrap_err(), "grp_signature");
        // shape: unknown kind, malformed group id, bad id, far-future time, non-base64 ct
        assert_eq!(make_grp_frame(&a, gid, "zap", &mls, NOW).unwrap_err(), "grp_kind");
        assert_eq!(make_grp_frame(&a, "short", "app", &mls, NOW).unwrap_err(), "grp_gid");
        assert_eq!(make_grp_frame(&a, gid, "app", &[], NOW).unwrap_err(), "grp_ct");
        assert_eq!(make_grp_frame(&a, gid, "app", &vec![1u8; 40_000], NOW).unwrap_err(), "grp_ct");
        let bad_id = FrameV2::Grp { id: "x".into(), ts, gid: g.clone(), k: k.clone(), ct: ct.clone(), sig: sig.clone() };
        assert_eq!(verify_grp(&a.public_b64(), &bad_id, NOW).unwrap_err(), "grp_id");
        let future = FrameV2::Grp { id: id.clone(), ts: NOW + MAX_FUTURE_TS_MS + 10, gid: g.clone(), k: k.clone(), ct: ct.clone(), sig: sig.clone() };
        assert_eq!(verify_grp(&a.public_b64(), &future, NOW).unwrap_err(), "grp_ts");
        let junk = FrameV2::Grp { id, ts, gid: g, k, ct: "!!!!!!!!!!".into(), sig };
        assert_eq!(verify_grp(&a.public_b64(), &junk, NOW).unwrap_err(), "grp_ct");
        // a grp signature is never a message or call signature
        let i = id_for_cross();
        let s = sign_grp(&a, &i, NOW, gid, "app", "AAAAAAAAAA");
        assert!(!verify_sig(&a.public_b64(), message_signing_string(&i, NOW, "", "", "AAAAAAAAAA", None).as_bytes(), &s));
    }

    fn id_for_cross() -> String {
        new_message_id()
    }

    #[test]
    fn dm_proto_any_frame_reads_old_and_new_and_refuses_unknown() {
        let k = key(6);
        let i = id();
        let old = Frame::Ack { id: i.clone() };
        assert_eq!(decode_any_frame(&encode_any_frame(&AnyFrame::V1(old.clone())).unwrap()[4..]).unwrap(), AnyFrame::V1(old));
        // existing frames still encode exactly as before
        assert_eq!(encode_any_frame(&AnyFrame::V1(Frame::Ack { id: i.clone() })).unwrap(), encode_frame(&Frame::Ack { id: i.clone() }).unwrap());
        assert_eq!(decode_any_frame(br#"{"t":"zap"}"#), Err("frame_decode"));
        // unknown fields on the new frames are refused
        let bad = br#"{"t":"grp","id":"x","ts":1,"gid":"g","k":"app","ct":"c","sig":"s","extra":1}"#;
        assert_eq!(decode_any_frame(bad), Err("frame_decode"));
        let _ = k;
    }

    #[tokio::test]
    async fn dm_proto_any_frame_stream_and_limits() {
        let (a, b) = (key(1), key(2));
        let i = id();
        let sealed = make_sealed_frame(Domain::Sync, &a, &b.public_b64(), &b.enc_public_b64(), &i, NOW, "x").unwrap();
        let grp = make_grp_frame(&a, "A1b2C3d4E5f6G7h8I9j0K1", "commit", &[1u8; 40], NOW).unwrap();
        let (mut w, mut r) = tokio::io::duplex(8192);
        write_any_frame(&mut w, &AnyFrame::V2(sealed.clone())).await.unwrap();
        write_any_frame(&mut w, &AnyFrame::V1(Frame::Ack { id: i.clone() })).await.unwrap();
        write_any_frame(&mut w, &AnyFrame::V2(grp.clone())).await.unwrap();
        drop(w);
        assert_eq!(read_any_frame(&mut r).await.unwrap(), Some(AnyFrame::V2(sealed)));
        assert_eq!(read_any_frame(&mut r).await.unwrap(), Some(AnyFrame::V1(Frame::Ack { id: i })));
        assert_eq!(read_any_frame(&mut r).await.unwrap(), Some(AnyFrame::V2(grp)));
        assert_eq!(read_any_frame(&mut r).await.unwrap(), None);
        // length is checked before anything is read
        let mut header = Vec::new();
        header.extend_from_slice(&((MAX_FRAME as u32) + 1).to_be_bytes());
        assert_eq!(read_any_frame(&mut std::io::Cursor::new(header)).await, Err("frame_too_large"));
        // a body too large for one frame is not encoded
        let big = FrameV2::Grp { id: new_message_id(), ts: 1, gid: "g".repeat(20), k: "app".into(), ct: "A".repeat(MAX_FRAME), sig: String::new() };
        assert_eq!(encode_any_frame(&AnyFrame::V2(big)), Err("frame_too_large"));
    }

    #[test]
    fn dm_proto_largest_sealed_body_fits_one_frame() {
        let (a, b) = (key(1), key(2));
        let body = "x".repeat(MAX_DOMAIN_BODY);
        let frame = make_sealed_frame(Domain::Link, &a, &b.public_b64(), &b.enc_public_b64(), &id(), NOW, &body).unwrap();
        assert!(encode_any_frame(&AnyFrame::V2(frame)).is_ok());
    }
}
