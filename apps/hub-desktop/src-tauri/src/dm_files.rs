//! File transfer over the device-to-device DM channel (docs/hub-desktop-messaging/TELEGRAM_CLASS.md section 4, lane L4).
//!
//! Pure rules plus the staging and saving of one file. The sealing and signing are `dm_p2p_proto` (`file` frames, `file|`
//! domain); the plaintext of such a frame is one `FileBody` JSON document built here. This is not `hub-file-v1` (the
//! face-to-face 16 MiB transfer): it shares no code, limit or channel with it.
//!
//! Shape of a transfer: one `Manifest`, then `n` `Piece` bodies in order. Every piece is also sealed under a per-file random
//! AES-256-GCM key (so a mailbox device that stores the frames never holds a readable file), and carries the SHA-256 of its
//! plaintext. The manifest carries the SHA-256 of the whole file and a root over the piece hashes.
//!
//! Receiver rules (the server cannot scan, because it never sees the bytes):
//! - nothing is shown or saved until every piece, the root and the whole-file hash match; any mismatch deletes the staging file;
//! - the verified file waits in the DM staging directory and is written only to a path the user chose, never to Downloads
//!   and never opened by us;
//! - on Windows the saved copy gets a Mark of the Web (`Zone.Identifier`, zone 3) so SmartScreen and Defender look at it
//!   before it runs; if that cannot be written the saved copy is removed (fail closed);
//! - risky types (executables, scripts, macro documents, archives, disk images) are flagged so the screen warns first.
//!
//! Nothing here logs. Never log names, sizes, keys, hashes or paths.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::dm_p2p_proto::{new_message_id, valid_message_id, MAX_DOMAIN_BODY};

/// Plaintext bytes per piece. The design note says 64 KiB; a sealed `file` frame body is capped at `MAX_DOMAIN_BODY`
/// (32,000 bytes) so that the whole frame fits `MAX_FRAME`, so a piece must be smaller. 16 KiB of data becomes about
/// 21.9 KB of base64 after the per-file seal.
pub const PIECE_SIZE: usize = 16 * 1024;
/// 1:1 chats: 256 MiB.
pub const MAX_FILE_ONE_TO_ONE: u64 = 256 * 1024 * 1024;
/// Groups: 32 MiB (the sender sends once per device).
pub const MAX_FILE_GROUP: u64 = 32 * 1024 * 1024;
/// A sticker image: 256 KiB.
pub const MAX_STICKER_FILE: u64 = 256 * 1024;
/// File names are shown and saved as given; keep them short.
pub const MAX_NAME_BYTES: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    OneToOne,
    Group,
}

impl Scope {
    pub fn max_file_size(self) -> u64 {
        match self {
            Scope::OneToOne => MAX_FILE_ONE_TO_ONE,
            Scope::Group => MAX_FILE_GROUP,
        }
    }
}

/// Which sticker a file frame carries. Only a sticker flag, never a path: the receiver keeps the image in its own sticker
/// store (`dm_stickers`), not in the file staging area.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StickerRef {
    pub pack: String,
    pub id: String,
    /// The pack author's public key, base64url.
    #[serde(default)]
    pub author: String,
    /// The text the author signed for the whole pack (it lists the hash of every image), and the signature over it.
    /// The receiver checks the signature with `author` and that this image is one of the listed ones.
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub sig: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Transfer id (32 hex, same shape as a message id).
    pub f: String,
    pub name: String,
    pub size: u64,
    /// Piece count: `ceil(size / ps)`, zero for an empty file.
    pub n: u32,
    pub ps: u32,
    /// Lower-case hex SHA-256 of the whole plaintext.
    pub sha: String,
    /// Lower-case hex SHA-256 over the concatenated 32-byte piece hashes.
    pub root: String,
    /// Per-file AES-256 key, base64url.
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sticker: Option<StickerRef>,
}

/// The per-file key opens every piece, so it never appears in Debug output.
impl std::fmt::Debug for Manifest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Manifest")
            .field("f", &self.f)
            .field("size", &self.size)
            .field("n", &self.n)
            .field("key", &"<redacted>")
            .field("sticker", &self.sticker.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase", deny_unknown_fields)]
pub enum FileBody {
    Manifest(Manifest),
    Piece { f: String, i: u32, h: String, d: String },
    /// Either side stops the transfer.
    Abort { f: String },
}

impl FileBody {
    pub fn to_plaintext(&self) -> Result<String, &'static str> {
        let text = serde_json::to_string(self).map_err(|_| "file_body")?;
        if text.len() > MAX_DOMAIN_BODY {
            return Err("file_body_too_large");
        }
        Ok(text)
    }

    pub fn parse(plaintext: &str) -> Result<FileBody, &'static str> {
        if plaintext.len() > MAX_DOMAIN_BODY {
            return Err("file_body_too_large");
        }
        serde_json::from_str(plaintext).map_err(|_| "file_body")
    }

    pub fn transfer_id(&self) -> &str {
        match self {
            FileBody::Manifest(m) => &m.f,
            FileBody::Piece { f, .. } | FileBody::Abort { f } => f,
        }
    }
}

// ---------------------------------------------------------------------------
// File names and risk
// ---------------------------------------------------------------------------

const RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6",
    "LPT7", "LPT8", "LPT9",
];

/// A file name from a peer. It is one plain file name: no folders, no drive, no stream, no device name, no trailing dot or
/// space, nothing that reorders the text on screen. A hostile name makes the whole transfer fail; it is never "cleaned".
pub fn check_file_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err("file_name");
    }
    if name == "." || name == ".." || name.starts_with(' ') || name.ends_with(' ') || name.ends_with('.') {
        return Err("file_name");
    }
    for c in name.chars() {
        let bad = c.is_control()
            || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
            // bidi overrides and isolates, zero-width and BOM: they disguise the extension
            || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200B}'..='\u{200F}' | '\u{FEFF}');
        if bad {
            return Err("file_name");
        }
    }
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    if RESERVED_DEVICE_NAMES.contains(&stem.as_str()) {
        return Err("file_name");
    }
    Ok(())
}

