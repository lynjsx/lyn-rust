//! TLS for connections that the app opens, done by the system's own library: Security.framework on macOS, OpenSSL 3 (or
//! 1.1.1) elsewhere. There is no server side, and no way to leave out a check:
//!
//! - The certificate has to lead to an authority that the system trusts, be valid today, and be for the host. The name in
//!   its subject doesn't count, only those in subjectAltName.
//! - TLS 1.2 at least. The host is sent along (SNI), unless it is an IP address.
//! - The whole handshake has one time limit, also when the server sends a byte now and then.
//! - A connection that ends without TLS saying so is an error, as someone in between may have cut it.
//!
//! A company's own authority is added with `trust()`, or a file that `LYN_CA_FILE` names; the system's stay.

use std::io::{self, Read, Write};
use std::sync::RwLock;
use std::time::{Duration, Instant};

use super::Wire;
use crate::crypto::base64_decode;
use crate::sync::Held;

#[cfg(target_os = "macos")]
#[path = "tls_apple.rs"]
mod apple;
#[cfg(unix)]
#[path = "tls_openssl.rs"]
mod openssl;

/// What both libraries do for a connection.
trait Session: Read + Write + Send {
    fn wire(&mut self) -> &mut Wire;
}

pub struct TlsStream(Box<dyn Session>);

impl TlsStream {
    pub(super) fn wire_mut(&mut self) -> &mut Wire {
        self.0.wire()
    }
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() { Ok(0) } else { self.0.read(buf) }
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() { Ok(0) } else { self.0.write(buf) }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Certificates that are trusted beside the system's (DER), and how often that changed.
static ROOTS: RwLock<(u64, Vec<Vec<u8>>)> = RwLock::new((0, Vec::new()));

/// Trusts the certificates of a PEM file too, in all connections from now on: how many they are. For the authority of a
/// private network. The names and dates of certificates are checked as always.
pub fn trust(pem: &str) -> Result<usize, String> {
    let mut found = Vec::new();
    for part in pem.split("-----BEGIN CERTIFICATE-----").skip(1) {
        let body = part.split("-----END CERTIFICATE-----").next().filter(|b| b.len() < part.len()).ok_or("a certificate has no end")?;
        let text: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        let der = base64_decode(&text).map_err(|_| "a certificate isn't valid base64")?;
        if der.len() < 64 || der[0] != 0x30 {
            return Err("a certificate isn't one".into());
        }
        found.push(der);
    }
    if found.is_empty() {
        return Err("there is no certificate (-----BEGIN CERTIFICATE-----) in it".into());
    }
    let n = found.len();
    let mut roots = ROOTS.write().held();
    found.retain(|c| !roots.1.contains(c));
    roots.1.extend(found);
    roots.0 += 1;
    Ok(n)
}

/// Who a certificate has to be for.
struct Host {
    name: String,
    is_ip: bool,
}

impl Host {
    fn new(host: &str) -> Result<Self, String> {
        let host = host.trim_matches(['[', ']']);
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            return Ok(Self { name: ip.to_string(), is_ip: true });
        }
        let name = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
        let ok = !name.is_empty() && name.len() <= 253 && name.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        if ok { Ok(Self { name, is_ip: false }) } else { Err(format!("TLS needs a host name in ASCII letters, not '{}'", host.escape_debug())) }
    }
}

/// Why a certificate isn't accepted.
enum Bad {
    Host,
    Expired,
    Unknown,
    Other(String),
}

impl Bad {
    fn say(self, host: &str) -> String {
        match self {
            Bad::Host => format!("TLS: the certificate isn't for '{}'", host),
            Bad::Expired => format!("TLS: the certificate of '{}' has expired, or isn't valid yet", host),
            Bad::Unknown => format!("TLS: the certificate of '{}' isn't from an authority that this system trusts (is ca-certificates installed? A private one goes in LYN_CA_FILE)", host),
            Bad::Other(s) => format!("TLS: the certificate of '{}' isn't accepted: {}", host, s),
        }
    }
}

/// Does the handshake on a connection that nothing encrypted has been sent on yet.
pub(super) fn connect(mut wire: Wire, host: &str) -> Result<TlsStream, String> {
    let host = Host::new(host)?;
    wire.deadline = Some(Instant::now() + wire.timeout);
    let mut s = handshake(wire, &host)?;
    s.wire().deadline = None;
    Ok(TlsStream(s))
}

#[cfg(target_os = "macos")]
fn handshake(wire: Wire, host: &Host) -> Result<Box<dyn Session>, String> {
    // (LYN_TLS=openssl: Homebrew's OpenSSL, which knows TLS 1.3. The checks are the same)
    if std::env::var("LYN_TLS").is_ok_and(|v| v == "openssl") {
        return openssl::connect(wire, host);
    }
    apple::connect(wire, host)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn handshake(wire: Wire, host: &Host) -> Result<Box<dyn Session>, String> {
    openssl::connect(wire, host)
}

#[cfg(not(unix))]
fn handshake(_: Wire, _: &Host) -> Result<Box<dyn Session>, String> {
    Err("TLS isn't supported on this system".into())
}

/// How long saying goodbye may take.
const GOODBYE: Duration = Duration::from_secs(1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_names_or_addresses() {
        assert_eq!(Host::new("API.example.com.").unwrap().name, "api.example.com");
        assert!(Host::new("[::1]").unwrap().is_ip && Host::new("10.0.0.1").unwrap().is_ip);
        for bad in ["", ".", "a..b", "a b", "a\0b", "exämple.com", "a/b", "*.example.com"] {
            assert!(Host::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn what_isnt_a_certificate_isnt_trusted() {
        for bad in ["", "hello", "-----BEGIN CERTIFICATE-----\nAAAA", "-----BEGIN CERTIFICATE-----\n!!\n-----END CERTIFICATE-----", "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----"] {
            assert!(trust(bad).is_err(), "{bad:?}");
        }
    }
}
