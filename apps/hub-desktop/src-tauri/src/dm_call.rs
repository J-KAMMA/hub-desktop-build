//! 1:1 calls over the device-to-device DM channel (docs/hub-calls/DESIGN.md, AGENTS.md "Calls").
//!
//! Pure rules only: what a call signalling payload may contain, who may call, which candidates may leave the device and
//! when the window may use the microphone and camera. The sealing and signing are `dm_p2p_proto` (`call` frames), the
//! carrying is `dm_p2p_net`, and the media is a WebRTC connection in the bundled window that connects directly (no TURN).
//!
//! Nothing here logs. Never log payloads, addresses or call ids, and never keep who called whom or for how long.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::dm_p2p_proto::valid_message_id;

/// Longest SDP we accept (candidates are stripped from the SDP and travel as `cand` payloads).
pub const MAX_SDP: usize = 12_000;
pub const MAX_CANDIDATE: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase", deny_unknown_fields)]
pub enum CallBody {
    Offer { c: String, media: String, fp: String, sdp: String },
    Answer { c: String, fp: String, sdp: String },
    Cand {
        c: String,
        cand: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idx: Option<u16>,
    },
    End { c: String, why: String },
}

impl CallBody {
    pub fn call_id(&self) -> &str {
        match self {
            CallBody::Offer { c, .. } | CallBody::Answer { c, .. } | CallBody::Cand { c, .. } | CallBody::End { c, .. } => c,
        }
    }
}

/// `AA:BB:..` (32 pairs, upper case hex), the form WebRTC puts after `a=fingerprint:sha-256 `.
pub fn valid_fingerprint(fp: &str) -> bool {
    fp.len() == 95
        && fp.split(':').count() == 32
        && fp.split(':').all(|pair| pair.len() == 2 && pair.bytes().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b)))
}

/// The SDP must offer audio and video sections only (no data channel, so a call can never carry `hub-media-v1`,
/// `hub-file-v1` or any other application data), and every DTLS fingerprint line must be the signalled SHA-256 value.
/// ICE candidates never travel in the SDP; they come one by one through `valid_candidate`.
pub fn check_sdp(sdp: &str, fp: &str) -> Result<(), &'static str> {
    if sdp.len() > MAX_SDP || !sdp.starts_with("v=0") || sdp.contains('\0') {
        return Err("call_sdp");
    }
    if !valid_fingerprint(fp) {
        return Err("call_fingerprint");
    }
    let mut sections = 0;
    let mut fingerprints = 0;
    for line in sdp.lines() {
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix("m=") {
            if !(rest.starts_with("audio ") || rest.starts_with("video ")) {
                return Err("call_sdp_media");
            }
            sections += 1;
        } else if line.starts_with("a=candidate:") || line.starts_with("a=end-of-candidates") {
            return Err("call_sdp_candidate");
        } else if let Some(rest) = line.strip_prefix("a=fingerprint:") {
            let Some(value) = rest.strip_prefix("sha-256 ") else { return Err("call_fingerprint") };
            if !value.eq_ignore_ascii_case(fp) {
                return Err("call_fingerprint");
            }
            fingerprints += 1;
        }
    }
    if sections == 0 || sections > 2 {
        return Err("call_sdp_media");
    }
    if fingerprints == 0 {
        return Err("call_fingerprint");
    }
    Ok(())
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || o[0] == 0
        || o[0] >= 240
        || (o[0] == 100 && (64..128).contains(&o[1]))
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || (o[0] == 192 && o[1] == 0 && o[2] == 0))
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let v4 = |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    // An address that carries an IPv4 address is judged by that IPv4 address: ::ffff:a.b.c.d (mapped), ::a.b.c.d
    // (compatible), 64:ff9b::/96 (NAT64) and 2002::/16 (6to4). The NAT64 local-use prefix 64:ff9b:1::/48 is refused.
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return public_v4(mapped);
    }
    if s[..5] == [0; 5] && s[5] == 0 && !(s[6] == 0 && s[7] <= 1) {
        return public_v4(v4(s[6], s[7]));
    }
    if s[0] == 0x64 && s[1] == 0xff9b {
        return s[2..6] == [0; 4] && public_v4(v4(s[6], s[7]));
    }
    if s[0] == 0x2002 {
        return public_v4(v4(s[1], s[2]));
    }
    !(ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80 || (s[0] & 0xffc0) == 0xfec0)
}

