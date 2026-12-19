//! Hardened outbound HTTP client (H-08, H-31):
//! - `https://` with the certificate and its host checked (`net::tls`); `http://` stays plain
//! - Connect, handshake, read and write timeouts
//! - `public_only()` for addresses that come from a user: refuses what isn't on the internet, by the address connected to
//! - NEVER follows HTTP redirects automatically (prevents forwarding `Authorization`/API keys to redirect targets)
//! - Validates all request header names and values against CR/LF/NUL injection
//! - Supports `OutboundClient::with_mock()` for deterministic tests (OAuth, S3, Mailer APIs, Mercure, Mesh).

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use crate::http::security::{is_loopback_host, is_safe_header_value, is_token};
use crate::net::{self, NOT_REACHED};

#[derive(Debug, Clone)]
pub struct OutboundRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub timeout_ms: u64,
}

impl OutboundRequest {
    pub fn new(method: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            method: method.into().to_ascii_uppercase(),
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
            timeout_ms: 10_000,
        }
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }

    pub fn timeout_ms(mut self, ms: u64) -> Self {
        self.timeout_ms = ms;
        self
    }
}

#[derive(Debug, Clone)]
pub struct OutboundResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl OutboundResponse {
    pub fn body_string(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub type MockTransportFn = Arc<dyn Fn(&OutboundRequest) -> Result<OutboundResponse, String> + Send + Sync>;

/// Whether an error of `send` means that nobody got the request, so it can't have done anything.
pub fn never_arrived(error: &str) -> bool {
    error.starts_with(NOT_REACHED)
}

#[derive(Clone, Default)]
pub struct OutboundClient {
    mock: Option<MockTransportFn>,
    pub max_response_bytes: usize,
    public_only: bool,
}

impl OutboundClient {
    pub fn new() -> Self {
        Self {
            mock: None,
            max_response_bytes: 16 * 1024 * 1024,
            public_only: false,
        }
    }

    pub fn with_mock(handler: impl Fn(&OutboundRequest) -> Result<OutboundResponse, String> + Send + Sync + 'static) -> Self {
        Self {
            mock: Some(Arc::new(handler)),
            max_response_bytes: 16 * 1024 * 1024,
            public_only: false,
        }
    }

    /// For addresses that a user of the app can choose, such as webhooks: only servers on the internet are reached, not this
    /// machine, its network or a cloud's metadata service (SSRF). What counts is the address that the name leads to.
    pub fn public_only(mut self) -> Self {
        self.public_only = true;
        self
    }

    /// Sends an outbound HTTP request without following redirects (H-31) and validates headers (H-08).
    pub fn send(&self, req: &OutboundRequest) -> Result<OutboundResponse, String> {
        if !is_safe_header_value(&req.url) {
            return Err("Outbound URL contains forbidden control characters".to_string());
        }
        for (k, v) in &req.headers {
            if !is_token(k) {
                return Err(format!("Invalid outbound header name '{}'", k));
            }
            if !is_safe_header_value(v) {
                return Err(format!("Unsafe control characters in outbound header '{}'", k));
            }
        }

        if let Some(mock) = &self.mock {
            return mock(req);
        }

        let parsed = parse_url(&req.url)?;
        let timeout = Duration::from_millis(req.timeout_ms.max(100));
        let (mut stream, usual) = match parsed.scheme.as_str() {
            "https" => (net::connect_tls(&parsed.host, parsed.port, timeout, self.public_only)?, 443),
            "http" => (net::connect(&parsed.host, parsed.port, timeout, self.public_only)?, 80),
            other => return Err(format!("Unsupported outbound URL scheme '{}'", other)),
        };
        let host_hdr = if parsed.port == usual { parsed.host.clone() } else { format!("{}:{}", parsed.host, parsed.port) };

        let mut wire = format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: {}\r\n",
            req.method,
            parsed.path_and_query,
            host_hdr,
            req.body.len()
        );
        for (k, v) in &req.headers {
            if k.eq_ignore_ascii_case("host")
                || k.eq_ignore_ascii_case("connection")
                || k.eq_ignore_ascii_case("content-length")
            {
                continue;
            }
            wire.push_str(k);
            wire.push_str(": ");
            wire.push_str(v);
            wire.push_str("\r\n");
        }
        wire.push_str("\r\n");
        stream
            .write_all(wire.as_bytes())
            .map_err(|e| format!("Outbound write error: {}", e))?;
        if !req.body.is_empty() {
            stream
                .write_all(&req.body)
                .map_err(|e| format!("Outbound body write error: {}", e))?;
        }
        let _ = stream.flush();

        // The response as it is, WITHOUT following any 3xx redirect (H-31)
        read_response(&mut BufReader::new(stream), req.method == "HEAD", self.max_response_bytes)
    }
}

/// Whether what is sent to a URL can't be read on the way: `https://`, or a server on this machine.
pub fn is_private_way(url: &str) -> bool {
    parse_url(url).is_ok_and(|u| u.scheme == "https" || is_loopback_host(&u.host))
}

#[derive(Debug)]
struct ParsedUrl {
    scheme: String,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    let Some(pos) = url.find("://") else {
        return Err("Outbound URL must include scheme (http:// or https://)".to_string());
    };
    let scheme = url[..pos].to_ascii_lowercase();
    let rest = &url[pos + 3..];
    if rest.bytes().any(|b| b <= b' ' || b == 0x7f || b == b'\\') {
        return Err("Outbound URL has a space or \\ in it: encode them (%20)".to_string());
    }
    let rest = rest.split('#').next().unwrap_or("");
    let (authority, path_and_query) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.contains('@') {
        return Err("Outbound URL has a user name in it: send an Authorization header instead".to_string());
    }
    if authority.is_empty() {
        return Err("Outbound URL missing host".to_string());
    }
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host, port) = if authority.starts_with('[') {
        if let Some(close) = authority.find(']') {
            let h = &authority[..=close];
            let p = match &authority[close + 1..] {
                "" => default_port,
                p => p.strip_prefix(':').and_then(|s| s.parse().ok()).ok_or("Invalid port in outbound URL")?,
            };
            (h.to_string(), p)
        } else {
            return Err("Invalid IPv6 host in URL".to_string());
        }
    } else if let Some(c) = authority.rfind(':') {
        let p: u16 = authority[c + 1..]
            .parse()
            .map_err(|_| "Invalid port in outbound URL".to_string())?;
        (authority[..c].to_string(), p)
    } else {
        (authority.to_string(), default_port)
    };
    if host.is_empty() {
        return Err("Outbound URL missing host".to_string());
    }
    let path_and_query = if path_and_query.starts_with('?') { format!("/{}", path_and_query) } else { path_and_query.to_string() };
    Ok(ParsedUrl { scheme, host, port, path_and_query })
}

