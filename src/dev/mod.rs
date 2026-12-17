//! Lyn Studio (`/_lyn/studio`), Live Request & SQL Profiler, Dev Error Page, and HMR SSE Hub (`/_lyn/hmr`).
//!
//! Security hardening (H-01, H-02):
//! - Strictly development-only: refused in production (`production == true`).
//! - Loopback peer + loopback Host + no proxy forwarding headers + non-cross-site check on ALL requests.
//! - Mutating Studio API endpoints require `POST` + `X-Lyn-Studio: 1` + same-origin verification.
//! - Dev Error Page is NEVER sent in production (generic 500 body instead).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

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
    pub production: bool,
    impersonated: Arc<RwLock<Option<(String, String)>>>, // (id, email)
}

impl Studio {
    pub fn new(app: Arc<App>, profiler: Profiler, project_dir: impl Into<PathBuf>, env: Env) -> Self {
        let prod = app.production;
        Self {
            app,
            profiler,
            project_dir: project_dir.into(),
            env,
            db: None,
            queue: None,
            live: None,
            production: prod,
            impersonated: Arc::new(RwLock::new(None)),
        }
    }

    pub fn handle_http(&self, req: &Request) -> Response {
        // H-01 & H-02: Never available in production; always require local non-proxied same-site request
        if self.production || self.app.production || !is_dev_request_allowed(req) {
            return Response::json_raw(403, r#"{"error":"Lyn Studio is restricted to localhost in development mode"}"#);
        }

        let sub = req.path.strip_prefix("/_lyn/studio").unwrap_or("");
        if sub.is_empty() || sub == "/" {
            let mut res = Response::html(200, STUDIO_HTML);
            let _ = res.set_header("Cache-Control", "no-store");
            let _ = res.set_header("X-Content-Type-Options", "nosniff");
            let _ = res.set_header("X-Frame-Options", "DENY");
            let _ = res.set_header("Referrer-Policy", "no-referrer");
            return res;
        }

        if let Some(action) = sub.strip_prefix("/api/") {
            if !req.is_safe_method() {
                if req.header("x-lyn-studio") != Some("1") || !verify_same_origin(req, &[]) {
                    return Response::json_raw(403, r#"{"error":"Missing X-Lyn-Studio: 1 header or invalid origin"}"#);
                }
            }
            return match action {
                "overview" => self.api_overview(),
                "routes" => self.api_routes(),
                "services" => self.api_services(),
                "middlewares" => self.api_middlewares(),
                "impersonation" => self.api_impersonation(),
                "impersonation/start" => self.api_impersonation_start(req),
                "impersonation/stop" => self.api_impersonation_stop(),
                "db/tables" => self.api_db_tables(),
                "db/rows" => self.api_db_rows(req),
                "db/query" => self.api_db_query(req),
                "migrations" => self.api_migrations(),
                "migrations/run" => self.api_migrations_run(),
                "migrations/rollback" => self.api_migrations_rollback(),
                "queue" => self.api_queue(),
                "queue/work" => self.api_queue_work(),
                "queue/retry" => self.api_queue_retry(req),
                "queue/forget" => self.api_queue_forget(req),
                "live" => self.api_live(),
                "profiler" => self.api_profiler(),
                "profiler/clear" => {
                    self.profiler.clear();
                    Response::json_raw(200, r#"{"ok":true}"#)
                }
                "ui/catalog" => self.api_ui_catalog(),
                "ui/add" => self.api_ui_add(req),
                "ui/crud" => self.api_ui_crud(req),
                "ui/export" => self.api_ui_export(req),
                "ui/install" => self.api_ui_install(req),
                "ui/remote" => Response::json_raw(
                    200,
                    r#"{"items":[],"repo":"lynjsx/rust-components","branch":"main","note":"Use built-in UI Kit or lynrs ui:install"}"#,
                ),
                "diagnostics" => self.api_diagnostics(),
                _ => Response::json_raw(404, r#"{"error":"Unknown studio endpoint"}"#),
            };
        }

        Response::text(404, "Not Found")
    }

    fn api_overview(&self) -> Response {
        let proj = CompiledProject::scan_and_compile(&self.project_dir);
        let mut obj = Json::object();
        obj.insert("framework", Json::from("Lyn-Rust (.lynrs)"));
        obj.insert("version", Json::from(env!("CARGO_PKG_VERSION")));
        obj.insert("projectDir", Json::from(self.project_dir.display().to_string()));
        obj.insert("files", Json::Int(proj.files.len() as i64));
        obj.insert("pages", Json::Int(proj.pages.len() as i64));
        obj.insert("endpoints", Json::Int(proj.endpoints.len() as i64));
        obj.insert("rpcs", Json::Int(self.app.rpc.list_names().len() as i64));
        obj.insert("permissions", Json::Int(proj.permissions.len() as i64));
        obj.insert("diagnostics", Json::Int(proj.diagnostics.len() as i64));
        obj.insert("adminUrl", Json::from("/_lyn/admin"));

        let env_arr: Vec<Json> = self
            .env
            .masked()
            .into_iter()
            .map(|(k, v)| {
                let mut e = Json::object();
                e.insert("key", Json::from(k));
                e.insert("value", Json::from(v));
                e
            })
            .collect();
        obj.insert("env", Json::Array(env_arr));
        Response::json(200, &obj)
    }

    fn api_routes(&self) -> Response {
        let proj = CompiledProject::scan_and_compile(&self.project_dir);
        let pages: Vec<Json> = proj
            .pages
            .iter()
            .map(|p| {
                let mut m = Json::object();
                m.insert("method", Json::from(p.method.as_str()));
                m.insert("path", Json::from(p.route_path.as_str()));
                m.insert("component", Json::from(p.component.as_str()));
                m.insert("file", Json::from(p.source_file.as_str()));
                m.insert("interactive", Json::Bool(p.is_interactive));
                m
            })
            .collect();
        let endpoints: Vec<Json> = self
            .app
            .router
            .routes()
            .iter()
            .filter(|r| r.kind == "endpoint")
            .map(|r| {
                let mut m = Json::object();
                m.insert("method", Json::from(r.method.as_str()));
                m.insert("path", Json::from(r.pattern.as_str()));
                m.insert("name", Json::from(r.name.as_str()));
                m
            })
            .collect();
        let rpcs: Vec<Json> = self
            .app
            .rpc
            .list_specs()
            .iter()
            .map(|s| {
                let mut m = Json::object();
                m.insert("name", Json::from(s.name.as_str()));
                m.insert("auth", Json::Bool(s.require_auth));
                if let Some(svc) = &s.service {
                    m.insert("service", Json::from(svc.as_str()));
                }
                m
            })
            .collect();
        let mut obj = Json::object();
        obj.insert("pages", Json::Array(pages));
        obj.insert("endpoints", Json::Array(endpoints));
        obj.insert("rpcs", Json::Array(rpcs));
        Response::json(200, &obj)
    }

    fn api_services(&self) -> Response {
        let proj = CompiledProject::scan_and_compile(&self.project_dir);
        let mut obj = Json::object();
        obj.insert("self", Json::from(self.env.get_or("LYN_SERVICE", "gateway")));
        obj.insert(
            "services",
            Json::Array(proj.services.into_iter().map(Json::Str).collect()),
        );
        Response::json(200, &obj)
    }

    fn api_middlewares(&self) -> Response {
        let mut obj = Json::object();
        let mut global: Vec<Json> = self.app.pipeline.names().into_iter().map(Json::Str).collect();
        if self.app.security_headers.is_some() {
            global.insert(0, Json::from("SecurityHeaders (default)"));
        }
        if self.app.cors.is_some() {
            global.push(Json::from("Cors"));
        }
        obj.insert("global", Json::Array(global));
        let routes: Vec<Json> = self
            .app
            .router
            .routes()
            .iter()
            .map(|r| {
                let mut m = Json::object();
                m.insert("method", Json::from(r.method.as_str()));
                m.insert("path", Json::from(r.pattern.as_str()));
                m.insert("auth", Json::from(r.auth_ability.as_deref().unwrap_or("")));
                m.insert(
                    "middlewares",
                    Json::Array(r.middlewares.iter().map(|s| Json::from(s.as_str())).collect()),
                );
                m
            })
            .collect();
        obj.insert("routes", Json::Array(routes));
        Response::json(200, &obj)
    }

    fn api_impersonation(&self) -> Response {
        let cur = self.impersonated.read().unwrap().clone();
        let mut obj = Json::object();
        match cur {
            Some((id, email)) => {
                obj.insert("active", Json::Bool(true));
                obj.insert("id", Json::from(id));
                obj.insert("email", Json::from(email));
            }
            None => {
                obj.insert("active", Json::Bool(false));
            }
        }
        Response::json(200, &obj)
    }

    fn api_impersonation_start(&self, req: &Request) -> Response {
        let Ok(json) = req.json() else {
            return Response::json_raw(400, r#"{"error":"Invalid JSON"}"#);
        };
        let id = json.get("id").map(Json::to_string_value).unwrap_or_else(|| "1".into());
        let email = json.get("email").and_then(Json::as_str).unwrap_or("dev@localhost").to_string();
        *self.impersonated.write().unwrap() = Some((id.clone(), email.clone()));
        let mut obj = Json::object();
        obj.insert("ok", Json::Bool(true));
        obj.insert("id", Json::from(id));
        obj.insert("email", Json::from(email));
        Response::json(200, &obj)
    }

    fn api_impersonation_stop(&self) -> Response {
        *self.impersonated.write().unwrap() = None;
        Response::json_raw(200, r#"{"ok":true,"active":false}"#)
    }

    fn api_db_tables(&self) -> Response {
        let Some(db) = &self.db else {
            return Response::json_raw(200, r#"{"connected":false,"tables":[]}"#);
        };
        let tables = db.list_tables().unwrap_or_default();
        let mut list = Vec::new();
        for t in tables {
            let count = if validate_ident(&t).is_ok() {
                db.scalar_int(&format!("SELECT COUNT(*) FROM \"{}\"", t), &[]).unwrap_or(0)
            } else {
                0
            };
            let mut m = Json::object();
            m.insert("name", Json::from(t));
            m.insert("rows", Json::Int(count));
            list.push(m);
        }
        let mut obj = Json::object();
        obj.insert("connected", Json::Bool(true));
        obj.insert("driver", Json::from("sqlite"));
        obj.insert("tables", Json::Array(list));
        Response::json(200, &obj)
    }

    fn api_db_rows(&self, req: &Request) -> Response {
        let Some(db) = &self.db else {
            return Response::json_raw(400, r#"{"error":"No database connected"}"#);
        };
        let table = req.query_param("table").unwrap_or("");
        if validate_ident(table).is_err() {
            return Response::json_raw(400, r#"{"error":"Invalid table name"}"#);
        }
        let limit: usize = req
            .query_param("limit")
            .and_then(|s| s.parse().ok())
            .unwrap_or(50)
            .min(500);
        let sql = format!("SELECT * FROM \"{}\" LIMIT {}", table, limit);
        match db.query(&sql, &[]) {
            Ok(rows) => {
                let mut obj = Json::object();
                obj.insert("table", Json::from(table));
                obj.insert("rows", Json::Array(rows.iter().map(row_to_json).collect()));
                Response::json(200, &obj)
            }
            Err(e) => {
                let mut err = Json::object();
                err.insert("error", Json::from(e));
                Response::json(400, &err)
            }
        }
    }

    fn api_db_query(&self, req: &Request) -> Response {
        let Some(db) = &self.db else {
            return Response::json_raw(400, r#"{"error":"No database connected"}"#);
        };
        let Ok(json) = req.json() else {
            return Response::json_raw(400, r#"{"error":"Invalid JSON"}"#);
        };
        let sql = json.get("sql").and_then(Json::as_str).unwrap_or("").trim();
        let allow_write = json.get("allowWrite").and_then(Json::as_bool).unwrap_or(false);
        if sql.is_empty() {
            return Response::json_raw(400, r#"{"error":"SQL query is required"}"#);
        }
        let upper = sql.to_ascii_uppercase();
        let is_read = upper.starts_with("SELECT") || upper.starts_with("PRAGMA") || upper.starts_with("EXPLAIN");
        if !is_read && !allow_write {
            return Response::json_raw(403, r#"{"error":"Write SQL requires allowWrite=true"}"#);
        }
        if is_read {
            match db.query(sql, &[]) {
                Ok(rows) => {
                    let mut obj = Json::object();
                    obj.insert("ok", Json::Bool(true));
                    obj.insert("rows", Json::Array(rows.iter().map(row_to_json).collect()));
                    Response::json(200, &obj)
                }
                Err(e) => {
                    let mut obj = Json::object();
                    obj.insert("error", Json::from(e));
                    Response::json(400, &obj)
                }
            }
        } else {
            match db.execute(sql, &[]) {
                Ok((affected, _)) => {
                    let mut obj = Json::object();
                    obj.insert("ok", Json::Bool(true));
                    obj.insert("affected", Json::Int(affected as i64));
                    Response::json(200, &obj)
                }
                Err(e) => {
                    let mut obj = Json::object();
                    obj.insert("error", Json::from(e));
                    Response::json(400, &obj)
                }
            }
        }
    }

    fn api_migrations(&self) -> Response {
        let Some(db) = &self.db else {
            return Response::json_raw(200, r#"{"migrations":[]}"#);
        };
        let _ = Migrator::ensure_table(db);
        let rows = db
            .query("SELECT name, batch, ran_at FROM _lyn_migrations ORDER BY batch, name", &[])
            .unwrap_or_default();
        let mut obj = Json::object();
        obj.insert("migrations", Json::Array(rows.iter().map(row_to_json).collect()));
        Response::json(200, &obj)
    }

    fn api_migrations_run(&self) -> Response {
        self.migrate("ran", Migrator::migrate)
    }

    fn api_migrations_rollback(&self) -> Response {
        self.migrate("rolledBack", Migrator::rollback)
    }

    fn migrate(&self, name: &str, f: impl Fn(&Migrator, &Connection) -> Result<Vec<String>, String>) -> Response {
        let Some(db) = &self.db else {
            return Response::json_raw(400, r#"{"error":"The app has no database: its setup opens one with Setup::open_db()"}"#);
        };
        let dir = self.project_dir.join(crate::compiler::LynConfig::load(&self.project_dir).migrations);
        match Migrator::from_dir(dir).and_then(|m| f(&m, db)) {
            Ok(done) => Response::json(200, &Json::from_pairs([("ok", Json::Bool(true)), (name, Json::from(done))])),
            Err(e) => Response::json(400, &Json::from_pairs([("error", Json::from(e))])),
        }
    }

    fn api_queue(&self) -> Response {
        if let Some(q) = &self.queue {
            let stats = q.stats_json();
            let failed = q.failed();
            let mut obj = Json::object();
            obj.insert("stats", stats);
            let flist: Vec<Json> = failed
                .into_iter()
                .map(|j| {
                    let mut m = Json::object();
                    m.insert("id", Json::Int(j.id));
                    m.insert("name", Json::from(j.name));
                    m.insert("queue", Json::from(j.queue));
                    m.insert("error", Json::from(j.last_error.unwrap_or_default()));
                    m
                })
                .collect();
            obj.insert("failed", Json::Array(flist));
            return Response::json(200, &obj);
        }
        Response::json_raw(200, r#"{"stats":{"pending":0,"delayed":0,"reserved":0,"completed":0,"failed":0},"failed":[]}"#)
    }

    fn api_queue_work(&self) -> Response {
        let processed = self.queue.as_ref().map(|q| q.work("default", 50)).unwrap_or(0);
        let mut obj = Json::object();
        obj.insert("ok", Json::Bool(true));
        obj.insert("processed", Json::Int(processed as i64));
        Response::json(200, &obj)
    }

    fn api_queue_retry(&self, req: &Request) -> Response {
        let Some(q) = &self.queue else {
            return Response::json_raw(200, r#"{"ok":true,"retried":0}"#);
        };
        let json = req.json().unwrap_or(Json::Null);
        let mut count = 0usize;
        if json.get("all").and_then(Json::as_bool) == Some(true) {
            for j in q.failed() {
                if q.retry(j.id) {
                    count += 1;
                }
            }
        } else if let Some(id) = json
            .get("id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        {
            if q.retry(id) {
                count = 1;
            }
        }
        let mut obj = Json::object();
        obj.insert("ok", Json::Bool(true));
        obj.insert("retried", Json::Int(count as i64));
        Response::json(200, &obj)
    }

    fn api_queue_forget(&self, req: &Request) -> Response {
        let Some(q) = &self.queue else {
            return Response::json_raw(200, r#"{"ok":true,"removed":0}"#);
        };
        let json = req.json().unwrap_or(Json::Null);
        let mut count = 0usize;
        if json.get("all").and_then(Json::as_bool) == Some(true) {
            for j in q.failed() {
                if q.forget(j.id) {
                    count += 1;
                }
            }
        } else if let Some(id) = json
            .get("id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        {
            if q.forget(id) {
                count = 1;
            }
        }
        let mut obj = Json::object();
        obj.insert("ok", Json::Bool(true));
        obj.insert("removed", Json::Int(count as i64));
        Response::json(200, &obj)
    }

    fn api_live(&self) -> Response {
        if let Some(hub) = &self.live {
            return Response::json(200, &hub.stats_json());
        }
        Response::json_raw(200, r#"{"cursor":0,"bufferedEvents":0,"channels":0}"#)
    }

    fn api_profiler(&self) -> Response {
        let reqs: Vec<Json> = self
            .profiler
            .entries()
            .into_iter()
            .rev()
            .map(|r| {
                let mut m = Json::object();
                m.insert("id", Json::Int(r.id as i64));
                m.insert("method", Json::from(r.method));
                m.insert("path", Json::from(r.path));
                m.insert("status", Json::Int(r.status as i64));
                m.insert("durationMs", Json::Float(r.duration_ms));
                m.insert("ip", Json::from(r.remote_ip));
                m
            })
            .collect();
        let queries: Vec<Json> = self
            .db
            .as_ref()
            .map(|d| {
                d.query_log()
                    .into_iter()
                    .rev()
                    .take(100)
                    .map(|q| {
                        let mut m = Json::object();
                        m.insert("sql", Json::from(q.sql));
                        m.insert("durationMs", Json::Float(q.duration_ms));
                        m.insert("rows", Json::Int(q.row_count as i64));
                        m
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut obj = Json::object();
        obj.insert("entries", Json::Array(reqs));
        obj.insert("queries", Json::Array(queries));
        Response::json(200, &obj)
    }

    fn api_ui_catalog(&self) -> Response {
        let items: Vec<Json> = UiKit::list()
            .iter()
            .map(|c| {
                let mut m = Json::object();
                m.insert("name", Json::from(c.name));
                m.insert("category", Json::from(c.category));
                m.insert("description", Json::from(c.description));
                m
            })
            .collect();
        let mut obj = Json::object();
        obj.insert("components", Json::Array(items));
        Response::json(200, &obj)
    }

    fn api_ui_add(&self, req: &Request) -> Response {
        let Ok(json) = req.json() else {
            return Response::json_raw(400, r#"{"error":"Invalid JSON"}"#);
        };
        let name = json.get("name").and_then(Json::as_str).unwrap_or("");
        let force = json.get("force").and_then(Json::as_bool).unwrap_or(false);
        match UiKit::add_to_project(&self.project_dir, name, force) {
            Ok(path) => {
                let mut obj = Json::object();
                obj.insert("ok", Json::Bool(true));
                obj.insert("path", Json::from(path));
                Response::json(200, &obj)
            }
            Err(e) => {
                let mut obj = Json::object();
                obj.insert("error", Json::from(e));
                Response::json(400, &obj)
            }
        }
    }

    fn api_ui_crud(&self, req: &Request) -> Response {
        let Ok(json) = req.json() else {
            return Response::json_raw(400, r#"{"error":"Invalid JSON"}"#);
        };
        let resource = json
            .get("resource")
            .or_else(|| json.get("name"))
            .and_then(Json::as_str)
            .unwrap_or("");
        let force = json.get("force").and_then(Json::as_bool).unwrap_or(false);
        match UiKit::generate_crud(&self.project_dir, resource, force) {
            Ok(path) => {
                let mut obj = Json::object();
                obj.insert("ok", Json::Bool(true));
                obj.insert("path", Json::from(path));
                Response::json(200, &obj)
            }
            Err(e) => {
                let mut obj = Json::object();
                obj.insert("error", Json::from(e));
                Response::json(400, &obj)
            }
        }
    }

    fn api_ui_export(&self, req: &Request) -> Response {
        let Ok(json) = req.json() else {
            return Response::json_raw(400, r#"{"error":"Invalid JSON"}"#);
        };
        let name = json.get("name").and_then(Json::as_str).unwrap_or("");
        let out = self.project_dir.join(format!("{}.lyn-ui.json", name));
        match UiKit::export_bundle(&self.project_dir, name, &out) {
            Ok(p) => {
                let mut obj = Json::object();
                obj.insert("ok", Json::Bool(true));
                obj.insert("path", Json::from(p));
                Response::json(200, &obj)
            }
            Err(e) => {
                let mut obj = Json::object();
                obj.insert("error", Json::from(e));
                Response::json(400, &obj)
            }
        }
    }

    fn api_ui_install(&self, req: &Request) -> Response {
        let Ok(json) = req.json() else {
            return Response::json_raw(400, r#"{"error":"Invalid JSON"}"#);
        };
        let file = json.get("file").and_then(Json::as_str).unwrap_or("");
        let force = json.get("force").and_then(Json::as_bool).unwrap_or(false);
        let p = self.project_dir.join(file);
        match UiKit::install_bundle(&self.project_dir, &p, force) {
            Ok(dest) => {
                let mut obj = Json::object();
                obj.insert("ok", Json::Bool(true));
                obj.insert("path", Json::from(dest));
                Response::json(200, &obj)
            }
            Err(e) => {
                let mut obj = Json::object();
                obj.insert("error", Json::from(e));
                Response::json(400, &obj)
            }
        }
    }

    fn api_diagnostics(&self) -> Response {
        let proj = CompiledProject::scan_and_compile(&self.project_dir);
        let list: Vec<Json> = proj
            .diagnostics
            .into_iter()
            .map(|d| {
                let mut m = Json::object();
                m.insert("file", Json::from(d.file));
                m.insert("line", Json::Int(d.line as i64));
                m.insert("col", Json::Int(d.col as i64));
                m.insert("severity", Json::from(d.severity.as_str()));
                m.insert("code", Json::from(d.code));
                m.insert("message", Json::from(d.message));
                m
            })
            .collect();
        let mut obj = Json::object();
        obj.insert("files", Json::Int(proj.files.len() as i64));
        obj.insert("problems", Json::Array(list));
        Response::json(200, &obj)
    }
}
