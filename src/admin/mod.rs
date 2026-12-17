//! Built-in Application Admin Console served at `/_lyn/admin`.
//!
//! Full parity with Lyn PHP's `AdminPanel`:
//! - Works in both dev and production (fail-closed HTTP 403 in production unless `guard`, `ability`,
//!   `admin_password`, or `admin_password_hash` is configured — H-02).
//! - 9 typed renderers (`stats`, `table`, `chart`, `log`, `detail`, `form`, `import` CSV, `action`, `custom`).
//! - RFC-4180 CSV parser & export support.
//! - Rate-limited built-in Login (`/login`, `/api/login`) with dummy-hash timing defense (H-15),
//!   256-bit CSPRNG server-side sessions (8h TTL), server-side logout (H-11), and localhost-only
//!   Dev Quick Admin Sign-In (`/api/dev-login`, refused in production & non-local requests — H-01).
//! - Every `/api/*` call enforces `X-Lyn-Admin: 1` + same-origin verification (H-07), strips CORS,
//!   and sets `X-Frame-Options: DENY` + `Content-Security-Policy: frame-ancestors 'none'`.
//! - Full interactive Granular RBAC (`#rbac`) API: Roles, Permission Objects, User Groups & Effective Access Inspector.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

use crate::auth::{AuthManager, Permissions};
use crate::compiler::AdminPanelType;
use crate::crypto::{ct_eq, random_hex, verify_dummy_password, verify_password, DEFAULT_PBKDF2_ROUNDS};
use crate::http::middleware::{now_unix, verify_same_origin, RateLimiter};
use crate::http::request::Request;
use crate::http::response::{CookieOptions, Response};
use crate::http::security::{is_dev_request_allowed, is_loopback_host};
use crate::json::Json;

pub const ADMIN_HTML: &str = include_str!("admin.html");
pub const ADMIN_LOGIN_HTML: &str = include_str!("login.html");
pub const ADMIN_SESSION_COOKIE: &str = "lyn_admin_session";
pub const ADMIN_SESSION_TTL_SECS: u64 = 8 * 3600;

pub type AdminInvokeFn = Arc<dyn Fn(&Request, &Json) -> Result<Json, String> + Send + Sync>;
pub type AdminGuardFn = Arc<dyn Fn(&Request) -> bool + Send + Sync>;

/// Whether who asks has an ability or a permission of the app
pub type AdminAskFn = Arc<dyn Fn(&Request, &str) -> bool + Send + Sync>;
/// What was typed on the sign-in page: the id of the user it is, if they may use the Console
pub type AdminLoginFn = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

/// What an app gives after the panel was made.
#[derive(Clone, Default)]
struct AdminHooks {
    guard: Option<AdminGuardFn>,
    ability: Option<String>,
    login: Option<AdminLoginFn>,
    asks: Option<AdminAskFn>,
}

#[derive(Clone)]
pub struct AdminItem {
    pub id: String,
    pub group: String,
    pub panel_type: AdminPanelType,
    pub title: String,
    pub description: String,
    pub icon: String,
    pub order: i32,
    pub columns: Vec<String>,
    pub confirm: Option<String>,
    pub danger: bool,
    pub ability: Option<String>,
    pub submit_label: String,
    pub auto_load: bool,
    pub kind: String, // "endpoint", "rpc", or "admin_rpc"
    pub method: String,
    pub path: Option<String>,
    pub fn_name: String,
    pub source: String,
    pub handler: AdminInvokeFn,
}

#[derive(Debug, Clone)]
pub struct AdminGroupMeta {
    pub name: String,
    pub icon: String,
    pub order: i32,
    pub description: String,
}

#[derive(Clone)]
pub struct AdminOptions {
    pub title: String,
    pub prefix: String,
    pub production: bool,
    pub allow_loopback_dev: bool,
    pub admin_password: Option<String>,
    pub admin_password_hash: Option<String>,
    pub ability: Option<String>,
    pub guard: Option<AdminGuardFn>,
    pub allowed_hosts: Vec<String>,
    pub studio_url: Option<String>,
}

