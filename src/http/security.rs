//! Shared HTTP, dev-tooling, static-file, and redirect security helpers (H-01..H-31).

use std::path::{Component, Path, PathBuf};

use crate::http::request::Request;

pub const MIN_SECRET_LEN: usize = 32;

pub fn require_secret(secret: &str) -> Result<(), String> {
    if secret.len() < MIN_SECRET_LEN {
        return Err(format!(
            "Weak secret: expected at least {} bytes, got {}",
            MIN_SECRET_LEN,
            secret.len()
        ));
    }
    Ok(())
}

pub fn host_without_port(host: &str) -> &str {
    let h = host.trim();
    if h.starts_with('[') {
        if let Some(close) = h.find(']') {
            return &h[..=close];
        }
        return h;
    }
    if let Some(colon) = h.rfind(':') {
        if !h[..colon].contains(':') {
            return &h[..colon];
        }
    }
    h
}

pub fn is_loopback_ip(ip: &str) -> bool {
    let trimmed = ip.trim();
    trimmed == "127.0.0.1"
        || trimmed == "::1"
        || trimmed == "[::1]"
        || trimmed == "::ffff:127.0.0.1"
        || trimmed.starts_with("127.")
}

pub fn is_loopback_host(host: &str) -> bool {
    let h = host_without_port(host);
    if h.is_empty() {
        return false;
    }
    let lower = h.to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || h == "127.0.0.1"
        || h == "[::1]"
        || h == "::1"
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevRefusal {
    NotLoopbackPeer,
    Proxied,
    ForeignHost,
    CrossSite,
}

/// Gate protecting Studio, HMR, and dev quick-login (H-01):
/// - Real socket peer must be loopback
/// - No proxy forwarding headers (`X-Forwarded-For`, `X-Real-IP`, `Forwarded`, `X-Forwarded-Host`)
/// - `Host` header (when present) must be loopback (DNS rebinding defense)
/// - `Sec-Fetch-Site` must not be `cross-site`
/// - `Origin` (when present) must be a loopback origin (never `null` or foreign site)
pub fn dev_request_refusal(req: &Request) -> Option<DevRefusal> {
    if !is_loopback_ip(&req.remote_addr) {
        return Some(DevRefusal::NotLoopbackPeer);
    }
    for h in ["x-forwarded-for", "x-real-ip", "forwarded", "x-forwarded-host", "x-forwarded-proto", "x-forwarded-server", "via", "cf-connecting-ip", "true-client-ip"] {
        if req.header(h).is_some() {
            return Some(DevRefusal::Proxied);
        }
    }
    if let Some(host) = req.header("host") {
        if !is_loopback_host(host) {
            return Some(DevRefusal::ForeignHost);
        }
    }
    if let Some(sfs) = req.header("sec-fetch-site") {
        if sfs.trim().eq_ignore_ascii_case("cross-site") {
            return Some(DevRefusal::CrossSite);
        }
    }
    if let Some(origin) = req.header("origin") {
        let o = origin.trim();
        if o.eq_ignore_ascii_case("null") {
            return Some(DevRefusal::CrossSite);
        }
        let Some(pos) = o.find("://") else {
            return Some(DevRefusal::CrossSite);
        };
        let host_part = o[pos + 3..].split('/').next().unwrap_or("");
        if !is_loopback_host(host_part) {
            return Some(DevRefusal::CrossSite);
        }
    }
    None
}

pub fn is_dev_request_allowed(req: &Request) -> bool {
    dev_request_refusal(req).is_none()
}

/// Header value validation rejecting CR, LF, and NUL (H-08).
pub fn is_safe_header_value(val: &str) -> bool {
    !val.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0))
}

/// RFC 7230 header/cookie token name check.
pub fn is_token(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
                )
        })
}

/// Local same-origin redirect check (H-09): starts with single `/`, not `//` or `/\`, no backslashes or control chars.
pub fn is_local_redirect(location: &str) -> bool {
    if !location.starts_with('/') {
        return false;
    }
    if location.starts_with("//") || location.starts_with("/\\") {
        return false;
    }
    !location
        .bytes()
        .any(|b| b < 0x20 || b == 0x7f || b == b'\\')
}