const DANGEROUS_EXTENSIONS: &[&str] = &[
    // programs and installers
    "exe", "com", "scr", "pif", "msi", "msp", "mst", "dll", "sys", "cpl", "msc", "gadget", "application", "appx", "msix", "appinstaller", "apk", "app", "dmg",
    "pkg", "deb", "rpm", "jar", "bin", "run",
    // scripts and shortcuts
    "bat", "cmd", "ps1", "psm1", "psd1", "vbs", "vbe", "js", "jse", "mjs", "wsf", "wsh", "ws", "hta", "reg", "inf", "lnk", "url", "scf", "chm", "sh", "py", "pyw",
    "rb", "pl", "php",
    // macro-enabled documents
    "docm", "dotm", "xlsm", "xltm", "xlam", "pptm", "potm", "ppam", "ppsm", "sldm", "xll", "wll", "one", "iqy", "slk",
    // archives and disk images
    "zip", "rar", "7z", "gz", "tgz", "bz2", "xz", "tar", "cab", "z", "lzh", "ace", "iso", "img", "vhd", "vhdx", "wim",
];

/// True when any extension part of the name is on the risky list, so `report.exe.txt` and `a.js.pdf` both count.
pub fn is_risky_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.split('.').skip(1).any(|part| DANGEROUS_EXTENSIONS.contains(&part.trim()))
}

/// First bytes of a Windows or Unix program, a script with a shebang, or a shortcut: risky whatever the name says.
pub fn is_risky_content(head: &[u8]) -> bool {
    head.starts_with(b"MZ") || head.starts_with(b"\x7fELF") || head.starts_with(b"#!") || head.starts_with(&[0x4c, 0, 0, 0, 0x01, 0x14, 0x02, 0])
        || head.starts_with(&[0xca, 0xfe, 0xba, 0xbe]) || head.starts_with(&[0xfe, 0xed, 0xfa])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Risk {
    /// Show as an ordinary file.
    Normal,
    /// Show 「開くと危ないかもしれません」 before anything else.
    Warn,
}

pub fn risk_of(name: &str, head: &[u8]) -> Risk {
    if is_risky_name(name) || is_risky_content(head) {
        Risk::Warn
    } else {
        Risk::Normal
    }
}

// ---------------------------------------------------------------------------
// Hex and the piece seal
// ---------------------------------------------------------------------------

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn valid_hex32(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn unhex32(text: &str) -> Option<[u8; 32]> {
    if !valid_hex32(text) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn piece_nonce(index: u32) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[8..].copy_from_slice(&index.to_be_bytes());
    nonce
}

fn piece_aad(f: &str, index: u32, n: u32) -> Vec<u8> {
    format!("file-piece|{f}|{index}|{n}").into_bytes()
}

fn seal_piece(key: &[u8; 32], f: &str, index: u32, n: u32, plain: &[u8]) -> Result<Vec<u8>, &'static str> {
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let aad = piece_aad(f, index, n);
    cipher.encrypt(Nonce::from_slice(&piece_nonce(index)), Payload { msg: plain, aad: &aad }).map_err(|_| "file_seal")
}

fn open_piece(key: &[u8; 32], f: &str, index: u32, n: u32, sealed: &[u8]) -> Result<Vec<u8>, &'static str> {
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let aad = piece_aad(f, index, n);
    cipher.decrypt(Nonce::from_slice(&piece_nonce(index)), Payload { msg: sealed, aad: &aad }).map_err(|_| "file_piece_auth")
}

fn piece_count(size: u64) -> u32 {
    size.div_ceil(PIECE_SIZE as u64) as u32
}

// ---------------------------------------------------------------------------
// Sender
// ---------------------------------------------------------------------------

/// A file being sent: the manifest is ready after one hashing pass; pieces are then read on demand, so a 256 MiB file is
/// never held in memory.
pub struct Outgoing {
    manifest: Manifest,
    key: [u8; 32],
    file: File,
}

impl Outgoing {
    /// `display_name` is what the receiver sees (the caller passes the file name part only). `scope` fixes the size limit.
    pub fn open(path: &Path, display_name: &str, scope: Scope, sticker: Option<StickerRef>) -> Result<Outgoing, &'static str> {
        check_file_name(display_name)?;
        let mut file = File::open(path).map_err(|_| "file_open")?;
        let meta = file.metadata().map_err(|_| "file_open")?;
        if !meta.is_file() {
            return Err("file_open");
        }
        let size = meta.len();
        let limit = if sticker.is_some() { MAX_STICKER_FILE } else { scope.max_file_size() };
        if size > limit {
            return Err("file_too_large");
        }
        let mut whole = Sha256::new();
        let mut root = Sha256::new();
        let mut buf = vec![0u8; PIECE_SIZE];
        let mut seen = 0u64;
        loop {
            let got = read_full(&mut file, &mut buf).map_err(|_| "file_read")?;
            if got == 0 {
                break;
            }
            seen += got as u64;
            whole.update(&buf[..got]);
            root.update(Sha256::digest(&buf[..got]));
            if got < PIECE_SIZE {
                break;
            }
        }
        if seen != size {
            return Err("file_changed");
        }
        let mut key = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut key);
        let manifest = Manifest {
            f: new_message_id(),
            name: display_name.to_string(),
            size,
            n: piece_count(size),
            ps: PIECE_SIZE as u32,
            sha: hex(&whole.finalize()),
            root: hex(&root.finalize()),
            key: B64.encode(key),
            sticker,
        };
        Ok(Outgoing { manifest, key, file })
    }

    pub fn manifest_body(&self) -> FileBody {
        FileBody::Manifest(self.manifest.clone())
    }

    pub fn transfer_id(&self) -> &str {
        &self.manifest.f
    }

    pub fn piece_count(&self) -> u32 {
        self.manifest.n
    }

    /// Piece `index`, read from the file now. If the file changed since hashing, the piece hash will not match the root and
    /// the receiver discards the transfer, so a changed file is reported here as an error instead.
    pub fn piece_body(&mut self, index: u32) -> Result<FileBody, &'static str> {
        use std::io::{Seek, SeekFrom};
        if index >= self.manifest.n {
            return Err("file_piece_index");
        }
        self.file.seek(SeekFrom::Start(index as u64 * PIECE_SIZE as u64)).map_err(|_| "file_read")?;
        let expect = std::cmp::min(PIECE_SIZE as u64, self.manifest.size - index as u64 * PIECE_SIZE as u64) as usize;
        let mut buf = vec![0u8; expect];
        self.file.read_exact(&mut buf).map_err(|_| "file_changed")?;
        let sealed = seal_piece(&self.key, &self.manifest.f, index, self.manifest.n, &buf)?;
        Ok(FileBody::Piece { f: self.manifest.f.clone(), i: index, h: hex(&Sha256::digest(&buf)), d: B64.encode(sealed) })
    }
}

