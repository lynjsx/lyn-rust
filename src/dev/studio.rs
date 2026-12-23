//! Lyn Studio (`/_lyn/studio`): the page that every port of Lyn shares, and the API it asks. lyn-php's
//! `docs/studio-api.md` says what each action gets and gives.
//!
//! It is only there in development, for requests of this computer (`http::security::dev_request_refusal`). What changes
//! something needs a POST with `X-Lyn-Studio: 1` from Studio's own page. What fetches code from elsewhere needs the header
//! too: an `<img>` of any page can send a GET. A demo runs that code, in a frame of Studio alone.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::people::{self, People};
use super::profiler::{clock, Profiler};
use super::activity::{is_keeping, ActivityStore};
use super::taskruns::TaskRuns;
use super::{demo, mask, port, sqlguard};
use crate::auth::permissions::Permissions;
use crate::cache::Cache;
use crate::compiler::{CompiledProject, LynConfig, source_file};
use crate::config::Env;
use crate::db::{Connection, Migrator};
use crate::http::app::App;
use crate::http::fields::{Fields, Wrong};
use crate::http::middleware::now_unix;
use crate::http::request::Request;
use crate::http::response::Response;
use crate::http::security::{is_dev_request_allowed_as, is_own_origin, passed_on_by};
use crate::json::Json;
use crate::live::LiveHub;
use crate::queue::{JobRecord, Queue};
use crate::service::Split;
use crate::sync::Held;
use crate::ui::remote::{RemoteRegistry, DEFAULT_BRANCH, DEFAULT_REPO};
use crate::ui::{CrudOptions, UiKit};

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
    /// Its attributes as the app writes them: `#[auth("admin")]`
    pub guards: Vec<String>,
    /// Anyone may ask
    pub open: bool,
    /// Of a page: the layouts around it, the outermost first
    pub layouts: Vec<String>,
}

/// Lyn Studio, for one app.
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
    /// The cache that Studio lists; without one, the one that the app made last
    pub cache: Option<Cache>,
    pub people: People,
    pub permissions: Option<Permissions>,
    pub remote: RemoteRegistry,
    pub(crate) split: Option<Arc<Split>>,
    /// What `s.middleware_everywhere()` got
    pub(crate) everywhere: Vec<String>,
    /// The database of lyn.json, when the app's setup opens none
    found: Arc<Mutex<Option<Connection>>>,
    /// What Studio keeps itself: the last mails and runs
    pub(crate) activity: ActivityStore,
    /// The app's scheduled tasks
    pub(crate) runs: Option<TaskRuns>,
    /// How long a statement of the SQL runner may take
    pub(crate) patience: std::time::Duration,
    /// One demo at a time: each is a build
    building: Arc<Mutex<()>>,
    /// One change of the project's files or tables at a time, so that a second click finds what the first one did
    changing: Arc<Mutex<()>>,
}

/// What an action answers when it can't: the status, and the text.
struct Refused(u16, String);

impl From<String> for Refused {
    fn from(e: String) -> Self {
        Refused(500, e)
    }
}

impl From<Wrong> for Refused {
    fn from(Wrong(status, message): Wrong) -> Self {
        Refused(status, message)
    }
}

type Answer = Result<Response, Refused>;

fn no(status: u16, message: impl Into<String>) -> Refused {
    Refused(status, message.into())
}

fn ok<const N: usize>(pairs: [(&str, Json); N]) -> Answer {
    answer(Json::from_pairs(pairs))
}

fn answer(all: Json) -> Answer {
    Ok(Response::json(200, &all.for_a_page()))
}

fn error(status: u16, message: impl Into<String>) -> Response {
    Response::json(status, &Json::from_pairs([("error", Json::from(message.into()))]))
}

fn millis(since: Instant) -> Json {
    Json::Float((since.elapsed().as_secs_f64() * 100_000.0).round() / 100.0)
}

const NO_DB: &str = "Database is not connected";
/// The one connection there is, by name: where an app can have several, `connection` says which
const DEFAULT: &str = "default";
/// What changes something: a POST of Studio's page
const CHANGES: [&str; 20] = [
    "impersonation/start", "impersonation/stop", "env/reveal", "db/query", "migrations/run", "migrations/rollback", "queue/work", "queue/retry", "queue/forget",
    "live/send", "schedules/run", "mail/clear", "cache/forget", "cache/flush", "profiler/clear", "ui/remote/install", "ui/add", "ui/crud", "ui/export", "ui/install",
];

impl Studio {
    pub fn new(app: Arc<App>, profiler: Profiler, project_dir: impl Into<PathBuf>, env: Env) -> Self {
        let production = app.production;
        let dir: PathBuf = project_dir.into();
        let cache = dir.join(LynConfig::load(&dir).cache);
        let (remote, activity) = (RemoteRegistry::new(&cache), ActivityStore::new(&cache));
        mask::know(&env);
        Self {
            app, profiler, project_dir: dir, env, db: None, queue: None, live: None, functions: Vec::new(), production, cache: None, people: People::default(), permissions: None, remote, split: None,
            everywhere: Vec::new(), found: Arc::default(), activity, runs: None, patience: crate::db::sqlite::PATIENCE, building: Arc::default(), changing: Arc::default(),
        }
    }

