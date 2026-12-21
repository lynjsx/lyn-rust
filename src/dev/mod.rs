//! Lyn Studio (`/_lyn/studio`), Live Request & SQL Profiler, Dev Error Page, and HMR SSE Hub (`/_lyn/hmr`).
//!
//! Security hardening (H-01, H-02):
//! - Strictly development-only: refused in production (`production == true`).
//! - Loopback peer + loopback Host + no proxy forwarding headers + non-cross-site check on ALL requests.
//! - Mutating Studio API endpoints require `POST` + `X-Lyn-Studio: 1` + same-origin verification.
//! - Dev Error Page is NEVER sent in production (generic 500 body instead).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::compiler::CompiledProject;
use crate::config::Env;
use crate::core::escape_html;
use crate::crypto::sha256_hex;
use crate::db::{row_to_json, validate_ident, Connection, Migrator};
use crate::http::app::{App, RequestProfile};
use crate::http::middleware::verify_same_origin;
use crate::http::request::Request;
use crate::http::response::Response;
use crate::http::security::is_dev_request_allowed;
use crate::json::Json;
use crate::live::LiveHub;
use crate::queue::Queue;
use crate::ui::UiKit;

const STUDIO_HTML: &str = include_str!("studio.html");
/// The component graph view: one file that every Lyn port carries as it is
const GRAPH_JS: &str = include_str!("studio-graph.js");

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
        let mut lh = self.last_hash.lock().unwrap();
        let mut ver = self.version.lock().unwrap();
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
        } else if p.extension().and_then(|x| x.to_str()) == Some("lynrs")
            || p.extension().and_then(|x| x.to_str()) == Some("css")
        {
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

/// Live Request & SQL Profiler backing Lyn Studio's Profiler tab.
#[derive(Clone, Default)]
pub struct Profiler {
    entries: Arc<Mutex<Vec<RequestProfile>>>,
}

impl Profiler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, rec: RequestProfile) {
        let mut list = self.entries.lock().unwrap();
        if list.len() >= 200 {
            list.remove(0);
        }
        list.push(rec);
    }

    pub fn entries(&self) -> Vec<RequestProfile> {
        self.entries.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        self.entries.lock().unwrap().clear();
    }
}

