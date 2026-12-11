//! 自作の曲の公開を Hub Desktop の中で行う窓口（Web の music-upload-panel.tsx のデスクトップ版）。
//!
//! 窓は CSP で fetch できないので、通信はここを通る。
//!   * `native_music_request`   一覧・公開・非公開・削除の固定表（自由なパスは作れない）
//!   * `native_music_pick_file` OS のファイル選択。実パスは Rust に残り、窓へは不透明な id だけ返す
//!   * `native_music_upload`    隔離領域への送信（小さいファイルは1回、大きいファイルは分割）
//!
//! Hub を通らない：窓 → この Rust → `{hub}/music/api/*`（エッジで Music ワーカーへ）。音源の本体も Hub には渡らない。
//! 認証は desktop assertions の service=music（music_attribution.rs と同じ）。Music は jti の使い回しを禁じるので、
//! 要求ごとに新しい assertion を取り、変数に持つだけでログにもディスクにも出さない。
//! Music の CSRF 検査は Origin を求める（Bearer の要求ならネイティブは省ける経路もあるが、アップロード系は求める）。
//! ブラウザと同じく送り先と同じ Origin を付ける——Bearer は環境の資格ではないので、これで CSRF の守りは変わらない。
//! 公開は検査（scan）が clean になってから別の操作として行う。clean でなければ Music が断る（ここでも窓へ出さない）。
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Mutex;

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::Emitter;

const MAX_BYTES: u64 = 100 * 1024 * 1024;
const MULTIPART_THRESHOLD: u64 = 16 * 1024 * 1024;
const MAX_PART_BYTES: u64 = 64 * 1024 * 1024;
const MAX_JSON: usize = 2 * 1024 * 1024;
const MAX_PICKED: usize = 8;
const EXTENSIONS: &[&str] = &["mp3", "m4a", "wav", "flac"];
const PROGRESS_EVENT: &str = "native-music-progress";

struct Picked {
    path: std::path::PathBuf,
    size: u64,
    media_type: &'static str,
    duration_seconds: f64,
}
static PICKED: Mutex<Option<HashMap<String, Picked>>> = Mutex::new(None);

// ---------------------------------------------------------------- allowlist

/// 曲の id は Music の UUID（小文字・ハイフン区切り36字）だけ。
pub fn valid_id(id: &str) -> bool {
    id.len() == 36 && id == id.to_ascii_lowercase() && uuid::Uuid::parse_str(id).is_ok()
}

/// 窓から来る操作名 → (メソッド, パス)。この表に無いものは作れない。
pub fn request_for(op: &str, id: Option<&str>) -> Result<(Method, String), String> {
    let id_path = |suffix: &str| -> Result<String, String> {
        let id = id.filter(|id| valid_id(id)).ok_or("native_music:bad_id")?;
        Ok(format!("/music/api/uploads/{id}{suffix}"))
    };
    match op {
        "list" => {
            if id.is_some() {
                return Err("native_music:bad_id".into());
            }
            Ok((Method::GET, "/music/api/uploads".to_owned()))
        }
        "publish" => Ok((Method::POST, id_path("/publish")?)),
        "unpublish" => Ok((Method::POST, id_path("/unpublish")?)),
        "delete" => Ok((Method::DELETE, id_path("")?)),
        _ => Err("native_music:op_not_allowed".into()),
    }
}

/// Music が返す一覧の行から、画面に要る項目だけを取り出す（保存場所・品質の中身・内部の理由は渡さない）。
pub fn project_uploads(body: &Value) -> Value {
    let rows = body.get("uploads").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let text = |row: &Value, key: &str, max: usize| -> String {
        row.get(key).and_then(Value::as_str).unwrap_or("").chars().take(max).collect()
    };
    let state = |row: &Value, key: &str, allowed: &[&'static str], fallback: &'static str| -> &'static str {
        let value = row.get(key).and_then(Value::as_str).unwrap_or("");
        allowed.iter().copied().find(|item| *item == value).unwrap_or(fallback)
    };
    let uploads: Vec<Value> = rows
        .iter()
        .filter_map(|row| {
            let id = row.get("id").and_then(Value::as_str).filter(|id| valid_id(id))?;
            Some(json!({
                "id": id,
                "title": text(row, "title", 120),
                "artist": text(row, "artist", 120),
                "album": text(row, "album", 160),
                "byteSize": row.get("byteSize").and_then(Value::as_u64).unwrap_or(0),
                "durationSeconds": row.get("durationSeconds").and_then(Value::as_f64),
                "createdAt": text(row, "createdAt", 40),
                // 未知の値は「検査中」に倒す：clean と published は完全一致のときだけ。
                "scanStatus": state(row, "scanStatus", &["pending", "clean", "rejected"], "pending"),
                "publicationStatus": state(row, "publicationStatus", &["draft", "published"], "draft"),
            }))
        })
        .take(200)
        .collect();
    json!({ "uploads": uploads })
}

// ---------------------------------------------------------------- input

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadInput {
    file_id: String,
    title: String,
    artist: String,
    #[serde(default)]
    album: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    credits: String,
    #[serde(default)]
    lyrics: String,
    rights_attested: bool,
}

pub struct Meta {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub description: String,
    pub credits: String,
    pub lyrics: String,
}

