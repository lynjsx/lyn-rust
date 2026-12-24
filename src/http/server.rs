//! Multi-threaded HTTP/1.1 TCP Server with security hardening:
//! - Bounded active connections (`max_connections = 512`, returning HTTP `503` beyond limit)
//! - Early `Content-Length` rejection (`413 Payload Too Large`) BEFORE reading/buffering the body (H-06)
//! - Chunked transfer-encoding decoder with size limit enforcement
//! - Header size cap (64 KiB), and time limits for a whole request, not only for each part of it
//! - An answer to what isn't read to its end arrives: the rest is read for a moment, as closing at once would take it back
//! - Graceful stop handle (`ServerHandle`) for clean E2E tests and production shutdown.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::http::app::App;
use crate::http::request::Request;
use crate::http::response::Response;
use crate::http::security::is_token;

pub const DEFAULT_MAX_CONNECTIONS: usize = 512;
pub const MAX_HEADER_BYTES: usize = 64 * 1024;
/// How long the line with a chunk's size may be
const MAX_CHUNK_LINE: u64 = 4096;
/// A body may take the time for reading, and a second more for each of these: whoever is slower holds a place for nothing
const SLOWEST_BYTES_PER_SEC: u64 = 4096;
/// How long, and how much, is still read of a request that has its answer already
const REST_TIME: Duration = Duration::from_secs(10);
const REST_BYTES: u64 = 64 * 1024 * 1024;
/// As many as get a 503 at once. Who comes then waits until one of them is done
const TURNED_AWAY: usize = 64;

#[derive(Debug, Clone)]
pub struct ListenOptions {
    pub host: String,
    pub port: u16,
    pub max_connections: usize,
    pub read_timeout_secs: u64,
    pub write_timeout_secs: u64,
}

impl Default for ListenOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 8080,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            read_timeout_secs: 15,
            write_timeout_secs: 15,
        }
    }
}

pub struct ServerHandle {
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl ServerHandle {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Poke listener to break accept loop promptly
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(50));
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Spawns a non-blocking background HTTP server (ideal for E2E tests and multi-service `--split`).
pub fn spawn(app: Arc<App>, opts: ListenOptions) -> std::io::Result<ServerHandle> {
    let bind_addr = format!("{}:{}", opts.host, opts.port);
    let listener = TcpListener::bind(&bind_addr)?;
    let addr = listener.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);

    let join = thread::spawn(move || {
        serve_listener(listener, app, opts, stop_clone);
    });

    Ok(ServerHandle {
        addr,
        stop,
        join: Some(join),
    })
}

/// Runs the HTTP server in the foreground until interrupted.
pub fn serve_blocking(app: Arc<App>, opts: ListenOptions) -> std::io::Result<()> {
    allow_files(opts.max_connections as u64 * 2 + 256);
    let bind_addr = format!("{}:{}", opts.host, opts.port);
    let listener = TcpListener::bind(&bind_addr)?;
    let stop = Arc::new(AtomicBool::new(false));
    serve_listener(listener, app, opts, stop);
    Ok(())
}

/// Lets this process have so many files and connections open, if the system does: macOS begins with 256.
#[cfg(unix)]
fn allow_files(n: u64) {
    #[repr(C)]
    struct Limit {
        now: u64,
        most: u64,
    }
    unsafe extern "C" {
        fn getrlimit(what: i32, limit: *mut Limit) -> i32;
        fn setrlimit(what: i32, limit: *const Limit) -> i32;
    }
    const FILES: i32 = if cfg!(target_os = "linux") { 7 } else { 8 };
    let mut l = Limit { now: 0, most: 0 };
    // SAFETY: both only read or write the two numbers, which 64-bit systems have as they are here
    if cfg!(target_pointer_width = "64") && unsafe { getrlimit(FILES, &mut l) } == 0 && l.now < n {
        l.now = n.min(l.most);
        unsafe { setrlimit(FILES, &l) };
    }
}

#[cfg(not(unix))]
fn allow_files(_: u64) {}

