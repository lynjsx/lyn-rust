//! TLS by macOS: Secure Transport for the connection, and the system's own judgement (SecTrust) of the certificate, with
//! the authorities of the keychain. Secure Transport speaks TLS 1.2 and nothing newer; `LYN_TLS=openssl` uses OpenSSL.

use std::ffi::{c_char, c_int, c_long, c_void};
use std::io::{self, Read, Write};
use std::ptr::{null, null_mut};

use super::{Bad, Host, Session, Wire, GOODBYE, ROOTS};
use crate::sync::Held;

type Ref = *const c_void;
type OSStatus = i32;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SSLCreateContext(alloc: Ref, side: c_int, kind: c_int) -> Ref;
    fn SSLSetIOFuncs(ssl: Ref, read: ReadFn, write: WriteFn) -> OSStatus;
    fn SSLSetConnection(ssl: Ref, connection: *mut c_void) -> OSStatus;
    fn SSLSetProtocolVersionMin(ssl: Ref, version: c_int) -> OSStatus;
    fn SSLSetPeerDomainName(ssl: Ref, name: *const c_char, len: usize) -> OSStatus;
    fn SSLSetSessionOption(ssl: Ref, option: c_int, on: u8) -> OSStatus;
    fn SSLHandshake(ssl: Ref) -> OSStatus;
    fn SSLCopyPeerTrust(ssl: Ref, trust: *mut Ref) -> OSStatus;
    fn SSLGetNegotiatedProtocolVersion(ssl: Ref, version: *mut c_int) -> OSStatus;
    fn SSLGetBufferedReadSize(ssl: Ref, size: *mut usize) -> OSStatus;
    fn SSLRead(ssl: Ref, data: *mut c_void, len: usize, done: *mut usize) -> OSStatus;
    fn SSLWrite(ssl: Ref, data: *const c_void, len: usize, done: *mut usize) -> OSStatus;
    fn SSLClose(ssl: Ref) -> OSStatus;
    fn SecPolicyCreateSSL(server: u8, host: Ref) -> Ref;
    fn SecTrustSetPolicies(trust: Ref, policies: Ref) -> OSStatus;
    fn SecTrustSetAnchorCertificates(trust: Ref, certs: Ref) -> OSStatus;
    fn SecTrustSetAnchorCertificatesOnly(trust: Ref, only: u8) -> OSStatus;
    fn SecTrustSetNetworkFetchAllowed(trust: Ref, allow: u8) -> OSStatus;
    fn SecTrustEvaluateWithError(trust: Ref, error: *mut Ref) -> bool;
    fn SecCertificateCreateWithData(alloc: Ref, data: Ref) -> Ref;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFRelease(x: Ref);
    fn CFStringCreateWithBytes(alloc: Ref, bytes: *const u8, len: c_long, encoding: u32, external: u8) -> Ref;
    fn CFStringGetCString(s: Ref, buf: *mut c_char, len: c_long, encoding: u32) -> u8;
    fn CFDataCreate(alloc: Ref, bytes: *const u8, len: c_long) -> Ref;
    fn CFArrayCreate(alloc: Ref, values: *const Ref, n: c_long, callbacks: *const c_void) -> Ref;
    fn CFErrorGetCode(e: Ref) -> c_long;
    fn CFErrorCopyDescription(e: Ref) -> Ref;
}

type ReadFn = unsafe extern "C" fn(*mut c_void, *mut u8, *mut usize) -> OSStatus;
type WriteFn = unsafe extern "C" fn(*mut c_void, *const u8, *mut usize) -> OSStatus;

const CLIENT: c_int = 1;
const STREAM: c_int = 0;
const BREAK_ON_SERVER_AUTH: c_int = 0;
const TLS_1_2: c_int = 8;
const UTF8: u32 = 0x0800_0100;
/// The handshake stops here for this end to judge the certificate
const SERVER_AUTH_COMPLETED: OSStatus = -9841;
const CLOSED_GRACEFUL: OSStatus = -9805;
const CLOSED_ABORT: OSStatus = -9806;
const WOULD_BLOCK: OSStatus = -9803;

/// Something of Core Foundation, given back at the end.
struct Owned(Ref);

impl Owned {
    fn new(x: Ref) -> Result<Self, String> {
        if x.is_null() { Err("TLS: macOS is out of memory".into()) } else { Ok(Self(x)) }
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: not null, and this is its one owner
        unsafe { CFRelease(self.0) }
    }
}

struct Line {
    wire: Wire,
    /// What went wrong on it, as Secure Transport only hears a number
    error: Option<io::Error>,
}

struct Conn {
    ssl: Owned,
    /// Secure Transport has this address too, so it is only reached through the pointer. Freed by Drop
    line: *mut Line,
    broken: bool,
    open: bool,
}
// SAFETY: a connection may move to another thread; `&mut self` keeps it to one at a time
unsafe impl Send for Conn {}