/// Resolves client IP from `X-Forwarded-For` right-to-left ONLY when `peer` is a configured trusted proxy (H-12).
pub fn client_ip_from_forwarded<'a>(peer: &'a str, xff: Option<&'a str>, trusted_proxies: &[String]) -> &'a str {
    if !is_trusted_proxy(peer, trusted_proxies) {
        return peer;
    }
    let Some(list) = xff else { return peer };
    for part in list.rsplit(',') {
        let ip = part.trim();
        if !ip.is_empty() && !is_trusted_proxy(ip, trusted_proxies) {
            return ip;
        }
    }
    peer
}

pub fn is_trusted_proxy(ip: &str, trusted: &[String]) -> bool {
    for t in trusted {
        if t == ip {
            return true;
        }
        if (t.ends_with('.') || t.ends_with(':')) && ip.starts_with(t.as_str()) {
            return true;
        }
    }
    false
}

/// Sanitizes a static URL path against traversal (`..`, `%2e%2e`, double-encoding, `\`, NUL) and dotfiles
/// except `.well-known` (H-10).
pub fn sanitize_static_rel_path(raw_path: &str) -> Option<PathBuf> {
    if raw_path.contains('\0') || raw_path.contains('\\') {
        return None;
    }
    // Reject any encoded traversal sequences before or after decoding
    let lower = raw_path.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") || lower.contains("%00") {
        return None;
    }
    let decoded = percent_decode(raw_path)?;
    if decoded.contains('\0') || decoded.contains('\\') || decoded.contains("..") {
        return None;
    }
    let stripped = decoded.trim_start_matches('/');
    let mut out = PathBuf::new();
    for seg in stripped.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." {
            return None;
        }
        // Hide dotfiles except `.well-known` (H-10)
        if seg.starts_with('.') && seg != ".well-known" {
            return None;
        }
        out.push(seg);
    }
    if out.components().any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_))) {
        return None;
    }
    Some(out)
}

/// Ensures `target` resolves inside `root` after resolving symlinks (H-10 / H-30).
/// For non-existent target files, walks up to the nearest existing ancestor and verifies it is inside `root`.
pub fn path_within_root(root: &Path, target: &Path) -> bool {
    let Ok(real_root) = std::fs::canonicalize(root) else {
        return false;
    };
    if let Ok(real_target) = std::fs::canonicalize(target) {
        return real_target.starts_with(&real_root);
    }
    // Check nearest existing ancestor for writes to new files
    let mut cur = target;
    while let Some(parent) = cur.parent() {
        if parent.exists() {
            return match std::fs::canonicalize(parent) {
                Ok(real_p) => real_p.starts_with(&real_root),
                Err(_) => false,
            };
        }
        cur = parent;
    }
    false
}

pub fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let h1 = (bytes[i + 1] as char).to_digit(16)?;
            let h2 = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((h1 << 4) | h2) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub fn percent_encode_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for &b in seg.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_hosts_redirects_proxies_and_static_paths() {
        assert!(is_loopback_host("localhost:8080"));
        assert!(is_loopback_host("sub.localhost:3000"));
        assert!(is_loopback_host("[::1]:8080"));
        assert!(!is_loopback_host("127.0.0.1.evil.test"));

        assert!(is_local_redirect("/dashboard?tab=1"));
        assert!(!is_local_redirect("//evil.test/x"));
        assert!(!is_local_redirect("/\\evil.test"));
        assert!(!is_local_redirect("https://evil.test"));
        assert!(!is_local_redirect("/a\r\nSet-Cookie: x=1"));

        let trusted = vec!["127.0.0.1".to_string(), "10.0.".to_string()];
        assert_eq!(
            client_ip_from_forwarded("127.0.0.1", Some("203.0.113.9, 10.0.0.2"), &trusted),
            "203.0.113.9"
        );
        assert_eq!(
            client_ip_from_forwarded("198.51.100.1", Some("203.0.113.9"), &trusted),
            "198.51.100.1"
        );

        assert!(sanitize_static_rel_path("/style.css").is_some());
        assert!(sanitize_static_rel_path("/.well-known/security.txt").is_some());
        assert!(sanitize_static_rel_path("/.env").is_none());
        assert!(sanitize_static_rel_path("/%2e%2e/.env").is_none());
        assert!(sanitize_static_rel_path("/../secret").is_none());
    }
}