fn bounded(value: &str, max: usize) -> Result<String, String> {
    let value = value.trim();
    if value.chars().count() > max || value.chars().any(|c| c == '\u{0}') {
        return Err("native_music:bad_input".into());
    }
    Ok(value.to_owned())
}

/// 権利の確認がなければ送らない。長さは Music の上限と同じ。
pub fn meta_from(input: &UploadInput) -> Result<Meta, String> {
    if !input.rights_attested {
        return Err("native_music:rights_attestation_required".into());
    }
    let meta = Meta {
        title: bounded(&input.title, 120)?,
        artist: bounded(&input.artist, 120)?,
        album: bounded(&input.album, 160)?,
        description: bounded(&input.description, 1000)?,
        credits: bounded(&input.credits, 2000)?,
        lyrics: bounded(&input.lyrics, 12000)?,
    };
    if meta.title.is_empty() || meta.artist.is_empty() {
        return Err("native_music:bad_input".into());
    }
    Ok(meta)
}

/// JavaScript の encodeURIComponent と同じ（Music は decodeURIComponent で読む）。
pub fn encode_header(value: &str) -> String {
    let mut out = String::new();
    for byte in value.trim().bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn origin_of(base: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(base).map_err(|_| "native_music:unavailable".to_owned())?;
    Ok(url.origin().ascii_serialization())
}

// ---------------------------------------------------------------- audio probe

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Mp3,
    M4a,
    Wav,
    Flac,
}

impl Kind {
    pub fn media_type(self) -> &'static str {
        match self {
            Kind::Mp3 => "audio/mpeg",
            Kind::M4a => "audio/mp4",
            Kind::Wav => "audio/wav",
            Kind::Flac => "audio/flac",
        }
    }
}

fn mp3_sync(head: &[u8], at: usize) -> bool {
    head.get(at) == Some(&0xFF) && head.get(at + 1).is_some_and(|b| b & 0xE0 == 0xE0)
}

/// 拡張子ではなく中身で形式を決める。名前だけ変えたファイルは通さない。
pub fn detect_kind(head: &[u8]) -> Option<Kind> {
    if head.starts_with(b"fLaC") {
        return Some(Kind::Flac);
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        return Some(Kind::Wav);
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return Some(Kind::M4a);
    }
    if head.starts_with(b"ID3") || mp3_sync(head, 0) {
        return Some(Kind::Mp3);
    }
    None
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_be_bytes(s.try_into().unwrap()))
}
fn le32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

pub fn wav_seconds(file: &[u8], total: u64) -> Option<f64> {
    let mut at = 12usize;
    let mut byte_rate: Option<u32> = None;
    while at + 8 <= file.len() {
        let id = &file[at..at + 4];
        let size = le32(file, at + 4)? as u64;
        if id == b"fmt " {
            byte_rate = le32(file, at + 8 + 8);
        } else if id == b"data" {
            let rate = byte_rate.filter(|r| *r > 0)?;
            let remaining = total.saturating_sub(at as u64 + 8);
            let bytes = if size == 0 || size > remaining { remaining } else { size };
            return Some(bytes as f64 / rate as f64);
        }
        at = at.checked_add(8)?.checked_add(size as usize)?.checked_add((size & 1) as usize)?;
    }
    None
}

pub fn flac_seconds(head: &[u8]) -> Option<f64> {
    if head.len() < 4 + 4 + 34 || &head[0..4] != b"fLaC" || head[4] & 0x7F != 0 {
        return None;
    }
    let info = &head[8..8 + 34];
    let rate = (u32::from(info[10]) << 12) | (u32::from(info[11]) << 4) | (u32::from(info[12]) >> 4);
    let samples = (u64::from(info[13] & 0x0F) << 32) | u64::from(be32(info, 14)?);
    (rate > 0 && samples > 0).then(|| samples as f64 / rate as f64)
}

const V1_L3: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
const V2_L3: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

/// MPEG Layer III（mp3）。Xing/Info/VBRI のフレーム数があればそれで、なければ固定ビットレートとして概算する。
pub fn mp3_seconds(head: &[u8], total: u64) -> Option<f64> {
    let mut start = 0usize;
    if head.starts_with(b"ID3") {
        let size = head.get(6..10)?.iter().fold(0usize, |acc, b| (acc << 7) | usize::from(b & 0x7F));
        start = 10 + size + if head.get(5)? & 0x10 != 0 { 10 } else { 0 };
    }
    let limit = head.len().saturating_sub(4);
    let at = (start..limit).find(|&i| {
        if !mp3_sync(head, i) {
            return false;
        }
        let (b1, b2) = (head[i + 1], head[i + 2]);
        (b1 >> 3) & 3 != 1 && (b1 >> 1) & 3 == 1 && (b2 >> 4) != 0 && (b2 >> 4) != 15 && (b2 >> 2) & 3 != 3
    })?;
    let (b1, b2, b3) = (head[at + 1], head[at + 2], head[at + 3]);
    let version = (b1 >> 3) & 3; // 3 = MPEG1, 2 = MPEG2, 0 = MPEG2.5
    let v1 = version == 3;
    let bitrate = 1000 * if v1 { V1_L3 } else { V2_L3 }[usize::from(b2 >> 4)];
    let rate = [[11025u32, 12000, 8000], [0, 0, 0], [22050, 24000, 16000], [44100, 48000, 32000]][usize::from(version)][usize::from((b2 >> 2) & 3)];
    let samples_per_frame = if v1 { 1152.0 } else { 576.0 };
    let mono = b3 >> 6 == 3;
    let side = match (v1, mono) {
        (true, true) => 17,
        (true, false) => 32,
        (false, true) => 9,
        (false, false) => 17,
    };
    let crc = if b1 & 1 == 0 { 2 } else { 0 };
    let tag = at + 4 + crc + side;
    if matches!(head.get(tag..tag + 4), Some(b"Xing" | b"Info")) && be32(head, tag + 4)? & 1 != 0 {
        let frames = be32(head, tag + 8)?;
        if frames > 0 {
            return Some(f64::from(frames) * samples_per_frame / f64::from(rate));
        }
    }
    let vbri = at + 4 + 32;
    if head.get(vbri..vbri + 4) == Some(b"VBRI") {
        let frames = be32(head, vbri + 14)?;
        if frames > 0 {
            return Some(f64::from(frames) * samples_per_frame / f64::from(rate));
        }
    }
    let audio_bytes = total.checked_sub(at as u64)?;
    Some(audio_bytes as f64 * 8.0 / f64::from(bitrate))
}

