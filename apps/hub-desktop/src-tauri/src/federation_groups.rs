//! 他のハブのコミュニティ（ActivityPub の Group）への参加・退出・書き込み・取り下げ。
//! 宛先は固定の `/api/client/federation/groups` だけ。窓から来る文字列は、形を絞った handle・本文・識別子に限る。
//! 相手の解決（WebFinger）と Follow / 投稿の配送はハブと連合サービスが行い、ここは Web と同じ関数に着く口へ渡すだけ。
//! 持ち主のハブが受け入れる（Accept）まで書き込めず、書いた発言も持ち主が Announce するまでは表示されない（ハブ側が決める）。

use serde_json::{json, Value};

type Request = (reqwest::Method, String, Value);

const INVALID: &str = "指定が正しくありません";
const HANDLE: &str = "コミュニティは 名前@ホスト の形で入力してください";
const FIXED: &str = "固定の入力項目を使ってください";

pub fn is_action(action: &str) -> bool {
    matches!(action, "join_remote_community" | "leave_remote_community" | "remote_community_post" | "remote_community_post_delete" | "community_remote_participation_set" | "community_remote_held_decide")
}

/// 保留中の書き込みの識別子（相手のハブの object URL）。https・2048字以内・認証情報なし・空白と制御文字なし。
fn object_url(raw: Option<&str>) -> Result<String, String> {
    let url = raw.ok_or(INVALID)?;
    let rest = url.strip_prefix("https://").ok_or(INVALID)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let valid = url.len() <= 2048
        && !authority.is_empty()
        && !authority.contains('@')
        && url.chars().all(|c| c.is_ascii() && !c.is_ascii_control() && c != ' ' && c != '\\');
    if valid { Ok(url.to_owned()) } else { Err(INVALID.to_owned()) }
}

fn segment(raw: Option<&str>) -> Result<String, String> {
    let id = raw.unwrap_or("").trim();
    if !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        Ok(id.to_owned())
    } else {
        Err(INVALID.to_owned())
    }
}

fn group_handle(options: Option<&Value>) -> Result<String, String> {
    let raw = options.and_then(|v| v.get("handle")).and_then(Value::as_str).map(str::trim).ok_or(HANDLE)?;
    let handle = raw.strip_prefix(['!', '@']).unwrap_or(raw);
    let valid = handle.len() <= 320
        && handle.split_once('@').is_some_and(|(name, host)| {
            !host.contains('@')
                && (1..=64).contains(&name.len())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
                && (3..=255).contains(&host.len())
                && host.contains('.')
                && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
                && !host.starts_with(['.', '-', ':'])
        });
    if valid { Ok(handle.to_owned()) } else { Err(HANDLE.to_owned()) }
}

