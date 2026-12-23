//! Lyn Studio (`/_lyn/studio`, in `studio`), its Profiler, the Dev Error Page, and the HMR SSE hub (`/_lyn/hmr`).
//!
//! Security hardening (H-01, H-02):
//! - Strictly development-only: refused in production (`production == true`).
//! - Loopback peer + loopback Host + no proxy forwarding headers + non-cross-site check on ALL requests.
//! - What changes something in Studio needs `POST` + `X-Lyn-Studio: 1` from Studio's own page.
//! - Dev Error Page is NEVER sent in production (generic 500 body instead).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::core::escape_html;
use crate::crypto::sha256_hex;
use crate::http::request::Request;
use crate::http::response::Response;
use crate::http::security::is_dev_request_allowed;
use crate::json::Json;
use crate::native::place;
use crate::sync::Held;

pub(crate) mod confine;
mod demo;
mod demo_rules;
pub(crate) mod activity;
pub(crate) mod lock;
pub(crate) mod mask;
mod placeholders;
pub mod people;
pub mod port;
pub mod profiler;
pub(crate) mod redact;
pub mod sqlguard;
pub mod studio;
pub(crate) mod taskruns;

pub use people::{People, Person};
pub use profiler::Profiler;
pub use studio::{Function, Studio};

/// Hot Module Reloading SSE & content-hash hub served at `/_lyn/hmr` in dev mode.
#[derive(Clone)]
pub struct HmrHub {
    watch_dir: PathBuf,
    version: Arc<Mutex<u64>>,
    last_hash: Arc<Mutex<String>>,
    pub production: bool,
}

impl HmrHub {
    pub fn new(watch_dir: impl Into<PathBuf>, production: bool) -> Self {
        let dir = watch_dir.into();
        let initial_hash = compute_dir_hash(&dir);
        Self {
            watch_dir: dir,
            version: Arc::new(Mutex::new(1)),
            last_hash: Arc::new(Mutex::new(initial_hash)),
            production,
        }
    }

    pub fn current_hash(&self) -> (u64, String) {
        let now_hash = compute_dir_hash(&self.watch_dir);
        let mut lh = self.last_hash.lock().held();
        let mut ver = self.version.lock().held();
        if *lh != now_hash {
            *lh = now_hash.clone();
            *ver += 1;
        }
        (*ver, now_hash)
    }

    pub fn handle_http(&self, req: &Request) -> Response {
        if self.production || !is_dev_request_allowed(req) {
            return Response::json_raw(403, r#"{"error":"HMR is restricted to localhost in development mode"}"#);
        }
        let (ver, hash) = self.current_hash();
        let accept = req.header("accept").unwrap_or("");
        if accept.contains("text/event-stream") || req.query_param("stream") == Some("1") {
            let sse = format!(
                "id: {}\nevent: hmr\ndata: {{\"version\":{},\"hash\":\"{}\"}}\n\n",
                ver, ver, hash
            );
            let mut r = Response::bytes(200, "text/event-stream; charset=utf-8", sse.into_bytes());
            let _ = r.set_header("Cache-Control", "no-cache");
            return r;
        }
        let mut obj = Json::object();
        obj.insert("version", Json::Int(ver as i64));
        obj.insert("hash", Json::from(hash));
        let mut r = Response::json(200, &obj);
        let _ = r.set_header("Cache-Control", "no-store");
        r
    }
}

fn compute_dir_hash(dir: &Path) -> String {
    let mut acc = String::new();
    collect_mtimes(dir, &mut acc);
    sha256_hex(acc.as_bytes())[..16].to_string()
}

fn collect_mtimes(dir: &Path, out: &mut String) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name == "target" || name == "node_modules" {
            continue;
        }
        let p = e.path();
        if p.is_dir() {
            collect_mtimes(&p, out);
        } else if crate::compiler::source_file::is(&name) || p.extension().and_then(|x| x.to_str()) == Some("css") {
            if let Ok(meta) = p.metadata() {
                let len = meta.len();
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                out.push_str(&format!("{}:{}:{};", p.display(), len, mtime));
            }
        }
    }
}