/// A line without its end, of 64 KB at most.
fn read_line(from: &mut impl BufRead) -> Result<String, String> {
    let mut line = Vec::new();
    from.by_ref().take(64 * 1024).read_until(b'\n', &mut line).map_err(|e| format!("Outbound read error: {}", e))?;
    if line.pop() != Some(b'\n') {
        return Err("The answer ended early, or a line in it is too long".to_string());
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

/// Reads as much of the body as the answer says it has: so many bytes, pieces with their lengths, or all until the end.
fn read_response(from: &mut impl BufRead, head_only: bool, max: usize) -> Result<OutboundResponse, String> {
    let too_big = || "Outbound response exceeded max size".to_string();
    let failed = |e: std::io::Error| format!("Outbound read error: {}", e);
    loop {
        let status_line = read_line(from)?;
        let status: u16 = status_line
            .strip_prefix("HTTP/")
            .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
            .ok_or_else(|| format!("Invalid HTTP status line '{}'", status_line))?;
        let mut headers: Vec<(String, String)> = Vec::new();
        let mut size = 0;
        loop {
            let line = read_line(from)?;
            if line.is_empty() {
                break;
            }
            size += line.len();
            if size > 256 * 1024 {
                return Err(too_big());
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        if (100..200).contains(&status) {
            continue; // ("100 Continue": the answer is still to come)
        }
        let mut res = OutboundResponse { status, headers, body: Vec::new() };
        if head_only || matches!(status, 204 | 304) {
            return Ok(res);
        }
        if res.header("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
            loop {
                let line = read_line(from)?;
                let n = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16).map_err(|_| format!("Invalid chunk size '{}'", line))?;
                if n == 0 {
                    while !read_line(from)?.is_empty() {}
                    break;
                }
                if n > max - res.body.len() {
                    return Err(too_big());
                }
                take(from, n, &mut res.body)?;
                read_line(from)?;
            }
            // (the body is whole now, so these would be wrong about it)
            res.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("transfer-encoding"));
        } else if let Some(len) = res.header("content-length").map(str::to_string) {
            let n: usize = len.parse().map_err(|_| format!("Invalid Content-Length '{}'", len))?;
            if n > max {
                return Err(too_big());
            }
            take(from, n, &mut res.body)?;
        } else {
            from.take(max as u64 + 1).read_to_end(&mut res.body).map_err(failed)?;
            if res.body.len() > max {
                return Err(too_big());
            }
        }
        return Ok(res);
    }
}

fn take(from: &mut impl BufRead, n: usize, into: &mut Vec<u8>) -> Result<(), String> {
    let got = from.by_ref().take(n as u64).read_to_end(into).map_err(|e| format!("Outbound read error: {}", e))?;
    if got < n { Err("The answer ended early".to_string()) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_rejects_header_injection_and_never_follows_redirects() {
        let client = OutboundClient::with_mock(|req| {
            Ok(OutboundResponse {
                status: 302,
                headers: vec![("Location".to_string(), "https://attacker.test/steal".to_string())],
                body: req.url.as_bytes().to_vec(),
            })
        });
        let bad = OutboundRequest::new("GET", "https://api.test/x").header("X-Bad", "ok\r\nEvil: 1");
        assert!(client.send(&bad).is_err());

        let ok = OutboundRequest::new("GET", "https://api.test/x").header("Authorization", "Bearer secret");
        let res = client.send(&ok).unwrap();
        // Returns 302 directly instead of following redirect!
        assert_eq!(res.status, 302);
    }

    #[test]
    fn urls_mean_one_thing() {
        let of = |u: &str| parse_url(u).map(|p| format!("{} {} {} {}", p.scheme, p.host, p.port, p.path_and_query));
        assert_eq!(of("https://api.test?a=1#x").unwrap(), "https api.test 443 /?a=1");
        assert_eq!(of("http://[::1]:81/a").unwrap(), "http [::1] 81 /a");
        for bad in ["https://good.test@evil.test/", "https://good.test\\@evil.test/", "http://a b/", "http://a/b c", "http://:80/", "http://[::1]x/", "http:///x", "api.test"] {
            assert!(of(bad).is_err(), "{bad}");
        }
        assert!(is_private_way("https://api.test/") && is_private_way("http://127.0.0.1:99/x") && !is_private_way("http://api.test/"));
    }

    #[test]
    fn reads_bodies_as_they_are_sent() {
        let read = |raw: &str| read_response(&mut raw.as_bytes(), false, 20).map(|r| r.body_string());
        let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nHello\r\n7;x=y\r\n, world\r\n0\r\nX-Trailer: 1\r\n\r\n";
        assert_eq!(read(chunked).unwrap(), "Hello, world");
        assert!(read(&chunked.replace("0\r\nX-Trailer: 1\r\n\r\n", "")).is_err(), "cut off");
        assert!(read(&chunked.replace("7;", "FFFFFFFFFFFFFFFF;")).is_err());
        assert_eq!(read("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nokmore").unwrap(), "ok");
        assert!(read("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nok").is_err());
        assert!(read("HTTP/1.1 200 OK\r\nContent-Length: 21\r\n\r\nok").is_err());
        assert_eq!(read("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.0 200 OK\r\n\r\nall of it").unwrap(), "all of it");
    }
}