/// 形式と長さ。長さが読めない・0 以下・半日超なら受け付けない（Music も同じ範囲で断る）。
pub fn inspect<R: Read + Seek>(reader: &mut R, total: u64) -> Result<(Kind, f64), String> {
    let mut head = vec![0u8; 256 * 1024];
    reader.seek(SeekFrom::Start(0)).map_err(|_| "native_music:file_unavailable".to_owned())?;
    let mut filled = 0;
    while filled < head.len() {
        let read = reader.read(&mut head[filled..]).map_err(|_| "native_music:file_unavailable".to_owned())?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    head.truncate(filled);
    let kind = detect_kind(&head).ok_or("native_music:unsupported_media_type")?;
    let seconds = match kind {
        Kind::Wav => wav_seconds(&head, total),
        Kind::Flac => flac_seconds(&head),
        Kind::Mp3 => mp3_seconds(&head, total),
        Kind::M4a => crate::native_video::probe_mp4(reader).seconds,
    };
    match seconds {
        Some(seconds) if seconds.is_finite() && seconds > 0.0 && seconds <= 43200.0 => Ok((kind, seconds)),
        _ => Err("native_music:invalid_duration".into()),
    }
}

// ---------------------------------------------------------------- HTTP

fn base() -> String {
    crate::hub_window::hub_url(std::env::var("HUB_APP_URL").ok().as_deref())
}

fn require_main(window: &tauri::Webview) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err("native_music:rejected".into())
    }
}

fn client(seconds: u64) -> Result<reqwest::Client, String> {
    crate::anon_http::shared_client(crate::tor_net::Dest::Music, std::time::Duration::from_secs(seconds), true)
        .map_err(|_| "native_music:unavailable".to_owned())
}

/// 認証の失敗は短い符号だけを窓へ返す（本文・トークンは返さない）。
fn auth_error(error: &str) -> String {
    let code = error.trim();
    if code.contains("desktop_not_connected") {
        return "desktop_not_connected".to_owned();
    }
    if code.contains("music_link_required") {
        return "native_music:music_link_required".to_owned();
    }
    "native_music:auth_unavailable".to_owned()
}

async fn assertion(base: &str) -> Result<String, String> {
    crate::desktop_account::assertion_with(base, json!({ "service": "music" })).await.map_err(|error| auth_error(&error))
}

fn music_url(base: &str, path: &str) -> Result<reqwest::Url, String> {
    if !path.starts_with("/music/api/") || path.contains("..") || path.contains("//") || path.contains('?') {
        return Err("native_music:unavailable".into());
    }
    reqwest::Url::parse(&format!("{}{}", base.trim_end_matches('/'), path)).map_err(|_| "native_music:unavailable".to_owned())
}

/// 窓へ渡してよい Music の誤り符号（小文字の snake_case 48字まで）だけを拾う。
pub fn error_code(body: &Value) -> Option<String> {
    body.get("error")
        .and_then(Value::as_str)
        .filter(|code| !code.is_empty() && code.len() <= 48 && code.chars().all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit()))
        .map(str::to_owned)
}

async fn read_json(response: reqwest::Response) -> Result<Value, String> {
    let status = response.status();
    let bytes = response.bytes().await.map_err(|_| "native_music:unavailable".to_owned())?;
    if bytes.len() > MAX_JSON {
        return Err("native_music:unavailable".into());
    }
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if status.is_success() {
        return Ok(body);
    }
    Err(match (status.as_u16(), error_code(&body)) {
        (_, Some(code)) => format!("native_music:{code}"),
        (401, None) => "native_music:unauthenticated".to_owned(),
        (status, None) => format!("native_music:http_{status}"),
    })
}

/// 1回の要求。assertion は要求ごとに新しく取る（使い回すと Music が replay として断る）。
async fn call(client: &reqwest::Client, base: &str, method: Method, path: &str, build: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder) -> Result<Value, String> {
    let token = assertion(base).await?;
    let request = client.request(method, music_url(base, path)?).bearer_auth(token).header("origin", origin_of(base)?);
    let response = build(request).send().await.map_err(|error| if error.is_timeout() { "native_music:timeout".to_owned() } else { "native_music:unavailable".to_owned() })?;
    read_json(response).await
}

