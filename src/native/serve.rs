//! The server of an app: what the `main.rs` that `lynrs` writes calls with the app's pages, endpoints and functions.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::{Arc, OnceLock, RwLock};

use crate::auth::AuthManager;
use super::{object, Comp, Given, Grants, Here, HERE, LIVE};
pub use crate::admin::AdminParam;
use crate::admin::{AdminAnswer, AdminItem, AdminOptions, AdminPanel, ItemMore, PermissionSource};
use crate::auth::Permissions;
use crate::cache::Cache;
use crate::compiler::{AdminPanelType, LynConfig};
use crate::config::Env;
use crate::core::{escape_html, Node};
use crate::db::{Connection, Migrator};
use crate::dev::{mask, plain_error_page, render_error_page, Function, People, Person, Profiler, Studio};
use crate::http::app::note_impersonation;
use crate::http::rpc::log_error;
use crate::http::security::{counted_as, host_names, is_dev_request_allowed, is_local_redirect, trusted_proxies};
use crate::http::middleware::MiddlewareFn;
use crate::http::{serve_blocking, App, ArgSpec, ArgType, ListenOptions, RateLimiter, Request, Response, Route, RpcError, RpcSpec};
use crate::json::Json;
use crate::live::LiveHub;
use crate::native::place::{self, Place, Source};
use crate::native::rt::what_went_wrong_inside;
use crate::native::settings::load_or_say;
use crate::queue::Queue;
use crate::service::Split;
use crate::schedule::{unix_to_cron_time, Scheduler};
use crate::runtime::{build_inline_extensions, runtime_version, script_url, FeatureFlags};
use crate::sync::Held;

pub type Render = fn(&mut Request) -> Result<Node, Response>;

/// `#[auth]`, `#[permission]`, `#[rate_limit]` and `#[admin]` of a function.
#[derive(Debug, Clone, Copy)]
pub struct Guard {
    /// Only for who the Admin Console lets in
    pub admin: bool,
    pub auth: bool,
    pub ability: Option<&'static str>,
    pub redirect: Option<&'static str>,
    pub permissions: &'static [&'static str],
    /// Names of `s.middleware()`, in the order in which they run
    pub middleware: &'static [&'static str],
    /// At most so many, in so many seconds; functions with the same name for it (not "") count together
    pub rate: Option<(u32, u64, &'static str)>,
}

pub struct Page {
    pub method: &'static str,
    pub path: &'static str,
    pub name: &'static str,
    pub file: &'static str,
    pub render: Render,
    pub guard: Guard,
    /// Those of `Spec::layouts` that are around it, the outermost first
    pub layouts: &'static [usize],
}

/// What is around the pages of a folder.
pub struct Layout {
    /// Its function, whose name the browser knows it by
    pub name: &'static str,
    pub file: &'static str,
    pub render: Render,
}

pub struct Endpoint {
    pub method: &'static str,
    pub path: &'static str,
    pub name: &'static str,
    pub file: &'static str,
    pub call: fn(&mut Request) -> Result<Response, Response>,
    pub guard: Guard,
}

pub struct Rpc {
    pub name: &'static str,
    pub file: &'static str,
    pub params: &'static [&'static str],
    pub call: fn(&Request, &[Json]) -> Result<Json, RpcError>,
    pub service: &'static str,
    pub guard: Guard,
}

pub struct Admin {
    pub name: &'static str,
    pub file: &'static str,
    pub line: usize,
    /// "endpoint" and "rpc", which the Console calls as everyone does, or "admin_rpc", which only it calls
    pub called: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    /// The parts of the address
    pub in_path: &'static [&'static str],
    pub upload: bool,
    /// Without `#[admin]`: by its address, name or folder
    pub found: bool,
    pub group_order: Option<i32>,
    pub group: &'static str,
    pub kind: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub icon: &'static str,
    pub order: i32,
    pub columns: &'static [&'static str],
    pub confirm: Option<&'static str>,
    pub danger: bool,
    pub ability: Option<&'static str>,
    pub submit: &'static str,
    pub auto_load: Option<bool>,
    pub params: &'static [AdminParam],
    /// Of an "admin_rpc"
    pub call: Option<fn(&Request, &Json) -> Result<Json, RpcError>>,
    pub guard: Guard,
}

pub struct Spec {
    pub pages: &'static [Page],
    pub endpoints: &'static [Endpoint],
    pub rpcs: &'static [Rpc],
    pub admin: &'static [Admin],
    /// Key, label, group, description, file
    pub permissions: &'static [(&'static str, &'static str, &'static str, &'static str, &'static str)],
    /// Where the code asks for permissions
    pub grants: &'static [PermissionSource],
    /// Each with a function whose data it tells about
    pub channels: &'static [(&'static str, &'static str)],
    pub layouts: &'static [Layout],
    pub not_found: Option<Render>,
    /// The layouts around the page that isn't found
    pub outer: &'static [usize],
    pub setup: Option<fn(&mut Setup) -> Result<(), String>>,
    /// The app's files, which errors name
    pub sources: &'static [Source],
}

type UserFn = Arc<dyn Fn(&Request) -> Option<String> + Send + Sync>;
type AbilityFn = Arc<dyn Fn(&Request, &str) -> bool + Send + Sync>;

/// What the app's setup gets before the server starts: `pub fn setup(s: &mut Setup) -> Result<(), String>` in the Rust
/// file that `"bootstrap"` in lyn.json names.
pub struct Setup<'a> {
    pub app: &'a mut App,
    pub env: &'a Env,
    pub live: LiveHub,
    pub permissions: Permissions,
    pub admin: AdminPanel,
    pub production: bool,
    /// The app's database and job queue, for Studio to show
    pub db: Option<Connection>,
    pub queue: Option<Queue>,
    /// The cache for Studio to show. Without it, the one that was made last
    pub cache: Option<Cache>,
    /// Tasks for `lynrs schedule:run` and `schedule:work`
    pub schedule: Scheduler,
    dir: &'a Path,
    bootstrap: Option<&'a str>,
    migrations: PathBuf,
    user: Option<UserFn>,
    ability: Option<AbilityFn>,
    middlewares: BTreeMap<String, MiddlewareFn>,
    everywhere: Vec<(String, MiddlewareFn)>,
    repeatable: Vec<String>,
    auth: Option<AuthManager>,
    users: Option<crate::dev::people::UserList>,
}

/// A file of the app as its developer calls it. A program that was built runs elsewhere than its files are, and where they
/// were is nobody's business.
fn own_name(file: &str, dir: &Path, bootstrap: Option<&str>) -> String {
    let path = Path::new(file);
    let own = path.strip_prefix(dir).ok().or_else(|| bootstrap.map(Path::new).filter(|b| path.ends_with(b)));
    let own = own.unwrap_or_else(|| if path.is_absolute() { Path::new(path.file_name().unwrap_or_default()) } else { path });
    own.to_string_lossy().replace('\\', "/")
}

impl Setup<'_> {
    /// Code around the pages, endpoints and server functions with `#[middleware("name")]`. It runs after their other guards,
    /// so `req.user_id` says who is asking. Without `next(req)`, its response is the answer.
    pub fn middleware(&mut self, name: impl Into<String>, f: impl Fn(&mut Request, &dyn Fn(&mut Request) -> Response) -> Response + Send + Sync + 'static) {
        self.middlewares.insert(name.into(), Arc::new(f));
    }
    /// As `middleware()`, around every page, endpoint and server function. They run in the order in which they are added,
    /// before those that a function names.
    #[track_caller]
    pub fn middleware_everywhere<F: Fn(&mut Request, &dyn Fn(&mut Request) -> Response) -> Response + Send + Sync + 'static>(&mut self, f: F) {
        // For Studio: the function's name, or where the closure is
        let name = std::any::type_name::<F>().split('<').next().and_then(|n| n.rsplit("::").next()).filter(|n| !n.starts_with('{'));
        let at = std::panic::Location::caller();
        let file = own_name(at.file(), self.dir, self.bootstrap);
        self.everywhere.push((name.map_or_else(|| format!("closure ({}:{})", file, at.line()), str::to_string), Arc::new(f)));
    }
    /// The first value of a context for each request: `context("theme")` in a component starts with it, and it is in the
    /// page's source. `s.context("theme", |req| req.cookie("theme").unwrap_or("light").to_string())`
    pub fn context<T: super::ToJson>(&mut self, name: impl Into<String>, f: impl Fn(&Request) -> T + Send + Sync + 'static) {
        self.app.provide_context(name, true, Arc::new(move |req| f(req).to_json()));
    }
    /// A value that the server's code reads with `req.context("plan")`, and that no component can send to the browser as a
    /// context.
    pub fn server_context<T: super::ToJson>(&mut self, name: impl Into<String>, f: impl Fn(&Request) -> T + Send + Sync + 'static) {
        self.app.provide_context(name, false, Arc::new(move |req| f(req).to_json()));
    }
    /// Who is asking: the id that `#[auth]` needs and permissions are given to. Without it, whoever may use the Admin
    /// Console is the one user there is.
    pub fn user(&mut self, f: impl Fn(&Request) -> Option<String> + Send + Sync + 'static) {
        self.user = Some(Arc::new(f));
    }
    /// Who may use the Admin Console, for an app with users of its own. Without it, it is this computer in development, and
    /// whoever has `LYN_ADMIN_PASSWORD`.
    pub fn admins(&mut self, f: impl Fn(&Request) -> bool + Send + Sync + 'static) {
        self.admin.set_guard(f);
    }
    /// Lets the app's users into the Admin Console who have this ability (`ability`) or permission (`permissions`).
    pub fn admin_ability(&mut self, ability: impl Into<String>) {
        self.admin.set_ability(ability);
    }
    /// Who signs in on the Console's own page: gets the name and the password, and gives the id of the user who may use it.
    /// The Console's functions then run for that user.
    pub fn admin_login(&mut self, f: impl Fn(&str, &str) -> Option<String> + Send + Sync + 'static) {
        self.admin.set_login(f);
    }
    /// The app's accounts, for the Console to show in Access Control, and for Studio's Account Impersonation. Those of
    /// `open_auth()` are there without it.
    pub fn users(&mut self, f: impl Fn() -> Vec<crate::admin::ConsoleUser> + Send + Sync + 'static) {
        let f: crate::dev::people::UserList = Arc::new(f);
        self.users = Some(f);
    }
    /// Names `#[service]` functions that may run twice, such as those that only read: when a copy of the service fails
    /// during such a call, another one gets it.
    pub fn safe_to_repeat(&mut self, functions: &[&str]) {
        self.repeatable.extend(functions.iter().map(|f| f.to_string()));
    }
    /// The app's SQLite database: the file that `"database"` in lyn.json names (`database/app.sqlite` without it), or
    /// `DB_PATH` in the environment. Studio shows it.
    pub fn open_db(&mut self) -> Result<Connection, String> {
        let db = open_database(&database_path(self.dir, self.env)?)?;
        self.db = Some(db.clone());
        Ok(db)
    }
    /// Runs the migrations that `lynrs migrate` would run.
    pub fn migrate(&self) -> Result<Vec<String>, String> {
        let db = self.db.as_ref().ok_or("open_db() comes before migrate()")?;
        let ran = Migrator::from_dir(&self.migrations)?.migrate(db)?;
        // (a backup that takes the place of the database may be from before some of them)
        let dir = self.migrations.clone();
        db.prepare("migrations", move |db| Migrator::from_dir(&dir)?.migrate(db).map(drop))?;
        Ok(ran)
    }
    /// The app's job queue, in its database. Register its jobs on it; `lynrs queue:work` runs them.
    pub fn open_queue(&mut self) -> Result<Queue, String> {
        let db = self.db.clone().ok_or("open_db() comes before open_queue()")?;
        let q = Queue::with_sqlite(db)?;
        q.attach_live(self.live.clone());
        self.queue = Some(q.clone());
        Ok(q)
    }
    /// Sign-in with the app's database: users in the table `users`, sessions that outlast a restart. Says who is asking, as
    /// `user()` does. `auth.sign_in(req, email, password)` in a server function is then all there is to do.
    pub fn open_auth(&mut self) -> Result<AuthManager, String> {
        let db = match &self.db {
            Some(db) => db.clone(),
            None => self.open_db()?,
        };
        let secret = self.env.app_key().unwrap_or_default();
        let mut auth = AuthManager::with_database(&secret, self.production, &db).map_err(|e| if secret.len() < 32 { format!("open_auth() signs with APP_KEY: {}", e) } else { e })?;
        auth = auth.with_permissions(self.permissions.clone());
        if self.env.get("SESSION_SECURE_COOKIE").is_some() {
            auth.secure_cookie_override = Some(self.env.get_bool("SESSION_SECURE_COOKIE", true));
        }
        let a = auth.clone();
        self.auth = Some(auth.clone());
        self.user(move |req| a.user(req).map(|u| u.id));
        Ok(auth)
    }
    /// The project's folder.
    pub fn dir(&self) -> &Path {
        self.dir
    }
    /// What `#[auth("ability")]` asks. Without it, nobody has an ability.
    pub fn ability(&mut self, f: impl Fn(&Request, &str) -> bool + Send + Sync + 'static) {
        self.ability = Some(Arc::new(f));
    }
}