/// A candidate may leave the device only when it is a UDP candidate of type host or srflx with a publicly routable
/// address (or an mDNS name). LAN addresses, loopback, link-local and relay candidates never travel: WebView2 lifts the
/// browser's mDNS hiding while the microphone is in use, so the filter is enforced here and in the window.
pub fn valid_candidate(cand: &str) -> bool {
    if cand.is_empty() || cand.len() > MAX_CANDIDATE || cand.contains(['\r', '\n', '\0']) {
        return false;
    }
    let parts: Vec<&str> = cand.split(' ').collect();
    if parts.len() < 8 || !parts[0].starts_with("candidate:") || !parts[0][10..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/') {
        return false;
    }
    if parts[2] != "udp" || parts[6] != "typ" || !matches!(parts[7], "host" | "srflx") {
        return false;
    }
    if parts[1].parse::<u8>().is_err() || parts[3].parse::<u32>().is_err() || parts[5].parse::<u16>().is_err() {
        return false;
    }
    match parts[4].parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => public_v4(ip),
        Ok(IpAddr::V6(ip)) => public_v6(ip),
        // An mDNS name (random uuid under .local) reveals no address; it is only valid for a host candidate.
        Err(_) => parts[7] == "host" && parts[4].len() <= 64 && parts[4].ends_with(".local") && parts[4].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.'),
    }
}

pub fn valid_end_reason(why: &str) -> bool {
    matches!(why, "hangup" | "decline" | "busy" | "cancel" | "failed")
}

/// Everything checked on a payload before it is sent and again after it is received.
pub fn parse_call_payload(text: &str) -> Result<CallBody, &'static str> {
    // Whatever is accepted here must also be sealable and fit one frame.
    if !crate::dm_p2p_proto::valid_call_body(text) {
        return Err("call_body");
    }
    let body: CallBody = serde_json::from_str(text).map_err(|_| "call_payload")?;
    if !valid_message_id(body.call_id()) {
        return Err("call_id");
    }
    match &body {
        CallBody::Offer { media, fp, sdp, .. } => {
            if !matches!(media.as_str(), "audio" | "video") {
                return Err("call_media");
            }
            check_sdp(sdp, fp)?;
        }
        CallBody::Answer { fp, sdp, .. } => check_sdp(sdp, fp)?,
        CallBody::Cand { cand, mid, idx, .. } => {
            if !valid_candidate(cand) {
                return Err("call_candidate");
            }
            if mid.as_deref().is_some_and(|m| m.len() > 16 || !m.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')) || idx.is_some_and(|i| i > 8) {
                return Err("call_candidate");
            }
        }
        CallBody::End { why, .. } => {
            if !valid_end_reason(why) {
                return Err("call_reason");
            }
        }
    }
    Ok(body)
}

/// Who may place a call from here. Only a peer in state "ok" (accepted, not a request, not blocked), and never while
/// anonymous mode is requested: a call is a direct connection that shows both IP addresses.
pub fn call_allowed(pin_state: Option<&str>, anonymous: bool) -> Result<(), &'static str> {
    if anonymous {
        return Err("anonymous_mode");
    }
    match pin_state {
        Some("ok") => Ok(()),
        Some("blocked") => Err("blocked"),
        Some(_) => Err("not_accepted"),
        None => Err("unknown_peer"),
    }
}

/// Incoming signalling is dropped without any answer unless the sender is an accepted peer.
pub fn incoming_allowed(pin_state: Option<&str>, anonymous: bool) -> bool {
    call_allowed(pin_state, anonymous).is_ok()
}

/// Call history line kept in the DM store: direction, time and `missed` or `ended`. No participants beyond the
/// conversation it belongs to, no duration.
pub fn valid_outcome(outcome: &str) -> bool {
    matches!(outcome, "ended" | "missed")
}