fn serve_listener(listener: TcpListener, app: Arc<App>, opts: ListenOptions, stop: Arc<AtomicBool>) {
    let active = Arc::new(AtomicUsize::new(0));
    let (away, turned) = sync_channel(TURNED_AWAY);
    // (ends with `away`. Without this thread, those that it would answer wait for a place)
    let turns_away = thread::Builder::new().spawn(move || turn_away(&turned)).is_ok();
    for incoming in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let stream = match incoming {
            Ok(s) => Arc::new(s),
            Err(_) => {
                // (no more files may be open: the visitor waits in the system's queue until one is closed)
                thread::sleep(Duration::from_millis(10));
                continue;
            }
        };
        let current = active.fetch_add(1, Ordering::SeqCst) + 1;
        let place = Place(Arc::clone(&active));
        let busy = |place: Place| {
            drop(place);
            refuse_busy(&away, stream.clone(), turns_away);
        };
        if current > opts.max_connections {
            busy(place);
            continue;
        }

        let (app_c, its) = (Arc::clone(&app), Arc::clone(&stream));
        let read_to = Duration::from_secs(opts.read_timeout_secs.max(1));
        let write_to = Duration::from_secs(opts.write_timeout_secs.max(1));
        let started = thread::Builder::new().spawn(move || {
            let _place = place;
            let _ = its.set_write_timeout(Some(write_to));
            handle_connection(&its, &app_c, read_to);
        });
        if started.is_err() {
            // (the system gives no more threads. The place was given back with what the thread would have run)
            refuse_busy(&away, stream, turns_away);
        }
    }
}

/// One of the connections that are served at once. It is given back however the connection ends, by a panic too.
struct Place(Arc<AtomicUsize>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A visitor for whom there is no place gets a 503. When there are too many of those too, the next ones wait.
fn refuse_busy(away: &SyncSender<Arc<TcpStream>>, stream: Arc<TcpStream>, turns_away: bool) {
    if turns_away {
        let _ = away.send(stream);
    } else {
        let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
        let _ = (&*stream).write_all(&Response::text(503, "Service Unavailable").to_http1_bytes());
        read_rest(&stream, Duration::from_millis(100));
    }
}

/// Answers 503 to those for whom there is no place, all in one thread: it reads what they still send, a little of each.
fn turn_away(turned: &Receiver<Arc<TcpStream>>) {
    let mut open: Vec<(Arc<TcpStream>, Instant)> = Vec::new();
    let answer = Response::text(503, "Service Unavailable").to_http1_bytes();
    let mut buf = [0u8; 16 * 1024];
    loop {
        // (with nobody left it waits here; with too many, the others wait)
        while open.len() < TURNED_AWAY {
            let next = if open.is_empty() { turned.recv().map_err(|_| TryRecvError::Disconnected) } else { turned.try_recv() };
            match next {
                Ok(s) => {
                    // (it fits into what the system keeps for a connection)
                    let _ = s.set_nonblocking(true);
                    let _ = (&*s).write_all(&answer);
                    let _ = s.shutdown(Shutdown::Write);
                    open.push((s, Instant::now() + Duration::from_secs(2)));
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        open.retain(|(s, until)| {
            let goes_on = match (&**s).read(&mut buf) {
                Ok(n) => n > 0,
                Err(e) => matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
            };
            goes_on && Instant::now() < *until
        });
        thread::sleep(Duration::from_millis(5));
    }
}

/// Ends a connection whose request wasn't read to its end. Closed at once, the system would tell the client that
/// something it sent got lost, and the answer would be gone with it.
fn read_rest(stream: &TcpStream, time: Duration) {
    let _ = stream.shutdown(Shutdown::Write);
    let until = Instant::now() + time;
    let (mut buf, mut left) = ([0u8; 16 * 1024], REST_BYTES);
    while left > 0 {
        let time = until.saturating_duration_since(Instant::now()).min(Duration::from_secs(2));
        if time.is_zero() || stream.set_read_timeout(Some(time)).is_err() {
            return;
        }
        match (&mut &*stream).read(&mut buf) {
            Ok(n) if n > 0 => left = left.saturating_sub(n as u64),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            _ => return,
        }
    }
}

/// What a connection sends, up to a time at which all of it has to be there.
struct Incoming<'a> {
    stream: &'a TcpStream,
    until: Instant,
    /// How long there may be nothing
    pause: Duration,
    /// With each byte there is a little more time, once the head is read
    in_body: bool,
}

impl Read for Incoming<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now()).min(self.pause);
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        let n = (&mut &*self.stream).read(buf)?;
        if self.in_body {
            self.until += Duration::from_micros(n as u64 * 1_000_000 / SLOWEST_BYTES_PER_SEC);
        }
        Ok(n)
    }
}

