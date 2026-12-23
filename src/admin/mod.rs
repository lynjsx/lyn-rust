//! The Admin Console (`/_lyn/admin`), in development and in production: the page that every port of Lyn shares, and the
//! API it asks. lyn-php's `docs/studio-api.md` says what each call gets and gives.
//!
//! - It is closed in production (403) until a guard, an ability, a sign-in or `LYN_ADMIN_PASSWORD` is set up, or the app
//!   has accounts of `s.open_auth()`, of which only administrators get in (H-02).
//! - In development without any of these it answers this computer alone (H-01).
//! - Every call of the API needs `X-Lyn-Admin: 1` from the Console's own page (H-07). No answer is for another site: no
//!   CORS, no frames, nothing kept by a cache.
//! - `signin` has the sign-in and its sessions, `schema` what the Console shows and runs, `access` the roles, groups and
//!   Permission Objects.

mod access;
mod schema;
mod signin;
#[cfg(test)]
mod tests;

pub use access::{ConsoleUser, PermissionSource};
pub use schema::{AdminAnswer, AdminCallFn, AdminParam, ItemMore};
pub use signin::{ADMIN_SESSION_COOKIE, ADMIN_SESSION_TTL_SECS};

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use crate::auth::{AuthManager, Permissions};
use crate::compiler::AdminPanelType;
use crate::dev::people::{none_without_table, People};
use crate::dev::port;
use crate::http::fields::Wrong;
use crate::http::middleware::RateLimiter;
use crate::http::request::Request;
use crate::http::response::Response;
use crate::http::security::{dev_request_refusal_as, host_without_port, is_address_host, is_dev_request_allowed, is_dev_request_allowed_as, is_loopback_host, may_read_errors, passed_on_by, DevRefusal};
use crate::json::Json;
use crate::sync::{copy, Held};

pub type AdminInvokeFn = Arc<dyn Fn(&Request, &Json) -> Result<Json, String> + Send + Sync>;
pub type AdminGuardFn = Arc<dyn Fn(&Request) -> bool + Send + Sync>;

/// Whether who asks has an ability or a permission of the app
pub type AdminAskFn = Arc<dyn Fn(&Request, &str) -> bool + Send + Sync>;
/// What was typed on the sign-in page: the id of the user it is, if they may use the Console
pub type AdminLoginFn = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;
/// The app's user who asks
type WhoFn = Arc<dyn Fn(&Request) -> Option<String> + Send + Sync>;

/// The roles of an administrator, for an app that has accounts and says nothing else about who may use the Console.
pub const ADMIN_ROLES: [&str; 5] = ["admin", "super", "superadmin", "super_admin", "owner"];

