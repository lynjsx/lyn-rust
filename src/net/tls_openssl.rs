//! TLS by OpenSSL 3, 4 or 1.1.1, which is loaded when the first connection needs it. OpenSSL never sees the socket: it
//! reads and writes memory, and `Wire` does the rest, with its time limits.

use std::ffi::{c_char, c_int, c_long, c_uchar, c_ulong, c_void, CStr, CString};
use std::io::{self, Read, Write};
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, OnceLock};

use super::{Bad, Host, Session, Wire, GOODBYE, ROOTS};

type Ptr = *mut c_void;

#[cfg_attr(target_os = "linux", link(name = "dl"))]
unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> Ptr;
    fn dlsym(lib: Ptr, name: *const c_char) -> Ptr;
}
const RTLD_NOW: c_int = 2; // (the same number on Linux, macOS and the BSDs)

macro_rules! library {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// The functions of OpenSSL that are used, as its header files have them.
        #[allow(non_snake_case)]
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
            /// `SSL_get1_peer_certificate`, which 1.1.1 calls `SSL_get_peer_certificate`
            peer_certificate: unsafe extern "C" fn(Ptr) -> Ptr,
        }
        impl Api {
            unsafe fn load(lib: Ptr) -> Result<Api, String> {
                Ok(Api {
                    $($name: {
                        let p = unsafe { dlsym(lib, concat!(stringify!($name), "\0").as_ptr().cast()) };
                        if p.is_null() { return Err(concat!("it has no ", stringify!($name)).into()); }
                        unsafe { std::mem::transmute::<Ptr, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(p) }
                    },)*
                    peer_certificate: {
                        let mut p = unsafe { dlsym(lib, c"SSL_get1_peer_certificate".as_ptr()) };
                        if p.is_null() { p = unsafe { dlsym(lib, c"SSL_get_peer_certificate".as_ptr()) }; }
                        if p.is_null() { return Err("it has no SSL_get1_peer_certificate".into()); }
                        unsafe { std::mem::transmute::<Ptr, unsafe extern "C" fn(Ptr) -> Ptr>(p) }
                    },
                })
            }
        }
    };
}

library! {
    OpenSSL_version_num: fn() -> c_ulong;
    TLS_client_method: fn() -> Ptr;
    SSL_CTX_new: fn(Ptr) -> Ptr;
    SSL_CTX_free: fn(Ptr);
    SSL_CTX_ctrl: fn(Ptr, c_int, c_long, Ptr) -> c_long;
    SSL_CTX_set_verify: fn(Ptr, c_int, Ptr);
    SSL_CTX_set_default_verify_paths: fn(Ptr) -> c_int;
    SSL_CTX_get_cert_store: fn(Ptr) -> Ptr;
    X509_STORE_add_cert: fn(Ptr, Ptr) -> c_int;
    d2i_X509: fn(*mut Ptr, *mut *const c_uchar, c_long) -> Ptr;
    X509_free: fn(Ptr);
    SSL_new: fn(Ptr) -> Ptr;
    SSL_free: fn(Ptr);
    SSL_ctrl: fn(Ptr, c_int, c_long, Ptr) -> c_long;
    SSL_get0_param: fn(Ptr) -> Ptr;
    X509_VERIFY_PARAM_set_hostflags: fn(Ptr, u32);
    X509_VERIFY_PARAM_set1_host: fn(Ptr, *const c_char, usize) -> c_int;
    X509_VERIFY_PARAM_set1_ip_asc: fn(Ptr, *const c_char) -> c_int;
    BIO_s_mem: fn() -> Ptr;
    BIO_new: fn(Ptr) -> Ptr;
    BIO_free: fn(Ptr) -> c_int;
    BIO_read: fn(Ptr, Ptr, c_int) -> c_int;
    BIO_write: fn(Ptr, *const c_void, c_int) -> c_int;
    SSL_set_bio: fn(Ptr, Ptr, Ptr);
    SSL_connect: fn(Ptr) -> c_int;
    SSL_read: fn(Ptr, Ptr, c_int) -> c_int;
    SSL_write: fn(Ptr, *const c_void, c_int) -> c_int;
    SSL_shutdown: fn(Ptr) -> c_int;
    SSL_get_error: fn(Ptr, c_int) -> c_int;
    SSL_get_verify_result: fn(Ptr) -> c_long;
    SSL_version: fn(Ptr) -> c_int;
    X509_verify_cert_error_string: fn(c_long) -> *const c_char;
    ERR_clear_error: fn();
    ERR_get_error: fn() -> c_ulong;
    ERR_error_string_n: fn(c_ulong, *mut c_char, usize);
}