fn read_full(reader: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        let got = reader.read(&mut buf[total..])?;
        if got == 0 {
            break;
        }
        total += got;
    }
    Ok(total)
}

// ---------------------------------------------------------------------------
// Receiver
// ---------------------------------------------------------------------------

/// Checks a manifest before any byte is accepted.
pub fn check_manifest(m: &Manifest, scope: Scope) -> Result<[u8; 32], &'static str> {
    if !valid_message_id(&m.f) {
        return Err("file_id");
    }
    check_file_name(&m.name)?;
    let limit = if m.sticker.is_some() { MAX_STICKER_FILE } else { scope.max_file_size() };
    if m.size > limit {
        return Err("file_too_large");
    }
    if m.ps as usize != PIECE_SIZE || m.n != piece_count(m.size) {
        return Err("file_pieces");
    }
    if !valid_hex32(&m.sha) || !valid_hex32(&m.root) {
        return Err("file_hash");
    }
    let key = B64.decode(&m.key).ok().and_then(|raw| <[u8; 32]>::try_from(raw).ok()).ok_or("file_key")?;
    if m.size == 0 {
        // an empty file has no pieces; its hashes are the empty-input hashes
        if m.sha != hex(&Sha256::digest([])) || m.root != hex(&Sha256::digest([])) {
            return Err("file_hash");
        }
    }
    Ok(key)
}

/// A file that arrived and passed every check. It still sits in the staging area.
#[derive(Debug)]
pub struct Verified {
    pub staging: PathBuf,
    pub name: String,
    pub size: u64,
    pub sha: String,
    pub risk: Risk,
    pub sticker: Option<StickerRef>,
}

/// The state of one incoming file. Pieces must arrive in order; a repeat of an old piece is ignored (the channel retries),
/// a piece from the future, a piece the key cannot open, or a hash that does not match ends the transfer.
pub struct Incoming {
    manifest: Manifest,
    key: [u8; 32],
    staging: PathBuf,
    file: Option<File>,
    whole: Sha256,
    root: Sha256,
    next: u32,
    written: u64,
    head: Vec<u8>,
}

impl Incoming {
    /// `staging_dir` is the DM staging directory (never the Downloads folder). The staging file name is derived from the
    /// validated transfer id only, so a file name from the peer never reaches a path here.
    pub fn begin(manifest: Manifest, scope: Scope, staging_dir: &Path) -> Result<Incoming, &'static str> {
        let key = check_manifest(&manifest, scope)?;
        std::fs::create_dir_all(staging_dir).map_err(|_| "file_staging")?;
        let staging = staging_dir.join(format!("{}.part", manifest.f));
        let file = OpenOptions::new().write(true).create_new(true).open(&staging).map_err(|_| "file_staging")?;
        Ok(Incoming { manifest, key, staging, file: Some(file), whole: Sha256::new(), root: Sha256::new(), next: 0, written: 0, head: Vec::new() })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn next_index(&self) -> u32 {
        self.next
    }

    /// Takes one piece. `Ok(true)` means it was new and accepted, `Ok(false)` an old piece seen again. Any error discards the
    /// staging file; the caller drops the transfer.
    pub fn accept_piece(&mut self, body: &FileBody) -> Result<bool, &'static str> {
        let result = self.accept_piece_inner(body);
        if result.is_err() {
            self.discard();
        }
        result
    }

    fn accept_piece_inner(&mut self, body: &FileBody) -> Result<bool, &'static str> {
        let FileBody::Piece { f, i, h, d } = body else { return Err("file_not_piece") };
        if *f != self.manifest.f {
            return Err("file_id");
        }
        if self.file.is_none() {
            return Err("file_closed");
        }
        if *i >= self.manifest.n {
            return Err("file_piece_index");
        }
        if *i < self.next {
            return Ok(false);
        }
        if *i > self.next {
            return Err("file_out_of_order");
        }
        let hash = unhex32(h).ok_or("file_hash")?;
        let sealed = B64.decode(d).map_err(|_| "file_piece")?;
        let plain = open_piece(&self.key, &self.manifest.f, *i, self.manifest.n, &sealed)?;
        let expect = std::cmp::min(PIECE_SIZE as u64, self.manifest.size - *i as u64 * PIECE_SIZE as u64) as usize;
        if plain.len() != expect {
            return Err("file_piece_size");
        }
        if Sha256::digest(&plain).as_slice() != hash {
            return Err("file_piece_hash");
        }
        if self.head.len() < 16 {
            let take = (16 - self.head.len()).min(plain.len());
            self.head.extend_from_slice(&plain[..take]);
        }
        self.file.as_mut().ok_or("file_closed")?.write_all(&plain).map_err(|_| "file_staging")?;
        self.whole.update(&plain);
        self.root.update(hash);
        self.written += plain.len() as u64;
        self.next += 1;
        Ok(true)
    }

    /// After the last piece: the count, the size, the root and the whole-file hash must all match. A truncated transfer or
    /// any mismatch deletes the staging file.
    pub fn finish(mut self) -> Result<Verified, &'static str> {
        let outcome = self.check_complete();
        match outcome {
            Ok(()) => {
                if let Some(mut file) = self.file.take() {
                    if file.flush().and_then(|_| file.sync_all()).is_err() {
                        self.file = Some(file);
                        self.discard();
                        return Err("file_staging");
                    }
                }
                Ok(Verified {
                    staging: self.staging.clone(),
                    name: self.manifest.name.clone(),
                    size: self.manifest.size,
                    sha: self.manifest.sha.clone(),
                    risk: risk_of(&self.manifest.name, &self.head),
                    sticker: self.manifest.sticker.clone(),
                })
            }
            Err(error) => {
                self.discard();
                Err(error)
            }
        }
    }

    fn check_complete(&self) -> Result<(), &'static str> {
        if self.file.is_none() {
            return Err("file_closed");
        }
        if self.next != self.manifest.n || self.written != self.manifest.size {
            return Err("file_truncated");
        }
        if hex(&self.root.clone().finalize()) != self.manifest.root || hex(&self.whole.clone().finalize()) != self.manifest.sha {
            return Err("file_hash_mismatch");
        }
        Ok(())
    }

    /// Stops the transfer and removes what was staged (also used for a peer `Abort`).
    pub fn discard(&mut self) {
        self.file = None;
        let _ = std::fs::remove_file(&self.staging);
    }
}