#[tauri::command]
pub async fn native_music_request(window: tauri::Webview, op: String, id: Option<String>) -> Result<Value, String> {
    require_main(&window)?;
    let (method, path) = request_for(&op, id.as_deref())?;
    let base = base();
    let value = call(&client(20)?, &base, method, &path, |request| request).await?;
    Ok(if op == "list" { project_uploads(&value) } else { json!({ "ok": true }) })
}

// ---------------------------------------------------------------- file pick

#[tauri::command]
pub async fn native_music_pick_file(window: tauri::Webview, app: tauri::AppHandle) -> Result<Value, String> {
    use tauri_plugin_dialog::DialogExt;
    require_main(&window)?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().add_filter("音源", EXTENSIONS).pick_file(move |chosen| {
        let _ = tx.send(chosen);
    });
    let Some(chosen) = rx.await.map_err(|_| "native_music:dialog_failed".to_owned())? else {
        return Ok(Value::Null);
    };
    let path = chosen.as_path().ok_or("native_music:file_unavailable")?.to_path_buf();
    let extension = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    if !EXTENSIONS.contains(&extension.as_str()) {
        return Err("native_music:unsupported_media_type".into());
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("audio").chars().take(120).collect::<String>();
    let probe_path = path.clone();
    let (size, kind, seconds) = tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&probe_path).map_err(|_| "native_music:file_unavailable".to_owned())?;
        let metadata = file.metadata().map_err(|_| "native_music:file_unavailable".to_owned())?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err("native_music:file_unavailable".to_owned());
        }
        if metadata.len() > MAX_BYTES {
            return Err("native_music:upload_too_large".to_owned());
        }
        let mut reader = std::io::BufReader::new(file);
        let (kind, seconds) = inspect(&mut reader, metadata.len())?;
        Ok::<_, String>((metadata.len(), kind, seconds))
    })
    .await
    .map_err(|_| "native_music:file_unavailable".to_owned())??;
    let id = uuid::Uuid::new_v4().to_string();
    {
        let mut guard = PICKED.lock().map_err(|_| "native_music:unavailable".to_owned())?;
        let map = guard.get_or_insert_with(HashMap::new);
        if map.len() >= MAX_PICKED {
            map.clear();
        }
        map.insert(id.clone(), Picked { path, size, media_type: kind.media_type(), duration_seconds: seconds });
    }
    Ok(json!({ "fileId": id, "name": name, "size": size, "durationSeconds": seconds }))
}

// ---------------------------------------------------------------- upload

fn sha256_file(path: &std::path::Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|_| "native_music:file_unavailable".to_owned())?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|_| "native_music:file_unavailable".to_owned())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

fn read_part(path: &std::path::Path, start: u64, length: u64) -> Result<Vec<u8>, String> {
    let mut file = std::fs::File::open(path).map_err(|_| "native_music:file_unavailable".to_owned())?;
    file.seek(SeekFrom::Start(start)).map_err(|_| "native_music:file_unavailable".to_owned())?;
    let mut buffer = vec![0u8; length as usize];
    file.read_exact(&mut buffer).map_err(|_| "native_music:file_unavailable".to_owned())?;
    Ok(buffer)
}

/// 分割送信の本文（Web の multipartMetadata と同じ項目）。
pub fn multipart_body(meta: &Meta, media_type: &str, size: u64, hash: &str, seconds: f64) -> Value {
    json!({
        "title": meta.title, "artist": meta.artist, "description": meta.description, "album": meta.album,
        "credits": meta.credits, "lyrics": meta.lyrics, "artworkUrl": "", "mediaType": media_type,
        "byteSize": size, "contentHash": hash, "durationSeconds": seconds, "rightsAttested": true,
    })
}

/// Music が返した分割の計画が、手元の大きさと合っているか。
pub fn part_plan(session: &Value, size: u64) -> Result<(String, u64, u64), String> {
    let session = session.get("session").ok_or("native_music:bad_response")?;
    let id = session.get("id").and_then(Value::as_str).filter(|id| valid_id(id)).ok_or("native_music:bad_response")?.to_owned();
    let part_size = session.get("partSize").and_then(Value::as_u64).filter(|n| *n > 0 && *n <= MAX_PART_BYTES).ok_or("native_music:bad_response")?;
    let count = session.get("partCount").and_then(Value::as_u64).ok_or("native_music:bad_response")?;
    if count == 0 || count != size.div_ceil(part_size) {
        return Err("native_music:bad_response".into());
    }
    Ok((id, part_size, count))
}

fn progress(app: &tauri::AppHandle, percent: u64) {
    let _ = app.emit(PROGRESS_EVENT, json!({ "percent": percent.min(100) }));
}