const SSL_VERIFY_PEER: c_int = 1;
const SSL_CTRL_SET_MIN_PROTO_VERSION: c_int = 123;
const SSL_CTRL_SET_TLSEXT_HOSTNAME: c_int = 55;
const TLS1_2_VERSION: c_int = 0x0303;
const X509_CHECK_FLAG_NO_PARTIAL_WILDCARDS: u32 = 0x4;
const X509_CHECK_FLAG_NEVER_CHECK_SUBJECT: u32 = 0x20;
const SSL_ERROR_SSL: c_int = 1;
const SSL_ERROR_WANT_READ: c_int = 2;
const SSL_ERROR_WANT_WRITE: c_int = 3;
const SSL_ERROR_ZERO_RETURN: c_int = 6;

#[cfg(target_os = "macos")]
const LIBRARIES: &[&CStr] = &[c"/opt/homebrew/opt/openssl@3/lib/libssl.3.dylib", c"/usr/local/opt/openssl@3/lib/libssl.3.dylib"];
#[cfg(not(target_os = "macos"))]
const LIBRARIES: &[&CStr] = &[c"libssl.so.3", c"libssl.so.4", c"libssl.so.1.1"];

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        let mut why = String::new();
        for name in LIBRARIES {
            // SAFETY: a library by its name. It stays loaded, so its functions stay valid
            let lib = unsafe { dlopen(name.as_ptr(), RTLD_NOW) };
            if lib.is_null() {
                continue;
            }
            // SAFETY: the types are those of OpenSSL's header files, and `load` refuses a library without one of them
            match unsafe { Api::load(lib) } {
                Ok(a) if unsafe { (a.OpenSSL_version_num)() } >= 0x1010100f => return Ok(a),
                Ok(_) => why = format!(" ({} is older than 1.1.1)", name.to_string_lossy()),
                Err(e) => why = format!(" ({}: {})", name.to_string_lossy(), e),
            }
        }
        let how = if cfg!(target_os = "macos") { "brew install openssl@3" } else { "on Debian and Ubuntu: apt install libssl3 ca-certificates" };
        Err(format!("TLS needs the library of OpenSSL 3 (libssl), which isn't there{}. Install it: {}", why, how))
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// The oldest error that OpenSSL has kept for this thread, in its words.
fn reason(api: &Api) -> String {
    let mut buf = [0 as c_char; 256];
    // SAFETY: it writes at most 256 bytes, with a 0 at the end
    unsafe {
        let code = (api.ERR_get_error)();
        if code == 0 {
            return "no reason given".into();
        }
        (api.ERR_error_string_n)(code, buf.as_mut_ptr(), buf.len());
        let all = CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned();
        // ("error:0A00010B:SSL routines::wrong version number": the end says what it is)
        all.rsplit(':').next().filter(|s| !s.is_empty()).unwrap_or(&all).to_string()
    }
}

/// What connections have in common: the trusted authorities and the lowest version.
struct Context {
    ctx: Ptr,
    api: &'static Api,
}
// SAFETY: an SSL_CTX may be used by several threads; it isn't changed after it is made
unsafe impl Send for Context {}
unsafe impl Sync for Context {}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: made by SSL_CTX_new; connections that still use it hold a reference of their own
        unsafe { (self.api.SSL_CTX_free)(self.ctx) }
    }
}

/// (reading the system's authorities takes a while, so it is done once, and again after `trust()`)
fn context(api: &'static Api) -> Result<Arc<Context>, String> {
    static LAST: Mutex<Option<(u64, Arc<Context>)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let roots = ROOTS.read().unwrap();
    if let Some((n, c)) = last.as_ref() {
        if *n == roots.0 {
            return Ok(c.clone());
        }
    }
    let fail = |what: &str| format!("TLS: OpenSSL can't {}: {}", what, reason(api));
    // SAFETY: the pointers come from OpenSSL and are checked; `c` frees the context on every way out
    unsafe {
        (api.ERR_clear_error)();
        let ctx = (api.SSL_CTX_new)((api.TLS_client_method)());
        if ctx.is_null() {
            return Err(fail("start"));
        }
        let c = Context { ctx, api };
        if (api.SSL_CTX_ctrl)(ctx, SSL_CTRL_SET_MIN_PROTO_VERSION, TLS1_2_VERSION as c_long, null_mut()) != 1 {
            return Err(fail("ask for TLS 1.2"));
        }
        (api.SSL_CTX_set_verify)(ctx, SSL_VERIFY_PEER, null_mut());
        if (api.SSL_CTX_set_default_verify_paths)(ctx) != 1 {
            return Err(fail("read the system's authorities"));
        }
        let store = (api.SSL_CTX_get_cert_store)(ctx);
        for der in &roots.1 {
            let mut p = der.as_ptr();
            let cert = (api.d2i_X509)(null_mut(), &mut p, der.len() as c_long);
            if cert.is_null() {
                return Err(fail("read a certificate that was given to trust()"));
            }
            let added = (api.X509_STORE_add_cert)(store, cert);
            (api.X509_free)(cert);
            if added != 1 {
                return Err(fail("add a certificate that was given to trust()"));
            }
        }
        (api.ERR_clear_error)();
        let c = Arc::new(c);
        *last = Some((roots.0, c.clone()));
        Ok(c)
    }
}