/// What an app gives after the panel was made.
#[derive(Clone, Default)]
struct AdminHooks {
    guard: Option<AdminGuardFn>,
    ability: Option<String>,
    login: Option<AdminLoginFn>,
    asks: Option<AdminAskFn>,
    who: Option<WhoFn>,
    /// `LYN_ADMIN_EMAIL` or `LYN_ADMIN_USER`: who signs in with `LYN_ADMIN_PASSWORD`
    name: Option<String>,
    hosts: Vec<String>,
    /// What is found by its address, name or folder is left out
    only_marked: bool,
    extension: Option<&'static str>,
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

impl AdminItem {
    /// An item that runs this code, for `s.admin.register`: `AdminItem { group: "Operations".into(),
    /// ..AdminItem::new("flush_cache", "action", |req, args| ...) }`. What it takes is for `s.admin.set_params`.
    pub fn new(id: impl Into<String>, kind: &str, run: impl Fn(&Request, &Json) -> Result<Json, String> + Send + Sync + 'static) -> Self {
        let id = id.into();
        Self {
            group: "General".into(),
            panel_type: AdminPanelType::from_str(kind),
            title: String::new(),
            description: String::new(),
            icon: String::new(),
            order: 100,
            columns: Vec::new(),
            confirm: None,
            danger: false,
            ability: None,
            submit_label: String::new(),
            auto_load: true,
            kind: "admin_rpc".into(),
            method: "POST".into(),
            path: None,
            fn_name: id.clone(),
            source: "app/boot.rs".into(),
            handler: Arc::new(run),
            id,
        }
    }
}

/// `import_orders` as "Import Orders"
pub fn humanize(name: &str) -> String {
    let mut words = String::new();
    let mut before = ' ';
    for c in name.chars() {
        if c.is_uppercase() && before.is_lowercase() {
            words.push(' ');
        }
        words.push(if matches!(c, '_' | '-' | '.') { ' ' } else { c });
        before = c;
    }
    let words = words.split_whitespace().map(|w| {
        let w = w.to_lowercase();
        w.chars().take(1).flat_map(char::to_uppercase).chain(w.chars().skip(1)).collect::<String>()
    });
    words.collect::<Vec<_>>().join(" ")
}

fn slug(name: &str) -> String {
    let words: Vec<String> = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    if words.is_empty() { "general".into() } else { words.join("-") }
}

/// A tab of the Console: its icon, where it stands, and what it is about.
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

#[derive(Clone)]
pub struct AdminPanel {
    pub opts: AdminOptions,
    own: Arc<RwLock<AdminHooks>>,
    people: Arc<RwLock<People>>,
    permissions: Arc<RwLock<Permissions>>,
    sources: Arc<RwLock<Vec<PermissionSource>>>,
    groups: Arc<RwLock<Vec<AdminGroupMeta>>>,
    items: Arc<RwLock<Vec<(AdminItem, ItemMore)>>>,
    params: Arc<RwLock<BTreeMap<String, Vec<AdminParam>>>>,
    sessions: signin::Sessions,
    login_limiter: RateLimiter,
}

/// Why somebody isn't let in.
enum Denied {
    /// The guard says no, and there is no way to sign in
    Guard,
    /// Signed in, without the ability that the Console asks for
    Ability(String),
    /// Not signed in
    SignIn,
}

impl AdminPanel {
    pub fn new(opts: AdminOptions) -> Self {
        Self {
            opts,
            own: Arc::default(),
            people: Arc::default(),
            permissions: Arc::new(RwLock::new(Permissions::new())),
            sources: Arc::default(),
            groups: Arc::default(),
            items: Arc::default(),
            params: Arc::default(),
            sessions: signin::Sessions::default(),
            login_limiter: RateLimiter::new(),
        }
    }

    /// Who may use the Console: from then on only those `guard` answers `true` for, and whoever signs in with
    /// `LYN_ADMIN_PASSWORD` or `set_login`.
    pub fn set_guard(&self, guard: impl Fn(&Request) -> bool + Send + Sync + 'static) {
        self.own.write().held().guard = Some(Arc::new(guard));
    }

    /// Lets in the app's users who have this ability or permission (`set_asks` says who has).
    pub fn set_ability(&self, ability: impl Into<String>) {
        self.own.write().held().ability = Some(ability.into());
    }

    /// Who signs in to the Console, instead of one password for all.
    pub fn set_login(&self, login: impl Fn(&str, &str) -> Option<String> + Send + Sync + 'static) {
        self.own.write().held().login = Some(Arc::new(login));
    }

    /// How the abilities of the Console and its items are asked.
    pub fn set_asks(&self, asks: impl Fn(&Request, &str) -> bool + Send + Sync + 'static) {
        self.own.write().held().asks = Some(Arc::new(asks));
    }

    /// Who of the app's users is asking.
    pub fn set_who(&self, who: impl Fn(&Request) -> Option<String> + Send + Sync + 'static) {
        self.own.write().held().who = Some(Arc::new(who));
    }

    /// The name that goes with `LYN_ADMIN_PASSWORD`; without it, `admin`.
    pub fn set_admin_name(&self, name: impl Into<String>) {
        self.own.write().held().name = Some(name.into());
    }

    /// The extension of the project's files: `"extension"` in lyn.json.
    pub(crate) fn set_extension(&self, extension: &'static str) {
        self.own.write().held().extension = Some(extension);
    }

    /// Names other than localhost under which the Console answers in development, or the only ones it answers to when it is
    /// guarded (`LYN_ADMIN_HOSTS`).
    pub fn set_hosts(&self, hosts: Vec<String>) {
        self.own.write().held().hosts = hosts;
    }