    pub fn handle_http(&self, req: &Request) -> Response {
        // H-01 & H-02: Never available in production; always require local non-proxied same-site request
        if self.production || self.app.production || !is_dev_request_allowed_as(req, &self.app.studio_hosts) {
            return error(403, format!("Lyn Studio is restricted to localhost in development mode{}", passed_on_by(req)));
        }
        if !is_own_origin(req) {
            return error(403, "Cross-origin requests to Lyn Studio are not allowed");
        }
        let sub = req.path.strip_prefix("/_lyn/studio").unwrap_or("");
        if sub.is_empty() || sub == "/" {
            let mut res = Response::html(200, port::studio_page());
            for (name, value) in [("Cache-Control", "no-store"), ("X-Content-Type-Options", "nosniff"), ("X-Frame-Options", "DENY"), ("Referrer-Policy", "no-referrer")] {
                let _ = res.set_header(name, value);
            }
            return res;
        }
        let Some(action) = sub.strip_prefix("/api/") else {
            return Response::text(404, "Not Found");
        };
        // (whoever looks at Studio wants to see what happens from now on)
        if is_keeping() {
            self.activity.renew();
        }
        let mut res = self.action(action, req).unwrap_or_else(|Refused(status, message)| {
            let message = mask::message(&message);
            if action == "ui/remote/demo" { Response::text(status, message) } else { error(status, message) }
        });
        if action == "ui/remote/demo" {
            for (name, value) in demo::HEADERS {
                let _ = res.set_header(name, value);
            }
        }
        if res.header("Cache-Control").is_none() {
            let _ = res.set_header("Cache-Control", "no-store");
        }
        res
    }

    fn action(&self, action: &str, req: &Request) -> Answer {
        if CHANGES.contains(&action) {
            if req.method != "POST" {
                let mut r = error(405, "Method Not Allowed");
                let _ = r.set_header("Allow", "POST");
                return Ok(r);
            }
            studio_call(req)?;
            return self.change(action, req, &Fields::of(req)?);
        }
        match action {
            "overview" => self.overview(),
            "routes" => self.routes(),
            "graph" => answer(crate::native::graph::graph(&self.project_dir)),
            "services" => self.services(),
            "middlewares" => self.middlewares(),
            "impersonation" => self.who(req, self.acting(req)),
            "db/tables" => {
                connection(req.query_param(CONNECTION))?;
                self.db_tables()
            }
            "db/rows" => {
                connection(req.query_param(CONNECTION))?;
                self.db_rows(req)
            }
            "migrations" => {
                connection(req.query_param(CONNECTION))?;
                self.migrations()
            }
            "queue" => self.jobs(),
            "cache" => self.cached(),
            "profiler" => ok([("entries", Json::Array(self.profiler.entries()))]),
            "ui/catalog" => self.ui_catalog(),
            "ui/remote" => {
                studio_call(req)?;
                self.ui_remote(req)
            }
            "ui/remote/preview" => {
                studio_call(req)?;
                self.ui_remote_preview(req)
            }
            "ui/remote/demo" => {
                if req.header("sec-fetch-site").map(|s| s.trim().to_ascii_lowercase()).as_deref() != Some("same-origin") {
                    return Err(no(403, "Lyn Studio only shows this page inside Studio itself (it needs a browser that sends Sec-Fetch-Site: same-origin)."));
                }
                self.ui_remote_demo(req)
            }
            "diagnostics" => self.diagnostics(),
            "schedules" => self.schedules(),
            // (what the app sent to people: only Studio's page gets it)
            "live" | "mail" | "mail/message" => {
                studio_call(req)?;
                match action {
                    "live" => self.live_hub(),
                    "mail" => self.mails(),
                    _ => self.mail(req),
                }
            }
            _ => Err(no(404, "Unknown studio endpoint")),
        }
    }

    fn change(&self, action: &str, req: &Request, body: &Fields) -> Answer {
        if matches!(action, "db/query" | "migrations/run" | "migrations/rollback") {
            connection(Some(&body.raw(CONNECTION)?))?;
        }
        let _one = (action.starts_with("ui/") || action.starts_with("migrations/")).then(|| self.changing.lock().held());
        match action {
            "impersonation/start" => self.impersonate(req, body),
            "impersonation/stop" => self.stop_impersonating(req),
            // A secret's full value: a POST from Studio's own page only, so no other site can read it
            "env/reveal" => {
                let key = body.raw("key")?;
                let value = self.env.get_local(&key).filter(|_| !key.is_empty()).ok_or_else(|| no(404, "Unknown .env variable"))?;
                ok([("key", Json::from(key)), ("value", Json::from(value))])
            }
            "db/query" => self.db_query(body),
            "migrations/run" => self.migrate("applied", Migrator::migrate),
            "migrations/rollback" => self.migrate("rolledBack", Migrator::rollback),
            "queue/work" | "queue/retry" | "queue/forget" => self.queue_do(action, body),
            "live/send" => self.live_send(body),
            "schedules/run" => self.run_task(body),
            "mail/clear" => self.clear_mails(),
            "cache/forget" => {
                let key = Some(body.raw("key")?).filter(|k| !k.is_empty()).ok_or_else(|| no(422, "Missing key"))?;
                self.the_cache().ok_or_else(|| no(404, "The app has no cache"))?.forget(&key)?;
                ok([("ok", Json::Bool(true))])
            }
            "cache/flush" => {
                self.the_cache().ok_or_else(|| no(404, "The app has no cache"))?.flush()?;
                ok([("ok", Json::Bool(true))])
            }
            "profiler/clear" => {
                self.profiler.clear();
                ok([("ok", Json::Bool(true))])
            }
            "ui/remote/install" => self.ui_remote_install(body),
            "ui/add" => {
                let (name, force) = (body.text("name")?, body.flag("force")?);
                if name.is_empty() {
                    return Err(no(400, "Component name is required"));
                }
                self.installed(UiKit::add_to_project(&self.project_dir, &name, force).map_err(mistake)?)
            }
            "ui/crud" => self.ui_crud(body),
            "ui/export" => self.ui_export(body),
            _ => {
                let (bundle, force) = (body.text("bundle")?, body.flag("force")?);
                if bundle.is_empty() {
                    return Err(no(400, "Paste a .lyn-ui.json bundle to install"));
                }
                self.installed(UiKit::install_text(&self.project_dir, &bundle, force).map_err(mistake)?)
            }
        }
    }

    // --- Overview, routes, middlewares ---------------------------------------------------------------------------------