struct Conn {
    ssl: Ptr,
    /// What came in for OpenSSL to read, and what it wants to send. They belong to `ssl`
    incoming: Ptr,
    outgoing: Ptr,
    api: &'static Api,
    wire: Wire,
    /// After an error OpenSSL mustn't be asked for more
    broken: bool,
    /// Something that had to be sent wasn't
    stuck: bool,
    open: bool,
}
// SAFETY: a connection may move to another thread; `&mut self` keeps it to one at a time
unsafe impl Send for Conn {}

impl Drop for Conn {
    fn drop(&mut self) {
        // SAFETY: `ssl` is valid until here, and frees both BIOs
        unsafe {
            if self.open && !self.broken {
                (self.api.ERR_clear_error)();
                (self.api.SSL_shutdown)(self.ssl);
                self.wire.timeout = self.wire.timeout.min(GOODBYE);
                let _ = self.send();
            }
            (self.api.SSL_free)(self.ssl);
        }
    }
}

impl Conn {
    /// Sends what OpenSSL has written.
    fn send(&mut self) -> io::Result<()> {
        let mut buf = [0u8; 16 * 1024];
        loop {
            // SAFETY: it writes at most as much as fits in `buf`
            let n = unsafe { (self.api.BIO_read)(self.outgoing, buf.as_mut_ptr().cast(), buf.len() as c_int) };
            if n <= 0 {
                return Ok(());
            }
            self.wire.write_all(&buf[..n as usize]).inspect_err(|_| self.stuck = true)?;
        }
    }

    /// Waits for more, and gives it to OpenSSL.
    fn receive(&mut self) -> io::Result<()> {
        let mut buf = [0u8; 16 * 1024];
        let n = self.wire.read(&mut buf)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the connection was cut off"));
        }
        // SAFETY: it reads the `n` bytes that are there. (A BIO in memory takes all of them)
        let took = unsafe { (self.api.BIO_write)(self.incoming, buf.as_ptr().cast(), n as c_int) };
        if took == n as c_int { Ok(()) } else { Err(io::Error::other("OpenSSL is out of memory")) }
    }

    /// Does `step` until it is done, with what it wants to read and send: its result, or 0 when the server has ended the
    /// connection as it should.
    fn until_done(&mut self, step: impl Fn(&Api, Ptr) -> c_int) -> io::Result<c_int> {
        if self.broken {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "the connection has failed"));
        }
        let r = self.steps(step);
        // (after waiting in vain for the server it can go on)
        self.broken |= r.as_ref().is_err_and(|e| e.kind() != io::ErrorKind::TimedOut) || self.stuck;
        r
    }

    fn steps(&mut self, step: impl Fn(&Api, Ptr) -> c_int) -> io::Result<c_int> {
        loop {
            // SAFETY: `ssl` is valid. SSL_get_error needs an empty list of errors before, and no other call in between
            let (n, e) = unsafe {
                (self.api.ERR_clear_error)();
                let n = step(self.api, self.ssl);
                (n, if n > 0 { 0 } else { (self.api.SSL_get_error)(self.ssl, n) })
            };
            let why = (e == SSL_ERROR_SSL).then(|| reason(self.api));
            let sent = self.send(); // (an alert too, which says why this end gives up)
            match e {
                0 => return sent.map(|_| n),
                SSL_ERROR_WANT_READ => {
                    sent?;
                    self.receive()?;
                }
                SSL_ERROR_WANT_WRITE => sent?,
                SSL_ERROR_ZERO_RETURN => return Ok(0),
                _ => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("TLS failed: {}", why.unwrap_or_else(|| "no reason given".into())))),
            }
        }
    }
}