impl Default for AdminOptions {
    fn default() -> Self {
        Self {
            title: "Lyn Admin".to_string(),
            prefix: "/_lyn/admin".to_string(),
            production: false,
            allow_loopback_dev: true,
            admin_password: None,
            admin_password_hash: None,
            ability: None,
            guard: None,
            allowed_hosts: Vec::new(),
            studio_url: Some("/_lyn/studio".to_string()),
        }
    }
}

#[derive(Debug, Clone)]
struct AdminSession {
    identity: String,
    user: Option<String>,
    expires_at: u64,
}

#[derive(Clone)]
pub struct AdminPanel {
    pub opts: AdminOptions,
    own: Arc<RwLock<AdminHooks>>,
    auth: Arc<RwLock<Option<AuthManager>>>,
    permissions: Arc<RwLock<Permissions>>,
    groups: Arc<RwLock<Vec<AdminGroupMeta>>>,
    items: Arc<RwLock<Vec<AdminItem>>>,
    sessions: Arc<Mutex<BTreeMap<String, AdminSession>>>,
    login_limiter: RateLimiter,
}

impl AdminPanel {
    pub fn new(opts: AdminOptions) -> Self {
        Self {
            opts,
            own: Arc::default(),
            auth: Arc::new(RwLock::new(None)),
            permissions: Arc::new(RwLock::new(Permissions::new())),
            groups: Arc::new(RwLock::new(Vec::new())),
            items: Arc::new(RwLock::new(Vec::new())),
            sessions: Arc::new(Mutex::new(BTreeMap::new())),
            login_limiter: RateLimiter::new(),
        }
    }

    /// Who may use the Console: from then on only those `guard` answers `true` for, and whoever signs in to it.
    pub fn set_guard(&self, guard: impl Fn(&Request) -> bool + Send + Sync + 'static) {
        self.own.write().unwrap().guard = Some(Arc::new(guard));
    }

    /// Lets in the app's users who have this ability or permission (`set_asks` says who has).
    pub fn set_ability(&self, ability: impl Into<String>) {
        self.own.write().unwrap().ability = Some(ability.into());
    }

    /// Who signs in to the Console, instead of one password for all.
    pub fn set_login(&self, login: impl Fn(&str, &str) -> Option<String> + Send + Sync + 'static) {
        self.own.write().unwrap().login = Some(Arc::new(login));
    }

    /// How the abilities of the Console and its items are asked.
    pub fn set_asks(&self, asks: impl Fn(&Request, &str) -> bool + Send + Sync + 'static) {
        self.own.write().unwrap().asks = Some(Arc::new(asks));
    }

    pub fn own_ability(&self) -> Option<String> {
        self.own.read().unwrap().ability.clone()
    }

    fn has(&self, req: &Request, ability: &str) -> bool {
        let asks = self.own.read().unwrap().asks.clone();
        if asks.is_some_and(|f| f(req, ability)) {
            return true;
        }
        let auth = self.auth.read().unwrap().clone();
        auth.is_some_and(|a| a.can(a.user(req).as_ref(), ability))
    }

    /// The app's user who signed in to the Console, when the app says who that is (`set_login`).
    pub fn session_user(&self, req: &Request) -> Option<String> {
        self.session(req)?.user
    }

    fn session(&self, req: &Request) -> Option<AdminSession> {
        let tok = req.cookie(ADMIN_SESSION_COOKIE)?;
        let mut sessions = self.sessions.lock().unwrap();
        let sess = sessions.get(tok)?.clone();
        if now_unix() < sess.expires_at {
            return Some(sess);
        }
        sessions.remove(tok);
        None
    }

    pub fn attach_auth(&self, auth: AuthManager, perms: Permissions) {
        *self.auth.write().unwrap() = Some(auth);
        *self.permissions.write().unwrap() = perms;
    }

    pub fn attach_permissions(&self, perms: Permissions) {
        *self.permissions.write().unwrap() = perms;
    }

    pub fn register_group(&self, g: AdminGroupMeta) {
        self.groups.write().unwrap().push(g);
    }

    /// The names of the groups there are.
    pub fn groups(&self) -> std::collections::BTreeSet<String> {
        self.groups.read().unwrap().iter().map(|g| g.name.clone()).collect()
    }

    pub fn register(&self, item: AdminItem) {
        self.items.write().unwrap().push(item);
    }