    fn overview(&self) -> Answer {
        let start = Instant::now();
        let config = LynConfig::load(&self.project_dir);
        let project = self.scan(&config);
        let refresh = millis(start);
        let count = |k: &str| Json::from(self.functions.iter().filter(|f| f.kind == k).count());
        let seen = self.profiler.entries();
        let failed = seen.iter().filter(|e| e.get("status").and_then(Json::as_i64).is_some_and(|s| s >= 500) || !e.get("error").is_none_or(Json::is_null)).count();
        // (one that can't be reached is said to be, and changes nothing else: this is what the page starts with)
        let tables = self.db().and_then(|db| db.map(|d| d.list_tables().map_err(Refused::from)).transpose());
        let (driver, tables) = (!matches!(tables, Ok(None)), tables.ok().flatten());
        let compiled = std::fs::read_to_string(compile_file(&self.project_dir, &config)).ok().and_then(|t| Json::parse(&t).ok());
        let last = compiled.unwrap_or_else(|| compile_json(start.elapsed().as_secs_f64() * 1000.0, project.files.len(), project.files.len()));
        let env = self.env.partly_masked().into_iter().map(|(k, v, masked)| Json::from_pairs([("key", Json::from(k)), ("value", Json::from(v)), ("masked", Json::Bool(masked))]));
        let components = project.files.iter().flat_map(|f| &f.funcs).filter(|f| f.is_component()).count();
        let interactive = project.scripts.len();
        ok([
            ("root", Json::from(self.project_dir.canonicalize().unwrap_or_else(|_| self.project_dir.clone()).to_string_lossy().into_owned())),
            ("navigation", Json::from(config.navigation.as_str())),
            ("filesCount", Json::from(project.files.len())),
            ("componentsCount", Json::from(components)),
            ("interactiveComponentsCount", Json::from(interactive)),
            ("staticComponentsCount", Json::from(components.saturating_sub(interactive))),
            ("pagesCount", count("page")),
            ("endpointsCount", count("endpoint")),
            ("serverFunctionsCount", count("rpc")),
            ("dbConnected", Json::Bool(tables.is_some())),
            ("dbDriver", if driver { Json::from("sqlite") } else { Json::Null }),
            ("tablesCount", Json::from(tables.map_or(0, |t| t.len()))),
            ("recentRequests", Json::from(seen.len())),
            ("recentErrors", Json::from(failed)),
            ("lastCompile", last),
            ("refreshMs", refresh),
            ("env", Json::Array(env.collect())),
            ("framework", port::framework(config.extension)),
            ("features", port::features(&self.features())),
            ("text", port::studio_text()),
        ])
    }