/// Where the app's database is, from the project's folder: `DB_PATH`, or else what lyn.json says.
pub fn database_path(dir: &Path, env: &Env) -> Result<PathBuf, String> {
    let file = match env.get("DB_PATH").filter(|p| !p.is_empty()) {
        Some(p) => LynConfig::sqlite_file(&p).map_err(|e| format!("DB_PATH: {}", e))?,
        None => LynConfig::load(dir).database_file(dir),
    };
    Ok(if file == IN_MEMORY { file.into() } else { dir.join(file) })
}

/// A database that is gone when the app ends, in place of a file.
const IN_MEMORY: &str = ":memory:";

/// Opens it, and makes its folder when that isn't there.
pub(crate) fn open_database(path: &Path) -> Result<Connection, String> {
    if path == Path::new(IN_MEMORY) {
        return Connection::open_memory();
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("{}: {}", folder.display(), e))?;
    }
    Connection::open_sqlite(&path.to_string_lossy(), true)
}

/// What the app's own commands work with.
pub struct Tools {
    pub queue: Option<Queue>,
    pub schedule: Scheduler,
}

static HUB: OnceLock<RwLock<Option<LiveHub>>> = OnceLock::new();

pub(crate) fn hub() -> Option<LiveHub> {
    HUB.get()?.read().held().clone()
}

/// Everything a request needs.
struct Shared {
    spec: &'static Spec,
    name: String,
    production: bool,
    hot: bool,
    spa: bool,
    css: Option<String>,
    favicon: bool,
    perms: Permissions,
    admin: AdminPanel,
    user: Option<UserFn>,
    ability: Option<AbilityFn>,
    limits: RateLimiter,
    middlewares: BTreeMap<String, MiddlewareFn>,
    everywhere: Vec<(String, MiddlewareFn)>,
    /// The app's own page for signing in, where who isn't signed in goes when a page has no `redirect`
    sign_in: Option<&'static str>,
    /// Whether this process answers the calls of another one, which has checked who asks
    inner: bool,
    /// Where `lynrs serve` says how the last build went
    status: Option<PathBuf>,
}

impl Shared {
    fn user(&self, req: &Request) -> Option<String> {
        if req.user_id.is_some() {
            return req.user_id.clone();
        }
        if self.inner {
            return None; // (the connection comes from the app itself, which says nothing about the visitor)
        }
        if let Some(id) = req.acting_as() {
            note_impersonation();
            return Some(id.to_string());
        }
        match &self.user {
            Some(f) => f(req),
            None => self.admin.identity(req).map(|_| ADMIN_USER.to_string()),
        }
    }

    /// The app's own user: nobody, in an app that has none.
    fn app_user(&self, req: &Request) -> Option<String> {
        req.user_id.clone().or_else(|| req.acting_as().map(str::to_string)).or_else(|| self.user.as_ref()?(req))
    }

    /// Something of the Console is asked for at its own address, or as the function of a page: whoever signed in to the
    /// Console is who asks, when the app doesn't know them.
    fn from_console(&self, req: &mut Request) {
        if req.user_id.is_none() && !self.inner {
            req.user_id = self.user(req).or_else(|| self.admin.session_user(req));
        }
    }

    fn check(&self, g: &Guard, name: &str, req: &Request) -> Result<(), Refused> {
        if let Some((max, secs, key)) = g.rate {
            // (a function can't have a space in its name)
            let of = if key.is_empty() { name.to_string() } else { format!("shared {}", key) };
            let r = self.limits.check(&format!("{}:{}", of, counted_as(req.visitor())), max, secs);
            if !r.allowed {
                return Err(Refused { status: 429, message: "Too Many Requests", retry: r.retry_after });
            }
        }
        if g.admin && self.admin.identity(req).is_none() {
            return Err(Refused { status: 401, message: "Only for the Admin Console", retry: 0 });
        }
        if !g.auth && g.permissions.is_empty() {
            return Ok(());
        }
        let Some(user) = self.user(req) else {
            return Err(Refused { status: 401, message: "Please sign in", retry: 0 });
        };
        let may = g.permissions.iter().all(|p| self.perms.check(Some(&user), p))
            && g.ability.is_none_or(|a| self.ability.as_ref().is_some_and(|f| f(req, a)) || (self.ability.is_none() && self.user.is_none()));
        if may { Ok(()) } else { Err(Refused { status: 403, message: "Forbidden", retry: 0 }) }
    }

    /// Runs `last` inside the middlewares of a function. `None` without any: there is nothing to do around it.
    fn around(&self, g: &Guard, name: &str, req: &mut Request, last: &dyn Fn(&mut Request) -> Response) -> Option<Response> {
        if self.everywhere.is_empty() && g.middleware.is_empty() {
            return None;
        }
        let mut all = crate::http::Pipeline::new();
        for (name, f) in &self.everywhere {
            all.push(name.as_str(), f.clone());
        }
        for n in g.middleware {
            match self.middlewares.get(*n) {
                Some(f) => all.push(*n, f.clone()),
                // (the app doesn't start with such a name)
                None => return Some(Response::text(500, "Internal Server Error")),
            }
        }
        Some(catch_unwind(AssertUnwindSafe(|| all.run(req, last))).unwrap_or_else(|e| failed(req, self.production, &format!("a middleware of {}", name), e)))
    }

    /// The same for a function that gives a value instead of a response. A middleware that doesn't go on, or that turns the
    /// answer into an error, is the function's error.
    fn around_call<T>(&self, g: &Guard, name: &str, req: &Request, call: &dyn Fn(&Request) -> Result<T, RpcError>) -> Result<T, RpcError> {
        if self.everywhere.is_empty() && g.middleware.is_empty() {
            return call(req);
        }
        let got = std::cell::RefCell::new(None);
        let res = self.around(g, name, &mut req.clone(), &|r| {
            let v = call(r);
            let status = v.as_ref().err().map_or(200, |e| e.status);
            *got.borrow_mut() = Some((status, v));
            Response::new(status, Vec::new())
        });
        let res = res.unwrap_or_else(|| Response::text(500, "Internal Server Error"));
        match got.into_inner() {
            Some((status, v)) if res.status == status || res.status < 400 => v,
            _ => Err(refusal(&res)),
        }
    }

    /// Whether who asks in the Admin Console has an ability or a permission.
    fn has(&self, req: &Request, ability: &str) -> bool {
        let req = self.in_console(req);
        self.ability.as_ref().is_some_and(|f| f(&req, ability)) || self.perms.check(req.user_id.as_deref(), ability)
    }

    /// The request as the Console's functions get it: from the app's user, or who signed in to the Console as one.
    fn in_console(&self, req: &Request) -> Request {
        let mut r = req.clone();
        r.user_id = self.user(req).or_else(|| self.admin.session_user(req));
        r
    }

    fn build_error(&self) -> Option<String> {
        let s = std::fs::read_to_string(self.status.as_ref()?).ok()?;
        s.strip_prefix("error\n").map(str::to_string)
    }
}

struct Refused {
    status: u16,
    message: &'static str,
    retry: u64,
}

/// The one user of an app without users of its own: whoever the Admin Console lets in.
const ADMIN_USER: &str = "admin@localhost";

fn refuse(r: Refused, redirect: Option<&str>, page: bool) -> Response {
    if let (401, Some(to)) = (r.status, redirect) {
        if let Ok(res) = Response::redirect(to, 302) {
            return res;
        }
    }
    let mut res = if page {
        Response::html(r.status, format!("<!doctype html><title>{0}</title><h1>{0}</h1>", r.message))
    } else {
        Response::json(r.status, &object(vec![("error", Json::from(r.message))]))
    };
    if r.retry > 0 {
        let _ = res.set_header("Retry-After", &r.retry.to_string());
    }
    res
}