fn handle_connection(stream: &TcpStream, app: &App, read_to: Duration) {
    let peer_ip = stream
        .peer_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "0.0.0.0".to_string());

    let mut reader = BufReader::new(Incoming { stream, until: Instant::now() + read_to, pause: read_to, in_body: false });

    let mut left = MAX_HEADER_BYTES;
    let Some(request_line) = head_line(&mut reader, &mut left) else { return };
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return refuse(stream, if left == 0 { 431 } else { 400 });
    }

    let method = parts[0];
    let target = parts[1];
    let mut req = Request::new(method, target);
    req.remote_addr = peer_ip;

    loop {
        // (what stops before its head does is no request: a header that says for whom it is may be missing)
        let Some(line) = head_line(&mut reader, &mut left) else { return };
        if left == 0 {
            return refuse(stream, 431);
        }
        if line.is_empty() {
            break;
        }
        // A line that isn't a header, or goes on with the one before it, could hide the next one from somebody else
        let Some((name, value)) = line.split_once(':').filter(|(name, _)| is_token(name)) else {
            return refuse(stream, 400);
        };
        let value = value.trim();
        match req.header(name).map(str::to_string) {
            None => req.set_header(name, value),
            Some(_) if ["host", "content-length", "transfer-encoding"].iter().any(|n| name.eq_ignore_ascii_case(n)) => {
                return refuse(stream, 400);
            }
            Some(before) => req.set_header(name, format!("{}{} {}", before, if name.eq_ignore_ascii_case("cookie") { ";" } else { "," }, value)),
        }
    }

    // Determine effective body limit BEFORE reading the body (H-06)
    let limit = if req.path == app.rpc_path {
        app.rpc.max_body_bytes
    } else {
        app.max_upload_bytes
    };
    let body = reader.get_mut();
    (body.until, body.in_body) = (Instant::now() + read_to, true);

    if let Some(coding) = req.header("transfer-encoding") {
        if req.header("content-length").is_some() {
            return refuse(stream, 400); // (which of the two counts, others may see otherwise)
        }
        if !coding.trim().eq_ignore_ascii_case("chunked") {
            return refuse(stream, 501);
        }
        match read_chunked_body(&mut reader, limit) {
            Ok(body) => req.body = body,
            Err(408) => {
                let _ = (&mut &*stream).write_all(&Response::text(408, "Request Timeout").to_http1_bytes());
                return;
            }
            Err(status) => return refuse(stream, status),
        }
    } else if let Some(cl_str) = req.header("content-length") {
        // (digits alone: `parse` would take a sign too)
        let Some(cl) = cl_str.parse::<usize>().ok().filter(|_| cl_str.bytes().all(|b| b.is_ascii_digit())) else {
            return refuse(stream, 400);
        };
        // H-06: Reject oversized Content-Length BEFORE allocating/buffering body!
        if cl > limit {
            return refuse(stream, 413);
        }
        if cl > 0 {
            let mut buf = vec![0u8; cl];
            if let Err(e) = reader.read_exact(&mut buf) {
                if e.kind() != ErrorKind::UnexpectedEof {
                    let _ = (&mut &*stream).write_all(&Response::text(408, "Request Timeout").to_http1_bytes());
                }
                return;
            }
            req.body = buf;
        }
    }
    let more = !reader.buffer().is_empty();

    // (a handler that panics is the error of its own request)
    let res = catch_unwind(AssertUnwindSafe(|| app.handle(&mut req))).unwrap_or_else(|_| Response::text(500, "Internal Server Error"));
    let bytes = res.to_http1_bytes();
    // HEAD: everything about the answer, its length too, but not the answer
    let end = if req.method == "HEAD" { bytes.len() - res.body.len() } else { bytes.len() };
    let mut out = stream;
    let sent = out.write_all(&bytes[..end]).and_then(|()| out.flush());
    // What came behind the request is nobody's, and must not cost the answer
    let waits = |s: &TcpStream| s.set_nonblocking(true).is_ok() && matches!(s.peek(&mut [0]), Ok(1)) | s.set_nonblocking(false).is_err();
    if sent.is_ok() && (more || waits(stream)) {
        read_rest(stream, REST_TIME);
    }
}