    /// The accounts that Access Control shows.
    pub fn set_users(&self, users: impl Fn() -> Vec<ConsoleUser> + Send + Sync + 'static) {
        self.people.write().held().list = Some(Arc::new(users));
    }

    /// Where the app has its accounts, for signing in and for Access Control.
    pub fn set_people(&self, mut people: People) {
        let mut old = self.people.write().held();
        people.auth = people.auth.or(old.auth.take()); // (what `attach_auth` gave)
        *old = people;
    }

    /// Keeps the sessions of the Console in the app's database: a restart signs nobody out, and several processes share
    /// them.
    pub fn use_database(&self, db: &crate::db::Connection) {
        self.sessions.use_database(db);
    }

    pub fn own_ability(&self) -> Option<String> {
        self.own.read().held().ability.clone()
    }

    fn ability(&self) -> Option<String> {
        self.own_ability().or_else(|| self.opts.ability.clone())
    }

    fn has(&self, req: &Request, ability: &str) -> bool {
        let asks = self.own.read().held().asks.clone();
        if asks.is_some_and(|f| asked("answer to who may do what", || f(req, ability)).unwrap_or(false)) {
            return true;
        }
        let auth = self.people.read().held().auth.clone();
        auth.is_some_and(|a| {
            let user = match &req.user_id {
                Some(id) => a.find_user(id),
                None => a.user(req),
            };
            a.can(user.as_ref(), ability)
        })
    }

    /// The same about an account rather than about who asks.
    fn has_as(&self, req: &Request, user: &str, ability: &str) -> bool {
        let mut r = req.clone();
        r.user_id = Some(user.to_string());
        self.has(&r, ability)
    }

    /// The app's user who asks, without the Console's own sessions.
    fn app_user(&self, req: &Request) -> Option<String> {
        if req.user_id.is_some() {
            return req.user_id.clone();
        }
        let who = self.own.read().held().who.clone();
        match who {
            Some(f) => asked("answer to who asks (s.user)", || f(req)).flatten(),
            None => copy(&self.people).auth?.user(req).map(|u| u.id),
        }
    }

    pub fn attach_auth(&self, auth: AuthManager, perms: Permissions) {
        self.people.write().held().auth = Some(auth);
        self.attach_permissions(perms);
    }

    pub fn attach_permissions(&self, perms: Permissions) {
        self.people.write().held().permissions = Some(perms.clone());
        *self.permissions.write().held() = perms;
    }

    pub fn register_group(&self, g: AdminGroupMeta) {
        self.groups.write().held().push(g);
    }

    /// The names of the groups there are.
    pub fn groups(&self) -> std::collections::BTreeSet<String> {
        self.groups.read().held().iter().map(|g| g.name.clone()).collect()
    }

    /// Adds something to the Console that isn't a function of a `.lynrs` file.
    pub fn register(&self, item: AdminItem) {
        self.items.write().held().push((item, ItemMore::default()));
    }

    /// The same, with what is known of a function of a `.lynrs` file.
    pub fn register_found(&self, item: AdminItem, more: ItemMore) {
        self.items.write().held().push((item, more));
    }

    /// `false` leaves out what the Console finds by its address, name, folder or `#[auth]`: then only functions with
    /// `#[admin]` and what `register` adds are in it.
    pub fn auto_discover(&self, on: bool) {
        self.own.write().held().only_marked = !on;
    }

    /// What is in the Console, before anybody's abilities are asked.
    fn shown(&self) -> Vec<(AdminItem, ItemMore)> {
        let only_marked = self.own.read().held().only_marked;
        self.items.read().held().iter().filter(|(_, m)| !only_marked || m.found != "convention").cloned().collect()
    }

    /// What an item asks for in its form.
    pub fn set_params(&self, id: impl Into<String>, params: Vec<AdminParam>) {
        self.params.write().held().insert(id.into(), params);
    }