impl Drop for Incoming {
    fn drop(&mut self) {
        // a transfer dropped before `finish` (app exit, closed channel) leaves nothing behind
        if self.file.is_some() {
            self.discard();
        }
    }
}

// ---------------------------------------------------------------------------
// Saving to the place the user chose
// ---------------------------------------------------------------------------

const MOTW_CONTENT: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";

/// Writes the Mark of the Web next to a saved file. Windows only (NTFS alternate data stream); elsewhere it does nothing.
pub fn set_mark_of_the_web(path: &Path) -> Result<(), &'static str> {
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_os_string();
        stream.push(":Zone.Identifier");
        std::fs::write(PathBuf::from(stream), MOTW_CONTENT).map_err(|_| "file_motw")
    }
    #[cfg(not(windows))]
    {
        let _ = (path, MOTW_CONTENT);
        Ok(())
    }
}

/// Saves a verified file to `dest`, a path the user picked in a save dialog. The staging file is consumed on success.
/// `overwrite` is true only when the user confirmed replacing an existing file. The Mark of the Web is written before the
/// function returns; if it cannot be written, the copy is removed and the staging file is kept so the user can pick
/// another place.
pub fn save_to(verified: &Verified, dest: &Path, overwrite: bool) -> Result<(), &'static str> {
    if verified.sticker.is_some() {
        // a sticker is kept by the sticker store, not saved as a file
        return Err("file_is_sticker");
    }
    let parent = dest.parent().ok_or("file_dest")?;
    if !parent.is_dir() || dest.file_name().is_none() {
        return Err("file_dest");
    }
    // the staging area itself is not a place to save to
    if let (Ok(a), Ok(b)) = (parent.canonicalize(), verified.staging.parent().unwrap_or(Path::new("")).canonicalize()) {
        if a == b {
            return Err("file_dest");
        }
    }
    if dest.is_dir() {
        return Err("file_dest");
    }
    let mut options = OpenOptions::new();
    options.write(true);
    if overwrite {
        options.create(true).truncate(true);
    } else {
        options.create_new(true);
    }
    let mut out = options.open(dest).map_err(|_| "file_dest")?;
    let copied = (|| -> std::io::Result<()> {
        let mut input = File::open(&verified.staging)?;
        std::io::copy(&mut input, &mut out)?;
        out.flush()?;
        out.sync_all()
    })();
    drop(out);
    if copied.is_err() {
        let _ = std::fs::remove_file(dest);
        return Err("file_dest");
    }
    if let Err(error) = set_mark_of_the_web(dest) {
        let _ = std::fs::remove_file(dest);
        return Err(error);
    }
    let _ = std::fs::remove_file(&verified.staging);
    Ok(())
}

// ---------------------------------------------------------------------------
// Image metadata (removed on the device before sending)
// ---------------------------------------------------------------------------

/// Removes location and camera data from a PNG, JPEG or WebP before it is sent. Colour and animation chunks stay. Bytes that
/// are not one of these image types are returned unchanged; an image that does not parse is an error (nothing is sent).
pub fn strip_image_metadata(bytes: &[u8]) -> Result<Vec<u8>, &'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        strip_png(bytes)
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        strip_jpeg(bytes)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        strip_webp(bytes)
    } else {
        Ok(bytes.to_vec())
    }
}

fn strip_png(bytes: &[u8]) -> Result<Vec<u8>, &'static str> {
    const KEEP: [&[u8; 4]; 13] =
        [b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"sBIT", b"acTL", b"fcTL", b"fdAT"];
    let mut out = bytes[..8].to_vec();
    let mut pos = 8usize;
    let mut ended = false;
    while pos < bytes.len() {
        if pos + 12 > bytes.len() {
            return Err("image_parse");
        }
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().map_err(|_| "image_parse")?) as usize;
        let end = pos.checked_add(12).and_then(|v| v.checked_add(len)).ok_or("image_parse")?;
        if end > bytes.len() {
            return Err("image_parse");
        }
        let kind: [u8; 4] = bytes[pos + 4..pos + 8].try_into().map_err(|_| "image_parse")?;
        if KEEP.iter().any(|k| **k == kind) {
            out.extend_from_slice(&bytes[pos..end]);
        }
        pos = end;
        if &kind == b"IEND" {
            ended = true;
            break;
        }
    }
    if !ended {
        return Err("image_parse");
    }
    Ok(out)
}

fn strip_jpeg(bytes: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut out = vec![0xff, 0xd8];
    let mut pos = 2usize;
    loop {
        if pos + 2 > bytes.len() || bytes[pos] != 0xff {
            return Err("image_parse");
        }
        let marker = bytes[pos + 1];
        if marker == 0xff {
            pos += 1;
            continue;
        }
        if marker == 0xd9 {
            out.extend_from_slice(&[0xff, 0xd9]);
            return Ok(out);
        }
        if marker == 0xda {
            // start of scan: the rest (entropy data and the end marker) is image data
            if pos + 4 > bytes.len() {
                return Err("image_parse");
            }
            out.extend_from_slice(&bytes[pos..]);
            return if bytes.ends_with(&[0xff, 0xd9]) { Ok(out) } else { Err("image_parse") };
        }
        if (0xd0..=0xd8).contains(&marker) || marker == 0x01 {
            out.extend_from_slice(&bytes[pos..pos + 2]);
            pos += 2;
            continue;
        }
        if pos + 4 > bytes.len() {
            return Err("image_parse");
        }
        let len = u16::from_be_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
        if len < 2 || pos + 2 + len > bytes.len() {
            return Err("image_parse");
        }
        let segment = &bytes[pos..pos + 2 + len];
        // keep JFIF (APP0) and the colour profile (APP2 ICC); drop EXIF/XMP (APP1), other APPn, IPTC (APP13) and comments
        let keep = match marker {
            0xe0 => true,
            0xe2 => segment[4..].starts_with(b"ICC_PROFILE\0"),
            0xe1 | 0xe3..=0xef | 0xfe => false,
            _ => true,
        };
        if keep {
            out.extend_from_slice(segment);
        }
        pos += 2 + len;
    }
}