    /// The sections that this app has.
    fn features(&self) -> Vec<&'static str> {
        port::STUDIO_FEATURES.into_iter().filter(|f| match *f {
            "activity.live" => self.live.is_some(),
            "activity.schedules" => self.runs.is_some(),
            _ => true,
        }).collect()
    }

    /// The app's sources, as `lynrs` reads them now.
    fn scan(&self, config: &LynConfig) -> crate::native::codegen::App {
        crate::native::codegen::translate(crate::native::run::sources(&self.project_dir, config), &crate::native::run::pages_dir(config))
    }

    /// What the sources say about each function, by its file and name: the server only knows their names.
    fn details(&self) -> BTreeMap<(String, String), Json> {
        let app = self.scan(&LynConfig::load(&self.project_dir));
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let mut callers: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for f in &app.files {
            for func in f.funcs.iter().filter(|x| x.returns_markup()) {
                let body = &f.source[func.body.start.min(f.source.len())..func.body.end.min(f.source.len())];
                let mut seen: Vec<&str> = body.split(|c: char| !word(c)).collect();
                seen.sort_unstable();
                seen.dedup();
                for name in seen {
                    callers.entry(name).or_default().push(func.name.clone());
                }
            }
        }
        let mut out = BTreeMap::new();
        for f in &app.files {
            for func in &f.funcs {
                let own: Vec<_> = func.params.iter().filter(|p| !crate::native::items::is_request(&p.ty)).collect();
                let params = own.iter().map(|p| {
                    Json::from_pairs([("name", Json::from(p.name.as_str())), ("type", Json::from(p.ty.as_str())), ("optional", Json::Bool(crate::native::ty::generic(p.ty.trim()).0.trim() == "Option"))])
                });
                let ret = if func.ret.trim().is_empty() { String::new() } else { format!(" -> {}", func.ret.trim()) };
                let signature = format!("{}({}){}", func.name, own.iter().map(|p| format!("{}: {}", p.name, p.ty)).collect::<Vec<_>>().join(", "), ret);
                out.insert((f.path.clone(), func.name.clone()), Json::from_pairs([
                    ("line", Json::from(crate::native::emit::line_of(&f.source, func.at))),
                    ("params", Json::Array(params.collect())),
                    ("signature", Json::from(signature)),
                    ("callers", Json::from(callers.get(func.name.as_str()).cloned().unwrap_or_default())),
                ]));
            }
        }
        out
    }

    fn routes(&self) -> Answer {
        let details = self.details();
        let list = |kind: &str| self.functions.iter().filter(|f| f.kind == kind).cloned().collect::<Vec<_>>();
        let of = |f: &Function, key: &str| details.get(&(f.file.clone(), f.name.clone())).and_then(|d| d.get(key).cloned());
        let params = |f: &Function| of(f, "params").unwrap_or_else(|| {
            Json::Array(f.params.iter().map(|p| Json::from_pairs([("name", Json::from(p.as_str())), ("type", Json::from("")), ("optional", Json::Bool(false))])).collect())
        });
        let s = |t: &str| Json::from(t);
        let pages = list("page").iter().map(|f| Json::from_pairs([
            ("method", s(&f.method)), ("path", s(&f.path)), ("component", s(&f.name)), ("layouts", Json::from(f.layouts.clone())), ("attributes", Json::from(f.guards.clone())),
        ])).collect();
        let endpoints = list("endpoint").iter().map(|f| Json::from_pairs([
            ("method", s(&f.method)), ("path", s(&f.path)), ("function", s(&f.name)), ("params", params(f)), ("attributes", Json::from(f.guards.clone())),
        ])).collect();
        let functions = list("rpc").iter().map(|f| Json::from_pairs([
            ("function", s(&f.name)),
            ("path", s(&f.file)),
            ("line", of(f, "line").unwrap_or(Json::Int(0))),
            ("callers", of(f, "callers").unwrap_or_else(Json::array)),
            ("params", params(f)),
            ("signature", of(f, "signature").unwrap_or_else(|| Json::from(format!("{}({})", f.name, f.params.join(", "))))),
            ("attributes", Json::from(f.guards.clone())),
        ])).collect();
        ok([("pages", Json::Array(pages)), ("endpoints", Json::Array(endpoints)), ("serverFunctions", Json::Array(functions))])
    }

    /// The functions with `#[service]` that run in processes of their own.
    fn services(&self) -> Answer {
        let me = self.split.as_ref().and_then(|s| s.service()).unwrap_or("app").to_string();
        let mut services = Vec::new();
        if let Some(mesh) = self.split.as_ref().and_then(|s| s.mesh()) {
            for (name, urls) in mesh.services() {
                let of: Vec<String> = self.functions.iter().filter(|f| f.service == *name).map(|f| f.name.clone()).collect();
                let urls: Vec<String> = urls.iter().map(|u| format!("{}/_lyn/rpc", u)).collect();
                services.push(Json::from_pairs([
                    ("name", Json::from(name.as_str())),
                    ("url", urls.first().map_or(Json::Null, |u| Json::from(u.as_str()))),
                    ("replicas", Json::from(urls.len())),
                    // (another copy gets the call when one doesn't)
                    ("retries", Json::from(urls.len().saturating_sub(1))),
                    ("urls", Json::from(urls)),
                    ("prefixes", Json::from(of)),
                    ("timeoutSeconds", Json::Int(mesh.timeout_secs() as i64)),
                    ("signed", Json::Bool(true)),
                ]));
            }
        }
        ok([("self", Json::from(me)), ("services", Json::Array(services))])
    }

    fn middlewares(&self) -> Answer {
        let mut global = self.app.pipeline.names();
        if self.app.security_headers.is_some() {
            global.insert(0, "SecurityHeaders".into());
        }
        if self.app.cors.is_some() {
            global.push("Cors".into());
        }
        global.extend(self.everywhere.iter().cloned());
        let routes = self.functions.iter().filter(|f| f.kind != "admin").map(|f| {
            let rpc = f.kind == "rpc";
            let guarded = |g: &String| ["#[auth", "#[permission", "#[admin"].iter().any(|a| g.starts_with(a));
            Json::from_pairs([
                ("kind", Json::from(f.kind)),
                ("method", Json::from(if rpc { "RPC" } else { f.method.as_str() })),
                ("target", Json::from(if rpc { format!("{}()", f.name) } else { f.path.clone() })),
                ("symbol", Json::from(f.name.as_str())),
                ("middlewares", Json::from(f.guards.clone())),
                ("protected", Json::Bool(f.guards.iter().any(guarded))),
            ])
        });
        ok([("global", Json::from(global)), ("builtin", port::builtin_middlewares()), ("routes", Json::Array(routes.collect()))])
    }

    // --- Acting as an account ------------------------------------------------------------------------------------------

    fn acting(&self, req: &Request) -> Option<String> {
        self.app.acting_as(req)
    }

    /// `current`: the account that is acted as.
    fn who(&self, req: &Request, current: Option<String>) -> Answer {
        let accounts = self.people.accounts(50).iter().map(people::Person::to_json).collect();
        let mut out = self.identity(req, current);
        out.insert("accounts", Json::Array(accounts));
        answer(out)
    }

    fn identity(&self, req: &Request, current: Option<String>) -> Json {
        let person = |id: &str| self.people.find(id).unwrap_or_else(|| people::Person { id: id.into(), ..Default::default() }).to_json();
        // Whoever the request would be from otherwise; and an app that has somebody act as another in its own session
        let mut own = req.clone();
        own.acting_as = None;
        let session = self.people.auth.as_ref().and_then(|a| a.session(&own)).and_then(|s| Some((s.impersonator_id?, s.user_id?)));
        let me = self.app.user_of(&own);
        let (user, by) = match (&current, session) {
            (Some(id), _) => (Some(id.clone()), Some(me)),
            (None, Some((by, id))) => (Some(id), Some(Some(by))),
            (None, None) => (me, None),
        };
        Json::from_pairs([
            ("currentUser", user.map_or(Json::Null, |id| person(&id))),
            ("isImpersonating", Json::Bool(by.is_some())),
            ("impersonatorId", by.flatten().map_or(Json::Null, Json::from)),
        ])
    }

    fn impersonate(&self, req: &Request, body: &Fields) -> Answer {
        let id = body.id("id")?.map(|s| s.trim().to_string()).unwrap_or_default();
        let email = body.text("email")?;
        if id.is_empty() && email.is_empty() {
            return Err(no(400, "Specify an account id or email to impersonate"));
        }
        let found = if id.is_empty() {
            self.people.list(usize::MAX).map(|all| all.into_iter().find(|p| p.email.eq_ignore_ascii_case(&email)))
        } else {
            self.people.look_up(&id)
        };
        let found = found.map_err(|e| {
            crate::sync::say_now_and_then(&format!("Studio: the app's accounts can't be read: {}", mask::message(&e)));
            no(503, crate::admin::CLOSED)
        })?;
        let target = match found {
            Some(p) => p.id,
            // (an app that doesn't list its accounts knows what the id is)
            None if !id.is_empty() && !self.people.known() && id.len() <= 200 && !id.chars().any(char::is_control) => id,
            None => return Err(no(404, format!("There is no account {:?}", if id.is_empty() { &email } else { &id }))),
        };
        self.now_as(req, Some(target))
    }

    /// Ends acting as an account. Whoever does not act as one is signed out, as the button says.
    fn stop_impersonating(&self, req: &Request) -> Answer {
        if self.acting(req).is_none() {
            if let Some(a) = &self.people.auth {
                let mut own = req.clone();
                own.acting_as = None;
                if !a.stop_impersonating(&own) && a.session(&own).is_some() {
                    let mut after = Request::new("GET", "/");
                    after.remote_addr = req.remote_addr.clone();
                    let mut out = self.identity(&after, None);
                    out.insert("ok", Json::Bool(true));
                    let mut res = Response::json(200, &out);
                    a.logout(&own, &mut res);
                    return Ok(res);
                }
            }
        }
        self.now_as(req, None)
    }

    fn now_as(&self, req: &Request, id: Option<String>) -> Answer {
        let key = self.app.studio_key.as_ref().ok_or_else(|| no(409, "This app decides itself who is signed in: its setup says who a user is with s.user(...), and Studio can then act as one"))?;
        let mut out = self.identity(req, id.clone());
        out.insert("ok", Json::Bool(true));
        let mut res = Response::json(200, &out);
        people::act_as(key, id.as_deref(), req.is_https, &mut res);
        Ok(res)
    }

    // --- Database ------------------------------------------------------------------------------------------------------

    /// The app's database: the one its setup opened, or else the file that lyn.json names, once it is there.
    /// One that can't be opened is tried again each time.
    fn db(&self) -> Result<Option<Connection>, Refused> {
        if self.db.is_some() {
            return Ok(self.db.clone());
        }
        let mut found = self.found.lock().held();
        if found.is_none() {
            let path = crate::native::rt::serve::database_path(&self.project_dir, &self.env)?;
            if path.is_file() {
                let db = Connection::open_sqlite(&path.to_string_lossy(), true)?;
                db.list_tables()?; // (SQLite reads the file only now)
                *found = Some(db);
            }
        }
        Ok(found.clone())
    }

    fn need_db(&self) -> Result<Connection, Refused> {
        self.db()?.ok_or_else(|| no(400, NO_DB))
    }

    fn db_tables(&self) -> Answer {
        let Some(db) = self.db()?.map(aside) else {
            return ok([("connected", Json::Bool(false)), ("tables", Json::array())]);
        };
        let mut tables = Vec::new();
        for t in db.list_tables()? {
            // (one that can't be read, such as one of a module that isn't there, says so and leaves the others)
            let seen = db.columns(&t).and_then(|c| Ok((c, db.scalar_int(&format!("SELECT COUNT(*) FROM {}", quoted(&t)), &[])?)));
            let mut table = Json::from_pairs([("name", Json::from(t))]);
            match seen {
                Ok((columns, rows)) => {
                    table.insert("rows", Json::Int(rows));
                    table.insert("columns", Json::Array(columns));
                }
                Err(e) => {
                    table.insert("rows", Json::Null);
                    table.insert("columns", Json::array());
                    table.insert("error", Json::from(mask::message(&e)));
                }
            }
            tables.push(table);
        }
        ok([("connected", Json::Bool(true)), ("driver", Json::from("sqlite")), ("tables", Json::Array(tables))])
    }

    fn db_rows(&self, req: &Request) -> Answer {
        let db = aside(self.need_db()?);
        let table = req.query_param("table").unwrap_or("");
        if !db.list_tables()?.iter().any(|t| t == table) {
            return Err(no(404, "Unknown table"));
        }
        let number = |k: &str, or: i64| req.query_param(k).map_or(or, |v| v.parse().unwrap_or(0)).max(1);
        let (page, per) = (number("page", 1).min(1_000_000_000), number("perPage", 25).min(100));
        let (rows, _) = db.query_json(&format!("SELECT * FROM {} LIMIT {} OFFSET {}", quoted(table), per, (page - 1) * per), &[], per as usize, true)?;
        let total = db.scalar_int(&format!("SELECT COUNT(*) FROM {}", quoted(table)), &[])?;
        let last = ((total + per - 1) / per).max(1);
        ok([
            ("items", Json::Array(rows)),
            ("total", Json::Int(total)),
            ("page", Json::Int(page)),
            ("perPage", Json::Int(per)),
            ("lastPage", Json::Int(last)),
            ("hasMore", Json::Bool(page < last)),
            ("columns", Json::Array(db.columns(table)?)),
        ])
    }

    fn db_query(&self, body: &Fields) -> Answer {
        let db = self.need_db()?;
        let (sql, writes) = (body.text("sql")?, body.flag("allowWrite")?);
        let sql = sql.as_str();
        if sql.is_empty() {
            return Err(no(400, "SQL query is required"));
        }
        let problem = sqlguard::problem(sql);
        if let Some(why) = problem.as_ref().filter(|_| !writes) {
            return Err(no(403, format!("Not run, because {}. To run it anyway, enable \"Allow write queries\"", why)));
        }
        let start = Instant::now();
        if problem.is_none() {
            let (rows, count) = aside(db).query_json_within(sql, &[], 200, true, Some(self.patience))?;
            return ok([("type", Json::from("select")), ("rows", Json::Array(rows)), ("count", Json::from(count)), ("durationMs", millis(start))]);
        }
        let affected = db.run_script(sql, self.patience)?;
        ok([("type", Json::from("statement")), ("affected", Json::from(affected)), ("durationMs", millis(start))])
    }

    fn migrator(&self) -> Result<(PathBuf, Migrator), String> {
        let dir = self.project_dir.join(LynConfig::load(&self.project_dir).migrations);
        // (no folder: no migrations yet)
        let m = if dir.is_dir() { Migrator::from_dir(&dir)? } else { Migrator::new() };
        Ok((dir, m))
    }

    fn states(&self, m: &Migrator, db: &Connection) -> Result<Json, String> {
        Ok(Json::Array(m.states(db)?.into_iter().map(|s| Json::from_pairs([
            ("migration", Json::from(s.name)),
            ("status", Json::from(if s.batch.is_some() { "ran" } else { "pending" })),
            ("batch", s.batch.map_or(Json::Null, Json::Int)),
            ("ran_at", s.ran_at.map_or(Json::Null, |t| Json::from(utc(t)))),
        ])).collect()))
    }

    fn migrations(&self) -> Answer {
        let Some(db) = self.db()? else {
            return ok([("connected", Json::Bool(false)), ("migrations", Json::array())]);
        };
        let (dir, m) = self.migrator()?;
        ok([("connected", Json::Bool(true)), ("directory", Json::from(dir.to_string_lossy().into_owned())), ("migrations", self.states(&m, &db)?)])
    }

    fn migrate(&self, done: &str, f: impl Fn(&Migrator, &Connection) -> Result<Vec<String>, String>) -> Answer {
        let db = self.need_db()?;
        let (_, m) = self.migrator()?;
        let names = f(&m, &db)?;
        ok([("ok", Json::Bool(true)), (done, Json::from(names)), ("migrations", self.states(&m, &db)?)])
    }

    // --- Queue and cache -----------------------------------------------------------------------------------------------

    fn jobs(&self) -> Answer {
        let Some(q) = &self.queue else {
            let connected = matches!(self.db(), Ok(Some(_)));
            let none = Json::from_pairs(["pending", "delayed", "reserved", "failed"].map(|k| (k, Json::Int(0))).into_iter().chain([("queues", Json::object())]));
            return ok([
                ("connected", Json::Bool(connected)), ("initialized", Json::Bool(false)), ("stats", if connected { none } else { Json::Null }),
                ("jobs", Json::array()), ("failed", Json::array()), ("progress", Json::array()),
            ]);
        };
        q.check()?;
        let s = |t: &str| Json::from(t);
        let said = |t: &Option<String>| t.as_ref().map_or(Json::Null, |t| Json::from(mask::secrets(t)));
        let maybe = |t: &Option<String>| t.as_ref().map_or(Json::Null, |t| Json::from(t.as_str()));
        let time = |t: u64| Json::Int(t as i64);
        let job = |j: &JobRecord| Json::from_pairs([
            ("id", Json::Int(j.id)), ("queue", s(&j.queue)), ("name", s(&j.name)), ("payload", j.payload.clone()), ("attempts", Json::Int(j.attempts as i64)),
            ("maxAttempts", Json::Int(j.max_attempts as i64)), ("priority", Json::Int(j.priority as i64)), ("availableAt", time(j.available_at)),
            ("reservedAt", if j.reserved_at == 0 { Json::Null } else { time(j.reserved_at) }), ("reservedBy", maybe(&j.reserved_by)), ("uniqueKey", maybe(&j.unique_key)),
            ("lastError", said(&j.last_error)), ("createdAt", time(j.created_at)),
        ]);
        let failed = |j: &JobRecord| {
            let error = j.last_error.clone().unwrap_or_default();
            Json::from_pairs([
                ("id", Json::Int(j.id)), ("queue", s(&j.queue)), ("name", s(&j.name)), ("payload", Json::from(j.payload.to_json_string())),
                ("exception_class", s(if error.starts_with("It panicked") { "panic" } else { "Error" })), ("error_message", Json::from(mask::secrets(&error))),
                ("trace", Json::Null), ("attempts", Json::Int(j.attempts as i64)), ("failed_at", time(j.updated_at)),
            ])
        };
        let progress = |j: &JobRecord| Json::from_pairs([
            ("jobId", Json::Int(j.id)), ("queue", s(&j.queue)), ("name", s(&j.name)), ("status", s(if j.status == "reserved" { "running" } else { &j.status })),
            ("progress", Json::Int(j.progress_pct as i64)), ("message", Json::from(mask::secrets(&j.progress_msg))), ("result", j.result.clone().unwrap_or(Json::Null)), ("error", said(&j.last_error)), ("updatedAt", time(j.updated_at)),
        ]);
        let mut dead = q.failed();
        dead.reverse();
        ok([
            ("connected", Json::Bool(true)),
            ("initialized", Json::Bool(true)),
            ("stats", stats(q)),
            ("jobs", Json::Array(q.waiting(50).iter().map(job).collect())),
            ("failed", Json::Array(dead.iter().take(50).map(failed).collect())),
            ("progress", Json::Array(q.latest_progress(25).iter().map(progress).collect())),
        ])
    }

    fn queue_do(&self, action: &str, body: &Fields) -> Answer {
        let Some(q) = &self.queue else {
            return Err(no(400, NO_DB)); // (that of the jobs)
        };
        q.check()?;
        if action == "queue/work" {
            let most = body.number("maxJobs", 25, 1, 100)? as usize;
            let mut names: Vec<String> = body.text("queue")?.split(',').map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect();
            if names.is_empty() {
                names = q.stats_json().get("queues").and_then(Json::as_object).map_or(vec![], |o| o.iter().map(|(k, _)| k.clone()).collect());
            }
            if names.is_empty() {
                names.push("default".into());
            }
            let mut done = 0;
            for n in &names {
                if done < most {
                    done += q.work(n, most - done);
                }
            }
            return ok([("ok", Json::Bool(true)), ("processed", Json::from(done)), ("stats", stats(q))]);
        }
        let (id, all) = (body.id("id")?, body.flag("all")?);
        if !all && id.is_none() {
            return Err(no(400, "Specify a failed job id or all=true"));
        }
        // (only those that failed: Studio offers it for no others)
        let ids: Vec<i64> = q.failed().iter().map(|j| j.id).filter(|j| all || id.as_deref() == Some(j.to_string().as_str())).collect();
        let retry = action == "queue/retry";
        let n = ids.iter().filter(|j| if retry { q.retry(**j) } else { q.forget(**j) }).count();
        if let Some(id) = id.filter(|_| !all && n == 0) {
            return Err(no(404, format!("There is no failed job {}", id)));
        }
        let mut out = Json::from_pairs([("ok", Json::Bool(true)), (if retry { "retried" } else { "removed" }, Json::from(n)), ("stats", stats(q))]);
        if retry && !all {
            out.insert("jobId", body.sent("id"));
        }
        answer(out)
    }

    fn the_cache(&self) -> Option<Cache> {
        self.cache.clone().or_else(Cache::latest)
    }

    /// The keys of the cache, not the values: those may be what one visitor saw.
    fn cached(&self) -> Answer {
        let cache = self.the_cache();
        let (items, failed) = match cache.as_ref().map(|c| c.items(200)) {
            None => (Some(vec![]), None),
            Some(Ok(items)) => (items, None),
            Some(Err(e)) => (Some(vec![]), Some(e)),
        };
        let entries = items.iter().flatten().map(|i| {
            Json::from_pairs([("key", Json::from(i.key.as_str())), ("bytes", Json::from(i.bytes)), ("expiresAt", i.expires_at.map_or(Json::Null, |t| Json::Int(t as i64)))])
        });
        ok([
            ("store", Json::from(cache.as_ref().map_or("None", |c| c.store_name()))),
            ("listed", Json::Bool(items.is_some())),
            ("entries", Json::Array(entries.collect())),
            ("now", Json::Int(now_unix() as i64)),
            ("error", failed.map_or(Json::Null, |e| Json::from(mask::message(&e)))),
        ])
    }

    // --- UI kit --------------------------------------------------------------------------------------------------------

    fn rel(&self, path: &str) -> String {
        Path::new(path).strip_prefix(&self.project_dir).map_or(path.to_string(), |p| p.to_string_lossy().replace('\\', "/"))
    }

    fn installed(&self, path: String) -> Answer {
        ok([("ok", Json::Bool(true)), ("path", Json::from(self.rel(&path))), ("namespace", Json::from(""))])
    }

    fn ui_catalog(&self) -> Answer {
        let catalog = UiKit::list().iter().map(|c| {
            Json::from_pairs([
                ("name", Json::from(c.name)),
                ("version", Json::from(c.version)),
                ("category", Json::from(c.category)),
                ("description", Json::from(c.description)),
                ("tags", Json::from(c.tags.to_vec())),
                ("installed", Json::Bool(UiKit::place(&self.project_dir, c.name).exists())),
            ])
        });
        let config = LynConfig::load(&self.project_dir);
        let tables = self.db().ok().flatten().and_then(|d| d.list_tables().ok()).unwrap_or_default().into_iter().filter(|t| !t.starts_with("_lyn_")).collect::<Vec<_>>();
        let files: Vec<String> = crate::native::run::sources(&self.project_dir, &config).into_iter().map(|s| s.0).collect();
        ok([
            ("catalog", Json::Array(catalog.collect())),
            ("componentsDir", Json::from(config.components)),
            // (a component is found by its name, wherever its file is)
            ("componentsNamespace", Json::from("")),
            ("tables", Json::from(tables)),
            ("files", Json::from(files)),
        ])
    }

    fn ui_remote(&self, req: &Request) -> Answer {
        let (repo, branch) = remote_of(req);
        let mut list = self.remote.list(&repo, &branch, req.query_param("refresh") == Some("1")).map_err(mistake)?;
        if let Some(Json::Array(items)) = list.get_mut("items") {
            for i in items {
                let there = UiKit::place(&self.project_dir, i.get("name").and_then(Json::as_str).unwrap_or("")).exists();
                i.insert("installed", Json::Bool(there));
            }
        }
        list.insert("componentsDir", Json::from(LynConfig::load(&self.project_dir).components));
        list.insert("componentsNamespace", Json::from(""));
        answer(list)
    }

    fn ui_remote_preview(&self, req: &Request) -> Answer {
        let file = req.query_param("file").unwrap_or("").trim();
        if file.is_empty() {
            return Err(no(400, "File parameter is required"));
        }
        let (repo, branch) = remote_of(req);
        answer(self.remote.preview(file, &repo, &branch).map_err(mistake)?.to_json())
    }

    /// A component and its demo, as an app of their own that is built, asked once for its page, and ended.
    fn ui_remote_demo(&self, req: &Request) -> Answer {
        let of = |k: &str| req.query_param(k).unwrap_or("").trim();
        if of("file").is_empty() || of("demo").is_empty() {
            return Err(no(400, "Both file and demo parameters are required"));
        }
        let (repo, branch) = remote_of(req);
        // (the branch may move between the two: both are of one commit)
        let component = self.remote.preview(of("file"), &repo, &branch)?;
        let example = self.remote.preview(of("demo"), &repo, &component.commit)?;
        let _one = self.building.lock().held();
        let name = source_file::name(of("file"));
        Ok(Response::html(200, demo::page(&self.project_dir, &component.source, &example.source, &format!("{} Demo", name))?))
    }

    fn ui_remote_install(&self, body: &Fields) -> Answer {
        let (file, force, commit) = (body.text("file")?, body.flag("force")?, body.text("commit")?);
        if file.is_empty() {
            return Err(no(400, "Component file is required"));
        }
        let or = |k: &str, default: &str| body.text(k).map(|v| if v.is_empty() { default.to_string() } else { v });
        // Install the commit that was looked at, not whatever the branch is at by now
        if !commit.is_empty() && !(matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(no(422, "\"commit\" must be the 40 or 64 hexadecimal digits of a commit"));
        }
        let commit = Some(commit.as_str()).filter(|c| !c.is_empty());
        let done = self.remote.install(&self.project_dir, &file, &or("repo", DEFAULT_REPO)?, &or("branch", DEFAULT_BRANCH)?, commit, force).map_err(mistake)?;
        ok([
            ("ok", Json::Bool(true)),
            ("path", Json::from(self.rel(&done.path))),
            ("namespace", Json::from("")),
            ("commit", Json::from(done.commit)),
            ("sha256", Json::from(done.sha256)),
        ])
    }

    fn ui_crud(&self, body: &Fields) -> Answer {
        let model = body.text("model")?;
        if model.is_empty() {
            return Err(no(400, "Model or table name is required"));
        }
        // `notes:string:nullable` is how lyn-php writes `notes:string?`
        let fields: Vec<String> = body.text("fields")?.split([',', ' ', '\n']).filter(|f| !f.is_empty()).map(|f| f.strip_suffix(":nullable").map_or(f.to_string(), |f| format!("{}?", f))).collect();
        let options = CrudOptions { force: body.flag("force")?, auth: body.flag("auth")?, virtual_list: body.flag("virtual")? };
        // (it reads the table's columns: that the database can't be reached is nobody's mistake)
        if let Some(db) = self.db()? {
            db.list_tables()?;
        }
        let made = UiKit::crud(&self.project_dir, &model, &fields, &options).map_err(mistake)?;
        ok([
            ("ok", Json::Bool(true)),
            ("path", Json::from(self.rel(&made.page))),
            ("component", Json::from(made.component)),
            ("table", Json::from(made.table)),
            ("route", Json::from(made.route)),
            ("mode", Json::from(if options.virtual_list { "VirtualList" } else { "Table" })),
        ])
    }

    fn ui_export(&self, body: &Fields) -> Answer {
        let file = body.text("file")?;
        let file = file.trim_start_matches(['/', '\\']);
        let mut about = Json::object();
        for k in ["name", "version", "author", "description"] {
            about.insert(k, Json::from(body.text(k)?));
        }
        if file.is_empty() || file.contains("..") {
            return Err(no(400, "Valid project .lynrs or .lrs file is required"));
        }
        let config = LynConfig::load(&self.project_dir);
        let known = crate::native::run::sources(&self.project_dir, &config).iter().any(|s| s.0 == file);
        let inside = |p: &Path| p.canonicalize().ok().zip(self.project_dir.canonicalize().ok()).is_some_and(|(p, d)| p.starts_with(d));
        let path = self.project_dir.join(file);
        if !known || !source_file::is(file) || !inside(&path) {
            return Err(no(404, "Only .lynrs and .lrs files inside configured project sources can be exported"));
        }
        ok([("ok", Json::Bool(true)), ("bundle", UiKit::export_of(&self.project_dir, file, &about).map_err(mistake)?)])
    }

    fn diagnostics(&self) -> Answer {
        let project = CompiledProject::scan_and_compile(&self.project_dir);
        // (a problem can be in a file that isn't one of the sources: lyn.json)
        let mut errors: BTreeMap<&str, usize> = project.files.iter().map(|f| (f.as_str(), 0)).collect();
        project.diagnostics.iter().for_each(|d| *errors.entry(d.file.as_str()).or_default() += 1);
        let mut checked: Vec<(&str, usize)> = errors.into_iter().collect();
        checked.sort_by_key(|c| std::cmp::Reverse(c.1)); // (those with as many stay in the order of their names)
        let checked = checked.iter().map(|(file, n)| Json::from_pairs([("file", Json::from(*file)), ("errors", Json::from(*n)), ("warnings", Json::Int(0))])).collect();
        let problems = project.diagnostics.into_iter().map(|d| {
            Json::from_pairs([("message", Json::from(format!("[{}] {}", d.code, d.message))), ("file", Json::from(d.file)), ("line", Json::from(d.line)), ("column", Json::from(d.col))])
        });
        ok([("files", Json::from(project.files.len())), ("checked", Json::Array(checked)), ("problems", Json::Array(problems.collect()))])
    }
}