    pub fn is_configured_for_production(&self) -> bool {
        self.opts.guard.is_some()
            || { let own = self.own.read().unwrap(); own.guard.is_some() || own.ability.is_some() || own.login.is_some() }
            || self.opts.ability.is_some()
            || self.opts.admin_password.as_deref().map(|s| !s.is_empty()).unwrap_or(false)
            || self.opts.admin_password_hash.as_deref().map(|s| !s.is_empty()).unwrap_or(false)
    }

    fn dev_mode_active(&self) -> bool {
        !self.opts.production && !self.is_configured_for_production() && self.opts.allow_loopback_dev
    }

    pub fn handle_http(&self, req: &Request) -> Response {
        let prefix = self.opts.prefix.trim_end_matches('/');
        let sub = req.path.strip_prefix(prefix).unwrap_or("");
        let is_api = sub.starts_with("/api/");

        // Host check (H-01)
        if !self.opts.allowed_hosts.is_empty() {
            if let Some(host) = req.header("host") {
                let h = crate::http::security::host_without_port(host);
                if !self.opts.allowed_hosts.iter().any(|a| a.eq_ignore_ascii_case(h)) {
                    return with_admin_headers(Response::json_raw(403, r#"{"ok":false,"error":"Host not allowed"}"#));
                }
            }
        } else if self.dev_mode_active() && !is_dev_request_allowed(req) {
            return with_admin_headers(Response::json_raw(
                403,
                r#"{"ok":false,"error":"Lyn Admin dev mode is restricted to localhost"}"#,
            ));
        }

        // H-02: Fail closed in production if unconfigured!
        if self.opts.production && !self.is_configured_for_production() {
            return with_admin_headers(Response::json_raw(
                403,
                r#"{"ok":false,"error":"Lyn Admin is disabled in production until a guard, ability, or LYN_ADMIN_PASSWORD is configured"}"#,
            ));
        }

        // Login page (accessible before admin session exists)
        if sub == "/login" {
            if req.method != "GET" && req.method != "HEAD" {
                return with_admin_headers(Response::json_raw(405, r#"{"error":"Method Not Allowed"}"#));
            }
            let html = if req.method == "HEAD" {
                String::new()
            } else {
                self.render_login_html(req)
            };
            return with_admin_headers(Response::html(200, html));
        }

        // Auth endpoints (always require X-Lyn-Admin: 1 + same-origin)
        if matches!(sub, "/api/login" | "/api/logout" | "/api/dev-login") {
            if let Err(err_res) = require_admin_call(req) {
                return with_admin_headers(err_res);
            }
            return with_admin_headers(match sub {
                "/api/login" => self.api_login(req),
                "/api/dev-login" => self.api_dev_login(req),
                _ => self.api_logout(req),
            });
        }

        // Access check for console & protected API endpoints
        let identity = self.authenticate_request(req);
        if identity.is_none() {
            if is_api {
                return with_admin_headers(Response::json_raw(401, r#"{"ok":false,"error":"Admin authentication required"}"#));
            }
            let login_url = format!("{}/login", prefix);
            return with_admin_headers(Response::redirect(&login_url, 302).unwrap_or_else(|_| Response::text(401, "Unauthorized")));
        }

        if sub.is_empty() || sub == "/" {
            if req.method != "GET" && req.method != "HEAD" {
                return with_admin_headers(Response::json_raw(405, r#"{"error":"Method Not Allowed"}"#));
            }
            let html = if req.method == "HEAD" {
                String::new()
            } else {
                self.render_admin_html()
            };
            return with_admin_headers(Response::html(200, html));
        }

        if let Some(action) = sub.strip_prefix("/api/") {
            if let Err(err_res) = require_admin_call(req) {
                return with_admin_headers(err_res);
            }
            let res = match action {
                "schema" => self.api_schema(req, identity.as_deref().unwrap_or("admin")),
                "invoke" => self.api_invoke(req),
                "rbac" => self.api_rbac_get(),
                "rbac/roles" => self.api_rbac_roles(req),
                "rbac/groups" => self.api_rbac_groups(req),
                "rbac/permissions" => self.api_rbac_permissions(req),
                "rbac/inspect" => self.api_rbac_inspect(req),
                _ => Response::json_raw(404, r#"{"ok":false,"error":"Unknown admin API endpoint"}"#),
            };
            return with_admin_headers(res);
        }

        with_admin_headers(Response::text(404, "Not Found"))
    }

    /// Who `req` is to the Admin Console, if it lets them in.
    pub fn identity(&self, req: &Request) -> Option<String> {
        self.authenticate_request(req)
    }

    fn authenticate_request(&self, req: &Request) -> Option<String> {
        // 1. Custom guard predicate
        let own = self.own.read().unwrap().clone();
        for guard in self.opts.guard.iter().chain(&own.guard) {
            if guard(req) {
                return Some(req.user_email.clone().unwrap_or_else(|| "guard-admin".to_string()));
            }
        }
        // 2. Server-side admin session cookie (H-11)
        if let Some(sess) = self.session(req) {
            return Some(sess.identity);
        }
        if own.ability.is_some_and(|a| self.has(req, &a)) {
            return Some(req.user_email.clone().unwrap_or_else(|| "ability-admin".to_string()));
        }
        // 3. Ability gate via attached AuthManager (H-13)
        if let Some(ability) = &self.opts.ability {
            if let Some(auth) = self.auth.read().unwrap().as_ref() {
                if let Some(u) = auth.user(req) {
                    if auth.can(Some(&u), ability) {
                        return Some(u.email);
                    }
                }
            }
        }
        // 4. Localhost dev mode without explicit credentials
        if self.dev_mode_active() && is_dev_request_allowed(req) {
            return Some("dev-local-admin".to_string());
        }
        None
    }

    fn api_login(&self, req: &Request) -> Response {
        if req.method != "POST" {
            return Response::json_raw(405, r#"{"ok":false,"error":"Method Not Allowed"}"#);
        }
        let rl = self.login_limiter.check(&format!("admin_login:{}", req.visitor()), 10, 60);
        if !rl.allowed {
            return Response::json_raw(429, r#"{"ok":false,"error":"Too many login attempts; please wait"}"#);
        }

        let body = req.json().unwrap_or(Json::Null);
        let email = body.get("email").and_then(Json::as_str).unwrap_or("admin").trim();
        let password = body.get("password").and_then(Json::as_str).unwrap_or("");

        let mut verified_identity: Option<String> = None;
        let own = self.own.read().unwrap().login.clone();
        if let Some(user) = own.as_ref().and_then(|f| f(email, password)) {
            return self.issue_admin_session(email, Some(user), req.is_https);
        }

        if let Some(hash) = &self.opts.admin_password_hash {
            if verify_password(password, hash) {
                verified_identity = Some(if email.is_empty() { "admin".to_string() } else { email.to_string() });
            }
        } else if let Some(plain) = &self.opts.admin_password {
            if ct_eq(password.as_bytes(), plain.as_bytes()) {
                verified_identity = Some(if email.is_empty() { "admin".to_string() } else { email.to_string() });
            }
        } else if own.is_some() {
            // (it has answered)
        } else if let Some(auth) = self.auth.read().unwrap().as_ref() {
            if let Some(user) = auth.attempt(email, password) {
                // Having an account of the app isn't being an admin of it: without an ability to ask for, nobody is let in
                if self.opts.ability.clone().or_else(|| self.own_ability()).is_some_and(|ab| auth.can(Some(&user), &ab)) {
                    verified_identity = Some(user.email);
                }
            }
        } else {
            verify_dummy_password(password, DEFAULT_PBKDF2_ROUNDS.min(20_000));
        }

        let Some(identity) = verified_identity else {
            return Response::json_raw(401, r#"{"ok":false,"error":"Invalid admin credentials"}"#);
        };

        self.issue_admin_session(&identity, None, req.is_https)
    }

    fn api_dev_login(&self, req: &Request) -> Response {
        // H-01 / H-02: Dev quick-login strictly refused in production or non-local requests!
        if self.opts.production || !is_dev_request_allowed(req) {
            return Response::json_raw(403, r#"{"ok":false,"error":"Dev quick login is restricted to localhost in development"}"#);
        }
        let body = req.json().unwrap_or(Json::Null);
        let identity = body
            .get("email")
            .and_then(Json::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("dev-admin@localhost");
        self.issue_admin_session(identity, None, req.is_https)
    }

    fn issue_admin_session(&self, identity: &str, user: Option<String>, req_is_https: bool) -> Response {
        let Ok(token) = random_hex(32) else {
            return Response::json_raw(500, r#"{"ok":false,"error":"CSPRNG unavailable"}"#);
        };
        self.sessions.lock().unwrap().insert(
            token.clone(),
            AdminSession {
                identity: identity.to_string(),
                user,
                expires_at: now_unix() + ADMIN_SESSION_TTL_SECS,
            },
        );
        let mut out = Json::object();
        out.insert("ok", Json::Bool(true));
        out.insert("identity", Json::from(identity));
        let mut res = Response::json(200, &out);
        let opts = CookieOptions {
            path: "/".to_string(),
            max_age: Some(ADMIN_SESSION_TTL_SECS as i64),
            http_only: true,
            secure: self.opts.production || req_is_https,
            same_site: "Lax".to_string(),
        };
        let _ = res.set_cookie(ADMIN_SESSION_COOKIE, &token, &opts);
        res
    }

    fn api_logout(&self, req: &Request) -> Response {
        if let Some(tok) = req.cookie(ADMIN_SESSION_COOKIE) {
            self.sessions.lock().unwrap().remove(tok);
        }
        let mut res = Response::json_raw(200, r#"{"ok":true}"#);
        let opts = CookieOptions {
            path: "/".to_string(),
            max_age: Some(0),
            http_only: true,
            secure: self.opts.production || req.is_https,
            same_site: "Lax".to_string(),
        };
        let _ = res.set_cookie(ADMIN_SESSION_COOKIE, "", &opts);
        res
    }

    fn api_schema(&self, req: &Request, identity: &str) -> Response {
        let items = self.items.read().unwrap().clone();
        let groups_meta = self.groups.read().unwrap().clone();

        let mut grouped: BTreeMap<String, Vec<Json>> = BTreeMap::new();
        for item in &items {
            // Per-item ability check (H-13: fail-closed when ability is set!)
            if item.ability.as_ref().is_some_and(|ab| !self.has(req, ab)) {
                continue;
            }
            let mut m = Json::object();
            m.insert("id", Json::from(item.id.as_str()));
            m.insert("group", Json::from(item.group.as_str()));
            m.insert("type", Json::from(item.panel_type.as_str()));
            m.insert("title", Json::from(item.title.as_str()));
            m.insert("description", Json::from(item.description.as_str()));
            m.insert("icon", Json::from(item.icon.as_str()));
            m.insert("order", Json::Int(item.order as i64));
            m.insert("columns", Json::from(item.columns.clone()));
            if let Some(c) = &item.confirm {
                m.insert("confirm", Json::from(c.as_str()));
            }
            m.insert("danger", Json::Bool(item.danger));
            m.insert("submitLabel", Json::from(item.submit_label.as_str()));
            m.insert("autoLoad", Json::Bool(item.auto_load));
            m.insert("kind", Json::from(item.kind.as_str()));
            m.insert("method", Json::from(item.method.as_str()));
            if let Some(p) = &item.path {
                m.insert("path", Json::from(p.as_str()));
            }
            m.insert("fn", Json::from(item.fn_name.as_str()));
            grouped.entry(item.group.clone()).or_default().push(m);
        }

        let mut group_arr = Vec::new();
        for (gname, gitems) in grouped {
            let meta = groups_meta.iter().find(|g| g.name == gname);
            let mut gm = Json::object();
            gm.insert("name", Json::from(gname.as_str()));
            gm.insert("icon", Json::from(meta.map(|m| m.icon.as_str()).unwrap_or("grid")));
            gm.insert("order", Json::Int(meta.map(|m| m.order).unwrap_or(100) as i64));
            gm.insert("description", Json::from(meta.map(|m| m.description.as_str()).unwrap_or("")));
            gm.insert("items", Json::Array(gitems));
            group_arr.push(gm);
        }

        let (roles_cnt, perms_cnt, groups_cnt) = self.permissions.read().unwrap().summary();
        let rbac_sum = Json::from_pairs([
            ("roles", Json::Int(roles_cnt as i64)),
            ("permissions", Json::Int(perms_cnt as i64)),
            ("groups", Json::Int(groups_cnt as i64)),
        ]);

        let mut out = Json::object();
        out.insert("ok", Json::Bool(true));
        out.insert("title", Json::from(self.opts.title.as_str()));
        out.insert("prefix", Json::from(self.opts.prefix.as_str()));
        out.insert("identity", Json::from(identity));
        out.insert("production", Json::Bool(self.opts.production));
        if let Some(su) = &self.opts.studio_url {
            if !self.opts.production {
                out.insert("studioUrl", Json::from(su.as_str()));
            }
        }
        out.insert("groups", Json::Array(group_arr));
        out.insert("rbacSummary", rbac_sum);
        Response::json(200, &out)
    }

    fn api_invoke(&self, req: &Request) -> Response {
        if req.method != "POST" {
            return Response::json_raw(405, r#"{"ok":false,"error":"Method Not Allowed"}"#);
        }
        let body = match req.json() {
            Ok(v) => v,
            Err(_) => return Response::json_raw(400, r#"{"ok":false,"error":"Invalid JSON body"}"#),
        };
        let id = body
            .get("id")
            .or_else(|| body.get("fn"))
            .and_then(Json::as_str)
            .unwrap_or("");
        let params = body.get("args").or_else(|| body.get("params")).cloned().unwrap_or_else(Json::object);

        let item = self
            .items
            .read()
            .unwrap()
            .iter()
            .find(|i| i.id == id || i.fn_name == id)
            .cloned();
        let Some(item) = item else {
            return Response::json_raw(404, r#"{"ok":false,"error":"Unknown admin panel item"}"#);
        };

        // Per-item ability enforcement (H-13: fail-closed when nobody says who has it)
        if item.ability.as_ref().is_some_and(|ab| !self.has(req, ab)) {
            return Response::json_raw(403, r#"{"ok":false,"error":"Forbidden: missing required item ability"}"#);
        }

        match (item.handler)(req, &params) {
            Ok(data) => {
                let mut out = Json::object();
                out.insert("ok", Json::Bool(true));
                out.insert("data", data);
                Response::json(200, &out)
            }
            Err(e) => {
                let mut out = Json::object();
                out.insert("ok", Json::Bool(false));
                out.insert("error", Json::from(e));
                Response::json(400, &out)
            }
        }
    }

    fn api_rbac_get(&self) -> Response {
        let mut snap = self.permissions.read().unwrap().snapshot_json();
        snap.insert("ok", Json::Bool(true));
        Response::json(200, &snap)
    }

    fn api_rbac_roles(&self, req: &Request) -> Response {
        let perms = self.permissions.read().unwrap().clone();
        let body = req.json().unwrap_or(Json::Null);
        match req.method.as_str() {
            "POST" => {
                let name = body.get("name").and_then(Json::as_str).unwrap_or("").trim();
                let slug = body.get("slug").and_then(Json::as_str).unwrap_or("");
                let desc = body.get("description").and_then(Json::as_str).unwrap_or("");
                if name.is_empty() {
                    return Response::json_raw(400, r#"{"ok":false,"error":"Role name is required"}"#);
                }
                match perms.create_role(name, slug, desc) {
                    Ok(role) => {
                        if let Some(plist) = body.get("permissions").and_then(Json::as_array) {
                            let keys: Vec<String> = plist.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect();
                            let _ = perms.set_role_permissions(role.id, keys);
                        }
                        self.api_rbac_get()
                    }
                    Err(e) => Response::json(400, &Json::from_pairs([("ok", Json::Bool(false)), ("error", Json::from(e))])),
                }
            }
            "PUT" | "PATCH" => {
                let id = body.get("id").and_then(Json::as_i64).unwrap_or(0);
                let keys: Vec<String> = body
                    .get("permissions")
                    .and_then(Json::as_array)
                    .map(|arr| arr.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
                    .unwrap_or_default();
                match perms.set_role_permissions(id, keys) {
                    Ok(()) => self.api_rbac_get(),
                    Err(e) => Response::json(400, &Json::from_pairs([("ok", Json::Bool(false)), ("error", Json::from(e))])),
                }
            }
            "DELETE" => {
                let id = body.get("id").and_then(Json::as_i64).unwrap_or(0);
                match perms.delete_role(id) {
                    Ok(()) => self.api_rbac_get(),
                    Err(e) => Response::json(400, &Json::from_pairs([("ok", Json::Bool(false)), ("error", Json::from(e))])),
                }
            }
            _ => Response::json_raw(405, r#"{"ok":false,"error":"Method Not Allowed"}"#),
        }
    }

    fn api_rbac_groups(&self, req: &Request) -> Response {
        let perms = self.permissions.read().unwrap().clone();
        let body = req.json().unwrap_or(Json::Null);
        match req.method.as_str() {
            "POST" => {
                if let Some(action) = body.get("action").and_then(Json::as_str) {
                    let gid = body.get("groupId").or_else(|| body.get("id")).and_then(Json::as_i64).unwrap_or(0);
                    let res = match action {
                        "addMember" => perms.add_user_to_group(gid, body.get("userId").and_then(Json::as_str).unwrap_or("")),
                        "removeMember" => perms.remove_user_from_group(gid, body.get("userId").and_then(Json::as_str).unwrap_or("")),
                        "assignRole" => perms.assign_role_to_group(gid, body.get("roleId").and_then(Json::as_i64).unwrap_or(0)),
                        _ => Err("Unknown group action".to_string()),
                    };
                    return match res {
                        Ok(()) => self.api_rbac_get(),
                        Err(e) => Response::json(400, &Json::from_pairs([("ok", Json::Bool(false)), ("error", Json::from(e))])),
                    };
                }
                let name = body.get("name").and_then(Json::as_str).unwrap_or("").trim();
                let slug = body.get("slug").and_then(Json::as_str).unwrap_or("");
                let desc = body.get("description").and_then(Json::as_str).unwrap_or("");
                if name.is_empty() {
                    return Response::json_raw(400, r#"{"ok":false,"error":"Group name is required"}"#);
                }
                match perms.create_user_group(name, slug, desc) {
                    Ok(_) => self.api_rbac_get(),
                    Err(e) => Response::json(400, &Json::from_pairs([("ok", Json::Bool(false)), ("error", Json::from(e))])),
                }
            }
            "DELETE" => {
                let id = body.get("id").and_then(Json::as_i64).unwrap_or(0);
                match perms.delete_user_group(id) {
                    Ok(()) => self.api_rbac_get(),
                    Err(e) => Response::json(400, &Json::from_pairs([("ok", Json::Bool(false)), ("error", Json::from(e))])),
                }
            }
            _ => Response::json_raw(405, r#"{"ok":false,"error":"Method Not Allowed"}"#),
        }
    }

    fn api_rbac_permissions(&self, req: &Request) -> Response {
        let perms = self.permissions.read().unwrap().clone();
        let body = req.json().unwrap_or(Json::Null);
        match req.method.as_str() {
            "POST" => {
                let key = body.get("key").and_then(Json::as_str).unwrap_or("").trim();
                let label = body.get("label").and_then(Json::as_str).unwrap_or(key);
                let group = body.get("group").and_then(Json::as_str).unwrap_or("General");
                let desc = body.get("description").and_then(Json::as_str).unwrap_or("");
                if key.is_empty() {
                    return Response::json_raw(400, r#"{"ok":false,"error":"Permission key is required"}"#);
                }
                perms.define(key, label, group, desc, "admin");
                self.api_rbac_get()
            }
            _ => self.api_rbac_get(),
        }
    }

    fn api_rbac_inspect(&self, req: &Request) -> Response {
        let perms = self.permissions.read().unwrap().clone();
        let uid = req.query_param("user").or_else(|| req.query_param("userId")).unwrap_or("").trim();
        let check = req.query_param("check").unwrap_or("").trim();
        let effective = perms.effective_permissions(uid);
        let allowed = if check.is_empty() {
            false
        } else {
            perms.check(Some(uid), check)
        };
        let mut out = Json::object();
        out.insert("ok", Json::Bool(true));
        out.insert("user", Json::from(uid));
        out.insert("check", Json::from(check));
        out.insert("allowed", Json::Bool(allowed));
        out.insert("effective", Json::from(effective));
        Response::json(200, &out)
    }

    fn render_admin_html(&self) -> String {
        let base_json = Json::from(self.opts.prefix.as_str()).to_script_json();
        ADMIN_HTML
            .replace("__ADMIN_PREFIX__", &self.opts.prefix)
            .replace("__ADMIN_TITLE__", &crate::core::escape_html(&self.opts.title))
            .replace("__BASE_JSON__", &base_json)
    }

    fn render_login_html(&self, req: &Request) -> String {
        let base_json = Json::from(self.opts.prefix.as_str()).to_script_json();
        let dev_picker = if !self.opts.production && is_dev_request_allowed(req) {
            r#"<div class="dev-box"><strong>Localhost Dev Quick Sign-In</strong><button type="button" class="btn-dev" onclick="devQuickLogin('admin@localhost')">Sign in as Local Dev Admin</button></div>"#
        } else {
            ""
        };
        let studio_link = if !self.opts.production {
            self.opts
                .studio_url
                .as_deref()
                .map(|u| format!(r#"<a href="{}" class="studio-link">Open Lyn Studio ↗</a>"#, u))
                .unwrap_or_default()
        } else {
            String::new()
        };
        ADMIN_LOGIN_HTML
            .replace("__ADMIN_PREFIX__", &self.opts.prefix)
            .replace("__ADMIN_TITLE__", &crate::core::escape_html(&self.opts.title))
            .replace("__BASE_JSON__", &base_json)
            .replace("__DEV_PICKER__", dev_picker)
            .replace("__STUDIO_LINK__", &studio_link)
    }
}

fn require_admin_call(req: &Request) -> Result<(), Response> {
    if req.header("x-lyn-admin") != Some("1") {
        return Err(Response::json_raw(403, r#"{"ok":false,"error":"Missing X-Lyn-Admin: 1 header"}"#));
    }
    if !verify_same_origin(req, &[]) {
        return Err(Response::json_raw(403, r#"{"ok":false,"error":"Cross-site admin API request refused"}"#));
    }
    if let Some(host) = req.header("host") {
        let _ = is_loopback_host(host);
    }
    Ok(())
}

fn with_admin_headers(mut res: Response) -> Response {
    res.remove_header("Access-Control-Allow-Origin");
    res.remove_header("Access-Control-Allow-Credentials");
    let _ = res.set_header("X-Content-Type-Options", "nosniff");
    let _ = res.set_header("X-Frame-Options", "DENY");
    let _ = res.set_header("Content-Security-Policy", "frame-ancestors 'none'");
    let _ = res.set_header("Referrer-Policy", "no-referrer");
    let _ = res.set_header("Cache-Control", "no-store");
    res
}

/// RFC-4180 compliant CSV parser for Admin `import` panels.
pub fn parse_csv_rfc4180(input: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        if in_quotes {
            if c == '"' {
                if i + 1 < chars.len() && chars[i + 1] == '"' {
                    field.push('"');
                    i += 2;
                    continue;
                }
                in_quotes = false;
            } else {
                field.push(c);
            }
        } else {
            match c {
                '"' if field.is_empty() => in_quotes = true,
                ',' => {
                    row.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if i + 1 < chars.len() && chars[i + 1] == '\n' {
                        i += 1;
                    }
                    row.push(std::mem::take(&mut field));
                    if !(row.len() == 1 && row[0].is_empty()) {
                        rows.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    if !(row.len() == 1 && row[0].is_empty()) {
                        rows.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                _ => field.push(c),
            }
        }
        i += 1;
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_fails_closed_in_production_and_parses_rfc4180_csv() {
        let prod_opts = AdminOptions {
            production: true,
            ..Default::default()
        };
        let panel = AdminPanel::new(prod_opts);
        let req = Request::new("GET", "/_lyn/admin");
        assert_eq!(panel.handle_http(&req).status, 403);

        let csv = "title,priority\r\n\"Ship, \"\"v1\"\"\",high\nAudit security,medium\n";
        let rows = parse_csv_rfc4180(csv);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1][0], "Ship, \"v1\"");
        assert_eq!(rows[1][1], "high");
    }
}
