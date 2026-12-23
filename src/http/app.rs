//! Full-stack `App` front controller wiring all Lyn-Rust subsystems with common hardening baseline (H-01..H-31).
//!
//! Request dispatch order (security-critical):
//! 1. `/_lyn/studio` and `/_lyn/hmr` are handled BEFORE global middleware & CORS (H-01) and off in production (H-02).
//! 2. `/_lyn/admin` (fail-closed in production, strips CORS, enforces X-Frame-Options: DENY).
//! 3. `/_lyn/health` (never discloses framework/Rust versions — H-04).
//! 4. Embedded browser runtime scripts (`/_lyn/lyn.js`, `/_lyn/nav.js`, `/_lyn/hmr.js`).
//! 5. `/_lyn/rpc` (`ServerRegistry`), `/_lyn/live` (`LiveHub`), `/_lyn/events` (`BroadcastHub`).
//! 6. Static files from `public/` (traversal, double-decoding, dotfiles except `.well-known`, symlink-escape blocked — H-10).
//! 7. Global middleware pipeline + CORS + parameterized `Router` (pages & JSON/multipart endpoints) + custom 404.
//! 8. Default `SecurityHeaders` applied to every response unless disabled/overridden (H-05).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use crate::http::middleware::{verify_same_origin, Cors, Pipeline, SecurityHeaders};
use crate::http::request::{Request, MAX_UPLOAD_BYTES_DEFAULT};
use crate::http::response::Response;
use crate::http::router::{Route, RouteHandler, Router};
use crate::http::rpc::ServerRegistry;
use crate::http::security::{is_dev_request_allowed, is_dev_request_allowed_as, may_read_errors, passed_on_by, path_within_root, sanitize_static_rel_path};
use crate::db::QueryLogEntry;
use crate::json::Json;
use crate::runtime::{etag_for, module_script, script_cache_control};
use crate::sync::{copy, Held};

/// What is known of a request that was answered. It has what the visitor sent as it is: Studio's Profiler takes the secrets
/// out before it keeps any of it.
#[derive(Debug, Clone, Default)]
pub struct RequestProfile {
    pub id: u64,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub duration_ms: f64,
    pub remote_ip: String,
    /// When it was answered, in Unix seconds
    pub at: u64,
    pub query: String,
    /// The function a call is for
    pub function: String,
    pub user: String,
    /// Whether somebody else acts as this user
    pub impersonating: bool,
    /// What it asked the database
    pub queries: Vec<QueryLogEntry>,
    /// As `at`, with fractions
    pub timestamp: f64,
    /// The kind ("page", "endpoint" or "rpc"), the address as the app writes it, and the function
    pub route: Option<(String, String, String)>,
    pub params: BTreeMap<String, String>,
    pub headers: Vec<(String, String)>,
    /// The first 256 KB of the body, and how long all of it is
    pub body: Vec<u8>,
    pub body_size: usize,
    /// The fields of a form with files
    pub form: Json,
    pub response_headers: Vec<(String, String)>,
    /// The first 256 KB of the answer, and how long all of it is
    pub response_body: Vec<u8>,
    pub response_size: usize,
    /// The contexts that were asked for
    pub contexts: Vec<(String, Json)>,
    /// What went wrong on the server
    pub error: Option<String>,
}

/// What the code that answers a request says of it, for its profile.
#[derive(Default)]
struct Notes {
    route: Option<(String, String, String)>,
    params: BTreeMap<String, String>,
    contexts: BTreeMap<String, Json>,
    impersonating: bool,
    form: Json,
    error: Option<String>,
}

thread_local! {
    /// Of the request that this thread answers, while somebody wants to know
    static NOTES: std::cell::RefCell<Option<Notes>> = const { std::cell::RefCell::new(None) };
}

fn note(f: impl FnOnce(&mut Notes)) {
    NOTES.with(|n| {
        if let Some(n) = n.borrow_mut().as_mut() {
            f(n);
        }
    });
}

pub(crate) fn note_error(message: &str) {
    note(|n| {
        n.error.get_or_insert_with(|| message.chars().take(2000).collect());
    });
}

pub(crate) fn note_context(name: &str, value: &Json) {
    note(|n| drop(n.contexts.insert(name.into(), value.clone())));
}