impl Drop for Conn {
    fn drop(&mut self) {
        // SAFETY: `line` was made by Box::into_raw and is freed here only. Nothing calls back after SSLClose: releasing
        // the context (after this, as a field) doesn't read or write
        unsafe {
            if self.open && !self.broken {
                (*self.line).wire.timeout = (*self.line).wire.timeout.min(GOODBYE);
                SSLClose(self.ssl.0);
            }
            SSLSetConnection(self.ssl.0, null_mut());
            drop(Box::from_raw(self.line));
        }
    }
}

/// Secure Transport wants `len` bytes: all of them, or an error.
unsafe extern "C" fn read_wire(line: *mut c_void, data: *mut u8, len: *mut usize) -> OSStatus {
    // SAFETY: the pointers are the ones of SSLSetConnection and of Secure Transport; nothing else uses `line` meanwhile
    unsafe {
        if line.is_null() {
            return CLOSED_ABORT;
        }
        let line = &mut *line.cast::<Line>();
        let want = *len;
        *len = 0;
        while *len < want {
            // (the memory may be new: it is only written to)
            std::ptr::write_bytes(data.add(*len), 0, want - *len);
            let rest = std::slice::from_raw_parts_mut(data.add(*len), want - *len);
            let e = match line.wire.read(rest) {
                Ok(0) => io::Error::new(io::ErrorKind::UnexpectedEof, "the connection was cut off"),
                Ok(n) => {
                    *len += n;
                    continue;
                }
                Err(e) => e,
            };
            // (after a timeout it can go on: what has come so far is kept)
            let status = if e.kind() == io::ErrorKind::TimedOut { WOULD_BLOCK } else { CLOSED_ABORT };
            line.error = Some(e);
            return status;
        }
        0
    }
}

unsafe extern "C" fn write_wire(line: *mut c_void, data: *const u8, len: *mut usize) -> OSStatus {
    // SAFETY: as in read_wire
    unsafe {
        if line.is_null() {
            return CLOSED_ABORT;
        }
        let line = &mut *line.cast::<Line>();
        match line.wire.write_all(std::slice::from_raw_parts(data, *len)) {
            Ok(()) => 0,
            Err(e) => {
                *len = 0;
                line.error = Some(e);
                CLOSED_ABORT
            }
        }
    }
}

impl Conn {
    /// What went wrong: the connection's own error, or Secure Transport's number in words.
    fn failed(&mut self, status: OSStatus) -> io::Error {
        self.broken = true;
        // SAFETY: `line` is valid until Drop
        let line = unsafe { &mut *self.line };
        line.error.take().unwrap_or_else(|| {
            let what = match status {
                -9800 | -9847 | -9849 => "the server doesn't speak TLS, or breaks its rules",
                -9801 | -9824 | -9836 => "no version or cipher in common (macOS speaks TLS 1.2 here; LYN_TLS=openssl knows 1.3)",
                _ => "refused",
            };
            io::Error::new(io::ErrorKind::InvalidData, format!("TLS failed: {} ({})", what, status))
        })
    }

    /// The system's judgement of the server's certificate.
    fn judge(&self, host: &Host) -> Result<(), String> {
        let fail = |what: &str, s: OSStatus| format!("TLS: macOS can't {} ({})", what, s);
        // SAFETY: each object is checked and owned by an `Owned`; the arrays keep what is in them
        unsafe {
            let mut trust = null();
            let s = SSLCopyPeerTrust(self.ssl.0, &mut trust);
            if s != 0 || trust.is_null() {
                return Err(format!("TLS: '{}' has no certificate ({})", host.name, s));
            }
            let trust = Owned(trust);
            let name = Owned::new(CFStringCreateWithBytes(null(), host.name.as_ptr(), host.name.len() as c_long, UTF8, 0))?;
            let policy = Owned::new(SecPolicyCreateSSL(1, name.0))?;
            match SecTrustSetPolicies(trust.0, policy.0) {
                0 => {}
                s => return Err(fail("set the host to check", s)),
            }
            // (an address in the certificate, of its issuer, isn't asked: that would be a request the server chooses)
            match SecTrustSetNetworkFetchAllowed(trust.0, 0) {
                0 => {}
                s => return Err(fail("judge the certificate", s)),
            }
            let roots = ROOTS.read().held();
            if !roots.1.is_empty() {
                let mut certs = Vec::new();
                for der in &roots.1 {
                    let data = Owned::new(CFDataCreate(null(), der.as_ptr(), der.len() as c_long))?;
                    let cert = SecCertificateCreateWithData(null(), data.0);
                    if cert.is_null() {
                        return Err("TLS: macOS can't read a certificate that was given to trust()".into());
                    }
                    certs.push(Owned(cert));
                }
                let list: Vec<Ref> = certs.iter().map(|c| c.0).collect();
                let list = Owned::new(CFArrayCreate(null(), list.as_ptr(), list.len() as c_long, &raw const kCFTypeArrayCallBacks))?;
                let s = SecTrustSetAnchorCertificates(trust.0, list.0);
                let s = if s == 0 { SecTrustSetAnchorCertificatesOnly(trust.0, 0) } else { s };
                if s != 0 {
                    return Err(fail("add a certificate that was given to trust()", s));
                }
            }
            drop(roots);
            let mut error = null();
            let good = SecTrustEvaluateWithError(trust.0, &mut error);
            let error = (!error.is_null()).then(|| Owned(error));
            if good {
                return Ok(());
            }
            Err(match error.as_ref().map_or(0, |e| CFErrorGetCode(e.0)) {
                -67602 => Bad::Host,
                -67818 | -67819 => Bad::Expired,
                -67843 | -25318 => Bad::Unknown,
                _ => Bad::Other(error.as_ref().map_or("no reason given".into(), |e| format!("{} ({})", words(e.0), CFErrorGetCode(e.0)))),
            }
            .say(&host.name))
        }
    }
}