const CONNECTION: &str = "connection";

/// There is one connection: whoever asks for another one gets no answer of this one.
fn connection(name: Option<&str>) -> Result<(), Refused> {
    match name.unwrap_or("") {
        "" | DEFAULT => Ok(()),
        other => Err(no(404, format!("No connection is called \"{}\"", other.chars().take(100).collect::<String>()))),
    }
}

/// Where Studio reads: next to the app, which waits for its connection as long as a question runs on it.
fn aside(db: Connection) -> Connection {
    db.aside().unwrap_or(db)
}

/// An error of what the page asked for, unless something here or on the way failed.
fn mistake(e: String) -> Refused {
    let failed = ["(os error ", "Could not ", "Failed to fetch ", "GitHub's list of "].iter().any(|w| e.contains(w));
    Refused(if failed { 500 } else { 422 }, e)
}

/// How many jobs wait, run and failed. (Those that are done aren't a number that every port has.)
fn stats(q: &Queue) -> Json {
    let all = q.stats_json();
    Json::from_pairs(all.as_object().unwrap_or_default().iter().filter(|(k, _)| k != "completed").cloned())
}

/// The name of a table that is there, whatever it is made of.
fn quoted(table: &str) -> String {
    format!("\"{}\"", table.replace('"', "\"\""))
}