    /// `LYN_ADMIN_PASSWORD` or its hash.
    fn has_password(&self) -> bool {
        let given = |s: &Option<String>| s.as_deref().is_some_and(|s| !s.is_empty());
        given(&self.opts.admin_password) || given(&self.opts.admin_password_hash)
    }

    fn has_guard(&self) -> bool {
        self.opts.guard.is_some() || self.own.read().held().guard.is_some()
    }

    /// Whether the app says who may use the Console.
    fn has_own_rule(&self) -> bool {
        self.has_guard() || self.ability().is_some() || self.own.read().held().login.is_some()
    }

    /// Whether the app or its environment says who may use the Console.
    fn guarded(&self) -> bool {
        self.has_own_rule() || self.has_password()
    }

    /// Whether the app has accounts with passwords.
    fn has_accounts(&self) -> bool {
        self.people.read().held().auth.is_some()
    }

    pub fn is_configured_for_production(&self) -> bool {
        self.guarded() || self.has_accounts()
    }

    fn hosts(&self) -> Vec<String> {
        self.opts.allowed_hosts.iter().cloned().chain(self.own.read().held().hosts.clone()).map(|h| h.to_ascii_lowercase()).collect()
    }

    /// Whether only this computer is asked for: development, and nobody has said who may use the Console.
    fn local_only(&self) -> bool {
        !self.opts.production && self.opts.allow_loopback_dev && !self.guarded()
    }

    /// A request of this computer in development.
    fn is_local(&self, req: &Request) -> bool {
        !self.opts.production && self.opts.allow_loopback_dev && is_dev_request_allowed_as(req, &self.hosts())
    }

    /// Whether one click signs in, without a password: only on this computer, and only while nothing else says who may
    /// come in. A name that is merely allowed doesn't count: it may be a tunnel's.
    fn is_one_click(&self, req: &Request) -> bool {
        self.local_only() && is_dev_request_allowed(req)
    }

    /// Whether it is the developer, at a name such as my-app.test: one click works at localhost for them.
    fn is_at_another_name(&self, req: &Request) -> bool {
        self.local_only() && self.is_local(req) && !self.is_one_click(req) && self.has_accounts()
    }

    pub fn handle_http(&self, req: &Request) -> Response {
        with_admin_headers(self.answer(req))
    }

    fn answer(&self, req: &Request) -> Response {
        let prefix = self.opts.prefix.trim_end_matches('/');
        let sub = req.path.strip_prefix(prefix).unwrap_or("");
        let reads = matches!(req.method.as_str(), "GET" | "HEAD");
        if let Some(why) = self.host_refusal(req) {
            return refused(403, why);
        }
        // H-02: Fail closed in production if unconfigured!
        if self.opts.production && !self.is_configured_for_production() {
            return refused(403, "Lyn Admin is disabled in production until a guard, ability, or LYN_ADMIN_PASSWORD is configured");
        }
        if sub == "/login" {
            if !reads {
                return only("GET, HEAD");
            }
            return match self.accounts_answer() {
                Err(e) if !self.signs_in_without_accounts() => self.closed(false, &e),
                _ => Response::html(200, self.login_page(req)),
            };
        }
        if matches!(sub, "/api/login" | "/api/logout" | "/api/dev-login") {
            if let Err(e) = admin_call(req) {
                return e;
            }
            return match sub {
                "/api/login" => self.api_login(req),
                "/api/dev-login" => self.api_dev_login(req),
                _ => self.api_logout(req),
            };
        }
        let api = sub.strip_prefix("/api/");
        if let Err(why) = self.access(req) {
            let forbidden = |reason: &str| {
                if api.is_some() { refused(403, "Forbidden") } else { self.forbidden(reason) }
            };
            // Whether they are somebody can't be told while the accounts can't be read. A password doesn't need them, so
            // its sign-in page is there all the same
            let page_signs_in = api.is_none() && self.signs_in_without_accounts();
            if let Some(e) = self.unknown(req).filter(|_| !matches!(why, Denied::Guard) && !page_signs_in) {
                return self.closed(api.is_some(), &e);
            }
            return match why {
                Denied::Guard => forbidden("Your request was rejected by the configured admin guard."),
                Denied::Ability(a) => forbidden(&format!("Signed-in account lacks the required '{}' permission.", a)),
                Denied::SignIn if api.is_some() || req.header("accept").is_some_and(|a| a.contains("application/json")) => refused(401, "Unauthenticated"),
                Denied::SignIn => Response::html(200, self.login_page(req)),
            };
        }
        match api {
            None if sub.is_empty() || sub == "/" => {
                if !reads {
                    return only("GET, HEAD");
                }
                Response::html(200, port::admin_page(prefix, &self.opts.title))
            }
            None => Response::text(404, "Not Found"),
            Some(action) => match admin_call(req) {
                Err(e) => e,
                Ok(()) => self.api(action, req),
            },
        }
    }