unsafe fn words(error: Ref) -> String {
    let mut buf = [0u8; 512];
    // SAFETY: the text is checked and owned; it is written with a 0 at the end, in at most 512 bytes
    unsafe {
        let Ok(text) = Owned::new(CFErrorCopyDescription(error)) else { return String::new() };
        if CFStringGetCString(text.0, buf.as_mut_ptr().cast(), buf.len() as c_long, UTF8) == 0 {
            return "no reason given".into();
        }
    }
    std::ffi::CStr::from_bytes_until_nul(&buf).map_or(String::new(), |s| s.to_string_lossy().into_owned())
}

impl Session for Conn {
    fn wire(&mut self) -> &mut Wire {
        // SAFETY: `line` is valid until Drop, and Secure Transport isn't running while `self` is borrowed
        unsafe { &mut (*self.line).wire }
    }
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.broken {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "the connection has failed"));
        }
        let mut done = 0;
        // SAFETY: at most `want` bytes are written to `buf`, which is as long or longer
        let status = unsafe {
            // It would wait until all it is asked for has come. So: what it has already, or else one byte
            let mut ready = 0;
            SSLGetBufferedReadSize(self.ssl.0, &mut ready);
            let want = buf.len().min(ready.max(1));
            SSLRead(self.ssl.0, buf.as_mut_ptr().cast(), want, &mut done)
        };
        match status {
            _ if done > 0 => Ok(done),
            0 | CLOSED_GRACEFUL => Ok(0),
            WOULD_BLOCK => {
                let e = self.failed(WOULD_BLOCK);
                self.broken = false;
                Err(e)
            }
            s => Err(self.failed(s)),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.broken {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "the connection has failed"));
        }
        let buf = &buf[..buf.len().min(16 * 1024)];
        let mut done = 0;
        // SAFETY: it reads `buf`
        match unsafe { SSLWrite(self.ssl.0, buf.as_ptr().cast(), buf.len(), &mut done) } {
            0 => Ok(done),
            s => Err(self.failed(s)),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.wire().flush()
    }
}

pub(super) fn connect(wire: Wire, host: &Host) -> Result<Box<dyn Session>, String> {
    // SAFETY: the context is checked and owned. `line` stays where it is until Drop, which first takes it from the context
    let mut c = unsafe {
        let ssl = Owned::new(SSLCreateContext(null(), CLIENT, STREAM))?;
        let c = Conn { ssl, line: Box::into_raw(Box::new(Line { wire, error: None })), broken: false, open: false };
        let s = c.ssl.0;
        let mut set = SSLSetIOFuncs(s, read_wire, write_wire);
        for next in [
            SSLSetConnection(s, c.line.cast()),
            SSLSetProtocolVersionMin(s, TLS_1_2),
            // It stops before it would trust the server, and `judge` decides
            SSLSetSessionOption(s, BREAK_ON_SERVER_AUTH, 1),
            if host.is_ip { 0 } else { SSLSetPeerDomainName(s, host.name.as_ptr().cast(), host.name.len()) },
        ] {
            set = if set == 0 { next } else { set };
        }
        if set != 0 {
            return Err(format!("TLS: macOS can't make a connection ({})", set));
        }
        c
    };
    let mut judged = false;
    loop {
        // SAFETY: the context is valid, and `c.line` isn't borrowed
        match unsafe { SSLHandshake(c.ssl.0) } {
            0 if judged => break,
            0 => return Err(format!("TLS: '{}' has no certificate", host.name)),
            SERVER_AUTH_COMPLETED if !judged => {
                c.judge(host)?;
                judged = true;
            }
            s => return Err(format!("TLS: the handshake with '{}' failed: {}", host.name, c.failed(s))),
        }
    }
    let mut version = 0;
    // SAFETY: as above
    if unsafe { SSLGetNegotiatedProtocolVersion(c.ssl.0, &mut version) } != 0 || version < TLS_1_2 {
        return Err(format!("TLS: '{}' has an old version of TLS", host.name));
    }
    c.open = true;
    Ok(Box::new(c))
}