impl Session for Conn {
    fn wire(&mut self) -> &mut Wire {
        &mut self.wire
    }
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let (p, len) = (buf.as_mut_ptr(), buf.len().min(c_int::MAX as usize) as c_int);
        // SAFETY: it writes at most `len` bytes to `buf`, which outlives the call
        self.until_done(|api, ssl| unsafe { (api.SSL_read)(ssl, p.cast(), len) }).map(|n| n as usize)
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // (one record's worth: so the time limit is for a piece, not for all of a large body)
        let buf = &buf[..buf.len().min(16 * 1024)];
        // SAFETY: it reads `buf`, which is the same when it is called again
        match self.until_done(|api, ssl| unsafe { (api.SSL_write)(ssl, buf.as_ptr().cast(), buf.len() as c_int) })? {
            0 => Err(io::Error::new(io::ErrorKind::BrokenPipe, "the server has ended the connection")),
            n => Ok(n as usize),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.wire.flush()
    }
}

pub(super) fn connect(wire: Wire, host: &Host) -> Result<Box<dyn Session>, String> {
    let api = api()?;
    let context = context(api)?;
    let name = CString::new(host.name.as_str()).map_err(|_| "TLS: the host name has a 0 in it")?;
    let fail = |what: &str| format!("TLS: OpenSSL can't {}: {}", what, reason(api));
    // SAFETY: the pointers come from OpenSSL and are checked. From `Conn` on, its Drop frees everything
    let mut c = unsafe {
        (api.ERR_clear_error)();
        let ssl = (api.SSL_new)(context.ctx);
        if ssl.is_null() {
            return Err(fail("make a connection"));
        }
        let (incoming, outgoing) = ((api.BIO_new)((api.BIO_s_mem)()), (api.BIO_new)((api.BIO_s_mem)()));
        if incoming.is_null() || outgoing.is_null() {
            for b in [incoming, outgoing] {
                if !b.is_null() {
                    (api.BIO_free)(b);
                }
            }
            (api.SSL_free)(ssl);
            return Err(fail("make a connection"));
        }
        (api.SSL_set_bio)(ssl, incoming, outgoing);
        let c = Conn { ssl, incoming, outgoing, api, wire, broken: false, stuck: false, open: false };

        // Who the certificate has to be for: part of the check, so the handshake fails when it isn't
        let param = (api.SSL_get0_param)(ssl);
        if param.is_null() {
            return Err(fail("set the host to check"));
        }
        (api.X509_VERIFY_PARAM_set_hostflags)(param, X509_CHECK_FLAG_NO_PARTIAL_WILDCARDS | X509_CHECK_FLAG_NEVER_CHECK_SUBJECT);
        let set = if host.is_ip {
            (api.X509_VERIFY_PARAM_set1_ip_asc)(param, name.as_ptr())
        } else {
            (api.X509_VERIFY_PARAM_set1_host)(param, name.as_ptr(), host.name.len())
        };
        if set != 1 {
            return Err(fail("set the host to check"));
        }
        if !host.is_ip && (api.SSL_ctrl)(ssl, SSL_CTRL_SET_TLSEXT_HOSTNAME, 0, name.as_ptr().cast_mut().cast()) != 1 {
            return Err(fail("set the host to ask for"));
        }
        c
    };
    // SAFETY: `ssl` is valid in `until_done`
    let done = c.until_done(|api, ssl| unsafe { (api.SSL_connect)(ssl) });
    // SAFETY: `ssl` is valid, and the text that the last one gives is OpenSSL's own and stays
    let verified = unsafe { (api.SSL_get_verify_result)(c.ssl) };
    if verified != 0 {
        return Err(match verified {
            62 | 64 => Bad::Host,
            9 | 10 => Bad::Expired,
            2 | 18 | 19 | 20 | 21 => Bad::Unknown,
            // SAFETY: a text of OpenSSL's own, which stays
            n => Bad::Other(unsafe { CStr::from_ptr((api.X509_verify_cert_error_string)(n)) }.to_string_lossy().into_owned()),
        }
        .say(&host.name));
    }
    match done {
        Ok(1) => {}
        Ok(_) => return Err(format!("TLS: '{}' ended the handshake", host.name)),
        Err(e) => return Err(format!("TLS: the handshake with '{}' failed: {}", host.name, e)),
    }
    // What the handshake has made sure of already, asked once more: there is a certificate, and the version is new enough
    // SAFETY: `ssl` is valid; the certificate has a reference of its own, which is given back
    unsafe {
        let cert = (api.peer_certificate)(c.ssl);
        if cert.is_null() || (api.SSL_version)(c.ssl) < TLS1_2_VERSION {
            if !cert.is_null() {
                (api.X509_free)(cert);
            }
            return Err(format!("TLS: '{}' has no certificate, or an old version of TLS", host.name));
        }
        (api.X509_free)(cert);
    }
    c.open = true;
    Ok(Box::new(c))
}