fn strip_webp(bytes: &[u8]) -> Result<Vec<u8>, &'static str> {
    let riff_len = u32::from_le_bytes(bytes[4..8].try_into().map_err(|_| "image_parse")?) as usize;
    if riff_len + 8 != bytes.len() && riff_len + 9 != bytes.len() {
        return Err("image_parse");
    }
    let mut body = Vec::new();
    let mut pos = 12usize;
    while pos < bytes.len() {
        if pos + 8 > bytes.len() {
            return Err("image_parse");
        }
        let kind: [u8; 4] = bytes[pos..pos + 4].try_into().map_err(|_| "image_parse")?;
        let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().map_err(|_| "image_parse")?) as usize;
        let padded = len + (len & 1);
        let end = pos.checked_add(8).and_then(|v| v.checked_add(padded)).ok_or("image_parse")?;
        if end > bytes.len() {
            return Err("image_parse");
        }
        if &kind == b"EXIF" || &kind == b"XMP " {
            pos = end;
            continue;
        }
        let mut chunk = bytes[pos..end].to_vec();
        if &kind == b"VP8X" && len >= 1 {
            // clear the EXIF (0x08) and XMP (0x04) presence flags
            chunk[8] &= !(0x08 | 0x04);
        }
        body.extend_from_slice(&chunk);
        pos = end;
    }
    let mut out = Vec::with_capacity(12 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&body);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Read receipts and typing: settings only (the protocol is lane L3's)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatKind {
    OneToOne,
    Group,
    Channel,
}

/// The local, per-device switches. 1:1 read receipts default on; group and channel read receipts and typing default off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptPrefs {
    #[serde(default = "yes")]
    pub one_to_one_read: bool,
    #[serde(default)]
    pub group_read: bool,
    #[serde(default)]
    pub typing: bool,
}

fn yes() -> bool {
    true
}

impl Default for ReceiptPrefs {
    fn default() -> Self {
        ReceiptPrefs { one_to_one_read: true, group_read: false, typing: false }
    }
}

impl ReceiptPrefs {
    /// Parses stored JSON. Anything unreadable falls back to the defaults, never to "more sharing".
    pub fn from_json(text: &str) -> ReceiptPrefs {
        serde_json::from_str(text).unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }

    fn read_on(&self, kind: ChatKind) -> bool {
        match kind {
            ChatKind::OneToOne => self.one_to_one_read,
            ChatKind::Group | ChatKind::Channel => self.group_read,
        }
    }

    /// Whether this device sends a `read` for a message in a chat of this kind.
    pub fn may_send_read(&self, kind: ChatKind) -> bool {
        self.read_on(kind)
    }

    /// Whether a `read` that arrived is shown. In 1:1 it is mutual: with our own receipts off the peer's are hidden too.
    /// In groups and channels only people who turned it on count, and we show a count at most, never who read.
    pub fn may_show_read(&self, kind: ChatKind) -> bool {
        self.read_on(kind)
    }

    /// Whether this device sends and shows typing.
    pub fn typing_on(&self) -> bool {
        self.typing
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dm-files-test-{tag}-{}", new_message_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_sample(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn sample(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i.wrapping_mul(31).wrapping_add(7) % 251) as u8).collect()
    }