    fn api(&self, action: &str, req: &Request) -> Response {
        match action {
            "schema" => self.api_schema(req),
            "invoke" => self.api_invoke(req),
            "docs" if req.method == "GET" => Response::json(200, &Json::from_pairs([("ok", Json::Bool(true)), ("sections", port::admin_docs())])),
            "docs" => only("GET"),
            "rbac" | "rbac/roles" | "rbac/groups" | "rbac/permissions" | "rbac/inspect" => self.api_rbac(action, req),
            _ => refused(404, "Unknown admin API endpoint"),
        }
    }

    /// Under which names the Console answers (H-01): an attacker's name can lead to this computer too.
    fn host_refusal(&self, req: &Request) -> Option<String> {
        let hosts = self.hosts();
        let host = req.header("host").map(|h| host_without_port(h.trim()).to_ascii_lowercase()).unwrap_or_default();
        let other = format!("Lyn Admin does not answer to Host '{}'. Add LYN_ADMIN_HOSTS={} to .env.", host, host);
        if self.local_only() {
            return dev_request_refusal_as(req, &hosts).map(|why| match why {
                DevRefusal::ForeignHost => other,
                _ => format!("Lyn Admin is restricted to localhost in dev mode unless an ability, authenticator, or guard is configured{}", passed_on_by(req)),
            });
        }
        // While the app is developed, a password doesn't change what this is for: another site's page that reaches here
        let here = !self.opts.production && !self.has_own_rule();
        let known = if here { host.is_empty() || is_loopback_host(&host) || is_address_host(&host) } else { hosts.is_empty() };
        (!known && !hosts.contains(&host)).then_some(other)
    }

    /// Whether `req` is let in to the Console, and if not, why.
    fn access(&self, req: &Request) -> Result<(), Denied> {
        let own = self.own.read().held().clone();
        // The app's rule about the request
        if self.opts.guard.iter().chain(&own.guard).any(|g| asked("rule about who may use it (s.admins)", || g(req)).unwrap_or(false)) {
            return Ok(());
        }
        // Who signed in to the Console (H-11)
        if self.let_in(req).is_some() {
            return Ok(());
        }
        // The app's own user, by an ability or a permission (H-13)
        if let Some(ability) = self.ability() {
            if self.has(req, &ability) {
                return Ok(());
            }
            if self.app_user(req).is_some() || self.session(req).is_some() {
                return Err(Denied::Ability(ability));
            }
        }
        // This computer, in development
        if self.local_only() && !self.has_accounts() && self.is_local(req) {
            return Ok(());
        }
        Err(if self.has_guard() && !self.sign_in_counts() { Denied::Guard } else { Denied::SignIn })
    }

    /// Whether signing in to the Console lets anybody in. Beside a guard alone, it doesn't: the guard decides.
    fn sign_in_counts(&self) -> bool {
        !self.has_guard() || self.has_password() || self.ability().is_some() || self.own.read().held().login.is_some()
    }

    /// Whether what went wrong inside may be told to who asks: in development, the developer at this computer.
    fn may_tell(&self, req: &Request) -> bool {
        !self.opts.production && may_read_errors(req, &self.hosts())
    }

    /// Whether the app's accounts can be read.
    fn accounts_answer(&self) -> Result<(), String> {
        let auth = copy(&self.people).auth;
        none_without_table(auth.map_or(Ok(None), |a| a.look_up("0"))).map(drop)
    }