#[tauri::command]
pub async fn native_music_upload(window: tauri::Webview, app: tauri::AppHandle, input: Value) -> Result<Value, String> {
    require_main(&window)?;
    let input: UploadInput = serde_json::from_value(input).map_err(|_| "native_music:bad_input".to_owned())?;
    let meta = meta_from(&input)?;
    let (path, size, media_type, seconds) = {
        let guard = PICKED.lock().map_err(|_| "native_music:unavailable".to_owned())?;
        let picked = guard.as_ref().and_then(|map| map.get(&input.file_id)).ok_or("native_music:file_unavailable")?;
        (picked.path.clone(), picked.size, picked.media_type, picked.duration_seconds)
    };
    // 選んだときと同じファイルであること。
    let current = std::fs::metadata(&path).map_err(|_| "native_music:file_unavailable".to_owned())?;
    if !current.is_file() || current.len() != size {
        return Err("native_music:file_changed".into());
    }
    progress(&app, 0);
    let hash_path = path.clone();
    let hash = tokio::task::spawn_blocking(move || sha256_file(&hash_path)).await.map_err(|_| "native_music:file_unavailable".to_owned())??;

    let base = base();
    let result = if needs_session(&meta, size) {
        match upload_multipart(&app, &base, &path, &meta, media_type, size, &hash, seconds).await {
            // 長い歌詞・クレジットはヘッダーに載せられないので、分割が使えないときは単発へ落とさず断る。
            Err(code) if code == "native_music:multipart_unavailable" && header_metadata_fits(&meta) => upload_single(&app, &base, &path, &meta, media_type, size, &hash, seconds).await,
            other => other,
        }
    } else {
        upload_single(&app, &base, &path, &meta, media_type, size, &hash, seconds).await
    }?;
    progress(&app, 100);
    let id = result.get("upload").and_then(|upload| upload.get("id")).and_then(Value::as_str).filter(|id| valid_id(id));
    Ok(json!({ "uploadId": id }))
}

/// 単発の送信でメタデータをヘッダーに載せてよい長さ（符号化後）。これを超える歌詞・クレジット・説明は JSON の分割セッションで送る。
pub const HEADER_METADATA_LIMIT: usize = 2048;

/// 歌詞・クレジット・説明が、どれもヘッダーに載せてよい長さに収まっているか。
pub fn header_metadata_fits(meta: &Meta) -> bool {
    [&meta.lyrics, &meta.credits, &meta.description].iter().all(|text| encode_header(text).len() <= HEADER_METADATA_LIMIT)
}

/// 分割セッション（JSON 本文）で送るか。大きいファイル、または長いメタデータ。
pub fn needs_session(meta: &Meta, size: u64) -> bool {
    size >= MULTIPART_THRESHOLD || !header_metadata_fits(meta)
}

async fn upload_single(app: &tauri::AppHandle, base: &str, path: &std::path::Path, meta: &Meta, media_type: &str, size: u64, hash: &str, seconds: f64) -> Result<Value, String> {
    if !header_metadata_fits(meta) {
        return Err("native_music:multipart_unavailable".into());
    }
    let read_from = path.to_path_buf();
    let body = tokio::task::spawn_blocking(move || read_part(&read_from, 0, size)).await.map_err(|_| "native_music:file_unavailable".to_owned())??;
    let client = client(300)?;
    let result = call(&client, base, Method::POST, "/music/api/uploads", |request| {
        request
            .header("content-type", media_type)
            .header("x-music-title", encode_header(&meta.title))
            .header("x-music-artist", encode_header(&meta.artist))
            .header("x-music-description", encode_header(&meta.description))
            .header("x-music-album", encode_header(&meta.album))
            .header("x-music-credits", encode_header(&meta.credits))
            .header("x-music-lyrics", encode_header(&meta.lyrics))
            .header("x-music-artwork-url", "")
            .header("x-music-rights-attested", "true")
            .header("x-music-sha256", hash)
            .header("x-music-duration-seconds", seconds.to_string())
            .body(body)
    })
    .await?;
    progress(app, 99);
    Ok(result)
}

async fn upload_multipart(app: &tauri::AppHandle, base: &str, path: &std::path::Path, meta: &Meta, media_type: &str, size: u64, hash: &str, seconds: f64) -> Result<Value, String> {
    let client = client(300)?;
    let body = multipart_body(meta, media_type, size, hash, seconds);
    let created = call(&client, base, Method::POST, "/music/api/multipart", |request| request.json(&body)).await?;
    let (id, part_size, count) = part_plan(&created, size)?;
    let outcome = send_parts(app, &client, base, path, &id, part_size, count, size).await;
    if outcome.is_err() {
        // 途中で止まったら、送った分を Music に捨てさせる（失敗しても元の誤りを返す）。
        let _ = call(&client, base, Method::DELETE, &format!("/music/api/multipart/{id}"), |request| request).await;
    }
    outcome
}