/// The answer to what isn't handled: it can't be read as a request, or is too long. Then the rest of it is read, for a while.
fn refuse(mut stream: &TcpStream, status: u16) {
    let answer = match status {
        413 => Response::json_raw(413, r#"{"error":"Payload Too Large"}"#),
        _ => Response::text(status, Response::reason_phrase(status)),
    };
    if stream.write_all(&answer.to_http1_bytes()).is_ok() {
        read_rest(stream, REST_TIME);
    }
}

/// A line of a request's head without its end, or `None` when there is none anymore. `left` is how much of the head may
/// come, and 0 after too much. Bytes that aren't UTF-8 are replaced: they must not end the head.
fn head_line(reader: &mut impl BufRead, left: &mut usize) -> Option<String> {
    let mut line = Vec::new();
    reader.by_ref().take(*left as u64).read_until(b'\n', &mut line).ok()?;
    *left -= line.len();
    if *left > 0 && line.last() != Some(&b'\n') {
        return None;
    }
    let line = String::from_utf8_lossy(&line);
    Some(line.trim_end_matches(['\r', '\n']).to_string())
}

fn read_chunked_body<R: BufRead>(reader: &mut R, max_bytes: usize) -> Result<Vec<u8>, u16> {
    let late = |e: std::io::Error| if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) { 408u16 } else { 400 };
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        reader.by_ref().take(MAX_CHUNK_LINE).read_line(&mut size_line).map_err(late)?;
        if !size_line.ends_with('\n') {
            return Err(400);
        }
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex, 16).ok().filter(|_| hex.bytes().all(|b| b.is_ascii_hexdigit())).ok_or(400u16)?;
        if chunk_len == 0 {
            // (headers may come after the last one: they are for nobody here)
            let mut left = MAX_HEADER_BYTES;
            while let Some(line) = head_line(reader, &mut left) {
                match line.is_empty() {
                    _ if left == 0 => return Err(431),
                    true => return Ok(out),
                    false => {}
                }
            }
            return Err(400);
        }
        if chunk_len > max_bytes - out.len() {
            return Err(413);
        }
        let mut chunk = vec![0u8; chunk_len];
        reader.read_exact(&mut chunk).map_err(late)?;
        out.extend_from_slice(&chunk);
        let mut end = [0u8; 2];
        reader.read_exact(&mut end).map_err(late)?;
        if end != *b"\r\n" {
            return Err(400);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(at: SocketAddr, head: &str) -> String {
        let mut s = TcpStream::connect(at).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.write_all(head.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    /// A `next` of a link stays on this site however it is read: in every kind of redirect it goes out in ASCII, as one line.
    #[test]
    fn redirects_are_ascii() {
        let mut app = App::new();
        app.get("/sign-in", |r| Response::redirect(r.query_param("next").unwrap_or("/"), 303).unwrap_or_else(|_| Response::text(400, "elsewhere")));
        app.get("/away", |r| Response::redirect_external(&format!("https://pay.test{}", r.query_param("next").unwrap_or("/")), 302).unwrap());
        app.get("/by-hand", |r| {
            let mut res = Response::new(302, "");
            res.headers.push(("location".into(), r.query_param("next").unwrap_or("/").into()));
            res.headers.push(("X-Line\r\nX-More".into(), "1".into()));
            res.set_header("X-Name", "Zo\u{eb} \u{10a}\u{12f}").unwrap();
            res
        });
        let server = spawn(Arc::new(app), ListenOptions { port: 0, ..Default::default() }).unwrap();
        let locations = |path: &str| {
            let r = asked(server.addr, &format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n"));
            let (head, body) = r.split_once("\r\n\r\n").unwrap();
            assert!(body.is_empty() || body == "elsewhere", "{r}");
            assert!(!head.contains("\nX-More") && !head.contains("\nX-Injected"), "{r}");
            head.lines().filter_map(|l| l.split_once(": ")).filter(|l| l.0.eq_ignore_ascii_case("location")).map(|l| l.1.to_string()).collect::<Vec<_>>()
        };
        for next in ["/%C4%8D", "/%C4%AF/other.example", "/%C4%8D%C4%8AX-Injected:%201", "/%C4%8D%C4%8A%C4%8D%C4%8Abody", "/%F0%9F%8D%B5?q=%C3%A9"] {
            let sent = next.replace("%20", " ");
            let next = next.replace('?', "%3F");
            assert_eq!(locations(&format!("/sign-in?next={next}")), [sent.clone()]);
            assert_eq!(locations(&format!("/away?next={next}")), [format!("https://pay.test{sent}")]);
            assert_eq!(locations(&format!("/by-hand?next={next}")), [sent]);
        }
        for next in ["%C4%8D%C4%8A", "%C4%AF/other.example", "%C4%AF%C4%AFother.example", "/%0D%0AX-Injected:%201"] {
            assert!(locations(&format!("/sign-in?next={next}")).is_empty(), "{next}");
        }
        assert!(locations("/by-hand?next=/a%0D%0AX-Injected:%201").is_empty());
        // Another header has its characters whole, in UTF-8: none of their bytes is a sign of its own
        let named = asked(server.addr, "GET /by-hand HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(named.contains("\r\nX-Name: Zo\u{eb} \u{10a}\u{12f}\r\n"), "{named}");
        assert!("\u{10a}\u{12f}".bytes().all(|b| b >= 0x80));
    }

    /// Whatever ends a connection gives its place back: otherwise the server says 503 for good after enough of them.
    #[test]
    fn a_place_is_given_back() {
        let mut app = App::new();
        app.get("/ok", |_| Response::text(200, "fine"));
        app.get("/panics", |_| panic!("of this request alone"));
        app.post("/ok", |r| Response::text(200, r.body.len().to_string()));
        let server = spawn(Arc::new(app), ListenOptions { port: 0, max_connections: 2, ..Default::default() }).unwrap();
        // A client may have its answer before the server has given the place back: then 503 for a moment, never for long
        let asked = |head: &str| {
            for _ in 0..250 {
                let r = asked(server.addr, head);
                if !r.starts_with("HTTP/1.1 503") { return r; }
                thread::sleep(Duration::from_millis(20));
            }
            panic!("the places weren't given back")
        };
        let ok = || asked("GET /ok HTTP/1.1\r\nHost: localhost\r\n\r\n").starts_with("HTTP/1.1 200");
        for _ in 0..4 {
            assert!(ok());
            let r = asked("GET /panics HTTP/1.1\r\nHost: localhost\r\n\r\n");
            assert!(r.starts_with("HTTP/1.1 500") && !r.contains("alone"), "{r}");
        }
        // Sizes of chunks: more than there is room for, more than a number can say, none, and a line without an end
        let chunked = |body: &str| asked(&format!("POST /ok HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n{body}"));
        for (body, status) in [("1\r\na\r\nffffffffffffffff\r\n", 413), ("fffffffffffffffff\r\n", 400), ("-1\r\n", 400), ("+1\r\na\r\n0\r\n\r\n", 400), (&"0".repeat(5000), 400)] {
            for _ in 0..3 {
                assert!(ok());
                let r = chunked(body);
                assert!(r.starts_with(&format!("HTTP/1.1 {status}")), "{r}");
            }
        }
        for (length, status) in [("3", 200), ("+3", 400), ("-3", 400), ("0x3", 400), ("3.0", 400), ("", 400), ("99999999999999999999", 400), ("18446744073709551615", 413)] {
            let r = asked(&format!("POST /ok HTTP/1.1\r\nHost: localhost\r\nContent-Length: {length}\r\n\r\nabc"));
            assert!(r.starts_with(&format!("HTTP/1.1 {status}")), "{length}: {r}");
        }
        // A request line and a header longer than the head may be, and one that just fits
        for (head, status) in [(format!("GET /ok?{} HTTP/1.1\r\n", "a".repeat(70_000)), 431), (format!("GET /ok HTTP/1.1\r\nX-A: {}\r\n", "a".repeat(70_000)), 431), (format!("GET /ok HTTP/1.1\r\nX-A: {}\r\n", "a".repeat(65_000)), 200)] {
            let r = asked(&format!("{head}Host: localhost\r\n\r\n"));
            assert!(r.starts_with(&format!("HTTP/1.1 {status}")) && (status != 431 || r.starts_with("HTTP/1.1 431 Request Header Fields Too Large\r\n")), "{}", &r[..r.len().min(200)]);
        }
        assert!(ok() && chunked("2 ;x=y\r\nab\r\n1\r\nc\r\n0\r\n\r\n").ends_with("\r\n\r\n3"));
    }

    /// A client that sends all of its request before it reads gets the answer all the same, and what is too much isn't handled.
    #[test]
    fn an_early_answer_arrives() {
        let mut app = App::new();
        app.max_upload_bytes = 1000;
        app.get("/ok", |_| Response::text(200, "fine"));
        app.post("/ok", |r| Response::text(200, r.body.len().to_string()));
        let server = spawn(Arc::new(app), ListenOptions { port: 0, ..Default::default() }).unwrap();
        let big = "a".repeat(8 << 20);
        let sent_first = |request: &str| {
            let mut s = TcpStream::connect(server.addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            s.write_all(request.as_bytes()).unwrap_or_else(|e| panic!("{e}: {}", &request[..60]));
            thread::sleep(Duration::from_millis(50));
            let mut out = Vec::new();
            s.read_to_end(&mut out).unwrap_or_else(|e| panic!("{e}: {}", &request[..60]));
            String::from_utf8(out).unwrap()
        };
        let chunk = format!("{:x}\r\n{big}\r\n0\r\n\r\n", big.len());
        for (request, status) in [
            (format!("POST /ok HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{big}", big.len()), "413 Payload Too Large"),
            (format!("POST /ok HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n{chunk}"), "413 Payload Too Large"),
            (format!("POST /ok HTTP/1.1\r\nHost: localhost\r\nContent-Length: +3\r\n\r\n{big}"), "400 Bad Request"),
            (format!("GET /ok HTTP/1.1\r\nHost: localhost\r\nX-A: {big}\r\n\r\n"), "431 Request Header Fields Too Large"),
            (format!("GET /ok HTTP/1.1\r\nHost: localhost\r\nno header\r\n\r\n{big}"), "400 Bad Request"),
            (format!("POST /ok HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: gzip\r\n\r\n{big}"), "501 Not Implemented"),
            // (more than the request says)
            (format!("GET /ok HTTP/1.1\r\nHost: localhost\r\n\r\n{big}"), "200 OK"),
        ] {
            let r = sent_first(&request);
            assert!(r.starts_with(&format!("HTTP/1.1 {status}\r\n")), "{}: {r}", &request[..60]);
        }
    }

    /// How a body is sent must be clear, or somebody else reads another request in it.
    #[test]
    fn bodies_that_arent_clear() {
        let mut app = App::new();
        app.max_upload_bytes = 1000;
        app.post("/ok", |r| Response::text(200, r.body_str().to_string()));
        let server = spawn(Arc::new(app), ListenOptions { port: 0, ..Default::default() }).unwrap();
        let chunks = |n: usize| (0..n).map(|_| format!("190\r\n{}\r\n", "a".repeat(0x190))).collect::<String>() + "0\r\n\r\n";
        for (headers, body, status) in [
            ("Transfer-Encoding: Chunked", "2\r\nab\r\n0\r\nX-Later: 1\r\n\r\n".to_string(), 200),
            ("Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked", chunks(0), 400),
            ("Transfer-Encoding: chunked\r\nTransfer-Encoding: gzip", chunks(0), 400),
            ("Transfer-Encoding: chunked\r\nContent-Length: 5", chunks(0), 400),
            ("Transfer-Encoding: gzip, chunked", chunks(0), 501),
            ("Transfer-Encoding: xchunkedx", chunks(0), 501),
            ("Transfer-Encoding: identity", chunks(0), 501),
            ("Transfer-Encoding: chunked", "2\r\nabXX0\r\n\r\n".into(), 400),
            ("Transfer-Encoding: chunked", "2\r\nab\n0\r\n\r\n".into(), 400),
            ("Content-Length: 2\r\ncontent-length: 2", "ab".into(), 400),
            ("Content-Length: 2\r\nContent-Length: 3", "ab".into(), 400),
            ("Content-Length: 2, 2", "ab".into(), 400),
            ("Host: localhost\r\nContent-Length: 2", "ab".into(), 400),
            // The limit is for all chunks together: 400 bytes each
            ("Transfer-Encoding: chunked", chunks(2), 200),
            ("Transfer-Encoding: chunked", chunks(3), 413),
        ] {
            let r = asked(server.addr, &format!("POST /ok HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n\r\n{body}"));
            assert!(r.starts_with(&format!("HTTP/1.1 {status} ")), "{headers} {body}: {r}");
        }
    }

    /// Time is for a whole request: one that comes byte by byte doesn't keep its place, and is never handled.
    #[test]
    fn a_request_has_its_time() {
        let mut app = App::new();
        app.post("/ok", |r| Response::text(200, r.body.len().to_string()));
        let server = spawn(Arc::new(app), ListenOptions { port: 0, read_timeout_secs: 1, ..Default::default() }).unwrap();
        let slowly = |at_once: &str, slow: &str| {
            let mut s = TcpStream::connect(server.addr).unwrap();
            s.write_all(at_once.as_bytes()).unwrap();
            let start = Instant::now();
            for b in slow.bytes() {
                thread::sleep(Duration::from_millis(200));
                if s.write_all(&[b]).is_err() { break }
            }
            // (the server may be gone already: then this says so)
            let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            (out.split("\r\n").next().unwrap_or("").to_string(), start.elapsed())
        };
        let head = "POST /ok HTTP/1.1\r\nHost: localhost\r\nContent-Length: 10\r\n\r\n";
        assert_eq!(slowly(head, "abc").0, "HTTP/1.1 408 Request Timeout", "it stops in the middle");
        assert!(["", "HTTP/1.1 408 Request Timeout"].contains(&slowly(head, "abcdefghij").0.as_str()), "each byte is in time, all of them aren't");
        let chunked = head.replace("Content-Length: 10", "Transfer-Encoding: chunked");
        for slow in ["", "5", "5\r\nab", "2\r\nab"] {
            assert_eq!(slowly(&chunked, slow).0, "HTTP/1.1 408 Request Timeout", "{slow:?}");
        }
        assert_eq!(slowly("POST /ok HT", "TP/1.1\r\n\r\n").0, "");
        assert_eq!(slowly(&head.replace("10", "2"), "ab").0, "HTTP/1.1 200 OK");
        // A long body has more time, by what came of it
        let mut s = TcpStream::connect(server.addr).unwrap();
        s.write_all(b"POST /ok HTTP/1.1\r\nHost: localhost\r\nContent-Length: 40960\r\n\r\n").unwrap();
        for _ in 0..8 {
            s.write_all(&[b'a'; 5120]).unwrap();
            thread::sleep(Duration::from_millis(250));
        }
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.ends_with("40960"), "{out}");
    }

    /// With all places taken, visitors get a 503 or wait, and the server goes on when there are places again.
    #[test]
    fn more_visitors_than_places() {
        let mut app = App::new();
        app.get("/ok", |_| Response::text(200, "fine"));
        let server = spawn(Arc::new(app), ListenOptions { port: 0, max_connections: 3, ..Default::default() }).unwrap();
        let holds: Vec<TcpStream> = (0..3).map(|_| TcpStream::connect(server.addr).unwrap()).collect();
        thread::sleep(Duration::from_millis(100));
        let at = server.addr;
        let get = format!("GET /ok HTTP/1.1\r\nHost: localhost\r\nX-A: {}\r\n\r\n", "a".repeat(50_000));
        let all: Vec<String> = thread::scope(|s| {
            let one = || asked(at, &get);
            let running: Vec<_> = (0..TURNED_AWAY + 40).map(|_| s.spawn(one)).collect();
            running.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(all.iter().all(|r| r.starts_with("HTTP/1.1 503 Service Unavailable\r\n") && r.ends_with("Service Unavailable")), "{all:?}");
        drop(holds);
        let until = Instant::now() + Duration::from_secs(10);
        while !asked(at, &get).starts_with("HTTP/1.1 200") {
            assert!(Instant::now() < until, "the places weren't given back");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// What answers when there isn't even a thread for the ones without a place.
    #[test]
    fn a_visitor_without_a_thread() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = thread::spawn({
            let at = listener.local_addr().unwrap();
            move || asked(at, "GET / HTTP/1.1\r\n\r\n")
        });
        let (away, _turned) = sync_channel(1);
        refuse_busy(&away, Arc::new(listener.accept().unwrap().0), false);
        assert!(client.join().unwrap().starts_with("HTTP/1.1 503"));
    }
}
