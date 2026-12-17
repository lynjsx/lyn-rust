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

mod access;

pub use access::ConsoleUser;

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

/// The accounts of the app, for Access Control
pub type AdminUsersFn = Arc<dyn Fn() -> Vec<ConsoleUser> + Send + Sync>;

/// What an app gives after the panel was made.
#[derive(Clone, Default)]
struct AdminHooks {
    guard: Option<AdminGuardFn>,
    ability: Option<String>,
    login: Option<AdminLoginFn>,
    asks: Option<AdminAskFn>,
    users: Option<AdminUsersFn>,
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

/// A parameter of an item, as a field of its form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdminParam {
    pub name: &'static str,
    /// `int`, `float`, `bool`, `string`, or `json` for anything with parts
    pub value: &'static str,
    /// The input: `text`, `number`, `checkbox`, `select`, `textarea`, `json`...
    pub input: &'static str,
    pub options: &'static [&'static str],
    pub required: bool,
    /// Gets the file of an import: its text, or its rows
    pub csv: bool,
}

impl AdminParam {
    fn to_json(&self) -> Json {
        Json::from_pairs([
            ("name", Json::from(self.name)),
            ("label", Json::from(humanize(self.name))),
            ("value", Json::from(self.value)),
            ("input", Json::from(self.input)),
            ("options", Json::Array(self.options.iter().map(|o| Json::from_pairs([("value", Json::from(*o)), ("label", Json::from(humanize(o)))])).collect())),
            ("required", Json::Bool(self.required)),
            ("csv", Json::Bool(self.csv)),
            ("step", Json::from(if self.value == "float" { "any" } else { "1" })),
        ])
    }
}