    fn roundtrip(bytes: &[u8], scope: Scope) -> Result<(PathBuf, Verified), &'static str> {
        let dir = scratch("rt");
        let src = write_sample(&dir, "src.bin", bytes);
        let mut out = Outgoing::open(&src, "photo.txt", scope, None)?;
        let wire = out.manifest_body().to_plaintext()?;
        let FileBody::Manifest(m) = FileBody::parse(&wire)? else { panic!() };
        let mut inc = Incoming::begin(m, scope, &dir.join("staging"))?;
        for i in 0..out.piece_count() {
            let piece = FileBody::parse(&out.piece_body(i)?.to_plaintext()?)?;
            assert!(inc.accept_piece(&piece)?);
        }
        Ok((dir, inc.finish()?))
    }

    #[test]
    fn roundtrip_many_pieces_and_exact_boundary() {
        for len in [1usize, PIECE_SIZE - 1, PIECE_SIZE, PIECE_SIZE + 1, PIECE_SIZE * 5 + 17] {
            let bytes = sample(len);
            let (dir, ok) = roundtrip(&bytes, Scope::OneToOne).unwrap();
            assert_eq!(ok.size as usize, len);
            assert_eq!(std::fs::read(&ok.staging).unwrap(), bytes);
            let dest = dir.join("saved.txt");
            save_to(&ok, &dest, false).unwrap();
            assert_eq!(std::fs::read(&dest).unwrap(), bytes);
            assert!(!ok.staging.exists(), "staging is consumed");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn zero_byte_file_has_no_pieces_and_saves() {
        let (dir, ok) = roundtrip(&[], Scope::OneToOne).unwrap();
        assert_eq!(ok.size, 0);
        let dest = dir.join("empty.txt");
        save_to(&ok, &dest, false).unwrap();
        assert_eq!(std::fs::metadata(&dest).unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn zero_byte_manifest_with_wrong_hash_is_refused() {
        let dir = scratch("zero");
        let src = write_sample(&dir, "z", &[]);
        let out = Outgoing::open(&src, "z.txt", Scope::OneToOne, None).unwrap();
        let FileBody::Manifest(mut m) = out.manifest_body() else { panic!() };
        m.sha = "0".repeat(64);
        assert_eq!(check_manifest(&m, Scope::OneToOne).err(), Some("file_hash"));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn manifest_for(size: u64) -> Manifest {
        let n = piece_count(size);
        Manifest {
            f: new_message_id(),
            name: "a.txt".into(),
            size,
            n,
            ps: PIECE_SIZE as u32,
            sha: hex(&Sha256::digest(b"x")),
            root: hex(&Sha256::digest(b"y")),
            key: B64.encode([7u8; 32]),
            sticker: None,
        }
    }

    #[test]
    fn size_limit_exact_and_one_over() {
        // manifest check only: no 256 MiB buffer is built
        assert!(check_manifest(&manifest_for(MAX_FILE_ONE_TO_ONE), Scope::OneToOne).is_ok());
        assert_eq!(check_manifest(&manifest_for(MAX_FILE_ONE_TO_ONE + 1), Scope::OneToOne).err(), Some("file_too_large"));
        assert!(check_manifest(&manifest_for(MAX_FILE_GROUP), Scope::Group).is_ok());
        assert_eq!(check_manifest(&manifest_for(MAX_FILE_GROUP + 1), Scope::Group).err(), Some("file_too_large"));
        // the group limit is lower than the 1:1 limit
        assert_eq!(check_manifest(&manifest_for(MAX_FILE_GROUP + 1), Scope::OneToOne).err(), None);
        // a sticker is capped at 256 KiB whatever the scope
        let mut s = manifest_for(MAX_STICKER_FILE);
        s.sticker = Some(StickerRef { pack: "p".into(), id: "s".into(), ..Default::default() });
        assert!(check_manifest(&s, Scope::OneToOne).is_ok());
        s.size = MAX_STICKER_FILE + 1;
        s.n = piece_count(s.size);
        assert_eq!(check_manifest(&s, Scope::OneToOne).err(), Some("file_too_large"));
    }

    #[test]
    fn sender_refuses_oversize_at_the_limit_plus_one() {
        // a sparse file keeps the test off the disk budget
        let dir = scratch("sparse");
        let path = dir.join("big");
        let file = File::create(&path).unwrap();
        file.set_len(MAX_FILE_GROUP + 1).unwrap();
        drop(file);
        assert_eq!(Outgoing::open(&path, "big.bin", Scope::Group, None).err(), Some("file_too_large"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hash_mismatch_discards_staging() {
        let dir = scratch("mismatch");
        let bytes = sample(PIECE_SIZE * 2 + 5);
        let src = write_sample(&dir, "s", &bytes);
        let mut out = Outgoing::open(&src, "x.txt", Scope::OneToOne, None).unwrap();
        let FileBody::Manifest(mut m) = out.manifest_body() else { panic!() };
        // the whole-file hash lies; every piece is individually fine
        m.sha = hex(&Sha256::digest(b"other"));
        let mut inc = Incoming::begin(m, Scope::OneToOne, &dir.join("st")).unwrap();
        let staging = dir.join("st").join(format!("{}.part", out.transfer_id()));
        assert!(staging.exists());
        for i in 0..out.piece_count() {
            inc.accept_piece(&out.piece_body(i).unwrap()).unwrap();
        }
        assert_eq!(inc.finish().err(), Some("file_hash_mismatch"));
        assert!(!staging.exists());
        // a piece whose plaintext hash does not match its sealed bytes
        let mut out2 = Outgoing::open(&src, "x.txt", Scope::OneToOne, None).unwrap();
        let FileBody::Manifest(m2) = out2.manifest_body() else { panic!() };
        let mut inc2 = Incoming::begin(m2, Scope::OneToOne, &dir.join("st")).unwrap();
        let FileBody::Piece { f, i, d, .. } = out2.piece_body(0).unwrap() else { panic!() };
        let bad = FileBody::Piece { f, i, h: hex(&Sha256::digest(b"nope")), d };
        assert_eq!(inc2.accept_piece(&bad).err(), Some("file_piece_hash"));
        assert!(!dir.join("st").join(format!("{}.part", out2.transfer_id())).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tampered_piece_fails_authentication() {
        let dir = scratch("tamper");
        let src = write_sample(&dir, "s", &sample(100));
        let mut out = Outgoing::open(&src, "x.txt", Scope::OneToOne, None).unwrap();
        let FileBody::Manifest(m) = out.manifest_body() else { panic!() };
        let mut inc = Incoming::begin(m, Scope::OneToOne, &dir.join("st")).unwrap();
        let FileBody::Piece { f, i, h, d } = out.piece_body(0).unwrap() else { panic!() };
        let mut raw = B64.decode(d).unwrap();
        raw[0] ^= 1;
        assert_eq!(inc.accept_piece(&FileBody::Piece { f, i, h, d: B64.encode(raw) }).err(), Some("file_piece_auth"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn truncated_transfer_is_refused_and_cleaned() {
        let dir = scratch("trunc");
        let src = write_sample(&dir, "s", &sample(PIECE_SIZE * 3));
        let mut out = Outgoing::open(&src, "x.txt", Scope::OneToOne, None).unwrap();
        let FileBody::Manifest(m) = out.manifest_body() else { panic!() };
        let mut inc = Incoming::begin(m, Scope::OneToOne, &dir.join("st")).unwrap();
        inc.accept_piece(&out.piece_body(0).unwrap()).unwrap();
        inc.accept_piece(&out.piece_body(1).unwrap()).unwrap();
        let staging = dir.join("st").join(format!("{}.part", out.transfer_id()));
        assert_eq!(inc.finish().err(), Some("file_truncated"));
        assert!(!staging.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn out_of_order_and_repeated_pieces() {
        let dir = scratch("order");
        let src = write_sample(&dir, "s", &sample(PIECE_SIZE * 3));
        let mut out = Outgoing::open(&src, "x.txt", Scope::OneToOne, None).unwrap();
        let FileBody::Manifest(m) = out.manifest_body() else { panic!() };
        let mut inc = Incoming::begin(m.clone(), Scope::OneToOne, &dir.join("st")).unwrap();
        assert_eq!(inc.accept_piece(&out.piece_body(1).unwrap()).err(), Some("file_out_of_order"));
        // the failed transfer is gone: a retry starts again with a fresh Incoming
        assert!(inc.accept_piece(&out.piece_body(0).unwrap()).is_err());
        let mut inc = Incoming::begin(Manifest { f: new_message_id(), ..m }, Scope::OneToOne, &dir.join("st2")).unwrap();
        // the manifest id changed, so the old pieces name another transfer
        assert_eq!(inc.accept_piece(&out.piece_body(0).unwrap()).err(), Some("file_id"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn repeat_of_an_accepted_piece_is_ignored() {
        let dir = scratch("repeat");
        let src = write_sample(&dir, "s", &sample(PIECE_SIZE * 2));
        let mut out = Outgoing::open(&src, "x.txt", Scope::OneToOne, None).unwrap();
        let FileBody::Manifest(m) = out.manifest_body() else { panic!() };
        let mut inc = Incoming::begin(m, Scope::OneToOne, &dir.join("st")).unwrap();
        let p0 = out.piece_body(0).unwrap();
        assert_eq!(inc.accept_piece(&p0), Ok(true));
        assert_eq!(inc.accept_piece(&p0), Ok(false));
        assert_eq!(inc.accept_piece(&out.piece_body(1).unwrap()), Ok(true));
        assert!(inc.finish().is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn piece_index_past_the_count_is_refused() {
        let dir = scratch("past");
        let src = write_sample(&dir, "s", &sample(10));
        let mut out = Outgoing::open(&src, "x.txt", Scope::OneToOne, None).unwrap();
        assert_eq!(out.piece_body(1).err(), Some("file_piece_index"));
        let FileBody::Manifest(m) = out.manifest_body() else { panic!() };
        let mut inc = Incoming::begin(m, Scope::OneToOne, &dir.join("st")).unwrap();
        let FileBody::Piece { f, h, d, .. } = out.piece_body(0).unwrap() else { panic!() };
        assert_eq!(inc.accept_piece(&FileBody::Piece { f, i: 1, h, d }).err(), Some("file_piece_index"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn path_traversal_names_are_refused() {
        for bad in [
            "../evil.txt", "..\\evil.txt", "a/b.txt", "a\\b.txt", "C:\\x.txt", "/etc/passwd", "..", ".", "", "x.txt ", "x.txt.", " x.txt",
            "a:b.txt", "evil.txt:stream", "CON", "con.txt", "NUL.png", "Lpt1.doc", "a\0b.txt", "a\nb.txt", "cod\u{202E}txt.exe", "q?.txt", "q*.txt",
        ] {
            assert_eq!(check_file_name(bad), Err("file_name"), "{bad:?}");
        }
        assert!(check_file_name(&"a".repeat(MAX_NAME_BYTES)).is_ok());
        assert!(check_file_name(&"a".repeat(MAX_NAME_BYTES + 1)).is_err());
        assert!(check_file_name("写真 2026.png").is_ok());
        // a manifest with a hostile name never opens a staging file
        let dir = scratch("trav");
        let mut m = manifest_for(5);
        m.name = "../../evil.txt".into();
        assert!(Incoming::begin(m, Scope::OneToOne, &dir.join("st")).is_err());
        assert!(!dir.join("st").exists() || std::fs::read_dir(dir.join("st")).unwrap().next().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn transfer_id_cannot_walk_the_staging_path() {
        let mut m = manifest_for(5);
        m.f = "../../../../x".into();
        assert_eq!(check_manifest(&m, Scope::OneToOne).err(), Some("file_id"));
    }

    #[test]
    fn risky_types_warn_and_never_pass_as_normal() {
        for name in ["a.exe", "A.EXE", "x.ps1", "m.docm", "pack.zip", "disk.iso", "setup.msi", "s.js", "l.lnk", "x.exe.txt", "x.pdf.exe", "r.7z"] {
            assert!(is_risky_name(name), "{name}");
            assert_eq!(risk_of(name, b""), Risk::Warn);
        }
        for name in ["a.png", "note.txt", "doc.pdf", "sheet.xlsx", "slides.pptx", "song.mp3", "noext"] {
            assert_eq!(risk_of(name, b"hello"), Risk::Normal, "{name}");
        }
        // a program renamed to something harmless is caught by its first bytes
        assert_eq!(risk_of("photo.png", b"MZ\x90\x00"), Risk::Warn);
        assert_eq!(risk_of("notes.txt", b"#!/bin/sh"), Risk::Warn);
        let (dir, ok) = roundtrip(b"MZ\x90\x00 pretend exe", Scope::OneToOne).unwrap();
        assert_eq!(ok.risk, Risk::Warn);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn save_refuses_the_staging_area_missing_folder_and_silent_overwrite() {
        let (dir, ok) = roundtrip(&sample(40), Scope::OneToOne).unwrap();
        assert_eq!(save_to(&ok, &ok.staging.parent().unwrap().join("x.txt"), false).err(), Some("file_dest"));
        assert_eq!(save_to(&ok, &dir.join("nope").join("x.txt"), false).err(), Some("file_dest"));
        let dest = dir.join("exists.txt");
        std::fs::write(&dest, b"mine").unwrap();
        assert_eq!(save_to(&ok, &dest, false).err(), Some("file_dest"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"mine");
        save_to(&ok, &dest, true).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap().len(), 40);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn saved_file_carries_the_mark_of_the_web() {
        let (dir, ok) = roundtrip(&sample(40), Scope::OneToOne).unwrap();
        let dest = dir.join("marked.txt");
        save_to(&ok, &dest, false).unwrap();
        let mut stream = dest.as_os_str().to_os_string();
        stream.push(":Zone.Identifier");
        let text = std::fs::read_to_string(PathBuf::from(stream)).unwrap();
        assert!(text.contains("[ZoneTransfer]") && text.contains("ZoneId=3"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_sticker_manifest_is_not_saved_as_a_file() {
        let dir = scratch("stk");
        let src = write_sample(&dir, "s", &sample(30));
        let mut out = Outgoing::open(&src, "s.png", Scope::OneToOne, Some(StickerRef { pack: "p1".into(), id: "s1".into(), ..Default::default() })).unwrap();
        let FileBody::Manifest(m) = out.manifest_body() else { panic!() };
        assert!(m.sticker.is_some());
        let mut inc = Incoming::begin(m, Scope::OneToOne, &dir.join("st")).unwrap();
        inc.accept_piece(&out.piece_body(0).unwrap()).unwrap();
        let ok = inc.finish().unwrap();
        assert_eq!(save_to(&ok, &dir.join("x.png"), false).err(), Some("file_is_sticker"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dropped_transfer_leaves_no_staging_file() {
        let dir = scratch("drop");
        let m = manifest_for(5);
        let staging = dir.join("st").join(format!("{}.part", m.f));
        let inc = Incoming::begin(m, Scope::OneToOne, &dir.join("st")).unwrap();
        assert!(staging.exists());
        drop(inc);
        assert!(!staging.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bodies_stay_inside_the_frame_limit_and_unknown_fields_are_refused() {
        let dir = scratch("size");
        let src = write_sample(&dir, "s", &sample(PIECE_SIZE));
        let mut out = Outgoing::open(&src, &"é".repeat(90), Scope::OneToOne, None).unwrap();
        assert!(out.manifest_body().to_plaintext().unwrap().len() < MAX_DOMAIN_BODY);
        let piece = out.piece_body(0).unwrap().to_plaintext().unwrap();
        assert!(piece.len() < MAX_DOMAIN_BODY, "a full piece fits a file frame");
        assert_eq!(FileBody::parse(&"x".repeat(MAX_DOMAIN_BODY + 1)).err(), Some("file_body_too_large"));
        assert_eq!(FileBody::parse(r#"{"k":"abort","f":"a","extra":1}"#).err(), Some("file_body"));
        assert_eq!(FileBody::parse(r#"{"k":"nope"}"#).err(), Some("file_body"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn changed_source_file_is_reported() {
        let dir = scratch("changed");
        let src = write_sample(&dir, "s", &sample(PIECE_SIZE * 2));
        let mut out = Outgoing::open(&src, "x.txt", Scope::OneToOne, None).unwrap();
        std::fs::write(&src, b"short").unwrap();
        assert_eq!(out.piece_body(1).err(), Some("file_changed"));
        let _ = std::fs::remove_dir_all(dir);
    }

    // --- metadata stripping ---

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut v = (data.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(data);
        v.extend_from_slice(&[0, 0, 0, 0]); // crc is not checked by the stripper
        v
    }

    #[test]
    fn png_text_and_exif_chunks_are_removed() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend(png_chunk(b"IHDR", &[0; 13]));
        png.extend(png_chunk(b"tEXt", b"GPS=35.0,139.0"));
        png.extend(png_chunk(b"eXIf", b"exif"));
        png.extend(png_chunk(b"tIME", &[0; 7]));
        png.extend(png_chunk(b"IDAT", b"pixels"));
        png.extend(png_chunk(b"IEND", b""));
        let out = strip_image_metadata(&png).unwrap();
        let text = String::from_utf8_lossy(&out);
        assert!(!text.contains("GPS") && !text.contains("tEXt") && !text.contains("eXIf") && !text.contains("tIME"));
        assert!(text.contains("IHDR") && text.contains("IDAT") && text.contains("IEND"));
        png.truncate(png.len() - 5);
        assert_eq!(strip_image_metadata(&png).err(), Some("image_parse"));
    }

    #[test]
    fn jpeg_exif_and_comment_segments_are_removed() {
        let mut jpg = vec![0xff, 0xd8];
        jpg.extend([0xff, 0xe0, 0x00, 0x06, b'J', b'F', b'I', b'F']);
        jpg.extend([0xff, 0xe1, 0x00, 0x0c, b'E', b'x', b'i', b'f', 0, 0, b'G', b'P', b'S', b'!']);
        jpg.extend([0xff, 0xfe, 0x00, 0x05, b'h', b'i', b'!']);
        jpg.extend([0xff, 0xdb, 0x00, 0x04, 1, 2]);
        jpg.extend([0xff, 0xda, 0x00, 0x04, 0, 0, 9, 9, 9, 0xff, 0xd9]);
        let out = strip_image_metadata(&jpg).unwrap();
        assert!(!out.windows(3).any(|w| w == b"GPS") && !out.windows(2).any(|w| w == b"hi"));
        assert!(out.windows(4).any(|w| w == b"JFIF"));
        assert!(out.ends_with(&[0xff, 0xd9]));
        assert!(strip_image_metadata(&jpg[..jpg.len() - 3]).is_err());
    }

    #[test]
    fn webp_exif_and_xmp_chunks_are_removed_and_flags_cleared() {
        let mut body = b"WEBP".to_vec();
        body.extend(b"VP8X");
        body.extend(10u32.to_le_bytes());
        body.extend([0x2c, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // ICC bit 0x20, EXIF 0x08, XMP 0x04
        body.extend(b"EXIF");
        body.extend(4u32.to_le_bytes());
        body.extend(b"gps!");
        body.extend(b"XMP ");
        body.extend(2u32.to_le_bytes());
        body.extend(b"ab");
        body.extend(b"VP8L");
        body.extend(2u32.to_le_bytes());
        body.extend([1, 2]);
        let mut webp = b"RIFF".to_vec();
        webp.extend((body.len() as u32).to_le_bytes());
        webp.extend(body);
        let out = strip_image_metadata(&webp).unwrap();
        assert!(!out.windows(4).any(|w| w == b"EXIF" || w == b"gps!"));
        assert_eq!(out[20], 0x20, "EXIF and XMP flags cleared, the colour flag kept");
        assert_eq!(u32::from_le_bytes(out[4..8].try_into().unwrap()) as usize + 8, out.len());
    }

    #[test]
    fn non_images_pass_through() {
        assert_eq!(strip_image_metadata(b"plain text").unwrap(), b"plain text");
    }

    // --- receipts ---

    #[test]
    fn receipt_defaults_one_to_one_on_groups_and_typing_off() {
        let p = ReceiptPrefs::default();
        assert!(p.may_send_read(ChatKind::OneToOne) && p.may_show_read(ChatKind::OneToOne));
        assert!(!p.may_send_read(ChatKind::Group) && !p.may_show_read(ChatKind::Group));
        assert!(!p.may_send_read(ChatKind::Channel) && !p.typing_on());
    }

    #[test]
    fn receipts_are_mutual_in_one_to_one_and_survive_a_round_trip() {
        let mut p = ReceiptPrefs::default();
        p.one_to_one_read = false;
        assert!(!p.may_send_read(ChatKind::OneToOne));
        assert!(!p.may_show_read(ChatKind::OneToOne), "our receipts off hides the peer's too");
        p.group_read = true;
        p.typing = true;
        let back = ReceiptPrefs::from_json(&p.to_json());
        assert_eq!(back, p);
        // unreadable storage never turns sharing on
        assert_eq!(ReceiptPrefs::from_json("garbage"), ReceiptPrefs::default());
        assert!(!ReceiptPrefs::from_json("{}").group_read);
        assert!(ReceiptPrefs::from_json("{}").one_to_one_read);
    }
}