    /// Whether somebody can sign in while the accounts can't be read.
    fn signs_in_without_accounts(&self) -> bool {
        self.has_password() || self.own.read().held().login.is_some()
    }

    /// Why it can't be told who asks, if it can't.
    fn unknown(&self, req: &Request) -> Option<String> {
        self.look_up_session(req).err().or_else(|| self.accounts_answer().err().filter(|_| !self.signs_in_without_accounts()))
    }

    fn forbidden(&self, reason: &str) -> Response {
        Response::html(403, port::forbidden_page(self.opts.prefix.trim_end_matches('/'), &self.opts.title, reason))
    }

    /// The Console is closed to whoever needs an account, the developer too, while the accounts can't be read. The
    /// terminal says why; who asks may be anybody.
    fn closed(&self, api: bool, e: &str) -> Response {
        crate::sync::say_now_and_then(&format!("Admin Console: the app's accounts can't be read: {}", crate::dev::mask::message(e)));
        if api { refused(503, CLOSED) } else { self.forbidden(CLOSED) }
    }

    /// What went wrong here, which people elsewhere aren't told.
    fn failed(&self, req: &Request, e: impl AsRef<str>) -> Response {
        let why = crate::dev::mask::message(e.as_ref());
        eprintln!("[lyn] Admin Console: {}", why);
        refused(500, if self.may_tell(req) { &why } else { "Internal Server Error" })
    }

    /// Who `req` is to the Admin Console, if it lets them in.
    pub fn identity(&self, req: &Request) -> Option<String> {
        if self.opts.production && !self.is_configured_for_production() || self.local_only() && !self.is_local(req) {
            return None;
        }
        self.access(req).ok()?;
        let session = self.let_in(req).map(|s| s.email).filter(|e| !e.is_empty());
        Some(session.or_else(|| req.user_email.clone()).unwrap_or_else(|| if self.local_only() { "dev-local-admin" } else { "admin" }.to_string()))
    }
}

/// What people read while the database doesn't say who they are.
pub(crate) const CLOSED: &str = "The app's accounts can't be read, so Lyn can't check who you are. The app's terminal or log has the details.";

/// What a function of the app says about a request. One that panics says nothing: it lets nobody in, and the terminal has why.
fn asked<T>(what: &str, f: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|_| crate::sync::say_now_and_then(&format!("Admin Console: the app's {} panicked, so it lets nobody in", what))).ok()
}

/// An answer that something can't be done.
fn refused(status: u16, why: impl Into<String>) -> Response {
    Response::json(status, &Json::from_pairs([("ok", Json::Bool(false)), ("error", Json::from(crate::dev::mask::message(&why.into())))]))
}

impl From<Wrong> for Response {
    fn from(Wrong(status, why): Wrong) -> Self {
        refused(status, why)
    }
}

fn only(methods: &str) -> Response {
    let mut r = refused(405, "Method Not Allowed");
    let _ = r.set_header("Allow", methods);
    r
}

/// A call of the Console's own page (H-07): no other site can send the header without asking first.
fn admin_call(req: &Request) -> Result<(), Response> {
    if req.header("x-lyn-admin") != Some("1") {
        return Err(refused(403, "Missing X-Lyn-Admin header"));
    }
    if req.header("sec-fetch-site").is_some_and(|s| !matches!(s.trim().to_ascii_lowercase().as_str(), "same-origin" | "none")) {
        return Err(refused(403, "Cross-site requests to Lyn Admin are not allowed"));
    }
    if !crate::http::security::is_own_origin(req) {
        return Err(refused(403, "Cross-origin requests to Lyn Admin are not allowed"));
    }
    Ok(())
}

fn with_admin_headers(mut res: Response) -> Response {
    res.remove_header("Access-Control-Allow-Origin");
    res.remove_header("Access-Control-Allow-Credentials");
    for (name, value) in [
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
        ("X-Frame-Options", "DENY"),
        ("Content-Security-Policy", "frame-ancestors 'none'"),
        ("Cross-Origin-Resource-Policy", "same-origin"),
        ("Referrer-Policy", "no-referrer"),
    ] {
        let _ = res.set_header(name, value);
    }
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