async fn send_parts(app: &tauri::AppHandle, client: &reqwest::Client, base: &str, path: &std::path::Path, id: &str, part_size: u64, count: u64, size: u64) -> Result<Value, String> {
    for part in 1..=count {
        let start = (part - 1) * part_size;
        let length = part_size.min(size - start);
        let read_from = path.to_path_buf();
        let bytes = tokio::task::spawn_blocking(move || read_part(&read_from, start, length)).await.map_err(|_| "native_music:file_unavailable".to_owned())??;
        let route = format!("/music/api/multipart/{id}/parts/{part}");
        let mut last = "native_music:unavailable".to_owned();
        let mut sent = false;
        for attempt in 0..3u32 {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(500 * 2u64.pow(attempt - 1))).await;
            }
            match call(client, base, Method::PUT, &route, |request| request.header("content-type", "application/octet-stream").body(bytes.clone())).await {
                Ok(_) => {
                    sent = true;
                    break;
                }
                Err(code) => {
                    // 作り直しても同じ結果になる誤りは、その場で止める。
                    let transient = matches!(code.as_str(), "native_music:unavailable" | "native_music:timeout" | "native_music:http_502" | "native_music:http_503" | "native_music:http_504" | "native_music:authentication_unavailable");
                    last = code;
                    if !transient {
                        return Err(last);
                    }
                }
            }
        }
        if !sent {
            return Err(last);
        }
        progress(app, (part * 95 / count).min(99));
    }
    call(client, base, Method::POST, &format!("/music/api/multipart/{id}/complete"), |request| request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const ID: &str = "11111111-1111-4111-8111-111111111111";

    #[test]
    fn only_the_listed_paths_and_methods_exist() {
        assert_eq!(request_for("list", None).unwrap(), (Method::GET, "/music/api/uploads".to_owned()));
        assert_eq!(request_for("publish", Some(ID)).unwrap(), (Method::POST, format!("/music/api/uploads/{ID}/publish")));
        assert_eq!(request_for("unpublish", Some(ID)).unwrap(), (Method::POST, format!("/music/api/uploads/{ID}/unpublish")));
        assert_eq!(request_for("delete", Some(ID)).unwrap(), (Method::DELETE, format!("/music/api/uploads/{ID}")));
        // 作成・分割・予約・許可は窓から呼べない。
        for op in ["create", "multipart", "schedule", "license", "admin", "", "LIST", "list/../x", "publish/../../x"] {
            assert!(request_for(op, Some(ID)).is_err(), "{op}");
        }
        assert!(request_for("list", Some(ID)).is_err());
        for op in ["publish", "unpublish", "delete"] {
            assert!(request_for(op, None).is_err());
        }
    }

    #[test]
    fn ids_reject_traversal_and_odd_forms() {
        let upper = "AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA".to_owned();
        let long = format!("{ID}x");
        let slash = format!("{ID}/x");
        let query = format!("{ID}?a=1");
        for bad in ["", "../x", "a/b", "music:x", upper.as_str(), long.as_str(), slash.as_str(), query.as_str(), "11111111111141118111111111111111", "{11111111-1111-4111-8111-111111111111}"] {
            assert!(!valid_id(bad), "{bad:?}");
            for op in ["publish", "unpublish", "delete"] {
                assert!(request_for(op, Some(bad)).is_err());
            }
        }
        assert!(valid_id(ID));
    }

    #[test]
    fn the_list_keeps_only_screen_fields_and_unknown_states_fail_closed() {
        let body = json!({ "uploads": [
            { "id": ID, "title": "曲", "artist": "A", "album": "", "byteSize": 10, "scanStatus": "clean", "publicationStatus": "draft",
              "createdAt": "2026-12-08T00:00:00Z", "objectKey": "quarantine/x", "qualityJson": "{}", "scanReason": "x" },
            { "id": "22222222-2222-4222-8222-222222222222", "title": "x", "scanStatus": "ok!", "publicationStatus": "live" },
            { "id": "not-a-uuid", "title": "bad", "scanStatus": "clean", "publicationStatus": "published" },
            { "title": "no id" },
        ] });
        let rows = project_uploads(&body);
        let rows = rows["uploads"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["scanStatus"], "clean");
        for forbidden in ["objectKey", "qualityJson", "scanReason"] {
            assert!(rows[0].get(forbidden).is_none(), "{forbidden}");
        }
        assert_eq!((rows[1]["scanStatus"].as_str(), rows[1]["publicationStatus"].as_str()), (Some("pending"), Some("draft")));
        assert!(project_uploads(&json!({})).get("uploads").unwrap().as_array().unwrap().is_empty());
        assert!(project_uploads(&json!({ "uploads": "x" })).get("uploads").unwrap().as_array().unwrap().is_empty());
    }

    fn input(rights: bool, title: &str) -> UploadInput {
        UploadInput { file_id: "f".into(), title: title.into(), artist: "A".into(), album: String::new(), description: String::new(), credits: String::new(), lyrics: String::new(), rights_attested: rights }
    }

    #[test]
    fn nothing_is_sent_without_the_rights_attestation_or_with_a_blank_title() {
        assert_eq!(meta_from(&input(false, "曲")).err().as_deref(), Some("native_music:rights_attestation_required"));
        assert!(meta_from(&input(true, "   ")).is_err());
        assert!(meta_from(&input(true, &"あ".repeat(121))).is_err());
        assert_eq!(meta_from(&input(true, " 曲 ")).unwrap().title, "曲");
        let unknown = json!({ "fileId": "f", "title": "t", "artist": "a", "rightsAttested": true, "path": "C:/x" });
        assert!(serde_json::from_value::<UploadInput>(unknown).is_err());
    }

    #[test]
    fn headers_encode_like_encode_uri_component() {
        assert_eq!(encode_header("a b"), "a%20b");
        assert_eq!(encode_header("日本"), "%E6%97%A5%E6%9C%AC");
        assert_eq!(encode_header("a-b_c.d!e~f*g'h(i)"), "a-b_c.d!e~f*g'h(i)");
        assert_eq!(encode_header("a/b?c&d"), "a%2Fb%3Fc%26d");
        assert_eq!(encode_header(""), "");
    }

    #[test]
    fn long_lyrics_credits_or_description_go_through_the_json_session_never_a_header() {
        let small = 5 * 1024 * 1024;
        let mut long = input(true, "曲");
        assert!(!needs_session(&meta_from(&long).unwrap(), small), "short metadata keeps the single request");
        for field in ["lyrics", "credits", "description"] {
            let mut long_input = input(true, "曲");
            // 2 KB の符号化後の長さを超える（日本語は 1 字が 9 バイトに符号化される）。
            let text = "あ".repeat(250);
            match field {
                "lyrics" => long_input.lyrics = text,
                "credits" => long_input.credits = text,
                _ => long_input.description = text,
            }
            let meta = meta_from(&long_input).unwrap();
            assert!(encode_header(&[&meta.lyrics, &meta.credits, &meta.description].into_iter().max_by_key(|t| t.len()).unwrap()).len() > HEADER_METADATA_LIMIT, "{field}");
            assert!(!header_metadata_fits(&meta), "{field}");
            assert!(needs_session(&meta, small), "{field}: a small file still needs the session");
            // 長い本文は JSON の本文に入り、ヘッダーには入らない。
            let body = multipart_body(&meta, "audio/mpeg", small, "abc", 1.0);
            assert_eq!(body[field].as_str().map(str::len), Some(750), "{field}");
        }
        // 境界: 符号化後ちょうど 2048 は単発のまま、1 バイト超えると分割。
        long.lyrics = "a".repeat(HEADER_METADATA_LIMIT);
        assert!(header_metadata_fits(&Meta { lyrics: long.lyrics.clone(), ..meta_from(&input(true, "曲")).unwrap() }));
        assert!(!header_metadata_fits(&Meta { lyrics: "a".repeat(HEADER_METADATA_LIMIT + 1), ..meta_from(&input(true, "曲")).unwrap() }));
        // 大きなファイルは今までどおり分割。
        assert!(needs_session(&meta_from(&input(true, "曲")).unwrap(), MULTIPART_THRESHOLD));
    }

    #[test]
    fn the_origin_is_the_scheme_host_and_port_only() {
        assert_eq!(origin_of("https://hub.example/").unwrap(), "https://hub.example");
        assert_eq!(origin_of("http://127.0.0.1:3020/x?y=1").unwrap(), "http://127.0.0.1:3020");
        assert!(origin_of("nope").is_err());
    }

    #[test]
    fn music_urls_stay_under_the_music_api() {
        assert!(music_url("https://h.example/", "/music/api/uploads").is_ok());
        for bad in ["/vault/api/x", "/music/api/../x", "/music/api//x", "/music/api/uploads?x=1", "music/api/x"] {
            assert!(music_url("https://h.example", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_short_error_codes_reach_the_window() {
        assert_eq!(error_code(&json!({ "error": "upload_too_large" })).as_deref(), Some("upload_too_large"));
        for bad in [json!({}), json!({ "error": "" }), json!({ "error": "x".repeat(49) }), json!({ "error": "Bad Code" }), json!({ "message": "token abc" }), json!({ "error": 3 })] {
            assert!(error_code(&bad).is_none());
        }
        assert_eq!(auth_error("desktop_not_connected"), "desktop_not_connected");
        assert_eq!(auth_error("403 music_link_required Bearer abc.def"), "native_music:music_link_required");
        assert_eq!(auth_error("Bearer abc.def.ghi leaked"), "native_music:auth_unavailable");
    }

    // ------------------------------------------------------------ probes

    fn wav(seconds: u32) -> Vec<u8> {
        let rate = 44100u32 * 4; // 44.1kHz 16bit stereo
        let data = rate * seconds;
        let mut out = b"RIFF".to_vec();
        out.extend((36 + data).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend([1, 0, 2, 0]);
        out.extend(44100u32.to_le_bytes());
        out.extend(rate.to_le_bytes());
        out.extend([4, 0, 16, 0]);
        out.extend(b"data");
        out.extend(data.to_le_bytes());
        out.extend(std::iter::repeat(0u8).take(data as usize));
        out
    }

    #[test]
    fn wav_length_comes_from_the_data_chunk() {
        let file = wav(3);
        let (kind, seconds) = inspect(&mut Cursor::new(&file), file.len() as u64).unwrap();
        assert_eq!(kind, Kind::Wav);
        assert!((seconds - 3.0).abs() < 1e-6);
        // 切り詰められたファイルは、実際にある分だけ数える。
        let cut = &file[..file.len() - 44100 * 4];
        let (_, seconds) = inspect(&mut Cursor::new(cut), cut.len() as u64).unwrap();
        assert!((seconds - 2.0).abs() < 1e-6);
    }

    fn flac(rate: u32, samples: u64) -> Vec<u8> {
        let mut out = b"fLaC".to_vec();
        out.extend([0x00, 0, 0, 34]);
        let mut info = [0u8; 34];
        info[10] = (rate >> 12) as u8;
        info[11] = (rate >> 4) as u8;
        info[12] = ((rate & 0x0F) << 4) as u8 | 0x02; // 2 channels = 1
        info[13] = ((samples >> 32) & 0x0F) as u8;
        info[14..18].copy_from_slice(&(samples as u32).to_be_bytes());
        out.extend(info);
        out
    }

    #[test]
    fn flac_length_comes_from_streaminfo() {
        let file = flac(44100, 44100 * 90 + 22050);
        let (kind, seconds) = inspect(&mut Cursor::new(&file), file.len() as u64).unwrap();
        assert_eq!(kind, Kind::Flac);
        assert!((seconds - 90.5).abs() < 1e-6);
        let silent = flac(44100, 0);
        assert!(inspect(&mut Cursor::new(&silent), silent.len() as u64).is_err());
    }

    #[test]
    fn mp3_cbr_is_estimated_from_the_first_frame_and_xing_is_exact() {
        // MPEG1 Layer III 128 kbps 44.1 kHz stereo。ID3v2 を 20 バイト付ける。
        let mut cbr = b"ID3\x03\x00\x00\x00\x00\x00\x0A".to_vec();
        cbr.extend([0u8; 10]);
        cbr.extend([0xFF, 0xFB, 0x90, 0x00]);
        cbr.extend(vec![0u8; 16_000 * 10 - 4]); // 10 秒ぶん
        let (kind, seconds) = inspect(&mut Cursor::new(&cbr), cbr.len() as u64).unwrap();
        assert_eq!(kind, Kind::Mp3);
        assert!((seconds - 10.0).abs() < 0.01, "{seconds}");

        let mut xing = vec![0xFF, 0xFB, 0x90, 0x00];
        xing.extend(vec![0u8; 32]);
        xing.extend(b"Xing");
        xing.extend(1u32.to_be_bytes());
        xing.extend(1000u32.to_be_bytes()); // 1000 フレーム
        xing.extend(vec![0u8; 400]);
        let (_, seconds) = inspect(&mut Cursor::new(&xing), xing.len() as u64).unwrap();
        assert!((seconds - 1000.0 * 1152.0 / 44100.0).abs() < 1e-6, "{seconds}");
    }

    #[test]
    fn m4a_length_comes_from_the_movie_header() {
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes()); // timescale
        mvhd[16..20].copy_from_slice(&45_000u32.to_be_bytes()); // 45 s
        let mut moov = Vec::new();
        moov.extend(((8 + mvhd.len()) as u32).to_be_bytes());
        moov.extend(b"mvhd");
        moov.extend(&mvhd);
        let mut file = Vec::new();
        file.extend(20u32.to_be_bytes());
        file.extend(b"ftypM4A \0\0\0\0M4A ");
        file.extend(((8 + moov.len()) as u32).to_be_bytes());
        file.extend(b"moov");
        file.extend(&moov);
        let (kind, seconds) = inspect(&mut Cursor::new(&file), file.len() as u64).unwrap();
        assert_eq!(kind, Kind::M4a);
        assert!((seconds - 45.0).abs() < 1e-6);
    }

    #[test]
    fn the_kind_comes_from_the_content_not_the_name() {
        for junk in [&b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\x00\x00"[..], b"%PDF-1.7 xxxxxxxx", b"", b"RIFF\0\0\0\0AVI LIST"] {
            let mut cursor = Cursor::new(junk.to_vec());
            assert_eq!(inspect(&mut cursor, junk.len() as u64).err().as_deref(), Some("native_music:unsupported_media_type"));
        }
        assert_eq!(Kind::Mp3.media_type(), "audio/mpeg");
        assert_eq!(Kind::M4a.media_type(), "audio/mp4");
    }

    #[test]
    fn a_recognised_file_with_no_readable_length_is_refused() {
        let mut bad = b"ID3\x03\x00\x00\x00\x00\x00\x00".to_vec();
        bad.extend([0u8; 64]); // フレームの同期が無い
        assert_eq!(inspect(&mut Cursor::new(&bad), bad.len() as u64).err().as_deref(), Some("native_music:invalid_duration"));
    }

    #[test]
    fn the_multipart_plan_must_match_the_local_size() {
        let session = json!({ "session": { "id": ID, "partSize": 8 * 1024 * 1024, "partCount": 3 } });
        assert_eq!(part_plan(&session, 20 * 1024 * 1024).unwrap(), (ID.to_owned(), 8 * 1024 * 1024, 3));
        assert!(part_plan(&session, 40 * 1024 * 1024).is_err());
        assert!(part_plan(&json!({ "session": { "id": "../x", "partSize": 8, "partCount": 1 } }), 8).is_err());
        assert!(part_plan(&json!({ "session": { "id": ID, "partSize": 0, "partCount": 1 } }), 8).is_err());
        assert!(part_plan(&json!({ "session": { "id": ID, "partSize": MAX_PART_BYTES + 1, "partCount": 1 } }), 8).is_err());
        assert!(part_plan(&json!({}), 8).is_err());
        let body = multipart_body(&meta_from(&input(true, "曲")).unwrap(), "audio/flac", 5, &"a".repeat(64), 1.5);
        assert_eq!(body["rightsAttested"], true);
        assert_eq!(body["mediaType"], "audio/flac");
    }

    #[test]
    fn source_never_logs_or_stores_the_assertion() {
        let source = include_str!("native_music.rs");
        let production = source.split("#[cfg(test)]").next().unwrap();
        for forbidden in ["println!", "eprintln!", "log::info", "log::warn", "log::error", "log::debug", "log::trace", "tracing::", "dbg!"] {
            assert!(!production.contains(forbidden), "{forbidden}");
        }
        // assertion は要求の直前に取り、定数・静的変数・ファイルには置かない。
        assert!(!production.contains("static ASSERTION"));
        assert_eq!(production.matches("std::fs::write").count(), 0);
    }

    #[test]
    fn every_command_is_main_window_only() {
        let source = include_str!("native_music.rs");
        let production = source.split("#[cfg(test)]").next().unwrap();
        for name in ["native_music_request", "native_music_pick_file", "native_music_upload"] {
            let body = production.split(&format!("pub async fn {name}(")).nth(1).unwrap().split("\n}").next().unwrap();
            assert!(body.contains("require_main(&window)?"), "{name}");
        }
    }
}
