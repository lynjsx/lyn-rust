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

/// The name or the address of a `Host`. What follows it and isn't a port stays: that makes another name of it.
pub fn host_without_port(host: &str) -> &str {
    let h = host.trim();
    let end = if h.starts_with('[') { h.find(']').map(|i| i + 1) } else { h.find(':') };
    match end.map(|i| h.split_at(i)) {
        Some((name, port)) if port.strip_prefix(':').is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit())) => name,
        _ => h,
    }
}

/// Whether an address is this computer's: 127.0.0.0/8 or ::1, also written ::ffff:127.0.0.1.
pub fn is_loopback_ip(ip: &str) -> bool {
    address(ip).is_some_and(|a| a.is_loopback())
}

pub fn is_loopback_host(host: &str) -> bool {
    let h = host_without_port(host);
    if h.is_empty() {
        return false;
    }
    let lower = h.to_ascii_lowercase();
    lower == "localhost" || lower.ends_with(".localhost") || is_loopback_ip(h)
}

/// Whether a `Host` is an address and not a name: no site's name can be made to lead here with it.
pub(crate) fn is_address_host(host: &str) -> bool {
    address(host_without_port(host)).is_some()
}

/// The first header that says that a request was made for somebody elsewhere. A tunnel or a proxy runs on this computer
/// too, and connects from 127.0.0.1 for a visitor anywhere, so every address that it names has to be this computer's as
/// well. A header only makes a visitor less local. Every header counts whose name ends like one of an address
/// (`X-Original-Forwarded-For`), and `X_Forwarded_For` and `X.Forwarded.For` as well: something between may have written
/// them so, and a visitor's must not hide the one that a tunnel added.
pub fn passed_on(req: &Request) -> Option<&str> {
    const ADDRESSES: [&str; 5] = ["forwarded-for", "real-ip", "connecting-ip", "client-ip", "original-ip"];
    let host = req.header("host").map(|h| host_without_port(h).to_ascii_lowercase()).unwrap_or_default();
    let elsewhere = |name: &str| {
        let n = unquoted(name);
        !n.is_empty() && !is_loopback_host(n) && !host_without_port(n).eq_ignore_ascii_case(&host)
    };
    req.headers.iter().find_map(|(name, value)| {
        let known: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
        let told = match known.as_str() {
            "forwarded" => match forwarded(value) {
                // (what the visitor sent could hide what the proxy added after it)
                None => true,
                Some(pairs) => pairs.iter().any(|(k, v)| match k.as_str() {
                    "for" => unquoted(v).is_empty() || !is_own_address(v),
                    "host" => elsewhere(v),
                    _ => false,
                }),
            },
            // (the name that the visitor used, when a tunnel asks for localhost)
            "x-forwarded-host" | "x-original-host" => value.split(',').any(elsewhere),
            _ if ADDRESSES.iter().any(|a| known.ends_with(a)) => !value.split(',').all(is_own_address),
            // Cloudflare's tunnel can be set to leave the address out, and still says these
            _ => known.starts_with("cf-"),
        };
        told.then_some(name.as_str())
    })
}

/// What a `Forwarded` header says (RFC 7239), as names and values without their quotes. None when it isn't one:
/// `for=127.0.0.1 evil`, `proto=https for=192.0.2.1`, a quote that is left open.
fn forwarded(value: &str) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut rest = value;
    loop {
        rest = rest.trim_start_matches([' ', '\t', ';', ',']);
        if rest.is_empty() {
            return Some(out);
        }
        let (name, after) = rest.split_once('=')?;
        let name = name.trim_end_matches([' ', '\t']);
        if !is_token(name) {
            return None;
        }
        let after = after.trim_start_matches([' ', '\t']);
        let (mut said, mut end) = (String::new(), None);
        if let Some(inside) = after.strip_prefix('"') {
            let mut chars = inside.char_indices();
            while let Some((i, c)) = chars.next() {
                match c {
                    '"' => {
                        end = Some(i + 2);
                        break;
                    }
                    '\\' => said.push(chars.next()?.1),
                    c => said.push(c),
                }
            }
        } else {
            let long = after.find(|c: char| c.is_whitespace() || matches!(c, ';' | ',' | '"' | '\\')).unwrap_or(after.len());
            said = after[..long].into();
            end = (long > 0).then_some(long);
        }
        rest = after[end?..].trim_start_matches([' ', '\t']);
        if !rest.is_empty() && !rest.starts_with([';', ',']) {
            return None;
        }
        out.push((name.to_ascii_lowercase(), said));
    }
}

