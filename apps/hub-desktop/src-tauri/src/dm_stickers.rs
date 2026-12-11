//! Stickers for the device-to-device DM channel (docs/hub-desktop-messaging/TELEGRAM_CLASS.md section 4, lane L4).
//!
//! Only packs the user made, or packs somebody gave a licence for, can exist: a pack must carry a licence statement
//! (`own`, or `licensed` with the grantor and the range) and the author's Ed25519 signature over its contents. There is no
//! importer for other services' packs and no art ships with the app. A pack that is unsigned, badly signed, over the limits
//! or without a licence is refused before it touches the disk.
//!
//! A sticker is sent as a `file` frame transfer (`dm_files`) whose manifest carries the sticker flag; the receiver checks the
//! image again against the same limits and keeps it in its own store, so nobody asks Hub for it and Hub cannot see who used
//! which sticker. The signature proves the pack was not altered, not who the author is.
//!
//! Nothing here logs.

use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::dm_files::{strip_image_metadata, Outgoing, Scope, StickerRef, MAX_STICKER_FILE};
use crate::dm_p2p_proto::{new_message_id, valid_message_id};

pub const MAX_STICKERS_PER_PACK: usize = 120;
pub const MAX_STICKER_SIDE: u32 = 512;
pub const MAX_PACK_NAME: usize = 40;
pub const MAX_LICENSE_TEXT: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LicenseKind {
    /// 「自分で作った」
    Own,
    /// 「許諾がある」: who allowed it and for what range.
    Licensed,
}

/// The licence field. It has no default: a pack JSON without it does not parse.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct License {
    pub kind: LicenseKind,
    /// `own`: the maker's name as they want it shown. `licensed`: the person or group that granted the licence.
    pub holder: String,
    /// `licensed`: the range of the permission (for example 「この端末のDMで送る用途」). Unused for `own`.
    #[serde(default)]
    pub scope: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StickerImage {
    pub id: String,
    /// `image/png` or `image/webp`
    pub mime: String,
    /// Image bytes, base64url.
    pub data: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StickerPack {
    pub v: u8,
    pub id: String,
    pub name: String,
    /// Author Ed25519 public key, base64url.
    pub author: String,
    pub license: License,
    pub stickers: Vec<StickerImage>,
    /// Ed25519 signature over `signing_text`, base64url.
    pub sig: String,
}

pub fn valid_sticker_id(id: &str) -> bool {
    (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn ext_of(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

/// Width and height of a PNG or WebP, read from its header. The format is decided by the bytes, not by a declared type.
pub fn image_size(bytes: &[u8]) -> Result<(&'static str, u32, u32), &'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        if bytes.len() < 24 || &bytes[12..16] != b"IHDR" {
            return Err("sticker_image");
        }
        let w = u32::from_be_bytes(bytes[16..20].try_into().map_err(|_| "sticker_image")?);
        let h = u32::from_be_bytes(bytes[20..24].try_into().map_err(|_| "sticker_image")?);
        return Ok(("image/png", w, h));
    }
    if bytes.len() >= 30 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let (w, h) = match &bytes[12..16] {
            b"VP8X" => {
                let w = 1 + (bytes[24] as u32 | (bytes[25] as u32) << 8 | (bytes[26] as u32) << 16);
                let h = 1 + (bytes[27] as u32 | (bytes[28] as u32) << 8 | (bytes[29] as u32) << 16);
                (w, h)
            }
            b"VP8 " => {
                if bytes[23..26] != [0x9d, 0x01, 0x2a] {
                    return Err("sticker_image");
                }
                ((u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3fff) as u32, (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3fff) as u32)
            }
            b"VP8L" => {
                if bytes[20] != 0x2f {
                    return Err("sticker_image");
                }
                let bits = u32::from_le_bytes(bytes[21..25].try_into().map_err(|_| "sticker_image")?);
                (1 + (bits & 0x3fff), 1 + ((bits >> 14) & 0x3fff))
            }
            _ => return Err("sticker_image"),
        };
        return Ok(("image/webp", w, h));
    }
    Err("sticker_image")
}

/// One sticker image: PNG or WebP, at most 256 KiB, at most 512 x 512, and the declared type matches the bytes.
pub fn check_image(mime: &str, bytes: &[u8]) -> Result<(), &'static str> {
    if ext_of(mime).is_none() {
        return Err("sticker_image");
    }
    if bytes.is_empty() || bytes.len() as u64 > MAX_STICKER_FILE {
        return Err("sticker_image_size");
    }
    let (found, w, h) = image_size(bytes)?;
    if found != mime {
        return Err("sticker_image");
    }
    if w == 0 || h == 0 || w > MAX_STICKER_SIDE || h > MAX_STICKER_SIDE {
        return Err("sticker_image_dimensions");
    }
    Ok(())
}

pub fn check_license(license: &License) -> Result<(), &'static str> {
    let holder = license.holder.trim();
    if holder.is_empty() || holder.chars().count() > MAX_LICENSE_TEXT || holder.chars().any(char::is_control) {
        return Err("sticker_license");
    }
    match license.kind {
        LicenseKind::Own => {
            if license.scope.chars().count() > MAX_LICENSE_TEXT || license.scope.chars().any(char::is_control) {
                return Err("sticker_license");
            }
        }
        LicenseKind::Licensed => {
            let scope = license.scope.trim();
            if scope.is_empty() || scope.chars().count() > MAX_LICENSE_TEXT || scope.chars().any(char::is_control) {
                return Err("sticker_license");
            }
        }
    }
    Ok(())
}

