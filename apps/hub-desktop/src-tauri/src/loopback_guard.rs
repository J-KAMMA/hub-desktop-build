//! Request filter for the app's 127.0.0.1 HTTP listeners (2026-12-04). A page in a browser tab, or any
//! site in the user's normal browser, must not be able to drive a local listener, including by DNS rebinding.
//! The Hub web pairing page is the one cross-origin caller, and only from an origin the user's Hub is known by.

pub fn host_is_loopback(host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    let name = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((inner, tail)) if tail.is_empty() || (tail.starts_with(':') && tail[1..].chars().all(|c| c.is_ascii_digit()) && tail.len() > 1) => format!("[{inner}]"),
            _ => return false,
        }
    } else {
        match host.rsplit_once(':') {
            Some((name, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => name.to_owned(),
            Some(_) => return false,
            None => host,
        }
    };
    matches!(name.as_str(), "127.0.0.1" | "localhost" | "[::1]")
}

/// `Host` must name the loopback listener (a rebound name fails), and a request that carries `Origin` must
/// come from an allowed origin. A missing `Host` is refused: every browser and HTTP/1.1 client sends one.
pub fn request_allowed(host: Option<&str>, origin: Option<&str>, allowed_origins: &[&str]) -> bool {
    host.is_some_and(host_is_loopback) && origin.is_none_or(|origin| allowed_origins.contains(&origin))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_names_are_the_listener() {
        for host in ["127.0.0.1:1430", "localhost:8788", "LOCALHOST:80", "127.0.0.1", "[::1]:9", "[::1]"] {
            assert!(host_is_loopback(host), "{host}");
        }
        for host in ["", "evil.example", "evil.example:1430", "127.0.0.1.evil.example:1430", "127.0.0.1@evil.example", "localhost.evil.example", "127.0.0.2:1", "0.0.0.0:1", "[::1]x", "127.0.0.1:", "127.0.0.1:abc", "[::1]:", "[::2]:1", "localhost:1:2"] {
            assert!(!host_is_loopback(host), "{host}");
        }
    }

    #[test]
    fn rebinding_and_foreign_origins_are_refused() {
        let hub = ["https://hub.jkamma.com", "http://localhost:3020"];
        assert!(request_allowed(Some("127.0.0.1:1430"), None, &hub));
        assert!(request_allowed(Some("127.0.0.1:1430"), Some("https://hub.jkamma.com"), &hub));
        assert!(!request_allowed(Some("127.0.0.1:1430"), Some("https://evil.example"), &hub));
        assert!(!request_allowed(Some("rebind.evil.example:1430"), None, &hub));
        assert!(!request_allowed(Some("rebind.evil.example:1430"), Some("https://hub.jkamma.com"), &hub));
        assert!(!request_allowed(None, None, &hub));
        assert!(!request_allowed(Some("127.0.0.1:1430"), Some("null"), &hub));
    }
}
