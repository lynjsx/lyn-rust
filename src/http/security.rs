//! Shared HTTP, dev-tooling, static-file, and redirect security helpers (H-01..H-31).

use std::net::IpAddr;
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
    dev_request_refusal_as(req, &[])
}

/// As `dev_request_refusal`, for a computer that has other names than localhost too.
pub fn dev_request_refusal_as(req: &Request, names: &[String]) -> Option<DevRefusal> {
    let here = |host: &str| is_loopback_host(host) || names.iter().any(|n| n.eq_ignore_ascii_case(host_without_port(host)));
    if !is_loopback_ip(&req.remote_addr) {
        return Some(DevRefusal::NotLoopbackPeer);
    }
    for h in ["x-forwarded-for", "x-real-ip", "forwarded", "x-forwarded-host", "x-forwarded-proto", "x-forwarded-server", "via", "cf-connecting-ip", "true-client-ip"] {
        if req.header(h).is_some() {
            return Some(DevRefusal::Proxied);
        }
    }
    if let Some(host) = req.header("host") {
        if !here(host) {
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
        if !here(host_part) {
            return Some(DevRefusal::CrossSite);
        }
    }
    None
}

/// Whether the `Origin` of a request, if it says one, is the address it was sent to: scheme, name and port. (`null`, as a
/// sandboxed frame or a file sends it, is nobody's.)
pub(crate) fn is_own_origin(req: &Request) -> bool {
    let Some(origin) = req.header("origin").map(|o| o.trim().to_ascii_lowercase()) else { return true };
    let Some((scheme, host)) = origin.split_once("://") else { return false };
    let usual = if scheme == "https" { ":443" } else { ":80" };
    let with_port = |h: &str| {
        let has = h.rsplit_once(':').is_some_and(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) && !h.ends_with(']');
        if has { h.to_string() } else { format!("{}{}", h, usual) }
    };
    let here = req.header("host").map(|h| h.trim().to_ascii_lowercase()).unwrap_or_default();
    !host.is_empty() && !here.is_empty() && with_port(host) == with_port(&here)
}

pub fn is_dev_request_allowed(req: &Request) -> bool {
    dev_request_refusal(req).is_none()
}

pub fn is_dev_request_allowed_as(req: &Request, names: &[String]) -> bool {
    dev_request_refusal_as(req, names).is_none()
}

/// The names of a list such as `LYN_STUDIO_HOSTS=my-app.test,app.lan`, without their ports.
pub fn host_names(list: &str) -> Vec<String> {
    list.split(',').map(|h| host_without_port(h.trim()).to_ascii_lowercase()).filter(|h| !h.is_empty()).collect()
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
        if in_range(ip, t) {
            return true;
        }
    }
    false
}

fn address(s: &str) -> Option<IpAddr> {
    let a: IpAddr = s.trim().trim_matches(['[', ']']).parse().ok()?;
    Some(a.to_canonical()) // (::ffff:10.0.0.1 is 10.0.0.1)
}

/// Whether `ip` is in a range like `10.0.0.0/8` or `fd00::/8`.
fn in_range(ip: &str, range: &str) -> bool {
    let Some((net, bits)) = range.split_once('/') else {
        return match (address(ip), address(range)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
    };
    let (Some(a), Some(n), Ok(bits)) = (address(ip), address(net), bits.parse::<u32>()) else { return false };
    match (a, n) {
        (IpAddr::V4(a), IpAddr::V4(n)) if bits <= 32 => bits == 0 || (u32::from(a) ^ u32::from(n)) >> (32 - bits) == 0,
        (IpAddr::V6(a), IpAddr::V6(n)) if bits <= 128 => bits == 0 || (u128::from(a) ^ u128::from(n)) >> (128 - bits) == 0,
        _ => false,
    }
}

/// `LYN_TRUSTED_PROXIES`: addresses and ranges, separated by commas. A list that can't be read is an error, as rate limits
/// would count all visitors as one.
pub fn trusted_proxies(list: &str) -> Result<Vec<String>, String> {
    let list: Vec<String> = list.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    for p in &list {
        let (net, bits) = p.split_once('/').map_or((p.as_str(), None), |(n, b)| (n, Some(b)));
        let most = match address(net) {
            Some(IpAddr::V4(_)) => 32,
            Some(IpAddr::V6(_)) => 128,
            None => return Err(format!("LYN_TRUSTED_PROXIES: {:?} is no address, and no range like 10.0.0.0/8", p)),
        };
        if bits.is_some_and(|b| b.parse::<u32>().map_or(true, |b| b > most)) {
            return Err(format!("LYN_TRUSTED_PROXIES: {:?} is no range: what follows / is a number up to {}", p, most));
        }
    }
    Ok(list)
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

        let ranges = trusted_proxies("10.0.0.0/8, ::1,fd00::/8 , 192.0.2.7").unwrap();
        for (ip, yes) in [("10.9.8.7", true), ("::ffff:10.9.8.7", true), ("11.0.0.1", false), ("::1", true), ("fd12::1", true), ("fe80::1", false), ("192.0.2.7", true), ("192.0.2.70", false), ("", false)] {
            assert_eq!(is_trusted_proxy(ip, &ranges), yes, "{ip}");
        }
        assert!(trusted_proxies("10.0.0.0/33").is_err() && trusted_proxies("localhost").is_err());

        assert!(sanitize_static_rel_path("/style.css").is_some());
        assert!(sanitize_static_rel_path("/.well-known/security.txt").is_some());
        assert!(sanitize_static_rel_path("/.env").is_none());
        assert!(sanitize_static_rel_path("/%2e%2e/.env").is_none());
        assert!(sanitize_static_rel_path("/../secret").is_none());
    }
}