fn check_name(name: &str) -> Result<(), &'static str> {
    let n = name.trim();
    if n.is_empty() || n.chars().count() > MAX_PACK_NAME || n.chars().any(char::is_control) {
        return Err("sticker_pack_name");
    }
    Ok(())
}

/// The bytes the author signs. Built from fields and image hashes with fixed separators, not from serialized JSON, so it
/// does not depend on field order or spacing.
pub fn signing_text(pack: &StickerPack) -> Result<String, &'static str> {
    let mut text = format!(
        "sticker-pack|{}|{}|{}|{}|{}|{}|{}|{}",
        pack.v,
        pack.id,
        pack.name,
        pack.author,
        match pack.license.kind {
            LicenseKind::Own => "own",
            LicenseKind::Licensed => "licensed",
        },
        pack.license.holder,
        pack.license.scope,
        pack.stickers.len()
    );
    for s in &pack.stickers {
        let bytes = B64.decode(&s.data).map_err(|_| "sticker_image")?;
        text.push_str(&format!("|{}:{}:{}", s.id, s.mime, Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect::<String>()));
    }
    Ok(text)
}

/// Every rule a pack has to meet, signature included. The only way into the store.
pub fn verify_pack(pack: &StickerPack) -> Result<(), &'static str> {
    if pack.v != 1 || !valid_message_id(&pack.id) {
        return Err("sticker_pack");
    }
    check_name(&pack.name)?;
    check_license(&pack.license)?;
    if pack.stickers.is_empty() || pack.stickers.len() > MAX_STICKERS_PER_PACK {
        return Err("sticker_pack_count");
    }
    let mut seen = std::collections::HashSet::new();
    for s in &pack.stickers {
        if !valid_sticker_id(&s.id) || !seen.insert(s.id.as_str()) {
            return Err("sticker_id");
        }
        let bytes = B64.decode(&s.data).map_err(|_| "sticker_image")?;
        check_image(&s.mime, &bytes)?;
    }
    if pack.sig.is_empty() {
        return Err("sticker_unsigned");
    }
    let key = B64.decode(&pack.author).ok().and_then(|raw| <[u8; 32]>::try_from(raw).ok()).ok_or("sticker_signature")?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| "sticker_signature")?;
    let sig = B64.decode(&pack.sig).ok().and_then(|raw| <[u8; 64]>::try_from(raw).ok()).ok_or("sticker_signature")?;
    key.verify(signing_text(pack)?.as_bytes(), &Signature::from_bytes(&sig)).map_err(|_| "sticker_signature")
}

/// Makes and signs a pack from images the user supplied. Metadata is removed from each image first. `images` are
/// `(sticker id, image bytes)`. A pack without a licence statement cannot be made.
pub fn build_pack(author: &SigningKey, name: &str, license: License, images: &[(String, Vec<u8>)]) -> Result<StickerPack, &'static str> {
    check_license(&license)?;
    check_name(name)?;
    let mut stickers = Vec::new();
    for (id, raw) in images {
        let clean = strip_image_metadata(raw).map_err(|_| "sticker_image")?;
        let (mime, _, _) = image_size(&clean)?;
        check_image(mime, &clean)?;
        stickers.push(StickerImage { id: id.clone(), mime: mime.to_string(), data: B64.encode(&clean) });
    }
    let mut pack = StickerPack {
        v: 1,
        id: new_message_id(),
        name: name.trim().to_string(),
        author: B64.encode(author.verifying_key().to_bytes()),
        license,
        stickers,
        sig: String::new(),
    };
    // everything but the signature must already pass
    if pack.stickers.is_empty() || pack.stickers.len() > MAX_STICKERS_PER_PACK {
        return Err("sticker_pack_count");
    }
    pack.sig = B64.encode(author.sign(signing_text(&pack)?.as_bytes()).to_bytes());
    verify_pack(&pack)?;
    Ok(pack)
}