/// What a middleware answered, as the error of a server function.
fn refusal(res: &Response) -> RpcError {
    let text = std::str::from_utf8(&res.body).unwrap_or("");
    let kind = res.header("Content-Type").unwrap_or("");
    let said = if kind.starts_with("application/json") {
        Json::parse(text).ok().and_then(|j| j.get("error").and_then(Json::as_str).map(str::to_string))
    } else {
        kind.starts_with("text/plain").then(|| text.to_string())
    };
    let status = if res.status < 400 { 403 } else { res.status };
    if status >= 500 {
        return RpcError::new(status, "Internal Server Error");
    }
    RpcError::new(status, said.filter(|s| !s.trim().is_empty() && s.len() <= 500).unwrap_or_else(|| if status == 401 { "Please sign in".into() } else { "Forbidden".into() }))
}

/// What the log says of a panic that was caught: `Orders panicked: no such order (ui/pages/orders.lynrs:12)`.
fn panicked(what: &str, e: &(dyn std::any::Any + Send)) -> (String, Option<Place>) {
    let message = place::said(e);
    let at = place::noted(&message);
    log_error("", &format!("{} panicked: {}", what, place::told(&message, at.as_ref())));
    (message, at)
}

/// The page for a panic, which is in the log.
fn failed(req: &Request, production: bool, what: &str, e: Box<dyn std::any::Any + Send>) -> Response {
    let (message, at) = panicked(what, &*e);
    error_page(req, production, &format!("{} panicked", what), &message, at)
}

/// Tells the developer what went wrong and where, and everybody else that something did.
fn error_page(req: &Request, production: bool, title: &str, message: &str, at: Option<Place>) -> Response {
    if req.may_read_errors() { render_error_page(production, title, message, at.as_ref().map(|p| p.file.as_str()), at.as_ref().map(|p| p.line as usize)) } else { plain_error_page(production) }
}

/// An endpoint's answer, for the developer with what went wrong in it.
fn with_why(req: &Request, mut r: Response, why: &str) -> Response {
    if req.may_read_errors() {
        let mut body = Json::parse(&String::from_utf8_lossy(&r.body)).unwrap_or_else(|_| Json::object());
        body.insert("error", Json::from(mask::message(why)));
        r.body = body.to_json_string().into_bytes();
    }
    r
}

/// A panic in a function that the browser or the Console calls.
fn call_panicked(name: &str, e: &(dyn std::any::Any + Send)) -> RpcError {
    let what = format!("{name}()");
    let (message, at) = panicked(&what, e);
    RpcError::internal(format!("{what} panicked: {}", place::told(&message, at.as_ref())))
}

/// What a page or a layout gives, or the answer instead. An error that isn't meant for the visitor is told to the developer.
fn rendered(req: &mut Request, production: bool, name: &str, render: Render) -> Result<Node, Response> {
    let made = catch_unwind(AssertUnwindSafe(|| render(req)));
    let inside = what_went_wrong_inside();
    let r = match made {
        Ok(Ok(n)) => return Ok(n),
        Ok(Err(r)) => r,
        Err(e) => return Err(failed(req, production, name, e)),
    };
    let Some((message, at)) = inside.filter(|_| !production) else { return Err(r) };
    Err(Response { status: r.status, ..error_page(req, production, &format!("{} failed", name), &message, at) })
}

fn begin(prefix: &'static str, req: &Request, grants: Grants, slot: Option<Node>, given: Option<Rc<Given>>, live_from: Option<u64>) {
    HERE.with(|h| *h.borrow_mut() = Here { prefix, path: req.path.clone(), query: req.query.clone(), grants, slot, given, live_from, ..Default::default() });
}

fn end() -> Here {
    HERE.with(|h| std::mem::take(&mut *h.borrow_mut()))
}

fn page(sh: &Shared, req: &mut Request, render: Render, name: &str, status: u16, layouts: &[usize]) -> Response {
    if let Some(e) = sh.build_error() {
        return build_failed(req, &e);
    }
    // (the app has said who asks before it looked for the page)
    let grants = Grants::of(&sh.perms, req.user_id.as_deref());
    let given = Given::of(req);
    begin("i", req, grants.clone(), None, given.clone(), None);
    let body = rendered(req, sh.production, name, render);
    let here = end();
    let body = match body {
        Ok(n) => n,
        Err(r) if r.status == 404 && status != 404 => return not_found(sh, req),
        Err(r) => return r,
    };
    if let Some(r) = sent_away(sh, req, name, &here) {
        return r;
    }
    let slot = |of: &str, child: Node| Node::Element { tag: "lyn-slot".into(), attrs: vec![crate::core::Attr::str("data-pe-slot", of)], children: vec![child] };
    // From the page outwards. Each layout is asked after what is in it, as it has that as its `children`
    let (mut tree, mut inner, mut live_from) = (body, Vec::new(), here.live_from);
    for (depth, i) in layouts.iter().enumerate().rev() {
        let l = &sh.spec.layouts[*i];
        const PREFIXES: [&str; 8] = ["l", "la", "lb", "lc", "ld", "le", "lf", "lg"];
        begin(PREFIXES[depth.min(7)], req, grants.clone(), Some(slot(l.name, tree)), given.clone(), live_from);
        let made = rendered(req, sh.production, l.name, l.render);
        let of = end();
        live_from = of.live_from;
        tree = match made {
            Ok(n) => n,
            Err(r) => return r,
        };
        if let Some(r) = sent_away(sh, req, l.name, &of) {
            return r;
        }
        inner.push(of);
    }
    // (what changes when the visitor goes to a page that shares no layout with this one)
    let root = layouts.first().is_some_and(|i| root_layout(sh.spec, *i));
    if !root {
        tree = slot("", tree);
    }
    let names: Vec<&str> = layouts.iter().map(|i| sh.spec.layouts[*i].name).collect();
    inner.reverse();
    let outer = if root { inner.remove(0) } else { Here::default() };
    document(sh, tree, here, inner, outer, &names, &grants, status)
}

/// Whether a layout is around every page, so that its scripts need not come again with each.
fn root_layout(spec: &Spec, i: usize) -> bool {
    spec.outer.first() == Some(&i)
}

/// The answer, when `Page::redirect` said to go elsewhere.
fn sent_away(sh: &Shared, req: &Request, name: &str, here: &Here) -> Option<Response> {
    let to = here.redirect.as_ref()?;
    Some(if is_local_redirect(to) {
        Response::redirect(to, 302).unwrap_or_else(|e| Response::text(500, e))
    } else {
        failed(req, sh.production, name, Box::new(format!("Page::redirect({:?}) leaves this site: give a path (/...)", to)))
    })
}

fn not_found(sh: &Shared, req: &mut Request) -> Response {
    match sh.spec.not_found {
        Some(r) => page(sh, req, r, "NotFound", 404, sh.spec.outer),
        None => Response::text(404, "Not Found"),
    }
}

