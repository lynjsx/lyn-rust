//! Connections to other servers: plain TCP, and TLS of the system's library (`tls`). Everything that Lyn opens goes
//! through here: the HTTP client, mail, Redis.
//!
//! - Connecting, the TLS handshake and each read and write have a time limit.
//! - `public_only` looks at the address that is connected to, after the name is looked up, so a name that leads to the
//!   machine's own network is refused however it got there (SSRF, DNS rebinding).

pub mod tls;

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// The start of an error which says that nobody was reached.
pub const NOT_REACHED: &str = "Outbound connect failed";

/// A TCP connection whose reads and writes end in time.
pub struct Wire {
    tcp: TcpStream,
    timeout: Duration,
    /// When all of what is going on has to be done, however often something arrives
    deadline: Option<Instant>,
}

impl Wire {
    fn left(&self) -> io::Result<Duration> {
        let left = match self.deadline {
            Some(d) => d.saturating_duration_since(Instant::now()).min(self.timeout),
            None => self.timeout,
        };
        if left.is_zero() { Err(late()) } else { Ok(left) }
    }
}

fn late() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "timed out")
}

/// (what a socket says when its time is up depends on the system)
fn plain_words(e: io::Error) -> io::Error {
    if e.kind() == io::ErrorKind::WouldBlock { late() } else { e }
}

impl Read for Wire {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            self.tcp.set_read_timeout(Some(self.left()?))?;
            match self.tcp.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                r => return r.map_err(plain_words),
            }
        }
    }
}

impl Write for Wire {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tcp.set_write_timeout(Some(self.left()?))?;
        self.tcp.write(buf).map_err(plain_words)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

/// A connection, with TLS or without.
pub enum Stream {
    Plain(Wire),
    Tls(tls::TlsStream),
}

impl Stream {
    pub fn is_tls(&self) -> bool {
        matches!(self, Stream::Tls(_))
    }

    /// Goes on with TLS. `host` is who the certificate has to be for. On an error the connection is closed.
    pub fn start_tls(self, host: &str) -> Result<Stream, String> {
        match self {
            Stream::Plain(w) => tls::connect(w, host).map(Stream::Tls),
            Stream::Tls(_) => Err("the connection has TLS already".into()),
        }
    }

    /// How long each read and write may take from now on.
    pub fn set_timeout(&mut self, timeout: Duration) {
        match self {
            Stream::Plain(w) => w.timeout = timeout,
            Stream::Tls(t) => t.wire_mut().timeout = timeout,
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(w) => w.read(buf),
            Stream::Tls(t) => t.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(w) => w.write(buf),
            Stream::Tls(t) => t.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(w) => w.flush(),
            Stream::Tls(t) => t.flush(),
        }
    }
}

/// Opens a connection, trying each address of `host` until one answers. With `public_only`, addresses that aren't on the
/// internet are passed over, and it is an error when there is no other.
pub fn connect(host: &str, port: u16, timeout: Duration, public_only: bool) -> Result<Stream, String> {
    let name = host.trim_matches(['[', ']']);
    let addrs = (name, port).to_socket_addrs().map_err(|e| format!("{}: no address for '{}': {}", NOT_REACHED, name, e))?;
    let until = Instant::now() + timeout;
    let mut why = format!("no address for '{}'", name);
    for a in addrs {
        if public_only && !is_public_ip(a.ip()) {
            why = format!("'{}' isn't a public address", name);
            continue;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            why = "timed out".into();
            break;
        }
        match TcpStream::connect_timeout(&a, left) {
            Ok(tcp) => {
                let _ = tcp.set_nodelay(true);
                return Ok(Stream::Plain(Wire { tcp, timeout, deadline: None }));
            }
            Err(e) => why = e.to_string(),
        }
    }
    Err(format!("{}: {}", NOT_REACHED, why))
}

/// As `connect`, with TLS from the first byte.
pub fn connect_tls(host: &str, port: u16, timeout: Duration, public_only: bool) -> Result<Stream, String> {
    // (nobody has got anything of a request when this fails, so it counts as not reached)
    connect(host, port, timeout, public_only)?.start_tls(host).map_err(|e| format!("{}: {}", NOT_REACHED, e))
}

/// Whether an address is one of the internet: not this machine, not a private network, not a cloud's metadata service.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => public_v4(a),
        IpAddr::V6(a) => public_v6(a),
    }
}

fn public_v4(a: Ipv4Addr) -> bool {
    let o = a.octets();
    !(o[0] == 0
        || a.is_loopback()
        || a.is_private()
        || a.is_link_local()
        || a.is_multicast()
        || a.is_documentation()
        || (o[0] == 100 && o[1] & 0xc0 == 64) // carrier-grade NAT
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && o[1] & 0xfe == 18) // for measuring networks
        || o[0] >= 240)
}

fn public_v6(a: Ipv6Addr) -> bool {
    let s = a.segments();
    let last = || Ipv4Addr::from(((s[6] as u32) << 16) | s[7] as u32);
    if let Some(v4) = a.to_ipv4_mapped() {
        return public_v4(v4);
    }
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return public_v4(last()); // (an IPv4 address behind NAT64)
    }
    // Only 2000::/3 is given out. In it: Teredo and 6to4 lead to an IPv4 address; 2001:db8:: and 3fff:: are for examples
    s[0] & 0xe000 == 0x2000 && !(s[0] == 0x2001 && (s[1] < 0x200 || s[1] == 0xdb8)) && s[0] != 0x2002 && !(s[0] == 0x3fff && s[1] < 0x1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_addresses_of_the_internet_are_public() {
        for yes in ["1.1.1.1", "93.184.216.34", "100.128.0.1", "172.32.0.1", "2606:4700::1111", "::ffff:1.1.1.1", "64:ff9b::101:101"] {
            assert!(is_public_ip(yes.parse().unwrap()), "{yes}");
        }
        for no in [
            "127.0.0.1", "127.9.9.9", "0.0.0.0", "10.0.0.1", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "224.0.0.1",
            "255.255.255.255", "198.18.0.1", "192.0.0.1", "::", "::1", "::ffff:127.0.0.1", "::ffff:169.254.169.254", "::127.0.0.1", "fe80::1",
            "fc00::1", "fd00:ec2::254", "ff02::1", "fec0::1", "64:ff9b::7f00:1", "64:ff9b:1::1", "2002:7f00:1::", "2001::1", "2001:db8::1", "100::1",
        ] {
            assert!(!is_public_ip(no.parse().unwrap()), "{no}");
        }
    }

    #[test]
    fn a_name_that_leads_home_is_refused() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        for host in ["localhost", "127.0.0.1", "[::ffff:127.0.0.1]"] {
            let e = connect(host, port, Duration::from_secs(2), true).err().unwrap();
            assert!(e.contains("isn't a public address"), "{e}");
        }
        assert!(connect("127.0.0.1", port, Duration::from_secs(2), false).is_ok());
    }

    #[test]
    fn a_server_that_says_nothing_is_given_up() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = connect("127.0.0.1", server.local_addr().unwrap().port(), Duration::from_millis(150), false).unwrap();
        assert_eq!(s.read(&mut [0; 9]).unwrap_err().kind(), io::ErrorKind::TimedOut);
    }
}