/// The proof a received sticker carries: the author's signature over the pack's signing text, and that this very image
/// is one of those the text lists.
fn verify_ref(reference: &StickerRef, mime: &str, bytes: &[u8]) -> Result<(), &'static str> {
    let key = B64.decode(&reference.author).ok().and_then(|raw| <[u8; 32]>::try_from(raw).ok()).ok_or("sticker_unsigned")?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| "sticker_signature")?;
    let sig = B64.decode(&reference.sig).ok().and_then(|raw| <[u8; 64]>::try_from(raw).ok()).ok_or("sticker_unsigned")?;
    key.verify(reference.text.as_bytes(), &Signature::from_bytes(&sig)).map_err(|_| "sticker_signature")?;
    let hash: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    let listed = format!("|{}:{}:{}", reference.id, mime, hash);
    let head = format!("sticker-pack|1|{}|", reference.pack);
    let author = format!("|{}|", reference.author);
    if !reference.text.starts_with(&head) || !reference.text.contains(&author) || !(reference.text.contains(&format!("{listed}|")) || reference.text.ends_with(&listed)) {
        return Err("sticker_signature");
    }
    Ok(())
}

pub fn new_author_key() -> SigningKey {
    let mut seed = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut seed);
    SigningKey::from_bytes(&seed)
}

// ---------------------------------------------------------------------------
// The local store
// ---------------------------------------------------------------------------

/// Packs live in `<root>/packs/<pack id>/` (`pack.json` plus one image file per sticker); stickers that arrived from a peer
/// live in `<root>/received/<pack id>/`. Ids are checked before they become path parts.
pub struct StickerStore {
    root: PathBuf,
}

impl StickerStore {
    pub fn new(root: &Path) -> StickerStore {
        StickerStore { root: root.to_path_buf() }
    }