pub(crate) fn note_impersonation() {
    note(|n| n.impersonating = true);
}

/// Who is asking: the id that becomes `Request::user_id`.
pub type IdentityFn = Arc<dyn Fn(&Request) -> Option<String> + Send + Sync>;

/// What a request must pass before anything else of the app sees it.
pub type GateFn = Arc<dyn Fn(&mut Request) -> Result<(), Response> + Send + Sync>;

/// The value of a context for a request.
pub type ContextFn = Arc<dyn Fn(&Request) -> Json + Send + Sync>;

/// The contexts that the app gives: by name, whether pages may show it, and its value.
#[derive(Clone, Default)]
pub struct Contexts(BTreeMap<String, (bool, ContextFn)>);

impl std::fmt::Debug for Contexts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

impl Contexts {
    pub fn get(&self, name: &str) -> Option<&(bool, ContextFn)> {
        self.0.get(name)
    }
}

pub type ProfilerHook = Arc<dyn Fn(RequestProfile) + Send + Sync>;

#[derive(Clone)]
pub struct App {
    pub router: Router,
    pub rpc: ServerRegistry,
    pub pipeline: Pipeline,
    pub security_headers: Option<SecurityHeaders>,
    pub cors: Option<Cors>,
    pub public_dir: Option<PathBuf>,
    pub production: bool,
    pub max_upload_bytes: usize,
    pub trusted_proxies: Vec<String>,
    pub trusted_origins: Vec<String>,
    /// Names other than localhost under which Studio answers this computer (`LYN_STUDIO_HOSTS`)
    pub studio_hosts: Vec<String>,
    pub rpc_path: String,
    /// Signs the cookie with which Studio has the developer act as one of the app's accounts. Without it, nobody can
    pub(crate) studio_key: Option<Arc<Vec<u8>>>,
    contexts: Option<Arc<Contexts>>,
    studio_handler: Arc<RwLock<Option<RouteHandler>>>,
    admin_handler: Arc<RwLock<Option<(String, RouteHandler)>>>,
    hmr_handler: Arc<RwLock<Option<RouteHandler>>>,
    live_handler: Arc<RwLock<Option<RouteHandler>>>,
    events_handler: Arc<RwLock<Option<RouteHandler>>>,
    not_found_handler: Arc<RwLock<Option<RouteHandler>>>,
    identity: Arc<RwLock<Option<IdentityFn>>>,
    gate: Option<GateFn>,
    profiler_hook: Arc<RwLock<Option<ProfilerHook>>>,
    req_counter: Arc<std::sync::atomic::AtomicU64>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        Self {
            router: Router::new(),
            rpc: ServerRegistry::new(),
            pipeline: Pipeline::new(),
            security_headers: Some(SecurityHeaders::default()),
            cors: None,
            public_dir: None,
            production: false,
            max_upload_bytes: MAX_UPLOAD_BYTES_DEFAULT,
            trusted_proxies: Vec::new(),
            trusted_origins: Vec::new(),
            studio_hosts: Vec::new(),
            rpc_path: "/_lyn/rpc".to_string(),
            studio_key: None,
            contexts: None,
            studio_handler: Arc::new(RwLock::new(None)),
            admin_handler: Arc::new(RwLock::new(None)),
            hmr_handler: Arc::new(RwLock::new(None)),
            live_handler: Arc::new(RwLock::new(None)),
            events_handler: Arc::new(RwLock::new(None)),
            not_found_handler: Arc::new(RwLock::new(None)),
            identity: Arc::new(RwLock::new(None)),
            gate: None,
            profiler_hook: Arc::new(RwLock::new(None)),
            req_counter: Arc::new(std::sync::atomic::AtomicU64::new(1)),
        }
    }

    pub fn set_production(&mut self, prod: bool) {
        self.production = prod;
        self.rpc.production = prod;
    }

    pub fn without_security_headers(&mut self) -> &mut Self {
        self.security_headers = None;
        self
    }

    pub fn with_security_headers(&mut self, sh: SecurityHeaders) -> &mut Self {
        self.security_headers = Some(sh);
        self
    }

    pub fn with_cors(&mut self, cors: Cors) -> &mut Self {
        self.cors = Some(cors);
        self
    }

    pub fn set_public_dir(&mut self, dir: impl Into<PathBuf>) {
        self.public_dir = Some(dir.into());
    }

    /// The value of the context `name` for each request that asks for it: `Request::context` in the app's code, and
    /// `context("name")` in components if `shown`, which puts it in the page's source.
    pub fn provide_context(&mut self, name: impl Into<String>, shown: bool, f: ContextFn) {
        let all = Arc::make_mut(self.contexts.get_or_insert_with(Default::default));
        all.0.insert(name.into(), (shown, f));
    }

    pub fn mount_studio(&self, handler: RouteHandler) {
        *self.studio_handler.write().held() = Some(handler);
    }

    pub fn mount_admin(&self, prefix: impl Into<String>, handler: RouteHandler) {
        let p = prefix.into();
        let clean = format!("/{}", p.trim_matches('/'));
        *self.admin_handler.write().held() = Some((clean, handler));
    }

    pub fn mount_hmr(&self, handler: RouteHandler) {
        *self.hmr_handler.write().held() = Some(handler);
    }

    pub fn mount_live(&self, handler: RouteHandler) {
        *self.live_handler.write().held() = Some(handler);
    }

    pub fn mount_events(&self, handler: RouteHandler) {
        *self.events_handler.write().held() = Some(handler);
    }

    pub fn set_not_found(&self, handler: RouteHandler) {
        *self.not_found_handler.write().held() = Some(handler);
    }

    /// Asked for each request that isn't for a file, unless a middleware has set `user_id`: guards, live channels and the
    /// app's own code all see the same user.
    pub fn set_identity(&self, f: IdentityFn) {
        *self.identity.write().held() = Some(f);
    }

    /// Asked first, for every request but that for the app's health: Studio, the Admin Console and files come after it.
    pub fn set_gate(&mut self, f: GateFn) {
        self.gate = Some(f);
    }

    /// The account that the developer of this computer chose in Studio's Account Impersonation.
    pub(crate) fn acting_as(&self, req: &Request) -> Option<String> {
        if self.production || !is_dev_request_allowed_as(req, &self.studio_hosts) {
            return None;
        }
        crate::dev::people::acting_as(self.studio_key.as_ref()?, req)
    }

    /// Who is asking, as `set_identity` says.
    pub(crate) fn user_of(&self, req: &Request) -> Option<String> {
        copy(&self.identity).and_then(|f| f(req))
    }

    fn identify(&self, req: &mut Request) {
        if req.user_id.is_none() {
            req.user_id = self.user_of(req);
        }
    }

    pub fn set_profiler_hook(&self, hook: ProfilerHook) {
        *self.profiler_hook.write().held() = Some(hook);
    }

    pub fn get(&mut self, pattern: impl Into<String>, handler: impl Fn(&mut Request) -> Response + Send + Sync + 'static) {
        self.router.get(pattern, handler);
    }

    pub fn post(&mut self, pattern: impl Into<String>, handler: impl Fn(&mut Request) -> Response + Send + Sync + 'static) {
        self.router.post(pattern, handler);
    }

    pub fn add_route(&mut self, route: Route) {
        self.router.add(route);
    }

    pub fn handle(&self, req: &mut Request) -> Response {
        let started = Instant::now();
        let path = req.path.clone();
        // (in production nobody reads them, so nothing is kept)
        let watched = self.profiler_hook.read().held().is_some();
        if watched {
            crate::db::watch_queries();
        }
        NOTES.with(|n| *n.borrow_mut() = watched.then(Notes::default));
        req.is_https = req.is_https_effective(&self.trusted_proxies);
        req.contexts = self.contexts.clone();
        req.visitor_ip = req.client_ip(&self.trusted_proxies).to_string();
        req.acting_as = self.acting_as(req);
        req.reads_errors = !self.production && may_read_errors(req, &self.studio_hosts);

        if let Some(gate) = self.gate.as_ref().filter(|_| path != "/_lyn/health") {
            if let Err(res) = gate(req) {
                return self.finalize(req, res, started, true);
            }
        }

        // H-01: Studio & HMR are answered BEFORE global middleware and CORS, and disabled in production
        if path == "/_lyn/studio" || path.starts_with("/_lyn/studio/") {
            if self.production {
                return self.finalize(req, Response::json_raw(404, r#"{"error":"Not Found"}"#), started, false);
            }
            if !is_dev_request_allowed_as(req, &self.studio_hosts) {
                let said = format!("Lyn Studio is restricted to localhost in development mode{}", passed_on_by(req));
                return self.finalize(req, Response::json(403, &Json::from_pairs([("error", Json::from(said))])), started, false);
            }
            let res = match copy(&self.studio_handler) {
                Some(handler) => handler(req),
                None => Response::json_raw(404, r#"{"error":"Studio not mounted"}"#),
            };
            return self.finalize(req, res, started, false);
        }

        if path == "/_lyn/hmr" || path.starts_with("/_lyn/hmr/") {
            if self.production {
                return self.finalize(req, Response::json_raw(404, r#"{"error":"Not Found"}"#), started, false);
            }
            if !is_dev_request_allowed(req) {
                return self.finalize(
                    req,
                    Response::json_raw(403, r#"{"error":"HMR is restricted to localhost in development mode"}"#),
                    started,
                    false,
                );
            }
            let res = match copy(&self.hmr_handler) {
                Some(handler) => handler(req),
                None => Response::json_raw(404, r#"{"error":"HMR disabled"}"#),
            };
            return self.finalize(req, res, started, false);
        }

        // Admin Console (strips CORS, enforces own Host/auth/CSRF security)
        if let Some((prefix, handler)) = copy(&self.admin_handler) {
            if path == prefix || path.starts_with(&format!("{}/", prefix)) {
                let mut res = handler(req);
                res.remove_header("Access-Control-Allow-Origin");
                res.remove_header("Access-Control-Allow-Credentials");
                return self.finalize(req, res, started, false);
            }
        }

        // H-04: Health endpoint NEVER discloses framework or Rust version
        if path == "/_lyn/health" {
            let mut body = Json::object();
            body.insert("ok", Json::Bool(true));
            body.insert("status", Json::from("healthy"));
            return self.finalize(req, Response::json(200, &body), started, true);
        }

        // Embedded browser runtime scripts (`/_lyn/lyn.js`, `/_lyn/nav.js`, `/_lyn/hmr.js`)
        if let Some(script_name) = path.strip_prefix("/_lyn/") {
            if matches!(script_name, "lyn.js" | "nav.js" | "hmr.js") {
                if let Some(code) = module_script(script_name) {
                    let etag = etag_for(code);
                    let cache = script_cache_control(req.query_param("v"));
                    if req.header("if-none-match") == Some(etag.as_str()) {
                        let mut r = Response::new(304, Vec::new());
                        let _ = r.set_header("ETag", &etag);
                        let _ = r.set_header("Cache-Control", cache);
                        return self.finalize(req, r, started, true);
                    }
                    let mut r = Response::bytes(200, "application/javascript; charset=utf-8", code.as_bytes().to_vec());
                    let _ = r.set_header("ETag", &etag);
                    let _ = r.set_header("Cache-Control", cache);
                    return self.finalize(req, r, started, true);
                }
            }
        }

        // Run remaining routes through global Middleware Pipeline (+ optional CORS)
        let mut res = self.pipeline.run(req, &|r| self.dispatch_app(r));
        if let Some(cors) = &self.cors {
            cors.apply(req, &mut res);
        }
        self.finalize(req, res, started, true)
    }

    fn dispatch_app(&self, req: &mut Request) -> Response {
        // CORS preflight
        if req.method == "OPTIONS" && self.cors.is_some() {
            return Response::new(204, Vec::new());
        }

        // Payload limit check (H-06)
        if req.body.len() > self.max_upload_bytes {
            return Response::json_raw(413, r#"{"error":"Payload Too Large"}"#);
        }

        // RPC endpoint
        if req.path == self.rpc_path {
            self.identify(req);
            return self.rpc.handle(req);
        }

        // Live realtime endpoint
        if req.path == "/_lyn/live" {
            self.identify(req);
            if let Some(h) = copy(&self.live_handler) {
                return h(req);
            }
            return Response::json_raw(404, r#"{"error":"Live hub not enabled"}"#);
        }

        // Broadcast SSE endpoint
        if req.path == "/_lyn/events" {
            self.identify(req);
            if let Some(h) = copy(&self.events_handler) {
                return h(req);
            }
            return Response::json_raw(404, r#"{"error":"Broadcast hub not enabled"}"#);
        }

        // H-07: Cross-site CSRF check on state-changing endpoint requests
        if !req.is_safe_method() {
            let has_bearer = req
                .header("authorization")
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(|t| t.trim().len() >= 16)
                .unwrap_or(false);
            if !has_bearer && !verify_same_origin(req, &self.trusted_origins) {
                return Response::json_raw(403, r#"{"error":"Cross-site state-changing request refused"}"#);
            }
        }

        // Static files from `public/` (H-10)
        if req.method == "GET" || req.method == "HEAD" {
            if let Some(pub_dir) = &self.public_dir {
                if let Some(static_res) = serve_static_file(pub_dir, &req.path) {
                    return static_res;
                }
            }
        }

        self.identify(req);

        // Parameterized router match
        if let Some((route, params)) = self.router.match_route(&req.method, &req.path) {
            note(|n| (n.route, n.params) = (Some((route.kind.clone(), route.pattern.clone(), route.name.clone())), params.clone()));
            req.params = params;
            req.parse_body_fields();
            note(|n| n.form = form_of(req));
            let handler = route.handler.clone();
            crate::http::rpc::drop_pending_cookies();
            let mut res = handler(req);
            crate::http::rpc::attach_pending_cookies(&mut res, self.production || req.is_https);
            return res;
        }

        // Custom NotFound page/handler or default 404
        if let Some(nf) = copy(&self.not_found_handler) {
            let mut r = nf(req);
            if r.status < 500 {
                r.status = 404; // (not the page of an error in it)
            }
            return r;
        }
        Response::text(404, "Not Found")
    }

    fn finalize(&self, req: &Request, mut res: Response, started: Instant, record_profile: bool) -> Response {
        if let Some(sh) = &self.security_headers {
            sh.apply(&mut res, req.is_https);
        }
        let queries = crate::db::take_queries();
        let notes = NOTES.with(|n| n.borrow_mut().take());
        if let (true, Some(notes)) = (record_profile, notes) {
            if let Some(hook) = copy(&self.profiler_hook) {
                const MOST: usize = 256 * 1024;
                let id = self.req_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let function = if req.path == self.rpc_path { called(req) } else { String::new() };
                let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
                hook(RequestProfile {
                    id,
                    method: req.method.clone(),
                    path: req.path.clone(),
                    status: res.status,
                    duration_ms: started.elapsed().as_secs_f64() * 1000.0,
                    remote_ip: req.visitor().to_string(),
                    at: timestamp as u64,
                    query: req.query_string.clone(),
                    route: notes.route.or_else(|| (!function.is_empty()).then(|| ("rpc".into(), self.rpc_path.clone(), function.clone()))),
                    function,
                    user: req.user_id.clone().unwrap_or_default(),
                    impersonating: notes.impersonating,
                    queries,
                    timestamp,
                    params: notes.params,
                    headers: req.headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                    body: req.body[..req.body.len().min(MOST)].to_vec(),
                    body_size: req.body.len(),
                    form: notes.form,
                    response_headers: res.headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                    response_body: res.body[..res.body.len().min(MOST)].to_vec(),
                    response_size: res.body.len(),
                    contexts: notes.contexts.into_iter().collect(),
                    error: notes.error,
                });
            }
        }
        res
    }
}

/// The fields of a form, and its files by their names and sizes.
fn form_of(req: &Request) -> Json {
    let mut out = Json::from_pairs(req.form.iter().map(|(k, v)| (k.as_str(), Json::from(v.as_str()))));
    for f in &req.files {
        out.insert(f.field_name.as_str(), Json::from(format!("{} ({} bytes)", f.original_name, f.bytes.len())));
    }
    out
}

/// The function that a call to the RPC address is for, or how many.
fn called(req: &Request) -> String {
    let Ok(body) = req.json() else { return String::new() };
    match body.get("batch").and_then(Json::as_array) {
        Some(b) => format!("{} calls", b.len()),
        None => body.get("fn").and_then(Json::as_str).unwrap_or("").to_string(),
    }
}

/// Serves a static file safely under `public_dir` (H-10):
/// blocks traversal (`..`, `%2e%2e`, `\`, NUL), hides dotfiles (except `.well-known`),
/// and refuses symlinks that resolve outside `public_dir`.
pub fn serve_static_file(public_dir: &Path, raw_path: &str) -> Option<Response> {
    if raw_path == "/" {
        return None;
    }
    let rel = sanitize_static_rel_path(raw_path)?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    let candidate = public_dir.join(&rel);
    if !candidate.is_file() {
        return None;
    }
    if !path_within_root(public_dir, &candidate) {
        return None;
    }
    let bytes = fs::read(&candidate).ok()?;
    let mime = mime_for_ext(candidate.extension().and_then(|s| s.to_str()).unwrap_or(""));
    let mut res = Response::bytes(200, mime, bytes);
    let _ = res.set_header("Cache-Control", "public, max-age=3600");
    Some(res)
}

fn mime_for_ext(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, path: &str) -> Request {
        let mut r = Request::new(method, path);
        r.set_header("Host", "localhost:8080");
        r
    }

    fn ask(app: &App, method: &str, path: &str) -> Response {
        app.handle(&mut request(method, path))
    }

    #[test]
    fn what_isnt_mounted() {
        let mut app = App::default();
        for (path, said) in [("/_lyn/studio", "Studio not mounted"), ("/_lyn/hmr", "HMR disabled"), ("/_lyn/live", "Live hub not enabled"), ("/_lyn/events", "Broadcast hub not enabled"), ("/_lyn/admin", "Not Found"), ("/_lyn/x.js", "Not Found"), ("/", "Not Found")] {
            let r = ask(&app, "GET", path);
            assert!(r.status == 404 && r.body_string().contains(said), "{path}: {} {}", r.status, r.body_string());
        }
        app.set_not_found(Arc::new(|r| Response::text(200, format!("no {}", r.path))));
        let r = ask(&app, "GET", "/x");
        assert_eq!((r.status, r.body_string()), (404, "no /x".into()));
        app.set_production(true);
        assert_eq!((ask(&app, "GET", "/_lyn/studio").status, ask(&app, "GET", "/_lyn/hmr").status), (404, 404));
        assert_eq!(ask(&app, "GET", "/_lyn/health").body_string(), r#"{"ok":true,"status":"healthy"}"#);
    }

    /// No lock is held while a handler runs: it may take long, and what is mounted can change meanwhile.
    #[test]
    fn handlers_run_without_a_lock() {
        let app = App::new();
        let a = app.clone();
        let h: RouteHandler = Arc::new(move |_| {
            let free = [a.studio_handler.try_write().is_ok(), a.admin_handler.try_write().is_ok(), a.hmr_handler.try_write().is_ok(), a.live_handler.try_write().is_ok(), a.events_handler.try_write().is_ok(), a.not_found_handler.try_write().is_ok()];
            Response::text(200, format!("{}", free.iter().all(|f| *f)))
        });
        app.mount_studio(h.clone());
        app.mount_admin("back/", h.clone());
        app.mount_hmr(h.clone());
        app.mount_live(h.clone());
        app.mount_events(h.clone());
        app.set_not_found(h);
        for path in ["/_lyn/studio", "/_lyn/studio/api/x", "/_lyn/hmr", "/back", "/back/api", "/_lyn/live", "/_lyn/events", "/backwards"] {
            assert_eq!(ask(&app, "GET", path).body_string(), "true", "{path}");
        }
    }

    #[test]
    fn answers_of_the_app_itself() {
        let mut app = App::new();
        app.get("/a", |_| Response::text(200, "a"));
        app.post("/a", |r| Response::text(200, r.body.len().to_string()));
        let from = |app: &App, method: &str, origin: &str, body: &str| {
            let mut r = request(method, "/a");
            r.set_header("Origin", origin);
            r.body = body.into();
            let res = app.handle(&mut r);
            (res.status, res.header("Access-Control-Allow-Origin").unwrap_or("").to_string(), res.body_string())
        };
        let (shop, own) = ("https://shop.example", "http://localhost:8080");
        assert_eq!((from(&app, "OPTIONS", shop, "").0, from(&app, "GET", shop, "")), (404, (200, String::new(), "a".into())));
        assert_eq!((from(&app, "POST", shop, "").0, from(&app, "POST", own, "1234").2), (403, "4".into()));
        app.max_upload_bytes = 3;
        assert_eq!((from(&app, "POST", own, "1234").0, from(&app, "POST", own, "123").2), (413, "3".into()));
        app.with_cors(Cors { allowed_origins: vec![shop.into()], ..Default::default() });
        assert_eq!(from(&app, "OPTIONS", shop, ""), (204, shop.into(), String::new()));
        assert_eq!((from(&app, "OPTIONS", "https://other.example", ""), from(&app, "GET", shop, "").1), ((204, String::new(), String::new()), shop.into()));

        let header = |app: &App, name: &str| ask(app, "GET", "/a").header(name).map(str::to_string);
        assert_eq!((header(&app, "X-Content-Type-Options").as_deref(), header(&app, "X-Frame-Options").as_deref()), (Some("nosniff"), Some("SAMEORIGIN")));
        app.with_security_headers(SecurityHeaders::default().with_override("X-Frame-Options", "DENY"));
        assert_eq!(header(&app, "X-Frame-Options").as_deref(), Some("DENY"));
        app.without_security_headers();
        assert_eq!((header(&app, "X-Content-Type-Options"), header(&app, "X-Frame-Options")), (None, None));
    }

    #[test]
    fn contexts_and_scripts() {
        let mut app = App::new();
        app.provide_context("theme", true, Arc::new(|_| Json::from("dark")));
        app.provide_context("secret", false, Arc::new(|r| Json::from(r.path.as_str())));
        let all = app.contexts.clone().unwrap();
        assert_eq!(format!("{all:?}"), r#"{"secret", "theme"}"#);
        assert!(all.get("theme").is_some_and(|c| c.0) && all.get("secret").is_some_and(|c| !c.0 && c.1(&request("GET", "/x")).as_str() == Some("/x")) && all.get("x").is_none());

        for name in ["lyn.js", "nav.js", "hmr.js"] {
            let path = format!("/_lyn/{name}");
            let r = ask(&app, "GET", &path);
            assert!(r.status == 200 && r.header("Content-Type").is_some_and(|t| t.starts_with("application/javascript")) && !r.body.is_empty(), "{name}");
            let mut again = request("GET", &path);
            again.set_header("If-None-Match", r.header("ETag").unwrap());
            let r = app.handle(&mut again);
            assert!(r.status == 304 && r.body.is_empty() && r.header("Cache-Control").is_some(), "{name}");
        }
    }

    #[test]
    fn files_and_their_types() {
        let dir = crate::temp::Temp::new("lyn_public");
        let mut app = App::new();
        app.set_public_dir(&*dir);
        for (name, kind) in [
            ("a.css", "text/css; charset=utf-8"), ("a.js", "application/javascript; charset=utf-8"), ("a.MJS", "application/javascript; charset=utf-8"), ("a.json", "application/json; charset=utf-8"), ("a.svg", "image/svg+xml"),
            ("a.png", "image/png"), ("a.jpg", "image/jpeg"), ("a.jpeg", "image/jpeg"), ("a.gif", "image/gif"), ("a.webp", "image/webp"), ("a.ico", "image/x-icon"), ("a.woff2", "font/woff2"), ("a.woff", "font/woff"),
            ("a.txt", "text/plain; charset=utf-8"), ("a.xml", "application/xml; charset=utf-8"), ("a.html", "text/html; charset=utf-8"), ("a.htm", "text/html; charset=utf-8"), ("a.exe", "application/octet-stream"), ("none", "application/octet-stream"),
        ] {
            fs::write(dir.join(name), name).unwrap();
            let r = ask(&app, "GET", &format!("/{name}"));
            assert_eq!((r.status, r.header("Content-Type"), r.body_string()), (200, Some(kind), name.into()));
        }
        fs::write(dir.join("é b.txt"), "x").unwrap();
        assert_eq!((ask(&app, "HEAD", "/%C3%A9%20b.txt").status, ask(&app, "POST", "/a.txt").status, ask(&app, "GET", "/").status), (200, 404, 404));
    }
}
