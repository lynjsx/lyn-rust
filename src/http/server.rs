//! Multi-threaded HTTP/1.1 TCP Server with security hardening:
//! - Bounded active connections (`max_connections = 512`, returning HTTP `503` beyond limit)
//! - Early `Content-Length` rejection (`413 Payload Too Large`) BEFORE reading/buffering the body (H-06)
//! - Chunked transfer-encoding decoder with size limit enforcement
//! - Header size cap (64 KiB) and socket read/write timeouts
//! - Graceful stop handle (`ServerHandle`) for clean E2E tests and production shutdown.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::http::app::App;
use crate::http::request::Request;
use crate::http::response::Response;
use crate::http::security::is_token;

pub const DEFAULT_MAX_CONNECTIONS: usize = 512;
pub const MAX_HEADER_BYTES: usize = 64 * 1024;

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
    let bind_addr = format!("{}:{}", opts.host, opts.port);
    let listener = TcpListener::bind(&bind_addr)?;
    let stop = Arc::new(AtomicBool::new(false));
    serve_listener(listener, app, opts, stop);
    Ok(())
}

fn serve_listener(listener: TcpListener, app: Arc<App>, opts: ListenOptions, stop: Arc<AtomicBool>) {
    let active = Arc::new(AtomicUsize::new(0));
    for incoming in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(mut stream) = incoming else { continue };
        if stop.load(Ordering::SeqCst) {
            break;
        }

        let current = active.fetch_add(1, Ordering::SeqCst) + 1;
        if current > opts.max_connections {
            active.fetch_sub(1, Ordering::SeqCst);
            let res = Response::text(503, "Service Unavailable");
            let _ = stream.write_all(&res.to_http1_bytes());
            continue;
        }

        let app_c = Arc::clone(&app);
        let active_c = Arc::clone(&active);
        let read_to = Duration::from_secs(opts.read_timeout_secs);
        let write_to = Duration::from_secs(opts.write_timeout_secs);

        thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(read_to));
            let _ = stream.set_write_timeout(Some(write_to));
            handle_connection(stream, &app_c);
            active_c.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

fn handle_connection(mut stream: TcpStream, app: &App) {
    let peer_ip = stream
        .peer_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "0.0.0.0".to_string());

    let Ok(read_clone) = stream.try_clone() else { return };
    let mut reader = BufReader::new(read_clone);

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

    let is_chunked = req
        .header("transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false);

    if is_chunked {
        match read_chunked_body(&mut reader, limit) {
            Ok(body) => req.body = body,
            Err(413) => {
                let _ = stream.write_all(&Response::json_raw(413, r#"{"error":"Payload Too Large"}"#).to_http1_bytes());
                return;
            }
            Err(_) => {
                let _ = stream.write_all(&Response::text(400, "Invalid chunked body").to_http1_bytes());
                return;
            }
        }
    } else if let Some(cl_str) = req.header("content-length") {
        let Ok(cl) = cl_str.trim().parse::<usize>() else {
            let _ = stream.write_all(&Response::text(400, "Invalid Content-Length").to_http1_bytes());
            return;
        };
        // H-06: Reject oversized Content-Length BEFORE allocating/buffering body!
        if cl > limit {
            let _ = stream.write_all(&Response::json_raw(413, r#"{"error":"Payload Too Large"}"#).to_http1_bytes());
            return;
        }
        if cl > 0 {
            let mut buf = vec![0u8; cl];
            if reader.read_exact(&mut buf).is_err() {
                return;
            }
            req.body = buf;
        }
    }

    let res = app.handle(&mut req);
    let bytes = res.to_http1_bytes();
    // HEAD: everything about the answer, its length too, but not the answer
    let end = if req.method == "HEAD" { bytes.len() - res.body.len() } else { bytes.len() };
    let _ = stream.write_all(&bytes[..end]);
    let _ = stream.flush();
}

/// The answer to what can't be read as a request.
fn refuse(mut stream: TcpStream, status: u16) {
    let _ = stream.write_all(&Response::text(status, if status == 431 { "Request Header Fields Too Large" } else { "Bad Request" }).to_http1_bytes());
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
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        if reader.read_line(&mut size_line).map_err(|_| 400u16)? == 0 {
            return Err(400);
        }
        let hex = size_line.trim().split(';').next().unwrap_or("");
        let chunk_len = usize::from_str_radix(hex, 16).map_err(|_| 400u16)?;
        if chunk_len == 0 {
            let mut trailer = String::new();
            let _ = reader.read_line(&mut trailer);
            break;
        }
        if out.len() + chunk_len > max_bytes {
            return Err(413);
        }
        let mut chunk = vec![0u8; chunk_len];
        reader.read_exact(&mut chunk).map_err(|_| 400u16)?;
        out.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        let _ = reader.read_exact(&mut crlf);
    }
    Ok(out)
}