/// `import_orders` as "Import orders"
pub fn humanize(name: &str) -> String {
    let mut out = String::new();
    let mut before = ' ';
    for c in name.chars() {
        if matches!(c, '_' | '-' | '.') {
            out.push(' ');
        } else if c.is_uppercase() && before.is_lowercase() {
            out.push(' ');
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
        before = c;
    }
    let out = out.trim();
    out.chars().take(1).flat_map(char::to_uppercase).chain(out.chars().skip(1)).collect()
}

fn slug(name: &str) -> String {
    let words: Vec<String> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    if words.is_empty() { "general".into() } else { words.join("-") }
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
    params: Arc<RwLock<BTreeMap<String, Vec<AdminParam>>>>,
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
            params: Arc::default(),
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

    /// The accounts that Access Control shows.
    pub fn set_users(&self, users: impl Fn() -> Vec<ConsoleUser> + Send + Sync + 'static) {
        self.own.write().unwrap().users = Some(Arc::new(users));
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
                "rbac" | "rbac/roles" | "rbac/groups" | "rbac/permissions" | "rbac/inspect" => self.api_rbac(action, req),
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
            .get("id")
            .or_else(|| body.get("email"))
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
        let mut items: Vec<AdminItem> = self.items.read().unwrap().clone();
        items.retain(|i| i.ability.as_ref().is_none_or(|ab| self.has(req, ab))); // (H-13)
        items.sort_by(|a, b| (a.order, &a.title).cmp(&(b.order, &b.title)));
        let params = self.params.read().unwrap().clone();

        let mut by_type: BTreeMap<&str, i64> = BTreeMap::new();
        let mut list = Vec::new();
        let mut groups: Vec<(i32, i32, String, i64)> = Vec::new(); // order of the group, of its first item, name, how many
        for item in &items {
            let kind = item.panel_type.as_str();
            *by_type.entry(kind).or_default() += 1;
            match groups.iter_mut().find(|g| g.2 == item.group) {
                Some(g) => g.3 += 1,
                None => {
                    let order = self.groups.read().unwrap().iter().find(|m| m.name == item.group).map_or(100, |m| m.order);
                    groups.push((order, item.order, item.group.clone(), 1));
                }
            }
            let fields = params.get(&item.id).cloned().unwrap_or_default();
            // What only reads is asked when the Console shows it; nothing that changes something ever is
            let reads = matches!(kind, "table" | "stats" | "chart" | "log" | "detail");
            let auto = item.auto_load && reads && !fields.iter().any(|f| f.required);
            let submit = match (item.submit_label.trim(), kind) {
                (l, _) if !l.is_empty() => l,
                (_, "table" | "log") => "Load",
                (_, "stats" | "chart" | "detail") => "Fetch",
                (_, "form") => "Submit",
                (_, "action") => "Run",
                (_, "import") => "Import CSV",
                _ => "Run",
            };
            list.push(Json::from_pairs([
                ("id", Json::from(item.id.as_str())),
                ("group", Json::from(item.group.as_str())),
                ("groupSlug", Json::from(slug(&item.group))),
                ("type", Json::from(kind)),
                ("title", Json::from(if item.title.is_empty() { humanize(&item.id) } else { item.title.clone() })),
                ("description", Json::from(item.description.as_str())),
                ("icon", Json::from(item.icon.as_str())),
                ("order", Json::from(item.order)),
                ("columns", Json::from(item.columns.clone())),
                ("confirm", Json::from(item.confirm.clone())),
                ("danger", Json::Bool(item.danger)),
                ("ability", Json::from(item.ability.clone())),
                ("submitLabel", Json::from(submit)),
                ("autoLoad", Json::Bool(auto)),
                ("kind", Json::from(item.kind.as_str())),
                ("method", Json::from(item.method.as_str())),
                ("path", Json::from(item.path.clone())),
                ("fn", Json::from(item.fn_name.as_str())),
                ("source", Json::from(item.source.as_str())),
                ("params", Json::Array(fields.iter().map(AdminParam::to_json).collect())),
            ]));
        }
        groups.sort();
        let of_kind = |k: &str| Json::from(items.iter().filter(|i| i.kind == k).count());
        let counts = Json::from_pairs([
            ("total", Json::from(items.len())),
            ("groups", Json::from(groups.len())),
            ("endpoints", of_kind("endpoint")),
            ("rpcs", of_kind("rpc")),
            ("adminRpcs", of_kind("admin_rpc")),
            ("byType", Json::from_pairs(by_type.into_iter().map(|(k, n)| (k, Json::Int(n))))),
        ]);
        let metas = self.groups.read().unwrap().clone();
        let groups = groups.into_iter().map(|(order, _, name, count)| {
            let meta = metas.iter().find(|g| g.name == name);
            Json::from_pairs([
                ("name", Json::from(name.as_str())),
                ("slug", Json::from(slug(&name))),
                ("icon", Json::from(meta.map_or("folder", |m| m.icon.as_str()))),
                ("order", Json::from(order)),
                ("description", Json::from(meta.map_or("", |m| m.description.as_str()))),
                ("count", Json::Int(count)),
            ])
        });
        let (roles, permissions, user_groups) = self.permissions.read().unwrap().summary();
        let dev = self.dev_mode_active();
        Response::json(200, &Json::from_pairs([
            ("ok", Json::Bool(true)),
            ("title", Json::from(self.opts.title.as_str())),
            ("prefix", Json::from(self.opts.prefix.as_str())),
            ("rpcPath", Json::from("/_lyn/rpc")),
            ("framework", Json::from("lyn-rust")),
            ("version", Json::from(env!("CARGO_PKG_VERSION"))),
            ("production", Json::Bool(self.opts.production)),
            ("mode", Json::from(if dev { "dev-loopback" } else { "guarded" })),
            ("identity", Json::from(identity)),
            ("user", if dev { Json::Null } else { Json::from_pairs([("name", Json::from(identity))]) }),
            ("loggedIn", Json::Bool(self.session(req).is_some())),
            ("loginAvailable", Json::Bool(self.can_sign_in())),
            ("studioUrl", Json::from(self.opts.studio_url.clone().filter(|_| !self.opts.production))),
            ("counts", counts),
            ("groups", Json::Array(groups.collect())),
            ("items", Json::Array(list)),
            ("rbacSummary", Json::from_pairs([("roles", Json::from(roles)), ("permissions", Json::from(permissions)), ("groups", Json::from(user_groups))])),
        ]))
    }

    /// Whether there is something to sign in to the Console with.
    fn can_sign_in(&self) -> bool {
        let given = |s: &Option<String>| s.as_deref().is_some_and(|s| !s.is_empty());
        given(&self.opts.admin_password) || given(&self.opts.admin_password_hash) || self.own.read().unwrap().login.is_some() || self.auth.read().unwrap().is_some()
    }

    /// What an item asks for in its form.
    pub fn set_params(&self, id: impl Into<String>, params: Vec<AdminParam>) {
        self.params.write().unwrap().insert(id.into(), params);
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
            r#"<div class="dev-box"><strong>Localhost Dev Quick Sign-In</strong><button type="button" class="btn-dev" data-dev-id="admin@localhost">Sign in as Local Dev Admin</button></div>"#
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