/// What an error's page is for whom nothing is told. In development it says where the details are.
pub(crate) fn plain_error_page(production: bool) -> Response {
    Response::html(500, if production {
        "<!doctype html><html><head><title>Internal Server Error</title></head><body><h1>500 Internal Server Error</h1></body></html>"
    } else {
        // (the title and the line breaks: a page that is open shows this text over itself, see errorText() in hmr.js)
        "<!doctype html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\"><title>Lyn error</title></head>\n<body>\n<h1>Something went wrong</h1>\n<p>The details are in the terminal of the development server, and in a browser on the developer's own computer.</p>\n</body>\n</html>\n"
    })
}

/// Dev Error Page mapping runtime/compile errors back to `.lynrs` source lines, without passwords and keys.
/// Returns a generic 500 body when `production == true` (H-02). In development it is for the developer alone:
/// `render_error_page(!req.may_read_errors(), ...)`.
pub fn render_error_page(
    production: bool,
    title: &str,
    message: &str,
    file: Option<&str>,
    line: Option<usize>,
) -> Response {
    if production {
        return plain_error_page(true);
    }
    let snippet = match (file, line) {
        (Some(f), Some(ln)) => place::text_of(f)
            .map(|src| {
                let start = ln.saturating_sub(4);
                let mut buf = String::new();
                for (idx, text) in src.lines().enumerate().skip(start).take(9) {
                    let cur = idx + 1;
                    let mark = if cur == ln { ">>" } else { "  " };
                    buf.push_str(&format!("{} {:4} | {}\n", mark, cur, escape_html(text)));
                }
                buf
            })
            .unwrap_or_default(),
        _ => String::new(),
    };
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>{title}: {msg}{at}</title>
<style>body{{font-family:ui-sans-serif,system-ui;background:#0f172a;color:#e2e8f0;padding:32px;margin:0}}
.card{{max-width:880px;margin:0 auto;background:#1e293b;border:1px solid #334155;border-radius:10px;padding:24px}}
h1{{margin:0 0 8px;color:#f87171;font-size:22px}}pre{{background:#020617;padding:16px;border-radius:8px;overflow:auto;font-size:13px;line-height:1.5}}</style></head>
<body><div class="card"><h1>{title}</h1><p>{msg}</p>{loc}<pre>{snip}</pre></div></body></html>"#,
        title = escape_html(&mask::message(title)),
        msg = escape_html(&mask::message(message)),
        // (a page that is open shows the title over itself)
        at = file.map(|f| format!("\n\n{}:{}", escape_html(f), line.unwrap_or(1))).unwrap_or_default(),
        loc = file
            .map(|f| format!("<p><code>{}:{}</code></p>", escape_html(f), line.unwrap_or(1)))
            .unwrap_or_default(),
        snip = snippet
    );
    Response::html(500, html)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a page that is open asks for: a source file of either extension counts, and other files don't.
    #[test]
    fn a_change_of_a_source_file_is_seen() {
        let dir = crate::temp::Temp::new("lyn_hmr");
        let save = |file: &str, text: &str| fs::write(dir.join(file), text).unwrap();
        save("index.lynrs", "one");
        let hub = HmrHub::new(&*dir, false);
        let first = hub.current_hash();
        for (file, text, version) in [("notes.lrs.txt", "a", 1), ("index.lrs~", "a", 1), ("card.lrs", "one", 2), ("card.lrs", "three", 3), ("index.lynrs", "three", 4), ("style.css", "a", 5)] {
            save(file, text);
            assert_eq!(hub.current_hash().0, version, "{file} {text}");
        }
        fs::rename(dir.join("card.lrs"), dir.join("card.lynrs")).unwrap();
        assert!(hub.current_hash().0 == 6 && hub.current_hash().1 != first.1);
    }
}