    fn pack_dir(&self, pack_id: &str) -> Result<PathBuf, &'static str> {
        if !valid_message_id(pack_id) {
            return Err("sticker_pack");
        }
        Ok(self.root.join("packs").join(pack_id))
    }

    /// Verifies and stores a pack (made here, or handed over by the user as a file). Replaces an older copy of the same id.
    pub fn save_pack(&self, pack: &StickerPack) -> Result<(), &'static str> {
        verify_pack(pack)?;
        let dir = self.pack_dir(&pack.id)?;
        let tmp = self.root.join("packs").join(format!("{}.tmp", pack.id));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).map_err(|_| "sticker_store")?;
        let written = (|| -> Result<(), &'static str> {
            for s in &pack.stickers {
                let bytes = B64.decode(&s.data).map_err(|_| "sticker_image")?;
                let ext = ext_of(&s.mime).ok_or("sticker_image")?;
                std::fs::write(tmp.join(format!("{}.{ext}", s.id)), bytes).map_err(|_| "sticker_store")?;
            }
            let json = serde_json::to_string(pack).map_err(|_| "sticker_store")?;
            std::fs::write(tmp.join("pack.json"), json).map_err(|_| "sticker_store")
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::rename(&tmp, &dir).map_err(|_| {
            let _ = std::fs::remove_dir_all(&tmp);
            "sticker_store"
        })
    }

    /// Reads a pack from disk and checks it again; a file edited on disk after saving is refused.
    pub fn load_pack(&self, pack_id: &str) -> Result<StickerPack, &'static str> {
        let text = std::fs::read_to_string(self.pack_dir(pack_id)?.join("pack.json")).map_err(|_| "sticker_missing")?;
        let pack: StickerPack = serde_json::from_str(&text).map_err(|_| "sticker_pack")?;
        if pack.id != pack_id {
            return Err("sticker_pack");
        }
        verify_pack(&pack)?;
        Ok(pack)
    }

    pub fn list_pack_ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(entries) = std::fs::read_dir(self.root.join("packs")) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if valid_message_id(&name) && entry.path().join("pack.json").is_file() {
                    out.push(name);
                }
            }
        }
        out.sort();
        out
    }

    pub fn delete_pack(&self, pack_id: &str) -> Result<(), &'static str> {
        std::fs::remove_dir_all(self.pack_dir(pack_id)?).map_err(|_| "sticker_missing")
    }

    fn image_path(&self, dir: PathBuf, id: &str) -> Result<PathBuf, &'static str> {
        if !valid_sticker_id(id) {
            return Err("sticker_id");
        }
        for ext in ["png", "webp"] {
            let path = dir.join(format!("{id}.{ext}"));
            if path.is_file() {
                return Ok(path);
            }
        }
        Err("sticker_missing")
    }

    /// Image bytes of a sticker in one of our own packs or one we kept from a peer, with its MIME type.
    pub fn image(&self, pack_id: &str, sticker_id: &str) -> Result<(String, Vec<u8>), &'static str> {
        let own = self.pack_dir(pack_id).and_then(|d| self.image_path(d, sticker_id));
        let path = match own {
            Ok(p) => p,
            Err(_) => {
                // Only the pack id is known here: the first received copy. Callers that know the author use `image_from`.
                let mut found = None;
                for dir in self.received_candidates(pack_id) {
                    if let Ok(p) = self.image_path(dir, sticker_id) {
                        found = Some(p);
                        break;
                    }
                }
                found.ok_or("sticker_missing")?
            }
        };
        let bytes = std::fs::read(&path).map_err(|_| "sticker_missing")?;
        let mime = if path.extension().and_then(|e| e.to_str()) == Some("webp") { "image/webp" } else { "image/png" };
        check_image(mime, &bytes)?;
        Ok((mime.to_string(), bytes))
    }

    /// Stickers that arrived from a peer are kept per author key and pack id, so one sender can never replace what
    /// another author's pack shows.
    fn received_dir(&self, author: &str, pack_id: &str) -> Result<PathBuf, &'static str> {
        if !valid_message_id(pack_id) || author.is_empty() || author.len() > 64 {
            return Err("sticker_pack");
        }
        let tag: String = Sha256::digest(author.as_bytes())[..8].iter().map(|b| format!("{b:02x}")).collect();
        Ok(self.root.join("received").join(tag).join(pack_id))
    }

    /// A received image of `author`'s pack.
    pub fn image_from(&self, author: &str, pack_id: &str, sticker_id: &str) -> Result<(String, Vec<u8>), &'static str> {
        let path = self.image_path(self.received_dir(author, pack_id)?, sticker_id)?;
        let bytes = std::fs::read(&path).map_err(|_| "sticker_missing")?;
        let mime = if path.extension().and_then(|e| e.to_str()) == Some("webp") { "image/webp" } else { "image/png" };
        check_image(mime, &bytes)?;
        Ok((mime.to_string(), bytes))
    }

    fn received_candidates(&self, pack_id: &str) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if valid_message_id(pack_id) {
            if let Ok(entries) = std::fs::read_dir(self.root.join("received")) {
                for entry in entries.flatten() {
                    let dir = entry.path().join(pack_id);
                    if dir.is_dir() {
                        out.push(dir);
                    }
                }
            }
        }
        out.sort();
        out
    }

    /// A sticker to send: a manifest/pieces source for a `file` frame transfer, read straight from the stored image.
    pub fn open_for_send(&self, pack_id: &str, sticker_id: &str) -> Result<Outgoing, &'static str> {
        let pack = self.load_pack(pack_id)?;
        let sticker = pack.stickers.iter().find(|s| s.id == sticker_id).ok_or("sticker_missing")?;
        let ext = ext_of(&sticker.mime).ok_or("sticker_image")?;
        let path = self.pack_dir(pack_id)?.join(format!("{sticker_id}.{ext}"));
        Outgoing::open(&path, &format!("{sticker_id}.{ext}"), Scope::OneToOne, Some(StickerRef { pack: pack_id.to_string(), id: sticker_id.to_string(), author: pack.author.clone(), text: signing_text(&pack)?, sig: pack.sig.clone() }))
    }

    /// Keeps a sticker that arrived in a `file` transfer (its staging file has been verified by `dm_files`). The image is
    /// checked again against the sticker limits; the staging file is removed either way.
    pub fn keep_received(&self, reference: &StickerRef, staging: &Path) -> Result<(), &'static str> {
        let result = (|| {
            if !valid_message_id(&reference.pack) || !valid_sticker_id(&reference.id) {
                return Err("sticker_id");
            }
            let bytes = std::fs::read(staging).map_err(|_| "sticker_missing")?;
            let (mime, _, _) = image_size(&bytes)?;
            check_image(mime, &bytes)?;
            // a received image is re-cleaned: nothing but pixels is kept
            let clean = strip_image_metadata(&bytes).map_err(|_| "sticker_image")?;
            check_image(mime, &clean)?;
            verify_ref(reference, mime, &bytes)?;
            let dir = self.received_dir(&reference.author, &reference.pack)?;
            std::fs::create_dir_all(&dir).map_err(|_| "sticker_store")?;
            let ext = ext_of(mime).ok_or("sticker_image")?;
            let other = if ext == "png" { "webp" } else { "png" };
            let _ = std::fs::remove_file(dir.join(format!("{}.{other}", reference.id)));
            std::fs::write(dir.join(format!("{}.{ext}", reference.id)), clean).map_err(|_| "sticker_store")
        })();
        let _ = std::fs::remove_file(staging);
        result
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dm_files::{FileBody, Incoming};

    fn png(w: u32, h: u32, extra: usize) -> Vec<u8> {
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

    fn own() -> License {
        License { kind: LicenseKind::Own, holder: "ゆうこ".into(), scope: String::new() }
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dm-stickers-test-{tag}-{}", new_message_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn pack_of(n: usize) -> (SigningKey, StickerPack) {
        let key = new_author_key();
        let images: Vec<(String, Vec<u8>)> = (0..n).map(|i| (format!("s{i}"), png(64, 64, 20 + i))).collect();
        let pack = build_pack(&key, "ねこ", own(), &images).unwrap();
        (key, pack)
    }

    #[test]
    fn a_licence_is_required_to_make_a_pack() {
        let key = new_author_key();
        let imgs = vec![("a".to_string(), png(32, 32, 10))];
        let blank = License { kind: LicenseKind::Own, holder: "  ".into(), scope: String::new() };
        assert_eq!(build_pack(&key, "p", blank, &imgs).err(), Some("sticker_license"));
        let no_range = License { kind: LicenseKind::Licensed, holder: "山田".into(), scope: String::new() };
        assert_eq!(build_pack(&key, "p", no_range, &imgs).err(), Some("sticker_license"));
        let no_grantor = License { kind: LicenseKind::Licensed, holder: String::new(), scope: "DMで送る".into() };
        assert_eq!(build_pack(&key, "p", no_grantor, &imgs).err(), Some("sticker_license"));
        let ok = License { kind: LicenseKind::Licensed, holder: "山田".into(), scope: "DMで送る".into() };
        assert!(build_pack(&key, "p", ok, &imgs).is_ok());
    }

    #[test]
    fn a_pack_json_without_a_licence_does_not_parse() {
        let (_, pack) = pack_of(1);
        let mut value = serde_json::to_value(&pack).unwrap();
        value.as_object_mut().unwrap().remove("license");
        assert!(serde_json::from_value::<StickerPack>(value).is_err());
    }

    #[test]
    fn unsigned_and_badly_signed_packs_are_refused() {
        let (key, pack) = pack_of(2);
        assert!(verify_pack(&pack).is_ok());
        let mut unsigned = pack.clone();
        unsigned.sig = String::new();
        assert_eq!(verify_pack(&unsigned).err(), Some("sticker_unsigned"));
        let mut junk = pack.clone();
        junk.sig = "AAAA".into();
        assert_eq!(verify_pack(&junk).err(), Some("sticker_signature"));
        // a changed licence, a changed name and a swapped image all break the signature
        let mut relabeled = pack.clone();
        relabeled.license.holder = "別人".into();
        assert_eq!(verify_pack(&relabeled).err(), Some("sticker_signature"));
        let mut renamed = pack.clone();
        renamed.name = "ほか".into();
        assert_eq!(verify_pack(&renamed).err(), Some("sticker_signature"));
        let mut swapped = pack.clone();
        swapped.stickers[0].data = B64.encode(png(40, 40, 99));
        assert_eq!(verify_pack(&swapped).err(), Some("sticker_signature"));
        // somebody else's signature under our author key
        let other = new_author_key();
        let mut forged = pack.clone();
        forged.sig = B64.encode(other.sign(signing_text(&forged).unwrap().as_bytes()).to_bytes());
        assert_eq!(verify_pack(&forged).err(), Some("sticker_signature"));
        // the store takes nothing that fails
        let dir = scratch("unsigned");
        assert!(StickerStore::new(&dir).save_pack(&unsigned).is_err());
        assert!(StickerStore::new(&dir).list_pack_ids().is_empty());
        let _ = (key, std::fs::remove_dir_all(dir));
    }

    #[test]
    fn pack_and_image_limits() {
        let key = new_author_key();
        let one = |bytes: Vec<u8>| build_pack(&key, "p", own(), &[("a".to_string(), bytes)]);
        assert!(one(png(512, 512, 10)).is_ok());
        assert_eq!(one(png(513, 512, 10)).err(), Some("sticker_image_dimensions"));
        assert_eq!(one(png(512, 513, 10)).err(), Some("sticker_image_dimensions"));
        assert_eq!(one(png(0, 10, 10)).err(), Some("sticker_image_dimensions"));
        // exactly 256 KiB passes, one byte more does not
        let base = png(64, 64, 0).len();
        let exact = png(64, 64, MAX_STICKER_FILE as usize - base);
        assert_eq!(exact.len() as u64, MAX_STICKER_FILE);
        assert!(one(exact).is_ok());
        assert_eq!(one(png(64, 64, MAX_STICKER_FILE as usize - base + 1)).err(), Some("sticker_image_size"));
        assert_eq!(one(b"GIF89a....".to_vec()).err(), Some("sticker_image"));
        assert_eq!(one(Vec::new()).err(), Some("sticker_image"));
        assert_eq!(check_image("image/png", &[]).err(), Some("sticker_image_size"));
        // 120 stickers pass, 121 do not
        let many = |n: usize| {
            let images: Vec<(String, Vec<u8>)> = (0..n).map(|i| (format!("s{i}"), png(16, 16, 5))).collect();
            build_pack(&key, "p", own(), &images)
        };
        assert!(many(MAX_STICKERS_PER_PACK).is_ok());
        assert_eq!(many(MAX_STICKERS_PER_PACK + 1).err(), Some("sticker_pack_count"));
        assert_eq!(many(0).err(), Some("sticker_pack_count"));
        // names and ids
        assert_eq!(build_pack(&key, "", own(), &[("a".into(), png(8, 8, 1))]).err(), Some("sticker_pack_name"));
        assert_eq!(build_pack(&key, "p", own(), &[("../a".into(), png(8, 8, 1))]).err(), Some("sticker_id"));
        assert_eq!(build_pack(&key, "p", own(), &[("a".into(), png(8, 8, 1)), ("a".into(), png(8, 8, 2))]).err(), Some("sticker_id"));
    }

    #[test]
    fn webp_headers_are_measured() {
        let mut lossless = b"RIFF".to_vec();
        lossless.extend(30u32.to_le_bytes());
        lossless.extend(b"WEBPVP8L");
        lossless.extend(10u32.to_le_bytes());
        lossless.push(0x2f);
        let bits: u32 = (511 & 0x3fff) | ((255 & 0x3fff) << 14);
        lossless.extend(bits.to_le_bytes());
        lossless.extend([0u8; 8]);
        assert_eq!(image_size(&lossless).unwrap(), ("image/webp", 512, 256));
        let mut extended = b"RIFF".to_vec();
        extended.extend(30u32.to_le_bytes());
        extended.extend(b"WEBPVP8X");
        extended.extend(10u32.to_le_bytes());
        extended.extend([0, 0, 0, 0]);
        extended.extend([0xff, 0x01, 0x00]); // width - 1 = 511
        extended.extend([0xff, 0x02, 0x00]); // height - 1 = 767
        assert_eq!(image_size(&extended).unwrap(), ("image/webp", 512, 768));
        assert_eq!(check_image("image/webp", &extended).err(), Some("sticker_image_dimensions"));
        assert_eq!(check_image("image/png", &lossless).err(), Some("sticker_image"), "declared type must match the bytes");
    }

    #[test]
    fn store_roundtrip_listing_and_delete() {
        let dir = scratch("store");
        let store = StickerStore::new(&dir);
        let (_, pack) = pack_of(3);
        store.save_pack(&pack).unwrap();
        assert_eq!(store.list_pack_ids(), vec![pack.id.clone()]);
        assert_eq!(store.load_pack(&pack.id).unwrap(), pack);
        let (mime, bytes) = store.image(&pack.id, "s1").unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(B64.encode(&bytes), pack.stickers[1].data);
        // saving the same pack again replaces it
        store.save_pack(&pack).unwrap();
        assert_eq!(store.list_pack_ids().len(), 1);
        store.delete_pack(&pack.id).unwrap();
        assert!(store.list_pack_ids().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_pack_edited_on_disk_is_refused_when_loaded() {
        let dir = scratch("edited");
        let store = StickerStore::new(&dir);
        let (_, pack) = pack_of(1);
        store.save_pack(&pack).unwrap();
        let path = dir.join("packs").join(&pack.id).join("pack.json");
        let text = std::fs::read_to_string(&path).unwrap().replace("ゆうこ", "だれか");
        std::fs::write(&path, text).unwrap();
        assert_eq!(store.load_pack(&pack.id).err(), Some("sticker_signature"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ids_cannot_walk_out_of_the_store() {
        let dir = scratch("walk");
        let store = StickerStore::new(&dir);
        for bad in ["../x", "..", "a/b", "", "C:\\x", &"a".repeat(31)] {
            assert!(store.load_pack(bad).is_err(), "{bad}");
            assert!(store.image(bad, "a").is_err(), "{bad}");
            assert!(store.delete_pack(bad).is_err(), "{bad}");
        }
        let (_, pack) = pack_of(1);
        store.save_pack(&pack).unwrap();
        for bad in ["../pack", "..\\x", "a/b", "", "A", "x.png"] {
            assert!(store.image(&pack.id, bad).is_err(), "{bad}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_sticker_travels_as_a_flagged_file_and_is_kept_by_the_receiver() {
        let sender_dir = scratch("send");
        let receiver_dir = scratch("recv");
        let sender = StickerStore::new(&sender_dir);
        let (_, pack) = pack_of(2);
        sender.save_pack(&pack).unwrap();
        let mut out = sender.open_for_send(&pack.id, "s0").unwrap();
        let wire = out.manifest_body().to_plaintext().unwrap();
        let FileBody::Manifest(m) = FileBody::parse(&wire).unwrap() else { panic!() };
        assert_eq!(m.sticker.as_ref().map(|s| (s.pack.clone(), s.id.clone(), s.author.clone())), Some((pack.id.clone(), "s0".to_string(), pack.author.clone())));
        let mut inc = Incoming::begin(m, Scope::Group, &receiver_dir.join("staging")).unwrap();
        for i in 0..out.piece_count() {
            let piece = FileBody::parse(&out.piece_body(i).unwrap().to_plaintext().unwrap()).unwrap();
            inc.accept_piece(&piece).unwrap();
        }
        let done = inc.finish().unwrap();
        let reference = done.sticker.clone().unwrap();
        let receiver = StickerStore::new(&receiver_dir);
        receiver.keep_received(&reference, &done.staging).unwrap();
        assert!(!done.staging.exists());
        let (mime, bytes) = receiver.image(&pack.id, "s0").unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(B64.encode(bytes), pack.stickers[0].data);
        assert_eq!(sender.open_for_send(&pack.id, "nope").err(), Some("sticker_missing"));
        let _ = (std::fs::remove_dir_all(sender_dir), std::fs::remove_dir_all(receiver_dir));
    }

    #[test]
    fn a_received_sticker_that_is_not_an_image_is_dropped() {
        let dir = scratch("bad-recv");
        let staging = dir.join("x.part");
        std::fs::write(&staging, b"MZ not an image").unwrap();
        let reference = StickerRef { pack: new_message_id(), id: "a".into(), ..Default::default() };
        let store = StickerStore::new(&dir);
        assert_eq!(store.keep_received(&reference, &staging).err(), Some("sticker_image"));
        assert!(!staging.exists());
        // an oversized picture is dropped too
        std::fs::write(&staging, png(600, 600, 10)).unwrap();
        assert_eq!(store.keep_received(&reference, &staging).err(), Some("sticker_image_dimensions"));
        // a hostile id never becomes a path
        std::fs::write(&staging, png(10, 10, 10)).unwrap();
        let hostile = StickerRef { pack: "../..".into(), id: "a".into(), ..Default::default() };
        assert_eq!(store.keep_received(&hostile, &staging).err(), Some("sticker_id"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