/// Dev Error Page mapping runtime/compile errors back to `.lynrs` source lines.
/// Returns a generic 500 body when `production == true` (H-02).
pub fn render_error_page(
    production: bool,
    title: &str,
    message: &str,
    file: Option<&str>,
    line: Option<usize>,
) -> Response {
    if production {
        return Response::html(
            500,
            "<!doctype html><html><head><title>Internal Server Error</title></head><body><h1>500 Internal Server Error</h1></body></html>",
        );
    }
    let snippet = match (file, line) {
        (Some(f), Some(ln)) => fs::read_to_string(f)
            .ok()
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
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>{title} — Lyn-Rust</title>
<style>body{{font-family:ui-sans-serif,system-ui;background:#0f172a;color:#e2e8f0;padding:32px;margin:0}}
.card{{max-width:880px;margin:0 auto;background:#1e293b;border:1px solid #334155;border-radius:10px;padding:24px}}
h1{{margin:0 0 8px;color:#f87171;font-size:22px}}pre{{background:#020617;padding:16px;border-radius:8px;overflow:auto;font-size:13px;line-height:1.5}}</style></head>
<body><div class="card"><h1>{title}</h1><p>{msg}</p>{loc}<pre>{snip}</pre></div></body></html>"#,
        title = escape_html(title),
        msg = escape_html(message),
        loc = file
            .map(|f| format!("<p><code>{}:{}</code></p>", escape_html(f), line.unwrap_or(1)))
            .unwrap_or_default(),
        snip = snippet
    );
    Response::html(500, html)
}

/// A page, endpoint or function of the app, for Studio to show.
#[derive(Debug, Clone, Default)]
pub struct Function {
    /// "page", "endpoint", "rpc" or "admin"
    pub kind: &'static str,
    pub method: String,
    pub path: String,
    pub name: String,
    pub params: Vec<String>,
    pub file: String,
    pub service: String,
    /// What guards it, as its attributes say it
    pub guards: Vec<String>,
    /// Anyone may ask
    pub open: bool,
}

/// Lyn Studio development dashboard served at `/_lyn/studio`.
#[derive(Clone)]
pub struct Studio {
    pub app: Arc<App>,
    pub profiler: Profiler,
    pub project_dir: PathBuf,
    pub env: Env,
    pub db: Option<Connection>,
    pub queue: Option<Queue>,
    pub live: Option<LiveHub>,
    pub functions: Vec<Function>,
    pub production: bool,
}

fn ok(pairs: Vec<(&str, Json)>) -> Response {
    Response::json(200, &Json::from_pairs(pairs))
}

fn error(status: u16, message: impl Into<String>) -> Response {
    Response::json(status, &Json::from_pairs([("error", Json::from(message.into()))]))
}

fn int(n: usize) -> Json {
    Json::Int(n as i64)
}

const NO_DB: &str = "The app has no database: its setup opens one with Setup::open_db()";
const NO_QUEUE: &str = "The app has no job queue: its setup opens one with Setup::open_queue()";

impl Studio {
    pub fn new(app: Arc<App>, profiler: Profiler, project_dir: impl Into<PathBuf>, env: Env) -> Self {
        let production = app.production;
        Self { app, profiler, project_dir: project_dir.into(), env, db: None, queue: None, live: None, functions: Vec::new(), production }
    }

    pub fn handle_http(&self, req: &Request) -> Response {
        // H-01 & H-02: Never available in production; always require local non-proxied same-site request
        if self.production || self.app.production || !is_dev_request_allowed(req) {
            return error(403, "Lyn Studio is restricted to localhost in development mode");
        }

        let sub = req.path.strip_prefix("/_lyn/studio").unwrap_or("");
        if sub.is_empty() || sub == "/" {
            let page = STUDIO_HTML.replacen("</body>", &format!("<script>\n{}</script>\n</body>", GRAPH_JS), 1);
            let mut res = Response::html(200, page);
            let _ = res.set_header("Cache-Control", "no-store");
            let _ = res.set_header("X-Content-Type-Options", "nosniff");
            let _ = res.set_header("X-Frame-Options", "DENY");
            let _ = res.set_header("Referrer-Policy", "no-referrer");
            return res;
        }
        let Some(action) = sub.strip_prefix("/api/") else {
            return Response::text(404, "Not Found");
        };
        const CHANGES: [&str; 10] = ["db/query", "env/reveal", "migrations/run", "migrations/rollback", "queue/work", "queue/retry", "queue/forget", "profiler/clear", "ui/add", "ui/crud"];
        if !CHANGES.contains(&action) {
            return match action {
                "overview" => self.overview(),
                "routes" => self.routes(),
                "graph" => Response::json(200, &crate::native::graph::graph(&self.project_dir)),
                "db/tables" => self.db_tables(),
                "db/rows" => self.db_rows(req),
                "migrations" => self.migrations(),
                "queue" => self.jobs(),
                "live" => self.live.as_ref().map_or_else(|| error(404, "The app has no live hub"), |h| Response::json(200, &h.stats_json())),
                "profiler" => self.requests(),
                "ui/catalog" => self.ui_catalog(),
                "diagnostics" => self.diagnostics(),
                _ => error(404, "Unknown studio endpoint"),
            };
        }
        if req.method != "POST" {
            return error(405, "Use POST");
        }
        if req.header("x-lyn-studio") != Some("1") || !verify_same_origin(req, &[]) {
            return error(403, "Missing X-Lyn-Studio: 1 header or invalid origin");
        }
        let body = if req.body.is_empty() { Json::object() } else {
            match req.json() {
                Ok(b) => b,
                Err(_) => return error(400, "Invalid JSON"),
            }
        };
        match action {
            "db/query" => self.db_query(&body),
            // A secret's full value: a POST from Studio's own page only, so no other site can read it
            "env/reveal" => self.env_reveal(&body),
            "migrations/run" => self.migrate(Migrator::migrate),
            "migrations/rollback" => self.migrate(Migrator::rollback),
            "profiler/clear" => {
                self.profiler.clear();
                ok(vec![("ok", Json::Bool(true))])
            }
            "ui/add" => match UiKit::add_to_project(&self.project_dir, body.get("name").and_then(Json::as_str).unwrap_or(""), false) {
                Ok(path) => ok(vec![("ok", Json::Bool(true)), ("path", Json::from(path))]),
                Err(e) => error(400, e),
            },
            "ui/crud" => {
                let text = |k: &str| body.get(k).and_then(Json::as_str).unwrap_or("");
                let fields: Vec<String> = text("fields").split([',', ' ', '\n']).filter(|f| !f.is_empty()).map(str::to_string).collect();
                match UiKit::generate_crud_with(&self.project_dir, text("name"), &fields, false) {
                    Ok(files) => ok(vec![("ok", Json::Bool(true)), ("files", Json::Array(files.into_iter().map(Json::from).collect()))]),
                    Err(e) => error(400, e),
                }
            }
            _ => self.queue_do(action, &body),
        }
    }

    fn overview(&self) -> Response {
        let proj = CompiledProject::scan_and_compile(&self.project_dir);
        let count = |k: &str| int(self.functions.iter().filter(|f| f.kind == k).count());
        let seen = self.profiler.entries();
        ok(vec![
            ("framework", Json::from("Lyn-Rust (.lynrs)")),
            ("version", Json::from(env!("CARGO_PKG_VERSION"))),
            ("projectDir", Json::from(self.project_dir.display().to_string())),
            ("navigation", Json::from(proj.config.navigation.as_str())),
            ("files", int(proj.files.len())),
            ("problems", int(proj.diagnostics.len())),
            ("pages", count("page")),
            ("endpoints", count("endpoint")),
            ("functions", count("rpc")),
            ("database", Json::Bool(self.db.is_some())),
            ("tables", int(self.db.as_ref().and_then(|d| d.list_tables().ok()).map_or(0, |t| t.len()))),
            ("requests", int(seen.len())),
            ("failedRequests", int(seen.iter().filter(|r| r.status >= 400).count())),
            ("env", Json::Array(self.env.partly_masked().into_iter().map(|(k, v, masked)| {
                Json::from_pairs([("key", Json::from(k)), ("value", Json::from(v)), ("masked", Json::Bool(masked))])
            }).collect())),
        ])
    }

    fn routes(&self) -> Response {
        let list = |v: &[String]| Json::Array(v.iter().map(|s| Json::from(s.as_str())).collect());
        let functions = self.functions.iter().map(|f| {
            Json::from_pairs([
                ("kind", Json::from(f.kind)),
                ("method", Json::from(f.method.as_str())),
                ("path", Json::from(f.path.as_str())),
                ("name", Json::from(f.name.as_str())),
                ("params", list(&f.params)),
                ("file", Json::from(f.file.as_str())),
                ("service", Json::from(f.service.as_str())),
                ("guards", list(&f.guards)),
                ("open", Json::Bool(f.open)),
            ])
        });
        let mut middleware = self.app.pipeline.names();
        if self.app.security_headers.is_some() {
            middleware.insert(0, "SecurityHeaders".into());
        }
        if self.app.cors.is_some() {
            middleware.push("Cors".into());
        }
        ok(vec![("functions", Json::Array(functions.collect())), ("middleware", list(&middleware))])
    }

    fn db_tables(&self) -> Response {
        let Some(db) = &self.db else {
            return ok(vec![("connected", Json::Bool(false)), ("tables", Json::Array(vec![]))]);
        };
        let tables = db.list_tables().unwrap_or_default().into_iter().map(|t| {
            let rows = if validate_ident(&t).is_ok() { db.scalar_int(&format!("SELECT COUNT(*) FROM \"{}\"", t), &[]).unwrap_or(0) } else { 0 };
            let columns = columns_of(db, &t);
            Json::from_pairs([("name", Json::from(t)), ("rows", Json::Int(rows)), ("columns", Json::from(columns))])
        });
        ok(vec![("connected", Json::Bool(true)), ("tables", Json::Array(tables.collect()))])
    }

    fn db_rows(&self, req: &Request) -> Response {
        let Some(db) = &self.db else { return error(400, NO_DB) };
        let table = req.query_param("table").unwrap_or("");
        if validate_ident(table).is_err() {
            return error(400, "Invalid table name");
        }
        let limit: usize = req.query_param("limit").and_then(|s| s.parse().ok()).unwrap_or(50).min(500);
        let rows = db.query(&format!("SELECT * FROM \"{}\" LIMIT {}", table, limit), &[]);
        let total = db.scalar_int(&format!("SELECT COUNT(*) FROM \"{}\"", table), &[]);
        match (rows, total) {
            (Ok(rows), Ok(total)) => ok(vec![
                ("table", Json::from(table)),
                ("columns", Json::from(columns_of(db, table))),
                ("total", Json::Int(total)),
                ("rows", Json::Array(rows.iter().map(row_to_json).collect())),
            ]),
            (Err(e), _) | (_, Err(e)) => error(400, e),
        }
    }

    /// The full value of a variable loaded from `.env` (not the process environment).
    fn env_reveal(&self, body: &Json) -> Response {
        let key = body.get("key").and_then(Json::as_str).unwrap_or("");
        match self.env.get_local(key).filter(|_| !key.is_empty()) {
            Some(value) => ok(vec![("key", Json::from(key)), ("value", Json::from(value))]),
            None => error(404, "Unknown .env variable"),
        }
    }

    fn db_query(&self, body: &Json) -> Response {
        let Some(db) = &self.db else { return error(400, NO_DB) };
        let sql = body.get("sql").and_then(Json::as_str).unwrap_or("").trim();
        if sql.is_empty() {
            return error(400, "SQL query is required");
        }
        let upper = sql.to_ascii_uppercase();
        let result = if ["SELECT", "PRAGMA", "EXPLAIN"].iter().any(|w| upper.starts_with(w)) {
            db.query(sql, &[]).map(|rows| ("rows", Json::Array(rows.iter().map(row_to_json).collect())))
        } else if body.get("allowWrite").and_then(Json::as_bool) != Some(true) {
            return error(403, "Write SQL requires allowWrite=true");
        } else {
            db.execute(sql, &[]).map(|(affected, _)| ("affected", int(affected)))
        };
        match result {
            Ok(r) => ok(vec![("ok", Json::Bool(true)), r]),
            Err(e) => error(400, e),
        }
    }

    fn migrator(&self) -> (PathBuf, Result<Migrator, String>) {
        let dir = self.project_dir.join(crate::compiler::LynConfig::load(&self.project_dir).migrations);
        // (no folder: no migrations yet)
        let m = if dir.is_dir() { Migrator::from_dir(&dir) } else { Ok(Migrator::new()) };
        (dir, m)
    }

    fn migrations(&self) -> Response {
        let (dir, found) = self.migrator();
        let status = match &self.db {
            None => Ok(Vec::new()),
            Some(db) => found.and_then(|m| m.status(db)),
        };
        let list = status.clone().unwrap_or_default().into_iter().map(|(name, _, batch)| Json::from_pairs([("name", Json::from(name)), ("batch", Json::Int(batch))]));
        let mut out = vec![("directory", Json::from(dir.display().to_string())), ("migrations", Json::Array(list.collect()))];
        if let Err(e) = status {
            out.push(("error", Json::from(e)));
        }
        ok(out)
    }

    fn migrate(&self, f: impl Fn(&Migrator, &Connection) -> Result<Vec<String>, String>) -> Response {
        let Some(db) = &self.db else { return error(400, NO_DB) };
        match self.migrator().1.and_then(|m| f(&m, db)) {
            Ok(done) => ok(vec![("ok", Json::Bool(true)), ("done", Json::from(done))]),
            Err(e) => error(400, e),
        }
    }

    fn jobs(&self) -> Response {
        let Some(q) = &self.queue else {
            return ok(vec![("connected", Json::Bool(false))]);
        };
        let now = crate::http::middleware::now_unix();
        let jobs = q.recent(200).into_iter().map(|j| {
            Json::from_pairs([
                ("id", Json::Int(j.id)),
                ("name", Json::from(j.name)),
                ("queue", Json::from(j.queue)),
                ("status", Json::from(j.status)),
                ("waitSeconds", Json::Int(j.available_at.saturating_sub(now) as i64)),
                ("progress", Json::Int(j.progress_pct as i64)),
                ("message", Json::from(j.progress_msg)),
                ("attempts", Json::Int(j.attempts as i64)),
                ("maxAttempts", Json::Int(j.max_attempts as i64)),
                ("payload", j.payload),
                ("error", Json::from(j.last_error.unwrap_or_default())),
            ])
        });
        ok(vec![("connected", Json::Bool(true)), ("stats", q.stats_json()), ("jobs", Json::Array(jobs.collect()))])
    }

    fn queue_do(&self, action: &str, body: &Json) -> Response {
        let Some(q) = &self.queue else { return error(400, NO_QUEUE) };
        let ids: Vec<i64> = if body.get("all").and_then(Json::as_bool) == Some(true) {
            q.failed().iter().map(|j| j.id).collect()
        } else {
            body.get("id").and_then(Json::as_i64).into_iter().collect()
        };
        let count = match action {
            "queue/work" => q.queues().iter().map(|name| q.work(name, 50)).sum(),
            "queue/retry" => ids.into_iter().filter(|id| q.retry(*id)).count(),
            _ => ids.into_iter().filter(|id| q.forget(*id)).count(),
        };
        ok(vec![("ok", Json::Bool(true)), ("count", int(count))])
    }

    fn requests(&self) -> Response {
        let list = self.profiler.entries().into_iter().rev().map(|r| {
            let queries = r.queries.into_iter().map(|q| {
                Json::from_pairs([("sql", Json::from(q.sql)), ("rows", int(q.row_count)), ("durationMs", Json::Float(q.duration_ms))])
            });
            Json::from_pairs([
                ("id", Json::Int(r.id as i64)),
                ("at", Json::Int(r.at as i64)),
                ("method", Json::from(r.method)),
                ("path", Json::from(r.path)),
                ("query", Json::from(r.query)),
                ("function", Json::from(r.function)),
                ("status", Json::Int(r.status as i64)),
                ("durationMs", Json::Float(r.duration_ms)),
                ("ip", Json::from(r.remote_ip)),
                ("user", Json::from(r.user)),
                ("queries", Json::Array(queries.collect())),
            ])
        });
        ok(vec![("requests", Json::Array(list.collect()))])
    }

    fn ui_catalog(&self) -> Response {
        let items = UiKit::list().iter().map(|c| {
            Json::from_pairs([
                ("name", Json::from(c.name)),
                ("category", Json::from(c.category)),
                ("description", Json::from(c.description)),
                ("installed", Json::Bool(UiKit::place(&self.project_dir, c.name).exists())),
            ])
        });
        ok(vec![("components", Json::Array(items.collect()))])
    }

    fn diagnostics(&self) -> Response {
        let proj = CompiledProject::scan_and_compile(&self.project_dir);
        let list = proj.diagnostics.into_iter().map(|d| {
            Json::from_pairs([
                ("file", Json::from(d.file)),
                ("line", int(d.line)),
                ("col", int(d.col)),
                ("severity", Json::from(d.severity.as_str())),
                ("code", Json::from(d.code)),
                ("message", Json::from(d.message)),
            ])
        });
        ok(vec![("files", int(proj.files.len())), ("problems", Json::Array(list.collect()))])
    }
}

fn columns_of(db: &Connection, table: &str) -> Vec<String> {
    if validate_ident(table).is_err() {
        return Vec::new();
    }
    let rows = db.query(&format!("PRAGMA table_info(\"{}\")", table), &[]).unwrap_or_default();
    rows.iter().filter_map(|r| r.get("name")?.as_str().map(str::to_string)).collect()
}