fn scripts_of(islands: &[&'static Comp], flags: &mut FeatureFlags, helpers: &mut BTreeSet<String>) -> String {
    let mut js = String::new();
    for c in islands {
        flags.blocks |= c.features & 1 != 0;
        flags.context |= c.features & 2 != 0;
        flags.server |= c.features & 4 != 0;
        flags.live |= c.features & LIVE != 0;
        flags.call |= c.features & 16 != 0;
        helpers.extend(c.helpers.iter().map(|h| h.to_string()));
        js.push_str(c.js);
    }
    js
}

/// JavaScript inside `<script>`: nothing in it can end the element.
fn script(js: &str) -> String {
    js.replace("</", "<\\/").replace("<!--", "<\\!--")
}

/// `outer`: what the layout of all pages needs; `inner`: each layout below it.
#[allow(clippy::too_many_arguments)]
fn document(sh: &Shared, tree: Node, here: Here, inner: Vec<Here>, outer: Here, layouts: &[&str], grants: &Grants, status: u16) -> Response {
    let mut flags = FeatureFlags::default();
    let mut helpers = BTreeSet::new();
    let layout_js = scripts_of(&outer.islands, &mut flags, &mut helpers);
    let mut below: Vec<&'static Comp> = Vec::new();
    for c in inner.iter().flat_map(|h| &h.islands).chain(&here.islands) {
        if !below.iter().any(|b| std::ptr::eq(*b, *c)) {
            below.push(c);
        }
    }
    let page_js = scripts_of(&below, &mut flags, &mut helpers);
    let asks = helpers.contains("is_allowed");
    let body = tree.render();
    let mut scripts = String::new();
    if !layout_js.is_empty() || !page_js.is_empty() || sh.hot {
        scripts.push_str(&format!("<script src=\"{}\" data-lyn-runtime></script>\n", script_url("lyn.js")));
        flags.nav = sh.spa;
        let extensions = build_inline_extensions(&flags, &helpers.into_iter().collect::<Vec<_>>());
        // (a page that arrives by navigation, or after a hot reload, runs the scripts with data-lyn-components: what its
        // components need comes with it)
        let (layout_js, page_js) = if sh.hot { (String::new(), format!("{}{}", layout_js, page_js)) } else { (layout_js, page_js) };
        if !layout_js.is_empty() {
            scripts.push_str(&format!("<script data-lyn-runtime>{}{}</script>\n", extensions, script(&layout_js)));
        }
        if !page_js.is_empty() {
            scripts.push_str(&format!("<script data-lyn-components>{}{}</script>\n", extensions, script(&page_js)));
        }
        if sh.spa || sh.hot {
            scripts.push_str(&format!("<script src=\"{}\"></script>\n", script_url("nav.js")));
        }
        if sh.hot {
            scripts.push_str(&format!("<script src=\"{}\"></script>\n", script_url("hmr.js")));
        }
    }
    let mut head = String::new();
    let mut meta = |name: &str, content: &str| head.push_str(&format!("<meta name=\"{}\" content=\"{}\">\n", name, escape_html(content)));
    meta("lyn-rpc", "/_lyn/rpc");
    // Only the browser code of this page reads them
    if asks {
        meta("lyn-permissions", &Json::Array(grants.list().iter().map(|g| Json::from(g.as_str())).collect()).to_json_string());
    }
    if sh.spa {
        meta("lyn-navigation", "spa");
        meta("lyn-version", runtime_version());
        if !sh.spec.layouts.is_empty() {
            meta("lyn-layouts", &layouts.join(","));
        }
    }
    if sh.hot {
        meta("lyn-hmr", "/_lyn/hmr");
    }
    let own: String = outer.head.iter().chain(inner.iter().flat_map(|h| &h.head)).chain(&here.head).map(|h| format!("{}\n", h)).collect();
    if sh.favicon && !own.contains("rel=\"icon\"") {
        head.push_str("<link rel=\"icon\" type=\"image/svg+xml\" href=\"/favicon.svg\">\n");
    }
    if let Some(css) = sh.css.as_ref().filter(|_| !own.contains("stylesheet")) {
        head.push_str(&format!("<link rel=\"stylesheet\" href=\"{}\">\n", css));
    }
    head.push_str(&own);
    let title = here.title.or(inner.into_iter().rev().find_map(|h| h.title)).or(outer.title).unwrap_or_else(|| sh.name.clone());
    let mut r = Response::html(
        status,
        format!(
            "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n<title>{}</title>\n{}</head>\n<body>\n{}\n{}</body>\n</html>",
            escape_html(&title), head, body, scripts
        ),
    );
    // What a page says can depend on who asks
    let _ = r.set_header("Cache-Control", "private, no-cache");
    r
}

/// What pages are while the code doesn't build. (`lynrs serve` has said it in the terminal.)
fn build_failed(req: &Request, e: &str) -> Response {
    let told = |e: &str| Response::html(
        500,
        format!(
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>Lyn error</title>\n<meta name=\"lyn-hmr\" content=\"/_lyn/hmr\">\n<style>body{{font-family:system-ui;margin:2rem;background:#0f172a;color:#e2e8f0}}pre{{background:#020617;padding:1rem;border-radius:8px;overflow:auto;white-space:pre-wrap}}</style></head>\n<body><h1>The app doesn't build</h1><pre>{}</pre>\n<script src=\"{}\"></script><script src=\"{}\"></script><script src=\"{}\"></script></body></html>",
            escape_html(e), script_url("lyn.js"), script_url("nav.js"), script_url("hmr.js")
        ),
    );
    let mut r = if req.may_read_errors() { told(&mask::secrets(e)) } else { plain_error_page(false) };
    let _ = r.set_header("Cache-Control", "no-store");
    r
}

/// The app of `spec` for the project in `dir`.
pub fn build(spec: &'static Spec, dir: &Path, hot: bool, status: Option<PathBuf>, build_id: &str) -> Result<(App, Tools), String> {
    let env = Env::load_file(dir.join(".env")).readable()?;
    mask::know(&env);
    let production = env.is_production();
    if production {
        let why = if env.is_production_by_itself() { ". (A built app runs as in production unless LYN_ENV or APP_ENV says something else: APP_ENV=development is for your own computer)" } else { "" };
        Env::check_secret(&env.app_key().unwrap_or_default(), true).map_err(|e| format!("APP_KEY: {}{}", e, why))?;
    }
    let config = load_or_say(dir)?;
    // An authority of the app's own network, for its connections to other servers
    if let Some(file) = env.get("LYN_CA_FILE").filter(|f| !f.is_empty()) {
        let text = std::fs::read_to_string(dir.join(&file)).map_err(|e| format!("LYN_CA_FILE: {}: {}", file, e))?;
        crate::net::tls::trust(&text).map_err(|e| format!("LYN_CA_FILE: {}: {}", file, e))?;
    }

    let live = LiveHub::new();
    *HUB.get_or_init(Default::default).write().held() = Some(live.clone());
    let perms = Permissions::new();
    for (key, label, group, description, file) in spec.permissions {
        perms.define(key, label, group, description, file);
    }
    let mut app = App::new();
    app.set_production(production);
    app.rpc.debug = !production;
    if let Some(list) = env.get("LYN_TRUSTED_PROXIES") {
        app.trusted_proxies = trusted_proxies(&list)?;
    }
    let public = dir.join(&config.public);
    if public.is_dir() {
        app.set_public_dir(public.clone());
    }
    let profiler = Profiler::new();
    if !production {
        let p = profiler.clone();
        app.set_profiler_hook(Arc::new(move |r| p.record(r)));
        for r in spec.rpcs {
            profiler.know_function(r.name, r.params);
        }
        app.studio_hosts = host_names(&env.get("LYN_STUDIO_HOSTS").unwrap_or_default());
        // (a key of the app, so that a rebuilt one still knows whom the developer acts as)
        let key = env.app_key().filter(|k| k.len() >= 32).map(String::into_bytes);
        app.studio_key = key.or_else(|| crate::crypto::random_hex(32).ok().map(String::into_bytes)).map(Arc::new);
    }
    let name = config.name.clone().or_else(|| env.get("APP_NAME")).filter(|n| !n.trim().is_empty());
    let folder = || std::fs::canonicalize(dir).ok().and_then(|d| Some(crate::compiler::app_title(&d.file_name()?.to_string_lossy())));

    let admin = AdminPanel::new(AdminOptions {
        title: name.as_ref().map_or("Lyn Admin".into(), |n| format!("{} Admin", n)),
        prefix: "/_lyn/admin".into(),
        production,
        allow_loopback_dev: !production,
        admin_password: env.get("LYN_ADMIN_PASSWORD").or_else(|| env.get("ADMIN_PASSWORD")),
        admin_password_hash: env.get("LYN_ADMIN_PASSWORD_HASH").or_else(|| env.get("ADMIN_PASSWORD_HASH")),
        ability: None,
        guard: None,
        allowed_hosts: Vec::new(),
        studio_url: (!production).then(|| "/_lyn/studio".to_string()),
    });
    admin.set_extension(config.extension);
    admin.attach_permissions(perms.clone());
    admin.set_permission_sources(spec.grants.to_vec());
    admin.set_hosts(host_names(&env.get("LYN_ADMIN_HOSTS").unwrap_or_default()));
    if let Some(name) = env.get("LYN_ADMIN_EMAIL").or_else(|| env.get("LYN_ADMIN_USER")).filter(|n| !n.trim().is_empty()) {
        admin.set_admin_name(name.trim());
    }
    let mut setup = Setup { app: &mut app, env: &env, live: live.clone(), permissions: perms.clone(), admin: admin.clone(), production, db: None, queue: None, cache: None, schedule: Scheduler::new(), dir, bootstrap: config.bootstrap.as_deref(), migrations: dir.join(&config.migrations), user: None, ability: None, middlewares: BTreeMap::new(), everywhere: Vec::new(), repeatable: Vec::new(), auth: None, users: None };
    if let Some(f) = spec.setup {
        f(&mut setup)?;
    }
    if setup.user.is_none() {
        // Whoever the Console lets in is the one user, who may do everything. (After the setup: roles may be in its database)
        perms.give_all(ADMIN_USER)?;
    }
    let (middlewares, everywhere) = (std::mem::take(&mut setup.middlewares), std::mem::take(&mut setup.everywhere));
    let named = (spec.pages.iter().map(|p| (p.name, p.file, &p.guard)))
        .chain(spec.endpoints.iter().map(|e| (e.name, e.file, &e.guard)))
        .chain(spec.rpcs.iter().map(|r| (r.name, r.file, &r.guard)))
        .chain(spec.admin.iter().map(|a| (a.name, a.file, &a.guard)));
    for (name, file, g) in named {
        if let Some(m) = g.middleware.iter().find(|m| !middlewares.contains_key(**m)) {
            return Err(format!("{}: {} has #[middleware({:?})], and the setup has no s.middleware({:?}, ...)", file, name, m, m));
        }
    }
    // Which functions run elsewhere. (An app whose setup passes calls on by itself goes on doing so.)
    let mut split = if setup.app.rpc.has_service_forwarder() { Split::default() } else { Split::from_env(&env, &dir.join(&config.cache).join("service-calls"))? };
    split.safe_to_repeat(&setup.repeatable);
    if let Some(n) = split.service().into_iter().chain(split.named()).find(|n| !spec.rpcs.iter().any(|r| r.service == *n)) {
        return Err(format!("no function has #[service({:?})], which {} names", n, if split.service().is_some() { "LYN_SERVICE" } else { "LYN_SPLIT_SERVICES" }));
    }
    let split = Arc::new(split);
    let schedule = setup.schedule.clone();
    if let Some(db) = &setup.db {
        schedule.use_database(db);
        // (without a channel nobody can listen)
        if !live.is_shared() && (!spec.channels.is_empty() || live.has_channels()) {
            if let Err(e) = live.use_database(db) {
                eprintln!("[lyn] live updates stay in this process: {}", e);
            }
        }
    }
    let (user, ability, db, queue, cache) = (setup.user.take(), setup.ability.take(), setup.db.take(), setup.queue.take(), setup.cache.take());
    if let Some(db) = &db {
        admin.use_database(db);
    }
    let people = People { list: setup.users.take(), auth: setup.auth.take(), db: db.clone(), permissions: Some(perms.clone()) };

    let css = ["site.css", "style.css", "app.css"].iter().find(|c| public.join(c).is_file()).map(|c| format!("/{}", c));
    let sh = Arc::new(Shared {
        spec,
        name: name.or_else(folder).unwrap_or_else(|| "Lyn App".into()),
        production,
        hot: hot && !production,
        spa: config.is_spa(),
        css,
        favicon: public.join("favicon.svg").is_file(),
        perms: perms.clone(),
        admin: admin.clone(),
        user,
        ability,
        limits: RateLimiter::new(),
        middlewares,
        everywhere,
        sign_in: spec.pages.iter().find(|p| p.path == "/login" && p.method == "GET" && !p.guard.admin && !p.guard.auth && p.guard.permissions.is_empty()).map(|p| p.path),
        inner: split.service().is_some(),
        status,
    });

    if admin.own_ability().is_some() && sh.user.is_none() {
        return Err("admin_ability() asks for the app's users: say who they are with user()".into());
    }
    admin.set_people(people.clone());
    let s = sh.clone();
    admin.set_who(move |req| s.app_user(req));
    let s = sh.clone();
    admin.set_asks(move |req, ability| s.has(req, ability));
    let s = sh.clone();
    app.set_identity(Arc::new(move |req| s.user(req)));

    // Who may call the function that live() names may hear that there is news. (What the app's setup says comes first.)
    for (channel, _) in spec.channels {
        let s = sh.clone();
        live.channel(*channel, move |req, _| {
            spec.channels.iter().filter(|c| c.0 == *channel).any(|(_, f)| {
                spec.rpcs.iter().find(|r| r.name == *f).is_some_and(|r| s.check(&Guard { rate: None, ..r.guard }, f, req).is_ok() && s.around_call(&r.guard, f, req, &|_| Ok(())).is_ok())
            })
        });
    }

    let all = functions(spec);
    for a in spec.admin {
        admin.set_params(a.name, a.params.to_vec());
        let s = sh.clone();
        let item = AdminItem {
            id: a.name.into(),
            group: a.group.into(),
            panel_type: AdminPanelType::from_str(a.kind),
            title: a.title.into(),
            description: a.description.into(),
            icon: a.icon.into(),
            order: a.order,
            columns: a.columns.iter().map(|c| c.to_string()).collect(),
            confirm: a.confirm.map(Into::into),
            danger: a.danger,
            ability: a.ability.map(Into::into),
            submit_label: a.submit.into(),
            auto_load: a.auto_load.unwrap_or(true),
            kind: a.called.into(),
            method: a.method.into(),
            path: (!a.path.is_empty()).then(|| a.path.into()),
            fn_name: a.name.into(),
            source: format!("{}:{}", a.file, a.line),
            handler: Arc::new(|_, _| Err("this has a function of its own".into())),
        };
        let more = ItemMore {
            found: if a.found { "convention" } else { "attribute" },
            attributes: all.iter().find(|f| f.name == a.name && f.file == a.file).map(|f| f.guards.clone()).unwrap_or_default(),
            in_path: a.in_path.iter().map(|p| p.to_string()).collect(),
            upload: a.upload,
            group_order: a.group_order,
            asks: a.guard.ability.or(a.guard.permissions.first().copied()).map(Into::into),
            call: Some(Arc::new(move |req, args| {
                run_for_console(&s, a, &s.in_console(req), args)
            })),
        };
        admin.register_found(item, more);
    }

    for p in spec.pages {
        let s = sh.clone();
        app.add_route(Route {
            method: p.method.into(),
            pattern: p.path.into(),
            name: p.name.into(),
            kind: "page".into(),
            auth_ability: p.guard.ability.map(Into::into),
            permissions: p.guard.permissions.iter().map(|p| p.to_string()).collect(),
            middlewares: p.guard.middleware.iter().map(|m| m.to_string()).collect(),
            handler: Arc::new(move |req| match s.check(&p.guard, p.name, req) {
                Ok(()) => {
                    let show = |req: &mut Request| page(&s, req, p.render, p.name, 200, p.layouts);
                    s.around(&p.guard, p.name, req, &show).unwrap_or_else(|| show(req))
                }
                Err(r) => {
                    let missing = p.guard.permissions.iter().find(|_| r.status == 403 && req.may_read_errors());
                    let mut res = refuse(r, p.guard.redirect.or(s.sign_in), true);
                    if let Some(p) = missing {
                        let to = format!("<p>This account doesn't have the permission <code>{}</code>. The Admin Console (/_lyn/admin, Access Control) gives it a role that has it. (Only who develops on this computer reads this.)</p>", escape_html(p));
                        res.body.extend_from_slice(to.as_bytes());
                    }
                    res
                }
            }),
        });
    }
    for e in spec.endpoints {
        let s = sh.clone();
        let of_console = spec.admin.iter().find(|a| a.name == e.name && a.file == e.file);
        app.add_route(Route {
            method: e.method.into(),
            pattern: e.path.into(),
            name: e.name.into(),
            kind: "endpoint".into(),
            auth_ability: e.guard.ability.map(Into::into),
            permissions: e.guard.permissions.iter().map(|p| p.to_string()).collect(),
            middlewares: e.guard.middleware.iter().map(|m| m.to_string()).collect(),
            handler: Arc::new(move |req| {
                if of_console.is_some() {
                    s.from_console(req);
                }
                if let Err(r) = s.check(&e.guard, e.name, req) {
                    return refuse(r, None, false);
                }
                if of_console.is_some_and(|a| a.ability.is_some_and(|x| !s.has(req, x))) {
                    return refuse(Refused { status: 403, message: "Forbidden", retry: 0 }, None, false);
                }
                let call = |req: &mut Request| {
                    let made = catch_unwind(AssertUnwindSafe(|| (e.call)(req)));
                    match (made, what_went_wrong_inside()) {
                        (Ok(Ok(r) | Err(r)), None) => r,
                        (Ok(Ok(r) | Err(r)), Some((why, _))) => with_why(req, r, &why),
                        (Err(x), _) => {
                            let (message, at) = panicked(&format!("{}()", e.name), &*x);
                            with_why(req, Response::json_raw(500, r#"{"error":"Internal Server Error"}"#), &format!("{}() panicked: {}", e.name, place::told(&message, at.as_ref())))
                        }
                    }
                };
                s.around(&e.guard, e.name, req, &call).unwrap_or_else(|| call(req))
            }),
        });
    }
    if split.service().is_some() {
        let (sp, path) = (split.clone(), app.rpc_path.clone());
        app.set_gate(Arc::new(move |req| sp.admit(req, &path).map_err(|e| Response::json(401, &object(vec![("ok", Json::Bool(false)), ("error", Json::from(e))])))));
    }
    for r in spec.rpcs {
        if split.service().is_some_and(|me| me != r.service) {
            continue;
        }
        let (s, split) = (sh.clone(), split.clone());
        let mut entry = RpcSpec::new(r.name, move |req, args| {
            let call = |req: &Request| {
                if args.len() > r.params.len() {
                    return Err(RpcError::bad_request(format!("{}() takes {} values", r.name, r.params.len())));
                }
                catch_unwind(AssertUnwindSafe(|| (r.call)(req, args))).unwrap_or_else(|x| Err(call_panicked(r.name, &*x)))
            };
            if s.inner {
                // The process that signed the call has checked the rest
                return if req.user_id.is_none() && (r.guard.auth || !r.guard.permissions.is_empty()) { Err(RpcError::unauthorized("Please sign in")) } else { call(req) };
            }
            let mut of_console = None;
            if req.user_id.is_none() && spec.admin.iter().any(|a| a.name == r.name && a.file == r.file) {
                s.from_console(of_console.insert(req.clone()));
            }
            let req = of_console.as_ref().unwrap_or(req);
            s.check(&r.guard, r.name, req).map_err(|x| RpcError::new(x.status, x.message))?;
            s.around_call(&r.guard, r.name, req, &|req| match split.elsewhere(r.service) {
                Some(mesh) => mesh.forward_rpc(r.service, r.name, args, req),
                None => call(req),
            })
        });
        // (by their names too, as the Admin Console calls them)
        entry = entry.with_args(r.params.iter().map(|p| ArgSpec::optional(*p, ArgType::Any)).collect());
        if !r.service.is_empty() {
            entry = entry.in_service(r.service);
        }
        app.rpc.register(entry);
    }
    let s = sh.clone();
    app.set_not_found(Arc::new(move |req| match s.build_error() {
        Some(e) => build_failed(req, &e),
        None => not_found(&s, req),
    }));
    let l = live.clone();
    app.mount_live(Arc::new(move |req| l.handle_http(req)));
    let a = admin.clone();
    app.mount_admin("/_lyn/admin", Arc::new(move |req| a.handle_http(req)));
    if !production {
        let who = people.clone();
        profiler.know_users(move |id| who.find(id).unwrap_or_else(|| Person { id: id.into(), ..Default::default() }).to_json());
        let everywhere = sh.everywhere.iter().map(|m| m.0.clone()).collect();
        let mut studio = Studio::new(Arc::new(app.clone()), profiler, dir, env);
        studio.live = Some(live);
        studio.db = db;
        studio.queue = queue.clone();
        studio.functions = functions(spec);
        studio.cache = cache;
        studio.people = people;
        studio.permissions = Some(perms);
        studio.split = Some(split);
        studio.everywhere = everywhere;
        // (a program that has the commands runs a task in a process of its own)
        let program = PROGRAM.get().map(|p| (p.clone(), dir.to_path_buf()));
        studio.runs = Some(crate::dev::taskruns::TaskRuns::new(schedule.clone(), studio.activity.clone(), program));
        app.mount_studio(Arc::new(move |req| studio.handle_http(req)));
        if hot {
            let (s, id) = (sh, build_id.to_string());
            app.mount_hmr(Arc::new(move |req| hot_status(&s, &id, &public, req)));
        }
    }
    Ok((app, Tools { queue, schedule }))
}

/// Runs a function for the Console, with the values of its form by their names.
fn run_for_console(s: &Shared, a: &'static Admin, req: &Request, args: &Json) -> Result<AdminAnswer, RpcError> {
    // (in production the Console only says that it went wrong)
    fn safely<T>(name: &str, f: impl FnOnce() -> Result<T, RpcError>) -> Result<T, RpcError> {
        catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|e| Err(call_panicked(name, &*e)))
    }
    let here = |name: &str, file: &str| a.name == name && a.file == file;
    // (an endpoint and a server function guard themselves; so does the page, when it calls them where they are)
    if let Some(e) = s.spec.endpoints.iter().find(|e| here(e.name, e.file)) {
        let given = args.as_object().unwrap_or_default();
        let mut r = req.clone();
        (r.method, r.path, r.body, r.query, r.form, r.files) = (e.method.into(), a.path.into(), Vec::new(), BTreeMap::new(), BTreeMap::new(), Vec::new());
        r.params = given.iter().filter(|(k, _)| a.in_path.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.to_string_value())).collect();
        let rest = given.iter().filter(|(k, v)| !a.in_path.contains(&k.as_str()) && !v.is_null());
        if matches!(e.method, "GET" | "HEAD" | "DELETE") {
            r.headers.remove("content-type"); // (it was that of the Console's own request)
            r.query = rest.map(|(k, v)| (k.clone(), if v.as_str().is_some() { v.to_string_value() } else { v.to_json_string() })).collect();
        } else {
            r.set_header("Content-Type", "application/json");
            r.body = Json::Object(rest.cloned().collect()).to_json_string().into_bytes();
        }
        s.check(&e.guard, e.name, &r).map_err(|x| RpcError::new(x.status, x.message))?;
        let call = |r: &mut Request| (e.call)(r).unwrap_or_else(|r| r);
        return safely(a.name, || {
            let made = s.around(&e.guard, e.name, &mut r, &call).unwrap_or_else(|| call(&mut r));
            // (as with a function of the Console's own, which it says to the developer only)
            match what_went_wrong_inside() {
                Some((why, _)) => Err(RpcError { status: made.status, ..RpcError::internal(why) }),
                None => Ok(AdminAnswer::Response(made)),
            }
        });
    }
    s.check(&a.guard, a.name, req).map_err(|r| RpcError::new(r.status, r.message))?;
    if let Some(r) = s.spec.rpcs.iter().find(|r| here(r.name, r.file)) {
        let list: Vec<Json> = r.params.iter().map(|p| args.get(p).cloned().unwrap_or(Json::Null)).collect();
        return s.around_call(&r.guard, r.name, req, &|req| safely(r.name, || (r.call)(req, &list))).map(AdminAnswer::Value);
    }
    let call = a.call.ok_or_else(|| RpcError::internal(format!("{} has no function", a.name)))?;
    s.around_call(&a.guard, a.name, req, &|r| safely(a.name, || call(r, args))).map(AdminAnswer::Value)
}

/// The app's pages and functions, for Studio.
fn functions(spec: &'static Spec) -> Vec<Function> {
    let of = |kind: &'static str, method: &str, path: &str, name: &str, file: &str, g: &Guard| {
        let mut guards = Vec::new();
        if g.auth || g.ability.is_some() {
            let more: Vec<String> = g.ability.iter().map(|a| format!("{:?}", a)).chain(g.redirect.map(|r| format!("redirect = {:?}", r))).collect();
            guards.push(if more.is_empty() { "#[auth]".into() } else { format!("#[auth({})]", more.join(", ")) });
        }
        guards.extend(g.permissions.iter().map(|p| format!("#[permission({:?})]", p)));
        let open = guards.is_empty() && !g.admin && kind != "admin";
        if let Some(a) = spec.admin.iter().find(|a| a.name == name && a.file == file) {
            guards.push(format!("#[admin(group = {:?}, kind = {:?})]", a.group, a.kind));
        }
        if let Some((max, secs, _)) = g.rate {
            guards.push(format!("#[rate_limit(max = {}, decay = {})]", max, secs));
        }
        guards.extend(g.middleware.iter().map(|m| format!("#[middleware({:?})]", m)));
        Function { kind, method: method.into(), path: path.into(), name: name.into(), file: file.into(), guards, open, ..Default::default() }
    };
    let names = |list: &[&str]| list.iter().map(|p| p.to_string()).collect();
    let mut out: Vec<Function> = spec.pages.iter().map(|p| Function {
        layouts: p.layouts.iter().filter_map(|i| spec.layouts.get(*i)).map(|l| l.name.to_string()).collect(),
        ..of("page", p.method, p.path, p.name, p.file, &p.guard)
    }).collect();
    out.extend(spec.endpoints.iter().map(|e| of("endpoint", e.method, e.path, e.name, e.file, &e.guard)));
    out.extend(spec.rpcs.iter().map(|r| {
        let mut f = Function { params: names(r.params), service: r.service.into(), ..of("rpc", "", "", r.name, r.file, &r.guard) };
        if !r.service.is_empty() {
            f.guards.push(format!("#[service({:?})]", r.service));
        }
        f
    }));
    out.extend(spec.admin.iter().map(|a| {
        let mut f = of("admin", "", "", a.name, a.file, &a.guard);
        f.params = a.params.iter().map(|p| p.name.to_string()).collect();
        f
    }));
    out
}