fn remote_of(req: &Request) -> (String, String) {
    let or = |k: &str, default: &str| req.query_param(k).map(str::trim).filter(|v| !v.is_empty()).unwrap_or(default).to_string();
    (or("repo", DEFAULT_REPO), or("branch", DEFAULT_BRANCH))
}

/// A call of Studio's own page: another site can't send the header without asking first, which Studio never allows.
fn studio_call(req: &Request) -> Result<(), Refused> {
    if req.header("x-lyn-studio") != Some("1") {
        return Err(no(403, "Missing X-Lyn-Studio header"));
    }
    if req.header("sec-fetch-site").is_some_and(|s| !matches!(s.trim().to_ascii_lowercase().as_str(), "same-origin" | "none")) {
        return Err(no(403, "Cross-site requests to Lyn Studio are not allowed"));
    }
    Ok(())
}

/// Where `lynrs serve` notes how long the last build took.
pub(crate) fn compile_file(dir: &Path, config: &LynConfig) -> PathBuf {
    dir.join(&config.cache).join("studio-compile.json")
}

pub(crate) fn compile_json(ms: f64, compiled: usize, total: usize) -> Json {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    Json::from_pairs([
        ("durationMs", Json::Float((ms * 100.0).round() / 100.0)),
        ("compiledFiles", Json::from(compiled)),
        ("totalFiles", Json::from(total)),
        ("time", Json::from(clock(now as i64))),
        ("timestamp", Json::Float(now)),
    ])
}

/// 2026-12-22 10:11:12, in UTC, as SQLite writes it.
fn utc(unix: i64) -> String {
    let s = unix.rem_euclid(86400);
    format!("{} {:02}:{:02}:{:02}", crate::dates::format_days_ymd(unix.div_euclid(86400)), s / 3600, s / 60 % 60, s % 60)
}

mod activity;
#[cfg(test)]
mod tests;