pub fn action(
    action: &str,
    target: Option<&str>,
    text: Option<&str>,
    request_id: Option<&str>,
    options: Option<&Value>,
) -> Result<Request, String> {
    if request_id.is_some() { return Err(FIXED.to_owned()); }
    match action {
        "join_remote_community" => {
            if target.is_some() || text.is_some() { return Err(FIXED.to_owned()); }
            Ok((reqwest::Method::POST, "/api/client/federation/groups".to_owned(), json!({ "handle": group_handle(options)? })))
        }
        "leave_remote_community" => {
            if text.is_some() || options.is_some() { return Err(FIXED.to_owned()); }
            Ok((reqwest::Method::DELETE, format!("/api/client/federation/groups/{}", segment(target)?), json!({})))
        }
        "remote_community_post" => {
            let community = segment(target)?;
            let body = text.map(str::trim).unwrap_or("");
            let title = options.and_then(|v| v.get("title")).and_then(Value::as_str).map(str::trim).unwrap_or("");
            if (body.is_empty() && title.is_empty()) || body.chars().count() > 1900 || title.chars().count() > 100 {
                return Err("投稿内容を確認してください（本文1900字・題名100字まで）".to_owned());
            }
            let reply = match options.and_then(|v| v.get("replyToItemId")).filter(|v| !v.is_null()) {
                Some(value) => Some(segment(value.as_str())?),
                None => None,
            };
            Ok((
                reqwest::Method::POST,
                format!("/api/client/federation/groups/{community}/posts"),
                json!({ "body": body, "title": title, "replyToItemId": reply }),
            ))
        }
        // 持ち主・モデレーターが「他のハブからの参加」をオン/オフする。送るのは真偽1つだけ。権限はハブが検べる。
        "community_remote_participation_set" => {
            if text.is_some() { return Err(FIXED.to_owned()); }
            let map = options.and_then(Value::as_object).ok_or(INVALID)?;
            if map.len() != 1 { return Err(INVALID.to_owned()); }
            let enabled = map.get("enabled").and_then(Value::as_bool).ok_or(INVALID)?;
            Ok((reqwest::Method::PUT, format!("/api/client/communities/{}/remote", segment(target)?), json!({ "enabled": enabled })))
        }
        // モデレーターが保留中の外部メンバーの書き込みを公開（release）か破棄（discard）する。送るのは objectUrl と decision だけ。
        "community_remote_held_decide" => {
            if text.is_some() { return Err(FIXED.to_owned()); }
            let community = segment(target)?;
            let map = options.and_then(Value::as_object).ok_or(INVALID)?;
            let url = object_url(map.get("objectUrl").and_then(Value::as_str))?;
            let decision = match map.get("decision").and_then(Value::as_str) {
                Some("release") => "release",
                Some("discard") => "discard",
                _ => return Err(INVALID.to_owned()),
            };
            Ok((reqwest::Method::POST, format!("/api/client/communities/{community}/remote/held"), json!({ "objectUrl": url, "decision": decision })))
        }
        "remote_community_post_delete" => {
            if text.is_some() { return Err(FIXED.to_owned()); }
            let item = segment(options.and_then(|v| v.get("itemId")).and_then(Value::as_str))?;
            Ok((reqwest::Method::DELETE, format!("/api/client/federation/groups/{}/posts/{item}", segment(target)?), json!({})))
        }
        _ => Err(INVALID.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_sends_only_a_shape_checked_handle_to_a_fixed_path() {
        let options = json!({ "handle": "!general@hub.example.org" });
        let (method, path, body) = action("join_remote_community", None, None, None, Some(&options)).unwrap();
        assert_eq!((method, path.as_str()), (reqwest::Method::POST, "/api/client/federation/groups"));
        assert_eq!(body, json!({ "handle": "general@hub.example.org" }));
        for bad in ["general", "a@b", "a@b@c.d", "a/b@c.d", "a@c.d/x", "a@.c.d", "a@c.d?x=1", ""] {
            assert!(action("join_remote_community", None, None, None, Some(&json!({ "handle": bad }))).is_err(), "{bad}");
        }
        assert!(action("join_remote_community", None, None, None, None).is_err());
        assert!(action("join_remote_community", Some("x"), None, None, Some(&options)).is_err());
        assert!(action("join_remote_community", None, Some("x"), None, Some(&options)).is_err());
    }

    #[test]
    fn reads_use_fixed_viewer_aware_paths() {
        assert_eq!(super::super::client_path("remote_communities"), Some("/api/client/federation/groups"));
        let (template, viewer) = super::super::detail_path("remote_community").unwrap();
        assert!(viewer);
        assert_eq!(super::super::fill_path(template, &["rc-1".into()]).unwrap(), "/api/client/federation/groups/rc-1");
        assert!(super::super::fill_path(template, &["../admin".into()]).is_err());
        assert!(super::super::fill_path(template, &[]).is_err());
    }

    #[test]
    fn participation_toggle_sends_one_boolean_to_a_fixed_path() {
        let (method, path, body) = action("community_remote_participation_set", Some("c-1"), None, None, Some(&json!({ "enabled": true }))).unwrap();
        assert_eq!((method, path.as_str()), (reqwest::Method::PUT, "/api/client/communities/c-1/remote"));
        assert_eq!(body, json!({ "enabled": true }));
        for bad in [json!({ "enabled": "yes" }), json!({}), json!({ "enabled": true, "x": 1 })] {
            assert!(action("community_remote_participation_set", Some("c-1"), None, None, Some(&bad)).is_err());
        }
        assert!(action("community_remote_participation_set", Some("../x"), None, None, Some(&json!({ "enabled": true }))).is_err());
        assert!(action("community_remote_participation_set", Some("c-1"), None, None, None).is_err());
        let (template, viewer) = super::super::detail_path("community_remote_participation").unwrap();
        assert!(viewer);
        assert_eq!(super::super::fill_path(template, &["c-1".into()]).unwrap(), "/api/client/communities/c-1/remote");
    }

    #[test]
    fn held_decision_builds_its_own_body_from_a_checked_url_and_an_exact_decision() {
        let good = json!({ "objectUrl": "https://b.example/o/1?x=1", "decision": "release", "extra": "ignored", "body": "no" });
        let (method, path, body) = action("community_remote_held_decide", Some("c-1"), None, None, Some(&good)).unwrap();
        assert_eq!((method, path.as_str()), (reqwest::Method::POST, "/api/client/communities/c-1/remote/held"));
        assert_eq!(body, json!({ "objectUrl": "https://b.example/o/1?x=1", "decision": "release" }));
        let (_, _, discard) = action("community_remote_held_decide", Some("c-1"), None, None, Some(&json!({ "objectUrl": "https://b.example/o/1", "decision": "discard" }))).unwrap();
        assert_eq!(discard["decision"], "discard");
        for decision in [json!("Release"), json!("delete"), json!(""), json!(true), Value::Null] {
            assert!(action("community_remote_held_decide", Some("c-1"), None, None, Some(&json!({ "objectUrl": "https://b.example/o/1", "decision": decision }))).is_err());
        }
        assert!(action("community_remote_held_decide", Some("c-1"), None, None, Some(&json!({ "objectUrl": "https://b.example/o/1" }))).is_err());
        let long = format!("https://b.example/{}", "x".repeat(2048));
        for bad in ["http://b.example/o/1", "ftp://b.example/o", "https://user:pw@b.example/o", "https://b.example@evil.example/o", "https:///o", "https://b.example/o 1", "https://b.example/o\n1", "javascript:alert(1)", "", long.as_str()] {
            assert!(action("community_remote_held_decide", Some("c-1"), None, None, Some(&json!({ "objectUrl": bad, "decision": "release" }))).is_err(), "{bad}");
        }
        assert!(action("community_remote_held_decide", Some("c-1"), None, None, Some(&json!({ "objectUrl": 5, "decision": "release" }))).is_err());
        for target in [None, Some(""), Some("../x"), Some("a/b")] {
            assert!(action("community_remote_held_decide", target, None, None, Some(&good)).is_err());
        }
        assert!(action("community_remote_held_decide", Some("c-1"), Some("x"), None, Some(&good)).is_err());
        assert!(action("community_remote_held_decide", Some("c-1"), None, None, None).is_err());
        let (template, viewer) = super::super::detail_path("community_remote_held").unwrap();
        assert!(viewer);
        assert_eq!(super::super::fill_path(template, &["c-1".into()]).unwrap(), "/api/client/communities/c-1/remote/held");
    }

    #[test]
    fn leave_and_withdraw_accept_identifiers_only() {
        let (method, path, _) = action("leave_remote_community", Some("rc-1"), None, None, None).unwrap();
        assert_eq!((method, path.as_str()), (reqwest::Method::DELETE, "/api/client/federation/groups/rc-1"));
        for bad in ["", "../x", "a/b", "a?b", "a#b", "a b"] {
            assert!(action("leave_remote_community", Some(bad), None, None, None).is_err(), "{bad}");
        }
        let options = json!({ "itemId": "it_9" });
        let (_, path, _) = action("remote_community_post_delete", Some("rc-1"), None, None, Some(&options)).unwrap();
        assert_eq!(path, "/api/client/federation/groups/rc-1/posts/it_9");
        assert!(action("remote_community_post_delete", Some("rc-1"), None, None, Some(&json!({ "itemId": "../x" }))).is_err());
        assert!(action("remote_community_post_delete", Some("rc-1"), None, None, None).is_err());
    }

    #[test]
    fn post_limits_text_and_reply_target() {
        let options = json!({ "title": "題", "replyToItemId": "it1" });
        let (method, path, body) = action("remote_community_post", Some("rc-1"), Some(" こんにちは "), None, Some(&options)).unwrap();
        assert_eq!((method, path.as_str()), (reqwest::Method::POST, "/api/client/federation/groups/rc-1/posts"));
        assert_eq!(body, json!({ "body": "こんにちは", "title": "題", "replyToItemId": "it1" }));
        assert!(action("remote_community_post", Some("rc-1"), Some(""), None, None).is_err());
        assert!(action("remote_community_post", Some("rc-1"), Some(&"あ".repeat(1901)), None, None).is_err());
        assert!(action("remote_community_post", Some("rc-1"), Some(&"あ".repeat(1900)), None, None).is_ok());
        assert!(action("remote_community_post", Some("rc-1"), Some("x"), None, Some(&json!({ "replyToItemId": "a/b" }))).is_err());
        assert!(action("remote_community_post", Some("rc-1"), Some("x"), Some("req"), None).is_err());
        assert!(action("unknown", None, None, None, None).is_err());
    }
}