/// What the browser's hot reloader asks twice a second: whether the code or only the stylesheets changed.
fn hot_status(sh: &Shared, build_id: &str, public: &Path, req: &Request) -> Response {
    if !is_dev_request_allowed(req) {
        return Response::json_raw(403, r#"{"error":"Hot reloading only answers this computer"}"#);
    }
    let mut css = BTreeMap::new();
    if let Ok(rd) = std::fs::read_dir(public) {
        for e in rd.flatten() {
            if e.path().extension().is_some_and(|x| x == "css") {
                if let Ok(t) = e.metadata().and_then(|m| m.modified()) {
                    css.insert(e.file_name(), t);
                }
            }
        }
    }
    let code = match sh.build_error() {
        Some(e) => crate::crypto::sha256_hex(e.as_bytes()),
        None => build_id.to_string(),
    };
    let css = crate::crypto::sha256_hex(format!("{:?}", css).as_bytes());
    let mut r = Response::json(200, &object(vec![("code", Json::from(&code[..code.len().min(16)])), ("css", Json::from(&css[..16]))]));
    let _ = r.set_header("Cache-Control", "no-store");
    r
}

/// The app's program, when `main` runs it.
static PROGRAM: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The program that runs now. On Linux by its process, as a new build may have taken its place meanwhile.
fn this_program() -> Option<PathBuf> {
    let own = Path::new("/proc/self/exe");
    if own.exists() { Some(own.into()) } else { std::env::current_exe().ok() }
}

/// Where this app keeps for Studio what happened, if it does: not in production.
fn activity_of(dir: &Path) -> Option<crate::dev::activity::ActivityStore> {
    let production = Env::load_file(dir.join(".env")).is_production();
    (!production).then(|| crate::dev::activity::ActivityStore::new(dir.join(LynConfig::load(dir).cache)))
}

/// `app queue:work`, `app schedule:run`...: the app's own jobs and tasks, which its setup registers.
fn command(spec: &'static Spec, name: &str, args: &[String]) -> ExitCode {
    let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    crate::dev::activity::keep_in(activity_of(&dir));
    let built = build(spec, &dir, false, None, "");
    if let Some(file) = value(args, "--studio").filter(|_| name == "schedule:run") {
        let ok = crate::dev::taskruns::run_for_studio(built.map(|(_, t)| t.schedule), Path::new(&file));
        return if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    let tools = match built {
        Ok((_, t)) => t,
        Err(e) => {
            eprintln!("[lyn] {}", e);
            return ExitCode::FAILURE;
        }
    };
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let run_due = || {
        let mut ok = true;
        for (task, r) in tools.schedule.run_due(&unix_to_cron_time(now())) {
            match r {
                Ok(()) => println!("{}: done", task),
                Err(e) => {
                    ok = false;
                    println!("{}: failed: {}", task, e);
                }
            }
        }
        ok
    };
    if name.starts_with("schedule:") {
        return match name {
            "schedule:list" => {
                for t in tools.schedule.tasks() {
                    let never = t.expression.problem.map_or(String::new(), |why| format!(" (never runs: {why})"));
                    println!("{:20} {}{}", t.expression.raw, t.name, never);
                }
                ExitCode::SUCCESS
            }
            "schedule:run" => if run_due() { ExitCode::SUCCESS } else { ExitCode::FAILURE },
            "schedule:work" => loop {
                std::thread::sleep(std::time::Duration::from_secs(60 - now() % 60));
                run_due();
            },
            _ => {
                eprintln!("there is no command {}", name);
                ExitCode::FAILURE
            }
        };
    }
    let Some(q) = tools.queue else {
        eprintln!("[lyn] the app has no queue: its setup makes one with open_queue()");
        return ExitCode::FAILURE;
    };
    match name {
        "queue:status" => println!("{}", q.stats_json().to_json_string()),
        "queue:failed" => q.failed().iter().for_each(|j| println!("#{} {}: {}", j.id, j.name, j.last_error.as_deref().unwrap_or(""))),
        "queue:work" => {
            let max = value(args, "--max").and_then(|n| n.parse().ok()).unwrap_or(usize::MAX);
            let done = q.work(&value(args, "--queue").unwrap_or_else(|| "default".into()), max);
            // (a job that isn't known to be done would run again)
            while !q.write_notes() {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            println!("{} job(s) done", done);
        }
        "queue:retry" => println!("{} job(s) queued again", q.failed().iter().filter(|j| q.retry(j.id)).count()),
        _ => {
            eprintln!("there is no command {}", name);
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

fn value(args: &[String], flag: &str) -> Option<String> {
    args.iter().enumerate().find_map(|(i, a)| {
        if a == flag { args.get(i + 1).cloned() } else { a.strip_prefix(flag)?.strip_prefix('=').map(str::to_string) }
    })
}

/// `app --render /`: writes one page, for a demo in Studio's Online Explorer.
fn render(spec: &'static Spec, path: &str) -> ExitCode {
    let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let res = build(spec, &dir, false, None, "").map(|(app, _)| app.handle(&mut Request::new("GET", path)));
    match res {
        Ok(r) if r.status == 200 => {
            let _ = std::io::Write::write_all(&mut std::io::stdout(), &r.body);
            ExitCode::SUCCESS
        }
        Ok(r) => {
            eprintln!("the page answers with the status {}", r.status);
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("{}", e);
            ExitCode::FAILURE
        }
    }
}

/// What is wrong with the words after the program's name, if anything is.
fn unknown(args: &[String]) -> Option<String> {
    let mut args = args.iter();
    if let Some(c) = args.clone().next().filter(|a| !a.starts_with('-')) {
        let there = ["queue:work", "queue:status", "queue:failed", "queue:retry", "schedule:list", "schedule:run", "schedule:work"];
        // (such a command says what it takes)
        return (!there.contains(&c.as_str())).then(|| format!("Unknown command: {}. Without one this program serves the app; there are {}", c, there.join(", ")));
    }
    while let Some(a) = args.next() {
        let (name, value) = a.split_once('=').map_or((a.as_str(), None), |(n, v)| (n, Some(v)));
        match name {
            "--host" | "--port" | "--status" | "--build" | "--render" => {
                if value.is_none() {
                    args.next();
                }
            }
            "--hot" | "--supervised" => {}
            _ => return Some(format!("Unknown option {}. There are --host and --port (or APP_HOST and APP_PORT)", a)),
        }
    }
    None
}

pub fn main(spec: &'static Spec) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // (`lynrs serve` builds with debug assertions, `lynrs build` without)
    crate::config::BUILT.store(!cfg!(debug_assertions), std::sync::atomic::Ordering::Relaxed);
    if let Some(wrong) = unknown(&args) {
        eprintln!("{}", wrong);
        return ExitCode::FAILURE;
    }
    place::watch(spec.sources, &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    if let Some(c) = args.first().filter(|a| a.starts_with("queue:") || a.starts_with("schedule:")) {
        return command(spec, c, &args[1..]);
    }
    if let Some(path) = value(&args, "--render") {
        return render(spec, &path);
    }
    if args.iter().any(|a| a == "--supervised") {
        // `lynrs serve` holds the other end of stdin: when it ends, so does this
        std::thread::spawn(|| {
            let mut b = [0u8; 64];
            while matches!(std::io::Read::read(&mut std::io::stdin(), &mut b), Ok(n) if n > 0) {}
            std::process::exit(0);
        });
    }
    let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let env = Env::load_file(dir.join(".env"));
    let host = value(&args, "--host").or_else(|| env.get("APP_HOST")).unwrap_or_else(|| "127.0.0.1".into());
    let port = match value(&args, "--port").or_else(|| env.get("APP_PORT")).map(|p| p.parse::<u16>()) {
        None => LynConfig::load(&dir).port.unwrap_or(8080),
        Some(Ok(p)) => p,
        Some(Err(_)) => {
            eprintln!("--port needs a number");
            return ExitCode::FAILURE;
        }
    };
    let hot = args.iter().any(|a| a == "--hot");
    if !args.iter().any(|a| a == "--supervised") {
        crate::native::settings::say_notices(&LynConfig::load(&dir), &env); // (`lynrs serve` has said it)
    }
    if let Some(p) = this_program() {
        let _ = PROGRAM.set(p);
    }
    let kept = activity_of(&dir);
    if let Some(s) = &kept {
        s.renew();
        s.prune_mails();
        crate::dev::taskruns::tidy(s, &std::env::temp_dir());
    }
    crate::dev::activity::keep_in(kept);
    let app = match build(spec, &dir, hot, value(&args, "--status").map(PathBuf::from), &value(&args, "--build").unwrap_or_default()) {
        Ok((a, tools)) => {
            tools.schedule.never_run().iter().for_each(|w| eprintln!("[lyn] {w}"));
            a
        }
        Err(e) => {
            eprintln!("[lyn] the app doesn't start: {}", e);
            return ExitCode::FAILURE;
        }
    };
    let mode = if app.production { "production" } else { "development" };
    if let Some(me) = env.get("LYN_SERVICE").filter(|m| !m.trim().is_empty()) {
        println!("Service {} on http://{}:{}", me, host, port);
    } else {
        println!("Lyn-Rust ({}) on http://{}:{}", mode, host, port);
    if !app.production {
        println!("  Studio: http://{}:{}/_lyn/studio", host, port);
    }
    println!("  Admin:  http://{}:{}/_lyn/admin", host, port);
    }
    if let Err(e) = serve_blocking(Arc::new(app), ListenOptions { host: host.clone(), port, ..Default::default() }) {
        eprintln!("[lyn] can't listen on {}:{}: {}", host, port, e);
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::rt;
    use crate::temp::Temp;

    const OPEN: Guard = Guard { admin: false, auth: false, ability: None, redirect: None, permissions: &[], middleware: &[], rate: None };
    /// With a password in it, which not even the developer is shown.
    const WHY: &str = "no answer from redis://app:S3cr/et@1@cache.test in src/boot.rs";

    /// Studio names the app's files as they are in the project, also in a program that was built and runs elsewhere.
    #[test]
    #[cfg(unix)]
    fn files_by_their_own_names() {
        for (file, name) in [("/shop/app/boot.rs", "app/boot.rs"), ("/shop/app/more/teas.rs", "app/more/teas.rs"), ("/home/ann/shop/app/boot.rs", "app/boot.rs"), ("/home/ann/shop/app/teas.rs", "teas.rs"), ("src/file3.rs", "src/file3.rs")] {
            assert_eq!(own_name(file, Path::new("/shop"), Some("app/boot.rs")), name);
        }
        assert_eq!(own_name("/home/ann/shop/setup.rs", Path::new("/shop"), None), "setup.rs");
    }

    fn fine() -> Result<Node, Response> {
        Ok(Node::Text("fine".into()))
    }

    const fn at(path: &'static str, name: &'static str, render: Render) -> Page {
        Page { method: "GET", path, name, file: "ui/pages/index.lynrs", render, guard: OPEN, layouts: &[] }
    }

    static SPEC: Spec = Spec {
        pages: &[
            at("/panics", "Panics", |_| panic!("{WHY}")),
            at("/fails", "Fails", |_| rt::page_result(Err(RpcError::internal(WHY)))),
            at("/closed", "Closed", |_| rt::page_result(Err(RpcError { user_facing: false, ..RpcError::new(503, WHY) }))),
            at("/leaves", "Leaves", |_| {
                rt::Page::redirect("https://other.example/?at=redis://app:S3cr/et@1@cache.test");
                fine()
            }),
            Page { layouts: &[0], ..at("/inside", "Inside", |_| fine()) },
            Page { layouts: &[1], ..at("/within", "Within", |_| fine()) },
            Page { guard: Guard { middleware: &["breaks"], ..OPEN }, ..at("/behind", "Behind", |_| fine()) },
            at("/gone", "Gone", |_| rt::page_result(Err(RpcError::new(410, "Gone since May")))),
            at("/fine", "Fine", |_| fine()),
            Page { guard: Guard { rate: Some((2, 60, "")), ..OPEN }, ..at("/limited", "Limited", |_| fine()) },
        ],
        endpoints: &[
            Endpoint { method: "GET", path: "/api/breaks", name: "breaks", file: "ui/api/x.lynrs", call: |_| panic!("{WHY}"), guard: OPEN },
            Endpoint { method: "GET", path: "/api/fails", name: "fails", file: "ui/api/x.lynrs", call: |_| rt::tried(Err::<Response, _>(RpcError::internal(WHY))), guard: OPEN },
            Endpoint { method: "GET", path: "/api/refuses", name: "refuses", file: "ui/api/x.lynrs", call: |_| rt::tried(Err::<Response, _>(RpcError::with_data(409, "Taken", object(vec![("left", Json::from(2))])))), guard: OPEN },
        ],
        rpcs: &[
            Rpc { name: "panics", file: "ui/pages/index.lynrs", params: &[], call: |_, _| panic!("{WHY}"), service: "", guard: OPEN },
            Rpc { name: "fails", file: "ui/pages/index.lynrs", params: &[], call: |_, _| rt::reply_result(Err::<i64, _>(std::io::Error::other(WHY))), service: "", guard: OPEN },
            Rpc { name: "refuses", file: "ui/pages/index.lynrs", params: &[], call: |_, _| rt::reply_result(Err::<i64, _>("Take another name")), service: "", guard: OPEN },
        ],
        admin: &[],
        permissions: &[],
        grants: &[],
        channels: &[],
        layouts: &[
            Layout { name: "Outer", file: "ui/pages/layout.lynrs", render: |_| panic!("{WHY}") },
            Layout { name: "Inner", file: "ui/pages/layout.lynrs", render: |_| rt::page_result(Err(RpcError::internal(WHY))) },
        ],
        not_found: Some(|_| panic!("{WHY}")),
        outer: &[],
        setup: Some(|s| {
            s.middleware("breaks", |_, _| panic!("{WHY}"));
            Ok(())
        }),
        sources: &[],
    };

    /// A visitor: the address that connects, and headers.
    type Who = (&'static str, &'static [(&'static str, &'static str)]);

    const HERE: &[Who] = &[
        ("127.0.0.1", &[("Host", "localhost:8080")]),
        ("::1", &[("Host", "localhost:8080"), ("X-Forwarded-For", "127.0.0.1"), ("Sec-Fetch-Site", "same-origin")]),
        ("127.0.0.1", &[("Host", "my-app.test")]), // (in LYN_STUDIO_HOSTS)
        // A sign-in that comes back from its provider
        ("127.0.0.1", &[("Host", "localhost:8080"), ("Sec-Fetch-Site", "cross-site"), ("Sec-Fetch-Mode", "navigate")]),
    ];
    const ELSEWHERE: &[Who] = &[
        ("192.0.2.7", &[("Host", "localhost:8080")]),
        ("127.0.0.1", &[("Host", "localhost:8080"), ("X-Forwarded-For", "192.0.2.7")]),
        ("127.0.0.1", &[("Host", "localhost:8080"), ("Fly-Client-IP", "192.0.2.7")]),
        ("127.0.0.1", &[("Host", "other.example")]), // (its name leads here)
        ("127.0.0.1", &[("Host", "localhost:8080"), ("Sec-Fetch-Site", "cross-site"), ("Sec-Fetch-Mode", "no-cors")]),
        // (a form of another site)
        ("127.0.0.1", &[("Host", "localhost:8080"), ("Origin", "https://other.example"), ("Sec-Fetch-Site", "cross-site"), ("Sec-Fetch-Mode", "navigate")]),
    ];

    fn ask(app: &App, (peer, headers): Who, method: &str, path: &str, body: &str) -> Response {
        let mut r = Request::new(method, path);
        r.remote_addr = peer.into();
        for (k, v) in headers {
            r.set_header(k, *v);
        }
        if method == "POST" {
            r.set_header("Content-Type", "application/json");
            r.set_header("X-Lyn-Rpc", "1");
            r.set_header("Authorization", "Bearer 0123456789abcdef"); // (so that it counts wherever it comes from)
            r.body = body.into();
        }
        app.handle(&mut r)
    }

    /// Whoever has one IPv6 address has a whole network of them, and is one visitor.
    #[test]
    fn limits_count_visitors() {
        let dir = Temp::new("lyn limits");
        std::fs::write(dir.join("lyn.json"), "{}").unwrap();
        std::fs::write(dir.join(".env"), "APP_ENV=development\n").unwrap();
        let app = build(&SPEC, &dir, false, None, "").unwrap().0;
        let from = |peers: &[&'static str]| -> Vec<u16> { peers.iter().map(|p| ask(&app, (*p, &[("Host", "localhost:8080")]), "GET", "/limited", "").status).collect() };
        assert_eq!(from(&["192.0.2.1", "192.0.2.1", "::ffff:192.0.2.1", "192.0.2.2"]), [200, 200, 429, 200]);
        assert_eq!(from(&["2001:db8::1", "2001:db8::2", "2001:db8::ffff:1", "2001:db8:0:1::1"]), [200, 200, 429, 200]);
    }

    /// A visitor who is signed in asks for something that needs nothing of the database: in production, all that is asked is
    /// who they are, as the app says it, and nothing is kept for Studio.
    #[test]
    #[cfg(feature = "sqlite")]
    fn a_request_asks_only_what_it_needs() {
        use crate::db::sqlite::{is_watched, take_asked};

        const WHO: &str = "SELECT id FROM people WHERE cookie = ?";
        const ROLES: &str = "PRAGMA data_version";
        const fn comp(name: &'static str, helpers: &'static [&'static str]) -> crate::native::rt::Comp {
            crate::native::rt::Comp { name, js: "window.__lyn;", helpers, features: 0, asks: &[], send: |_| {} }
        }
        static COUNTER: crate::native::rt::Comp = comp("Counter", &[]);
        static BUTTON: crate::native::rt::Comp = comp("Button", &["is_allowed"]);
        fn with(c: &'static crate::native::rt::Comp) -> Result<Node, Response> {
            super::HERE.with(|h| h.borrow_mut().islands.push(c));
            fine()
        }
        fn asking() -> Result<Node, Response> {
            Ok(Node::Text([rt::is_allowed("tea.pour"), rt::is_allowed("tea.spill")].map(|b| b.to_string()).join(" ").into()))
        }
        static IDLE: Spec = Spec {
            pages: &[
                at("/plain", "Plain", |_| fine()),
                Page { layouts: &[0], ..at("/within", "Within", |_| fine()) },
                at("/counter", "CounterPage", |_| with(&COUNTER)),
                at("/button", "ButtonPage", |_| with(&BUTTON)),
                at("/asking", "Asking", |_| asking()),
                Page { layouts: &[1], ..at("/both", "Both", |_| with(&BUTTON)) },
                at("/watched", "Watched", |_| Ok(Node::Text(is_watched().to_string().into()))),
            ],
            endpoints: &[Endpoint { method: "GET", path: "/api/ping", name: "ping", file: "ui/api/x.lynrs", call: |_| Ok(Response::text(200, "pong")), guard: OPEN }],
            rpcs: &[Rpc { name: "add", file: "ui/pages/index.lynrs", params: &[], call: |_, _| rt::reply_result(Ok::<i64, RpcError>(3)), service: "", guard: OPEN }],
            layouts: &[
                Layout { name: "Outer", file: "ui/pages/layout.lynrs", render: |_| Ok(rt::slot()) },
                Layout { name: "Asks", file: "ui/pages/layout.lynrs", render: |_| asking() },
            ],
            not_found: None,
            setup: Some(|s| {
                let db = s.open_db()?;
                db.exec("CREATE TABLE IF NOT EXISTS people (id TEXT, cookie TEXT); DELETE FROM people; INSERT INTO people VALUES ('7', 'ann')")?;
                s.permissions.attach_db(db.clone())?;
                if s.permissions.role_by_slug("waiter").is_none() {
                    let waiter = s.permissions.create_role("Waiter", "waiter", "")?;
                    s.permissions.set_role_permissions(waiter.id, vec!["tea.pour".into()])?;
                    s.permissions.assign_role_to_user("7", waiter.id)?;
                }
                s.user(move |req| db.scalar_string(WHO, &[req.cookie("who")?.into()]).ok().flatten());
                Ok(())
            }),
            ..SPEC
        };

        let dir = Temp::new("lyn idle");
        std::fs::write(dir.join("lyn.json"), r#"{"database": "app.db"}"#).unwrap();
        let app_as = |env: &str| {
            std::fs::write(dir.join(".env"), format!("APP_KEY=0123456789abcdef0123456789abcdef\nAPP_ENV={env}\n")).unwrap();
            build(&IDLE, &dir, false, None, "").unwrap().0
        };
        const ANN: Who = ("192.0.2.7", &[("Host", "shop.example"), ("Cookie", "who=ann")]);
        const NOBODY: Who = ("192.0.2.7", &[("Host", "shop.example")]);
        let asked = |app: &App, who: Who, path: &str| {
            let get = || if path == "add" { ask(app, who, "POST", "/_lyn/rpc", r#"{"fn":"add"}"#) } else { ask(app, who, "GET", path, "") };
            get(); // (the first one may make something that stays)
            take_asked();
            let r = get();
            assert_eq!(r.status, 200, "{path}: {}", r.body_string());
            (take_asked(), r.body_string())
        };
        let live = app_as("production");
        for path in ["/plain", "/within", "/counter", "/api/ping", "add"] {
            let (sent, body) = asked(&live, ANN, path);
            assert_eq!(sent, [WHO], "{path}");
            assert!(!body.contains("lyn-permissions"), "{path}: {body}");
            assert_eq!(asked(&live, NOBODY, path).0, [""; 0], "{path}");
        }
        // Whatever of a page asks, the roles are looked at once
        for (path, tells, says) in [("/button", true, "fine"), ("/asking", false, "true false"), ("/both", true, "true false")] {
            let (sent, body) = asked(&live, ANN, path);
            assert_eq!(sent, [WHO, ROLES], "{path}");
            assert!(body.contains(says) && body.contains(r#"<meta name="lyn-permissions" content="[&quot;tea.pour&quot;]">"#) == tells, "{path}: {body}");
            let (sent, body) = asked(&live, NOBODY, path);
            assert!(sent.is_empty() && !body.contains("tea.pour") && body.contains(r#"<meta name="lyn-permissions" content="[]">"#) == tells, "{path}: {body}");
        }
        assert!(asked(&live, ANN, "/watched").1.contains("false"), "nobody reads what is kept");
        drop(live);
        assert!(asked(&app_as("development"), ANN, "/watched").1.contains("true"), "Studio shows it");
    }

    /// The plain page of a development server says where to look, and nothing of what went wrong.
    #[test]
    fn what_went_wrong_is_for_the_developer() {
        let dir = Temp::new("lyn errors é");
        std::fs::write(dir.join("lyn.json"), "{}").unwrap();
        let app_as = |env: &str| {
            std::fs::write(dir.join(".env"), format!("APP_KEY=0123456789abcdef0123456789abcdef\nLYN_STUDIO_HOSTS=my-app.test\n{env}\n")).unwrap();
            build(&SPEC, &dir, false, Some(dir.join("status.txt")), "").unwrap().0
        };
        let dev = app_as("APP_ENV=development");
        let pages = [("/panics", 500, "Panics panicked"), ("/fails", 500, "Fails failed"), ("/closed", 503, "Closed failed"), ("/inside", 500, "Outer panicked"), ("/within", 500, "Inner failed"), ("/behind", 500, "a middleware of Behind panicked"), ("/nowhere", 500, "NotFound panicked")];
        let plain = plain_error_page(false).body_string();
        assert!(plain.contains("<h1>Something went wrong</h1>") && plain.contains("in the terminal of the development server, and in a browser on the developer's own computer"));
        for who in HERE {
            for (path, status, title) in pages {
                let r = ask(&dev, *who, "GET", path, "");
                let page = r.body_string();
                assert_eq!(r.status, status, "{who:?} {path}");
                // (a page that is open shows the title over itself)
                assert!(page.contains(&format!("<title>{title}: no answer from redis://••••••••@cache.test in src/boot.rs</title>")), "{page}");
                assert!(page.contains(&format!("<h1>{title}</h1>")) && page.contains("no answer from redis://••••••••@cache.test in src/boot.rs") && !page.contains("S3cr"), "{who:?} {path}: {page}");
            }
            let r = ask(&dev, *who, "GET", "/leaves", "").body_string();
            assert!(r.contains("leaves this site: give a path (/...)") && !r.contains("S3cr"), "{r}");
            for f in ["panics", "fails"] {
                let r = ask(&dev, *who, "POST", "/_lyn/rpc", &format!(r#"{{"fn":"{f}"}}"#));
                let why = "no answer from redis://••••••••@cache.test in src/boot.rs";
                let says = if f == "panics" { format!("panics() panicked: {why}") } else { why.into() };
                assert_eq!((r.status, r.body_string()), (500, format!(r#"{{"ok":false,"status":500,"error":"{says}"}}"#)), "{who:?}");
            }
            let all = ask(&dev, *who, "POST", "/_lyn/rpc", r#"{"batch":[{"fn":"fails"},{"fn":"refuses"}]}"#).body_string();
            assert!(all.contains("redis://••••••••@cache.test") && all.contains("Take another name"), "{all}");
            for (path, says) in [("/api/breaks", "breaks() panicked: "), ("/api/fails", "")] {
                let r = ask(&dev, *who, "GET", path, "");
                assert_eq!((r.status, r.body_string()), (500, format!(r#"{{"error":"{says}no answer from redis://••••••••@cache.test in src/boot.rs"}}"#)), "{who:?}");
            }
        }
        for who in ELSEWHERE {
            for (path, status, _) in pages.into_iter().chain([("/leaves", 500, "")]) {
                let r = ask(&dev, *who, "GET", path, "");
                assert_eq!((r.status, r.body_string()), (status, plain.clone()), "{who:?} {path}");
            }
            for path in ["/api/breaks", "/api/fails"] {
                let r = ask(&dev, *who, "GET", path, "");
                assert_eq!((r.status, r.body_string().as_str()), (500, r#"{"error":"Internal Server Error"}"#), "{who:?} {path}");
            }
            for call in [r#"{"fn":"panics"}"#, r#"{"fn":"fails"}"#] {
                let r = ask(&dev, *who, "POST", "/_lyn/rpc", call);
                assert_eq!((r.status, r.body_string().as_str()), (500, r#"{"ok":false,"status":500,"error":"Internal Server Error"}"#), "{who:?}");
            }
            let all = ask(&dev, *who, "POST", "/_lyn/rpc", r#"{"batch":[{"fn":"fails"},{"fn":"refuses"}]}"#).body_string();
            assert_eq!(all, r#"{"ok":true,"results":[{"ok":false,"status":500,"error":"Internal Server Error"},{"ok":false,"status":422,"error":"Take another name"}]}"#);
        }
        // What the app says to its visitors is for all of them
        for who in HERE.iter().chain(ELSEWHERE) {
            let r = ask(&dev, *who, "GET", "/gone", "");
            assert!(r.status == 410 && r.body_string().contains("Gone since May"), "{who:?}");
            let r = ask(&dev, *who, "GET", "/api/refuses", "");
            assert_eq!((r.status, r.body_string().as_str()), (409, r#"{"error":"Taken","data":{"left":2}}"#), "{who:?}");
            assert_eq!(ask(&dev, *who, "GET", "/fine", "").status, 200);
        }

        // While the code doesn't build, its lines are for the developer too
        std::fs::write(dir.join("status.txt"), "error\nui/pages/index.lynrs:11: error[E0425]: cannot find value `zero`\n11 |     let x = zero; // redis://app:S3cr/et@1@cache.test\n").unwrap();
        for (path, status) in [("/fine", 500), ("/nowhere", 500)] {
            for who in HERE {
                let r = ask(&dev, *who, "GET", path, "");
                let page = r.body_string();
                assert!(r.status == status && page.contains("The app doesn't build") && page.contains("ui/pages/index.lynrs:11: error[E0425]: cannot find value `zero`\n11 |     let x = zero; // redis://••••••••@cache.test"), "{path} {}: {page}", r.status);
            }
            for who in ELSEWHERE {
                let r = ask(&dev, *who, "GET", path, "");
                assert_eq!((r.status, r.body_string(), r.header("Cache-Control")), (status, plain.clone(), Some("no-store")), "{who:?}");
            }
        }
        std::fs::remove_file(dir.join("status.txt")).unwrap();

        // Production tells nobody, and doesn't say where to look
        let live = app_as("APP_ENV=production");
        for who in HERE.iter().chain(ELSEWHERE) {
            for (path, status, _) in pages {
                let r = ask(&live, *who, "GET", path, "");
                let page = r.body_string();
                assert!(r.status == status && page.contains("Internal Server Error") && !["terminal", "panicked", "failed", "redis", "boot.rs"].iter().any(|w| page.contains(w)), "{who:?} {path}: {page}");
            }
            assert_eq!(ask(&live, *who, "POST", "/_lyn/rpc", r#"{"fn":"fails"}"#).body_string(), r#"{"ok":false,"status":500,"error":"Internal Server Error"}"#);
        }
    }
}