/// Whether anonymous mode is requested. Tests set it per thread instead of reading the developer's own setting.
#[cfg(not(test))]
pub fn anonymous_now() -> bool {
    crate::tor_net::anonymous_requested()
}

#[cfg(test)]
thread_local! {
    pub static TEST_ANONYMOUS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub fn anonymous_now() -> bool {
    TEST_ANONYMOUS.with(|flag| flag.get())
}

// ---------------------------------------------------------------------------
// Frame replay guard
// ---------------------------------------------------------------------------

const SEEN_CAP: usize = 512;

/// `true` the first time a call frame id is seen on this device (a frame replayed inside the freshness window is not).
pub fn first_seen(id: &str) -> bool {
    static SEEN: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();
    let Ok(mut seen) = SEEN.get_or_init(|| Mutex::new(VecDeque::new())).lock() else { return false };
    if seen.iter().any(|known| known == id) {
        return false;
    }
    if seen.len() >= SEEN_CAP {
        seen.pop_front();
    }
    seen.push_back(id.to_owned());
    true
}

// ---------------------------------------------------------------------------
// Microphone and camera for the bundled window
// ---------------------------------------------------------------------------

/// WebView2 permission kinds.
pub const KIND_MICROPHONE: i32 = 1;
pub const KIND_CAMERA: i32 = 2;

static MEDIA_OPEN: AtomicBool = AtomicBool::new(false);

/// The window sets this for the length of a call (`dm_call_media`). Outside a call every request is denied.
pub fn set_media_open(open: bool) {
    MEDIA_OPEN.store(open, Ordering::SeqCst);
}

pub fn media_open() -> bool {
    MEDIA_OPEN.load(Ordering::SeqCst)
}

/// The bundled app's own origin (Windows: `http://tauri.localhost`).
pub fn app_origin(uri: &str) -> bool {
    let Some(rest) = uri.strip_prefix("http://").or_else(|| uri.strip_prefix("https://")) else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    host == "tauri.localhost"
}

/// `Some(answer)` for the microphone and camera of the app's own page; `None` for every other kind, which keeps whatever
/// handling it had. Allowed only while a call is open, never saved in the profile.
pub fn media_permission(kind: i32, uri: &str, call_open: bool) -> Option<bool> {
    if kind != KIND_MICROPHONE && kind != KIND_CAMERA {
        return None;
    }
    Some(call_open && app_origin(uri))
}

#[cfg(test)]
mod dm_call_tests {
    use super::*;

    const FP: &str = "AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89";

    fn sdp(extra: &str) -> String {
        format!("v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=fingerprint:sha-256 {FP}\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=fingerprint:sha-256 {FP}\r\n{extra}")
    }

    fn id() -> String {
        "0123456789abcdef0123456789abcdef".into()
    }

    fn offer(sdp: &str) -> String {
        serde_json::json!({ "k": "offer", "c": id(), "media": "audio", "fp": FP, "sdp": sdp }).to_string()
    }

    #[test]
    fn dm_call_payload_roundtrip_and_shape() {
        let text = offer(&sdp(""));
        let parsed = parse_call_payload(&text).unwrap();
        assert!(matches!(&parsed, CallBody::Offer { media, .. } if media == "audio"));
        assert_eq!(parsed.call_id(), id());
        assert_eq!(serde_json::from_str::<CallBody>(&serde_json::to_string(&parsed).unwrap()).unwrap(), parsed);
        let answer = serde_json::json!({ "k": "answer", "c": id(), "fp": FP, "sdp": sdp("") }).to_string();
        assert!(matches!(parse_call_payload(&answer), Ok(CallBody::Answer { .. })));
        let end = serde_json::json!({ "k": "end", "c": id(), "why": "hangup" }).to_string();
        assert!(matches!(parse_call_payload(&end), Ok(CallBody::End { .. })));
        // unknown kind, unknown field, bad id, bad reason, bad media
        assert_eq!(parse_call_payload(r#"{"k":"zap","c":"x"}"#), Err("call_payload"));
        assert_eq!(parse_call_payload(&end.replace("}", ",\"x\":1}")), Err("call_payload"));
        assert_eq!(parse_call_payload(&end.replace(&id(), "short")), Err("call_id"));
        assert_eq!(parse_call_payload(&end.replace("hangup", "boom")), Err("call_reason"));
        assert_eq!(parse_call_payload(&offer(&sdp("")).replace("\"audio\"", "\"screen\"")), Err("call_media"));
        assert_eq!(parse_call_payload("not json"), Err("call_payload"));
    }

    #[test]
    fn dm_call_fingerprint_must_match_the_signalled_one() {
        assert!(valid_fingerprint(FP));
        assert!(!valid_fingerprint(&FP.to_lowercase()));
        assert!(!valid_fingerprint(&FP[..94]));
        let other = FP.replace("AB:", "AC:");
        assert_eq!(check_sdp(&sdp(""), FP), Ok(()));
        // a case difference is the same value, a different value is not
        assert_eq!(check_sdp(&sdp("").replace(FP, &FP.to_lowercase()), FP), Ok(()));
        assert_eq!(check_sdp(&sdp(""), &other), Err("call_fingerprint"));
        // one section carrying another fingerprint, another hash, or none at all
        let mixed = format!("{}a=fingerprint:sha-256 {other}\r\n", sdp(""));
        assert_eq!(check_sdp(&mixed, FP), Err("call_fingerprint"));
        let sha1 = sdp("").replace("sha-256", "sha-1");
        assert_eq!(check_sdp(&sha1, FP), Err("call_fingerprint"));
        let none = "v=0\r\ns=-\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";
        assert_eq!(check_sdp(none, FP), Err("call_fingerprint"));
        assert_eq!(check_sdp(&sdp(""), "nope"), Err("call_fingerprint"));
    }

    #[test]
    fn dm_call_sdp_is_media_only_without_candidates() {
        let with_video = sdp(&format!("m=video 9 UDP/TLS/RTP/SAVPF 96\r\na=fingerprint:sha-256 {FP}\r\n"));
        assert_eq!(check_sdp(&with_video, FP), Ok(()));
        assert_eq!(check_sdp(&sdp("m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n"), FP), Err("call_sdp_media"));
        assert_eq!(check_sdp(&sdp("a=candidate:1 1 udp 1 8.8.8.8 9 typ srflx\r\n"), FP), Err("call_sdp_candidate"));
        assert_eq!(check_sdp(&sdp("a=end-of-candidates\r\n"), FP), Err("call_sdp_candidate"));
        assert_eq!(check_sdp("o=- 1 2 IN IP4 0.0.0.0\r\n", FP), Err("call_sdp"));
        assert_eq!(check_sdp(&format!("{}{}", sdp(""), "a=x\r\n".repeat(MAX_SDP)), FP), Err("call_sdp"));
        let three = format!("{0}m=video 9 x\r\nm=audio 9 x\r\n", sdp(""));
        assert_eq!(check_sdp(&three, FP), Err("call_sdp_media"));
    }

    #[test]
    fn dm_call_candidates_never_expose_a_lan_address() {
        for ok in [
            "candidate:842163049 1 udp 1677729535 8.8.8.8 46154 typ srflx raddr 0.0.0.0 rport 0 generation 0",
            "candidate:1 1 udp 2113937151 93.184.216.34 5000 typ host generation 0",
            "candidate:2 1 udp 2113937151 2001:db8::1 5000 typ host",
            "candidate:3 1 udp 2113937151 5a3c1f9e-aaaa-bbbb-cccc-0123456789ab.local 5000 typ host",
        ] {
            assert!(valid_candidate(ok), "{ok}");
        }
        for bad in [
            "candidate:1 1 udp 1 192.168.1.4 5000 typ host",
            "candidate:1 1 udp 1 10.0.0.2 5000 typ host",
            "candidate:1 1 udp 1 172.16.0.9 5000 typ host",
            "candidate:1 1 udp 1 100.64.1.1 5000 typ host",
            "candidate:1 1 udp 1 169.254.1.1 5000 typ host",
            "candidate:1 1 udp 1 127.0.0.1 5000 typ host",
            "candidate:1 1 udp 1 fe80::1 5000 typ host",
            "candidate:1 1 udp 1 fd00::1 5000 typ host",
            "candidate:1 1 udp 1 ::1 5000 typ host",
            "candidate:1 1 tcp 1 8.8.8.8 9 typ host tcptype passive",
            "candidate:1 1 udp 1 8.8.8.8 9 typ relay raddr 1.1.1.1 rport 9",
            "candidate:1 1 udp 1 8.8.8.8 9 typ prflx",
            "candidate:1 1 udp 1 evil.example.com 9 typ host",
            "candidate:1 1 udp 1 x.local 9 typ srflx",
            "a=candidate:1 1 udp 1 8.8.8.8 9 typ host",
            "candidate:1 1 udp 1 8.8.8.8 notaport typ host",
            "",
        ] {
            assert!(!valid_candidate(bad), "{bad}");
        }
        assert!(!valid_candidate(&format!("candidate:1 1 udp 1 8.8.8.8 9 typ host {}", "x".repeat(MAX_CANDIDATE))));
        let cand = |c: &str| serde_json::json!({ "k": "cand", "c": id(), "cand": c, "mid": "0", "idx": 0 }).to_string();
        assert!(parse_call_payload(&cand("candidate:1 1 udp 1 8.8.8.8 9 typ srflx")).is_ok());
        assert_eq!(parse_call_payload(&cand("candidate:1 1 udp 1 192.168.0.2 9 typ host")), Err("call_candidate"));
    }

    #[test]
    fn dm_call_gate_accepts_only_ok_state() {
        assert_eq!(call_allowed(Some("ok"), false), Ok(()));
        assert_eq!(call_allowed(Some("request"), false), Err("not_accepted"));
        assert_eq!(call_allowed(Some("blocked"), false), Err("blocked"));
        assert_eq!(call_allowed(Some("anything"), false), Err("not_accepted"));
        assert_eq!(call_allowed(None, false), Err("unknown_peer"));
        assert!(incoming_allowed(Some("ok"), false));
        assert!(!incoming_allowed(Some("request"), false));
        assert!(!incoming_allowed(Some("blocked"), false));
        assert!(!incoming_allowed(None, false));
    }

    #[test]
    fn dm_call_is_refused_in_anonymous_mode() {
        assert_eq!(call_allowed(Some("ok"), true), Err("anonymous_mode"));
        assert!(!incoming_allowed(Some("ok"), true));
        // the refusal wins over every other state
        assert_eq!(call_allowed(None, true), Err("anonymous_mode"));
        assert_eq!(call_allowed(Some("blocked"), true), Err("anonymous_mode"));
    }

    #[test]
    fn dm_call_history_outcomes_are_only_missed_or_ended() {
        assert!(valid_outcome("ended") && valid_outcome("missed"));
        assert!(!valid_outcome("declined") && !valid_outcome("") && !valid_outcome("ended 00:12"));
    }

    #[test]
    fn dm_call_frame_ids_are_seen_once() {
        let id = format!("{:032x}", 0xfeed_u64 + std::process::id() as u64);
        assert!(first_seen(&id));
        assert!(!first_seen(&id));
        assert!(first_seen(&format!("{id}x")));
    }

    #[test]
    fn dm_call_microphone_and_camera_only_for_the_app_during_a_call() {
        assert_eq!(media_permission(KIND_MICROPHONE, "http://tauri.localhost/index.html", true), Some(true));
        assert_eq!(media_permission(KIND_CAMERA, "https://tauri.localhost/", true), Some(true));
        // outside a call, from another origin, or look-alike hosts: denied
        assert_eq!(media_permission(KIND_MICROPHONE, "http://tauri.localhost/", false), Some(false));
        for uri in ["https://hub.jkamma.com/", "http://tauri.localhost.evil.example/", "http://evil.example/tauri.localhost", "about:blank", "file:///x", ""] {
            assert_eq!(media_permission(KIND_CAMERA, uri, true), Some(false), "{uri}");
        }
        // every other kind is none of this module's business
        for kind in [0, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, -1] {
            assert_eq!(media_permission(kind, "http://tauri.localhost/", true), None, "{kind}");
        }
        set_media_open(false);
        assert!(!media_open());
    }
}