/// For a refusal: which header says that the request was made for somebody elsewhere, when one does.
pub(crate) fn passed_on_by(req: &Request) -> String {
    let of = |name: &str| format!(". This request is from another computer, or came through a proxy or a tunnel ({}: {}): open it at localhost, on the port that `lynrs serve` shows", name, req.header(name).unwrap_or("").chars().take(100).collect::<String>());
    passed_on(req).map(of).unwrap_or_default()
}

/// Without the space around it and one pair of quotes. A quote without another stays: that is no address.
fn unquoted(s: &str) -> &str {
    let s = s.trim_matches([' ', '\t']);
    s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).map_or(s, |s| s.trim_matches([' ', '\t']))
}

/// Whether what a proxy says is an address of this computer: one address, maybe with a port. Anything more isn't: a quote
/// that the visitor left open can swallow what the proxy added after it.
fn is_own_address(said: &str) -> bool {
    let said = unquoted(said);
    let (at, port) = match said.strip_prefix('[').and_then(|s| s.split_once(']')) {
        Some(parts) => parts,
        None if said.matches(':').count() == 1 => said.split_at(said.find(':').unwrap_or(said.len())),
        None => (said, ""),
    };
    let port = port.is_empty() || port.strip_prefix(':').is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    said.is_empty() || port && (at.eq_ignore_ascii_case("localhost") || is_loopback_ip(at))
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
/// - No header of a proxy or a tunnel names somebody elsewhere (`passed_on`). What passes on no address can't be told from a browser on this
///   computer: raw TCP (`ssh -R`, `ngrok tcp`), and a proxy that isn't set to say for whom it asks
/// - `Host` header (when present) must be loopback (DNS rebinding defense)
/// - `Sec-Fetch-Site` must not be `cross-site`, nor anything that no browser says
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
    if passed_on(req).is_some() {
        return Some(DevRefusal::Proxied);
    }
    if let Some(host) = req.header("host") {
        if !here(host) {
            return Some(DevRefusal::ForeignHost);
        }
    }
    if let Some(site) = req.header("sec-fetch-site") {
        if !["same-origin", "same-site", "none", ""].contains(&site.trim().to_ascii_lowercase().as_str()) {
            return Some(DevRefusal::CrossSite);
        }
    }
    if let Some(origin) = req.header("origin") {
        let o = origin.trim();
        // (`null`, which a sandboxed frame sends, isn't one)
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

/// Whether a development server may tell this visitor what went wrong: the message of an error, the app's code, its paths.
/// Only the developer, at this computer, by the rule that Studio has. A link on another site, or a sign-in that comes back
/// from its provider, opens in the developer's own browser too, and that site can't read the page.
pub fn may_read_errors(req: &Request, names: &[String]) -> bool {
    match dev_request_refusal_as(req, names) {
        None => true,
        Some(DevRefusal::CrossSite) => req.header("origin").is_none() && req.header("sec-fetch-mode").is_some_and(|m| m.trim().eq_ignore_ascii_case("navigate")),
        Some(_) => false,
    }
}

/// The names of a list such as `LYN_STUDIO_HOSTS=my-app.test,app.lan`, without their ports.
pub fn host_names(list: &str) -> Vec<String> {
    list.split(',').map(|h| host_without_port(h.trim()).to_ascii_lowercase()).filter(|h| !h.is_empty()).collect()
}

/// Whether an address in a `Location` leads where it says. A browser drops spaces and control characters before an
/// address, and tabs and line breaks anywhere in it: `/<tab>/other.example` is another site's.
pub fn is_clean_address(location: &str) -> bool {
    !location.starts_with(' ') && !location.chars().any(char::is_control)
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

/// An address as a `Location` says it: what isn't ASCII goes out percent-encoded, as a browser writes it. A header has no
/// encoding of its own, and a reader that takes one byte of a character finds other signs there: a line break in `\u{10a}`.
pub(crate) fn ascii_address(to: &str) -> String {
    let mut out = String::with_capacity(to.len());
    for b in to.bytes() {
        if b.is_ascii() {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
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
    let s = s.trim();
    let a: IpAddr = s.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(s).parse().ok()?;
    Some(a.to_canonical()) // (::ffff:10.0.0.1 is 10.0.0.1)
}

/// An address as limits count it: whoever has one IPv6 address has all of its network, which is 2^64 of them.
pub(crate) fn counted_as(ip: &str) -> String {
    match address(ip) {
        Some(IpAddr::V6(a)) => a.segments()[..4].iter().map(|s| format!("{:x}:", s)).collect::<String>() + ":/64",
        Some(a) => a.to_string(),
        None => ip.to_string(),
    }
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
    fn who_is_counted_as_one() {
        for (all, one) in [
            (&["192.0.2.7", "::ffff:192.0.2.7", " 192.0.2.7 "][..], "192.0.2.7"),
            (&["2001:db8:0:7::1", "2001:DB8:0:7:ffff:ffff:ffff:ffff", "[2001:db8:0:7::2]"], "2001:db8:0:7::/64"),
            (&["2001:db8:0:8::1"], "2001:db8:0:8::/64"),
            (&["::1"], "0:0:0:0::/64"),
            (&[""], ""),
            (&["unknown"], "unknown"),
        ] {
            for a in all {
                assert_eq!(counted_as(a), one, "{a}");
            }
        }
    }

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

    #[test]
    fn addresses_and_names_of_this_computer() {
        for ip in ["127.0.0.1", "127.8.9.10", "::1", "0:0:0:0:0:0:0:1", "::ffff:127.0.0.1", " 127.0.0.1 ", "[::1]"] {
            assert!(is_loopback_ip(ip), "{ip}");
        }
        for ip in ["", "128.0.0.1", "10.0.0.1", "0.0.0.0", "::", "::2", "::ffff:10.0.0.1", "2001:db8::1", "127.0.0.1.evil.test", "127.1", "2130706433", "127.0.0.1:80", "[::1", "::1]", "unknown"] {
            assert!(!is_loopback_ip(ip), "{ip}");
        }
        for host in ["localhost", "LOCALHOST:8080", "a.localhost", "127.0.0.1:80", "127.8.9.10", "[::1]", "[::1]:80", "::1"] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in ["", ":80", "[]", "[::1", "evil.test", "localhost.evil.test", "evillocalhost", "localhost@evil.test", "localhost:80x", "localhost:80\u{fffd}", "localhost:80:90", "[::1].evil.test", "[::1]:x", "192.168.1.5", "0.0.0.0", "[2001:db8::1]"] {
            assert!(!is_loopback_host(host), "{host}");
        }
        for (host, yes) in [("192.168.1.5:80", true), ("[2001:db8::1]:80", true), ("10.0.0.1.evil.test", false), ("", false)] {
            assert_eq!(is_address_host(host), yes, "{host}");
        }
    }

    /// A tunnel connects from 127.0.0.1 for visitors anywhere, and can ask for localhost: its headers tell, however they are written.
    #[test]
    fn visitors_of_a_tunnel_are_not_at_this_computer() {
        let asked = |peer: &str, headers: &[(&str, &str)]| {
            let mut r = Request::new("GET", "/");
            r.remote_addr = peer.into();
            r.set_header("Host", "localhost:8080");
            for (name, value) in headers {
                r.set_header(name, *value);
            }
            dev_request_refusal_as(&r, &["abc.example-tunnel.dev".into()])
        };
        const TUNNEL: &str = "abc.example-tunnel.dev";
        for name in [
            "X-Forwarded-For", "X_Forwarded_For", "X.Forwarded.For", "x-forwarded_for", "X-Real-IP", "X_REAL_IP", "CF-Connecting-IP", "True-Client-IP", "X-Client-IP", "X-Cluster-Client-IP", "Fly-Client-IP",
            "X-AX-Forwarded-For", "X-Original-Forwarded-For", "X-Envoy-X-Real-IP", "X-Original-IP", "Ali-CDN-Real-IP", "X-Edge-Connecting-IP", "X-Azure-ClientIP-Client-IP",
        ] {
            for value in [
                "203.0.113.9", "203.0.113.9:4711", "127.0.0.1, 203.0.113.9", "203.0.113.9, 127.0.0.1", "2001:db8::7", "[2001:db8::7]:4711", "[2001:db8::7]", "::ffff:10.0.0.1", "0.0.0.0", "unknown", "_hidden", "localhost.evil.test",
                "127.0.0.1:", "127.0.0.1:80x", "127.0.0.1:80:90", "127.0.0.1 203.0.113.9", "[::1", "::1]", "[[::1]]", "[::1]x", "[::1]:", "127.0.0.1\0", "127.0.0.1;", "\u{fffd}", "127.1",
            ] {
                assert_eq!(asked("127.0.0.1", &[(name, value)]), Some(DevRefusal::Proxied), "{name}: {value}");
            }
            // A proxy of the developer's own, for the developer
            for value in ["127.0.0.1", "127.0.0.1:4711", "::1", "[::1]:4711", "[::1]", "::ffff:127.0.0.1", "127.8.9.10, ::1", "localhost", " \"127.0.0.1\" ", "", " ", ",", "127.0.0.1,"] {
                assert_eq!(asked("127.0.0.1", &[(name, value)]), None, "{name}: {value}");
                assert_eq!(asked("192.168.1.20", &[(name, value)]), Some(DevRefusal::NotLoopbackPeer), "a header lets nobody in: {name}: {value}");
            }
            assert_eq!(asked("127.0.0.1", &[(name, "203.0.113.9"), ("Host", TUNNEL)]), Some(DevRefusal::Proxied), "a name that is allowed isn't a visitor who is: {name}");
        }
        // One header beside another, whatever their order
        for (a, b) in [("X-Forwarded-For", "X_Forwarded_For"), ("X-Forwarded-For", "X-Real-IP"), ("A", "X-Forwarded-For")] {
            for headers in [[(a, "127.0.0.1"), (b, "203.0.113.9")], [(b, "203.0.113.9"), (a, "127.0.0.1")]] {
                assert_eq!(asked("127.0.0.1", &headers), Some(DevRefusal::Proxied), "{headers:?}");
            }
        }
        for (value, told) in [
            ("for=203.0.113.9", true), ("For=\"203.0.113.9:4711\"", true), ("for = 203.0.113.9", true), ("for=\"[2001:db8::7]\"", true), ("for=127.0.0.1, for=203.0.113.9;proto=https", true), ("proto=https;for=unknown", true),
            ("for=\"127.0.0.1:, for=\"203.0.113.9:4711\"", true), ("for=\"[::1], for=\"[2001:db8::7]:4711\"", true), ("for=\"127.0.0.1", true), ("203.0.113.9", true), ("host=abc.example-tunnel.dev", true),
            ("for=127.0.0.1", false), ("for=\"[::1]:4711\";host=\"localhost:8080\";proto=http;by=203.0.113.43", false), ("for=127.0.0.1;", false), ("", false), ("proto=http", false), ("for=127.0.0.1,, for=\"::1\"", false), ("for=\"127.0.0.\\1\"", false), ("a=\"b,for=203.0.113.9\"", false),
            ("for=", true), ("for=\"\"", true), ("for=\" \"", true), ("proto=https for=203.0.113.9", true), ("for=127.0.0.1 for=203.0.113.9", true), ("for=127.0.0.1 evil", true), ("for=\"127.0.0.1\"x", true), ("for=\"127.0.0.1\\", true),
            ("=127.0.0.1", true), ("f or=127.0.0.1", true), ("for=127.0.0.1\"", true), ("proto=\u{fffd}", false), ("for=\u{fffd}", true), ("host=\"\"", false),
        ] {
            assert_eq!(asked("127.0.0.1", &[("Forwarded", value)]), told.then_some(DevRefusal::Proxied), "Forwarded: {value}");
        }
        for name in ["X-Forwarded-Host", "X_Forwarded_Host", "X-Original-Host"] {
            for (value, told) in [(TUNNEL, true), ("localhost, abc.example-tunnel.dev", true), ("192.168.1.20:8080", true), ("localhost:8080", false), ("app.localhost", false), ("[::1]:80", false), ("\"127.0.0.1\", localhost", false), ("", false)] {
                assert_eq!(asked("127.0.0.1", &[(name, value)]), told.then_some(DevRefusal::Proxied), "{name}: {value}");
            }
            assert_eq!(asked("127.0.0.1", &[(name, "ABC.example-tunnel.dev:443"), ("Host", TUNNEL)]), None, "the name that was asked for, which is allowed");
        }
        for name in ["CF-Ray", "CF_Visitor", "Cf-Ipcountry"] {
            assert_eq!(asked("127.0.0.1", &[(name, "x")]), Some(DevRefusal::Proxied), "{name}");
        }
        assert_eq!(asked("192.168.1.20", &[]), Some(DevRefusal::NotLoopbackPeer));
        assert_eq!(asked("", &[]), Some(DevRefusal::NotLoopbackPeer));
        // Not whom a trusted proxy says that it is (`LYN_TRUSTED_PROXIES` can be a whole network), but who connected
        let mut r = Request::new("GET", "/");
        (r.remote_addr, r.visitor_ip) = ("192.168.1.20".into(), "127.0.0.1".into());
        r.set_header("X-Forwarded-For", "127.0.0.1");
        assert_eq!(dev_request_refusal(&r), Some(DevRefusal::NotLoopbackPeer));
        assert_eq!(passed_on_by(&r), "");
        r.set_header("X-Real-IP", format!("203.0.113.9 {}", "🫖".repeat(200)));
        assert!(passed_on_by(&r).contains("(x-real-ip: 203.0.113.9 🫖") && passed_on_by(&r).chars().count() < 300, "{}", passed_on_by(&r));
        for headers in [&[][..], &[("Host", "abc.example-tunnel.dev")], &[("Origin", "http://localhost:8080"), ("Sec-Fetch-Site", "same-origin")], &[("X-Requested-With", "x"), ("Via", "1.1 caddy"), ("X-Forwarded-Proto", "http"), ("X-Forwarded-Port", "80"), ("X-Forwarded-Server", "mine"), ("Accept", "*/*")]] {
            assert_eq!(asked("::1", headers), None, "{headers:?}");
        }
        for host in ["evil.test", "\u{fffd}", "localhost\u{fffd}", "local\0host", "localhost, evil.test", "[::1", ""] {
            assert_eq!(asked("127.0.0.1", &[("Host", host)]), Some(DevRefusal::ForeignHost), "{host:?}");
        }
        for (name, values) in [
            ("Origin", &["null", "", "\u{fffd}", "https://evil.test", "http://localhost\u{fffd}", "http://localhost:8080\u{fffd}", "http://localhost.evil.test:8080", "localhost:8080", "http://", "http://localhost@evil.test"][..]),
            ("Sec-Fetch-Site", &["cross-site", "Cross-Site", "\u{fffd}", "cross-site\u{fffd}", "same-origin, cross-site", "same-origin\0"]),
        ] {
            for v in values {
                assert_eq!(asked("127.0.0.1", &[(name, v)]), Some(DevRefusal::CrossSite), "{name}: {v:?}");
            }
        }
        for v in ["same-origin", "same-site", "none"] {
            assert_eq!(asked("127.0.0.1", &[("Sec-Fetch-Site", v)]), None, "{v}");
        }
    }
}
