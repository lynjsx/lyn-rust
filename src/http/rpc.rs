//! Server Function RPC Registry (`POST /_lyn/rpc`) with full hardening:
//! - Max body 1 MiB (413), JSON depth 64 (H-06), batch size <= 100 (`MAX_BATCH`)
//! - JSON-only (`application/json`), `X-Lyn-Rpc: 1`, same-origin / Sec-Fetch-Site CSRF check (H-07)
//! - Fail-closed `auth`, `ability`, `permission`, `rate_limit` guards (H-13, H-14)
//! - Strict argument type validation & rejection of extra/unknown arguments (H-24)
//! - `RpcError` for user-facing messages; internal errors masked in production (H-02)
//! - Transparent `#[service("name")]` forwarding via `Mesh`.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock};

use crate::http::middleware::{verify_same_origin, RateLimiter};
use crate::http::request::Request;
use crate::http::response::{CookieOptions, Response};
use crate::json::Json;
use crate::native::place;
use crate::sync::{copy, Held};

thread_local! {
    /// What the code of a request adds to its answer. `true`: whether it is `Secure` is settled already
    static PENDING_RPC_COOKIES: RefCell<Vec<(String, String, CookieOptions, bool)>> = const { RefCell::new(Vec::new()) };
}

/// Adds a cookie to the answer, in a server function, an endpoint or a page. It is `Secure` over HTTPS, and always in
/// production.
pub fn set_rpc_cookie(name: impl Into<String>, value: impl Into<String>, max_age: Option<i64>) {
    let opts = CookieOptions {
        path: "/".to_string(),
        http_only: true,
        secure: false,
        same_site: "Lax".to_string(),
        max_age,
    };
    PENDING_RPC_COOKIES.with(|c| c.borrow_mut().push((name.into(), value.into(), opts, false)));
}

/// The same, with options of one's own.
pub(crate) fn add_cookie(name: &str, value: &str, opts: CookieOptions) {
    PENDING_RPC_COOKIES.with(|c| c.borrow_mut().push((name.into(), value.into(), opts, true)));
}

pub(crate) fn drop_pending_cookies() {
    PENDING_RPC_COOKIES.with(|c| c.borrow_mut().clear());
}

pub fn clear_rpc_cookie(name: impl Into<String>) {
    set_rpc_cookie(name, "", Some(0));
}

pub(crate) fn attach_pending_cookies(resp: &mut Response, secure: bool) {
    PENDING_RPC_COOKIES.with(|c| {
        let cookies: Vec<_> = c.borrow_mut().drain(..).collect();
        for (name, val, mut opts, settled) in cookies {
            if !settled {
                opts.secure = secure;
            }
            let _ = resp.set_cookie(&name, &val, &opts);
        }
    });
}

thread_local! {
    /// Whether what went wrong in the function that this thread calls is in the log
    static LOGGED: Cell<bool> = const { Cell::new(false) };
}

/// Says in the log what went wrong, which visitors aren't told: `what` before the message, which is what Studio shows.
pub(crate) fn log_error(what: &str, message: &str) {
    eprintln!("[lyn] {}{}", what, message);
    crate::http::app::note_error(message);
    LOGGED.with(|l| l.set(true));
}

pub const MAX_RPC_BODY_BYTES: usize = 1024 * 1024; // 1 MiB
pub const MAX_RPC_BATCH: usize = 100;

#[derive(Debug, Clone)]
pub struct RpcError {
    pub status: u16,
    pub message: String,
    pub data: Option<Json>,
    pub user_facing: bool,
}

impl RpcError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            data: None,
            user_facing: true,
        }
    }

    pub fn with_data(status: u16, message: impl Into<String>, data: Json) -> Self {
        Self {
            status,
            message: message.into(),
            data: Some(data),
            user_facing: true,
        }
    }

    /// Something went wrong that isn't for the visitor. The log says it, with the line of the app that this was called on.
    #[track_caller]
    pub fn internal(message: impl Into<String>) -> Self {
        let message = message.into();
        place::note(&message, std::panic::Location::caller());
        Self {
            status: 500,
            message,
            data: None,
            user_facing: false,
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(401, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(403, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, message)
    }

    pub fn validation(errors: Json) -> Self {
        Self::with_data(422, "Validation failed", errors)
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RpcError({}): {}", self.status, self.message)
    }
}

impl std::error::Error for RpcError {}

/// What a database or a file says is for the log, not for the visitor: `db.query(...)?` in a function that returns
/// `Result<_, RpcError>`. Say what the visitor may read with `RpcError::bad_request("...")`.
impl From<String> for RpcError {
    #[track_caller]
    fn from(message: String) -> Self {
        Self::internal(message)
    }
}

impl From<std::io::Error> for RpcError {
    #[track_caller]
    fn from(e: std::io::Error) -> Self {
        Self::internal(e.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgType {
    Any,
    String,
    Int,
    Float,
    Bool,
    Array,
    Object,
}

#[derive(Debug, Clone)]
pub struct ArgSpec {
    pub name: String,
    pub ty: ArgType,
    pub required: bool,
}

impl ArgSpec {
    pub fn required(name: impl Into<String>, ty: ArgType) -> Self {
        Self {
            name: name.into(),
            ty,
            required: true,
        }
    }

    pub fn optional(name: impl Into<String>, ty: ArgType) -> Self {
        Self {
            name: name.into(),
            ty,
            required: false,
        }
    }
}

pub type RpcFn = Arc<dyn Fn(&Request, &[Json]) -> Result<Json, RpcError> + Send + Sync>;
pub type RpcGuardFn = Arc<dyn Fn(&Request, &RpcSpec) -> Result<(), RpcError> + Send + Sync>;
pub type ServiceForwardFn = Arc<dyn Fn(&str, &str, &[Json], &Request) -> Result<Json, RpcError> + Send + Sync>;

#[derive(Clone)]
pub struct RpcSpec {
    pub name: String,
    pub args: Option<Vec<ArgSpec>>,
    pub require_auth: bool,
    pub ability: Option<String>,
    pub permission: Option<String>,
    pub rate_limit: Option<(u32, u64)>, // (max, decay_seconds)
    pub service: Option<String>,
    pub handler: RpcFn,
}

impl RpcSpec {
    pub fn new(
        name: impl Into<String>,
        handler: impl Fn(&Request, &[Json]) -> Result<Json, RpcError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            args: None,
            require_auth: false,
            ability: None,
            permission: None,
            rate_limit: None,
            service: None,
            handler: Arc::new(handler),
        }
    }

    pub fn with_args(mut self, args: Vec<ArgSpec>) -> Self {
        self.args = Some(args);
        self
    }

    pub fn require_auth(mut self, ability: Option<&str>) -> Self {
        self.require_auth = true;
        self.ability = ability.map(ToString::to_string);
        self
    }

    pub fn require_permission(mut self, perm: impl Into<String>) -> Self {
        self.permission = Some(perm.into());
        self
    }

    pub fn with_rate_limit(mut self, max: u32, decay_seconds: u64) -> Self {
        self.rate_limit = Some((max, decay_seconds));
        self
    }

    pub fn in_service(mut self, svc: impl Into<String>) -> Self {
        self.service = Some(svc.into());
        self
    }
}

#[derive(Clone)]
pub struct ServerRegistry {
    specs: Arc<RwLock<BTreeMap<String, RpcSpec>>>,
    guard: Arc<RwLock<Option<RpcGuardFn>>>,
    forwarder: Arc<RwLock<Option<ServiceForwardFn>>>,
    self_service: Arc<RwLock<Option<String>>>,
    limiter: RateLimiter,
    pub max_body_bytes: usize,
    pub debug: bool,
    pub production: bool,
    pub trusted_origins: Vec<String>,
    pub trusted_proxies: Vec<String>,
}

impl Default for ServerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ServerRegistry {
    pub fn new() -> Self {
        Self {
            specs: Arc::new(RwLock::new(BTreeMap::new())),
            guard: Arc::new(RwLock::new(None)),
            forwarder: Arc::new(RwLock::new(None)),
            self_service: Arc::new(RwLock::new(None)),
            limiter: RateLimiter::new(),
            max_body_bytes: MAX_RPC_BODY_BYTES,
            debug: false,
            production: false,
            trusted_origins: Vec::new(),
            trusted_proxies: Vec::new(),
        }
    }

    /// Debug output is ALWAYS false in production (H-02).
    pub fn is_debug(&self) -> bool {
        self.debug && !self.production
    }

    pub fn register(&self, spec: RpcSpec) {
        self.specs.write().held().insert(spec.name.clone(), spec);
    }

    pub fn register_fn(
        &self,
        name: impl Into<String>,
        handler: impl Fn(&Request, &[Json]) -> Result<Json, RpcError> + Send + Sync + 'static,
    ) {
        self.register(RpcSpec::new(name, handler));
    }

    pub fn set_guard(&self, guard: RpcGuardFn) {
        *self.guard.write().held() = Some(guard);
    }

    pub fn set_service_forwarder(&self, self_service: Option<String>, forwarder: ServiceForwardFn) {
        *self.self_service.write().held() = self_service;
        *self.forwarder.write().held() = Some(forwarder);
    }

    pub fn has_service_forwarder(&self) -> bool {
        self.forwarder.read().held().is_some()
    }

    pub fn list_names(&self) -> Vec<String> {
        self.specs.read().held().keys().cloned().collect()
    }

    pub fn list_specs(&self) -> Vec<RpcSpec> {
        self.specs.read().held().values().cloned().collect()
    }

    pub fn handle(&self, req: &Request) -> Response {
        if req.method != "POST" {
            let mut r = Response::json_raw(405, r#"{"ok":false,"error":"Method Not Allowed"}"#);
            let _ = r.set_header("Allow", "POST");
            return r;
        }
        if req.body.len() > self.max_body_bytes {
            return Response::json_raw(413, r#"{"ok":false,"error":"RPC payload too large"}"#);
        }
        // H-07: Require JSON content-type, X-Lyn-Rpc: 1 header, and same-origin verification
        if !req.is_json() {
            return Response::json_raw(415, r#"{"ok":false,"error":"Content-Type must be application/json"}"#);
        }
        let has_rpc_hdr = req.header("x-lyn-rpc").map(|v| v.trim() == "1").unwrap_or(false);
        if !has_rpc_hdr {
            return Response::json_raw(403, r#"{"ok":false,"error":"Missing X-Lyn-Rpc: 1 header"}"#);
        }
        let has_bearer = req
            .header("authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|t| t.trim().len() >= 16)
            .unwrap_or(false);
        if !has_bearer && !verify_same_origin(req, &self.trusted_origins) {
            return Response::json_raw(403, r#"{"ok":false,"error":"Cross-site RPC request refused"}"#);
        }

        let payload = match req.json() {
            Ok(v) => v,
            Err(e) => {
                let mut err = Json::object();
                err.insert("ok", Json::Bool(false));
                err.insert("error", Json::from(format!("Invalid JSON: {}", e)));
                return Response::json(400, &err);
            }
        };

        // Clear any stale cookies from prior panics before dispatching
        PENDING_RPC_COOKIES.with(|c| c.borrow_mut().clear());

        // Batch mode: `{ "batch": [ { "fn": "...", "args": [...] }, ... ] }`
        if let Some(batch) = payload.get("batch") {
            let Some(calls) = batch.as_array() else {
                return Response::json_raw(400, r#"{"ok":false,"error":"batch must be a JSON array"}"#);
            };
            if calls.len() > MAX_RPC_BATCH {
                return Response::json_raw(
                    413,
                    r#"{"ok":false,"error":"RPC batch exceeds maximum of 100 calls"}"#,
                );
            }
            let mut results = Vec::with_capacity(calls.len());
            for call in calls {
                match self.dispatch_and_log(req, call) {
                    Ok(val) => {
                        let mut item = Json::object();
                        item.insert("ok", Json::Bool(true));
                        item.insert("result", val);
                        results.push(item);
                    }
                    Err(e) => {
                        results.push(self.error_json(req, &e));
                    }
                }
            }
            let mut out = Json::object();
            out.insert("ok", Json::Bool(true));
            out.insert("results", Json::Array(results));
            let mut resp = Response::json(200, &out);
            attach_pending_cookies(&mut resp, self.production || req.is_https);
            return resp;
        }

        // Single call: `{ "fn": "...", "args": [...] }`
        match self.dispatch_and_log(req, &payload) {
            Ok(result) => {
                let mut out = Json::object();
                out.insert("ok", Json::Bool(true));
                out.insert("result", result);
                let mut resp = Response::json(200, &out);
                attach_pending_cookies(&mut resp, self.production || req.is_https);
                resp
            }
            Err(e) => {
                PENDING_RPC_COOKIES.with(|c| c.borrow_mut().clear());
                Response::json(e.status, &self.error_json(req, &e))
            }
        }
    }

    pub fn invoke_direct(&self, req: &Request, fn_name: &str, args: &[Json]) -> Result<Json, RpcError> {
        let mut call = Json::object();
        call.insert("fn", Json::from(fn_name));
        call.insert("args", Json::Array(args.to_vec()));
        self.dispatch_single(req, &call)
    }

    /// What goes wrong inside is in the log once, whoever is told.
    fn dispatch_and_log(&self, req: &Request, call: &Json) -> Result<Json, RpcError> {
        LOGGED.with(|l| l.set(false));
        self.dispatch_single(req, call).inspect_err(|e| {
            if !e.user_facing && !LOGGED.with(Cell::get) {
                log_error(&format!("{}() failed: ", call.get("fn").and_then(Json::as_str).unwrap_or("a server function")), &e.message);
            }
        })
    }

    fn dispatch_single(&self, req: &Request, call: &Json) -> Result<Json, RpcError> {
        let Some(fn_name) = call.get("fn").and_then(Json::as_str) else {
            return Err(RpcError::bad_request("Missing 'fn' string in RPC call"));
        };
        let raw_args = call.get("args").unwrap_or(&Json::Null);
        let spec = self
            .specs
            .read()
            .held()
            .get(fn_name)
            .cloned()
            .ok_or_else(|| RpcError::not_found(format!("Unknown server function '{}'", fn_name)))?;

        // Validate & bind arguments strictly (H-24: no extra positional or unknown named args)
        let args = validate_and_bind_args(&spec, raw_args)?;

        // Rate limit check keyed on trusted client IP (H-12, H-14)
        if let Some((max, decay)) = spec.rate_limit {
            let ip = if self.trusted_proxies.is_empty() { req.visitor() } else { req.client_ip(&self.trusted_proxies) };
            let rl_key = format!("rpc:{}:{}", spec.name, crate::http::security::counted_as(ip));
            let res = self.limiter.check(&rl_key, max, decay);
            if !res.allowed {
                return Err(RpcError::new(
                    429,
                    format!("Too many requests; retry after {}s", res.retry_after),
                ));
            }
        }

        // Fail-closed auth & permission guard checks (H-13)
        let needs_guard = spec.require_auth || spec.ability.is_some() || spec.permission.is_some();
        let guard_opt = self.guard.read().held().clone();
        if let Some(guard) = guard_opt {
            guard(req, &spec)?;
        } else if needs_guard {
            return Err(RpcError::forbidden(format!(
                "Server function '{}' requires authentication/permission guard (fail-closed)",
                spec.name
            )));
        }

        // Transparent microservice forwarding if `#[service("...")]` targets another service
        if let Some(target_svc) = &spec.service {
            let self_svc = self.self_service.read().held().clone();
            if self_svc.as_deref() != Some(target_svc.as_str()) {
                if let Some(fwd) = copy(&self.forwarder) {
                    return fwd(target_svc, &spec.name, &args, req);
                }
            }
        }

        (spec.handler)(req, &args)
    }

    fn error_json(&self, req: &Request, err: &RpcError) -> Json {
        let mut obj = Json::object();
        obj.insert("ok", Json::Bool(false));
        obj.insert("status", Json::Int(err.status as i64));
        let msg = if err.user_facing {
            err.message.clone()
        } else if self.is_debug() && req.may_read_errors() {
            crate::dev::mask::message(&err.message)
        } else {
            "Internal Server Error".to_string()
        };
        obj.insert("error", Json::from(msg));
        if let Some(d) = &err.data {
            obj.insert("data", d.clone());
        }
        obj
    }
}

fn validate_and_bind_args(spec: &RpcSpec, raw: &Json) -> Result<Vec<Json>, RpcError> {
    match (&spec.args, raw) {
        (None, Json::Array(arr)) => Ok(arr.clone()),
        (None, Json::Null) => Ok(Vec::new()),
        (None, _) => Err(RpcError::bad_request("RPC 'args' must be a JSON array")),
        (Some(params), Json::Array(arr)) => {
            if arr.len() > params.len() {
                return Err(RpcError::bad_request(format!(
                    "'{}' expected at most {} arguments, got {}",
                    spec.name,
                    params.len(),
                    arr.len()
                )));
            }
            let mut bound = Vec::with_capacity(params.len());
            for (i, p) in params.iter().enumerate() {
                if let Some(v) = arr.get(i) {
                    check_arg_type(&spec.name, &p.name, p.ty, v)?;
                    bound.push(v.clone());
                } else if p.required {
                    return Err(RpcError::bad_request(format!(
                        "'{}' missing required argument '{}'",
                        spec.name, p.name
                    )));
                } else {
                    bound.push(Json::Null);
                }
            }
            Ok(bound)
        }
        (Some(params), Json::Object(entries)) => {
            // H-24: Reject unknown named arguments!
            for (k, _) in entries {
                if !params.iter().any(|p| &p.name == k) {
                    return Err(RpcError::bad_request(format!(
                        "'{}' received unknown argument '{}'",
                        spec.name, k
                    )));
                }
            }
            let mut bound = Vec::with_capacity(params.len());
            for p in params {
                if let Some((_, v)) = entries.iter().find(|(k, _)| k == &p.name) {
                    check_arg_type(&spec.name, &p.name, p.ty, v)?;
                    bound.push(v.clone());
                } else if p.required {
                    return Err(RpcError::bad_request(format!(
                        "'{}' missing required argument '{}'",
                        spec.name, p.name
                    )));
                } else {
                    bound.push(Json::Null);
                }
            }
            Ok(bound)
        }
        (Some(params), Json::Null) => {
            if params.iter().any(|p| p.required) {
                return Err(RpcError::bad_request(format!(
                    "'{}' missing required arguments",
                    spec.name
                )));
            }
            Ok(vec![Json::Null; params.len()])
        }
        (Some(_), _) => Err(RpcError::bad_request("RPC 'args' must be a JSON array or object")),
    }
}

fn check_arg_type(fn_name: &str, arg_name: &str, expected: ArgType, val: &Json) -> Result<(), RpcError> {
    let ok = match expected {
        ArgType::Any => true,
        ArgType::String => matches!(val, Json::Str(_)),
        ArgType::Int => matches!(val, Json::Int(_)),
        ArgType::Float => matches!(val, Json::Float(_) | Json::Int(_)),
        ArgType::Bool => matches!(val, Json::Bool(_)),
        ArgType::Array => matches!(val, Json::Array(_)),
        ArgType::Object => matches!(val, Json::Object(_)),
    };
    if !ok {
        return Err(RpcError::bad_request(format!(
            "'{}' argument '{}' expected {:?}",
            fn_name, arg_name, expected
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_csrf_typed_args_and_fail_closed_guards() {
        let reg = ServerRegistry::new();
        reg.register(
            RpcSpec::new("add", |_req, args| {
                let a = args[0].as_i64().unwrap();
                let b = args[1].as_i64().unwrap();
                Ok(Json::Int(a + b))
            })
            .with_args(vec![
                ArgSpec::required("a", ArgType::Int),
                ArgSpec::required("b", ArgType::Int),
            ]),
        );
        reg.register(RpcSpec::new("secret_op", |_, _| Ok(Json::Bool(true))).require_auth(Some("admin")));

        // Missing X-Lyn-Rpc -> 403
        let mut req = Request::new("POST", "/_lyn/rpc");
        req.set_header("Content-Type", "application/json");
        req.set_header("Host", "127.0.0.1:8080");
        req.body = br#"{"fn":"add","args":[2,3]}"#.to_vec();
        assert_eq!(reg.handle(&req).status, 403);

        // Valid RPC call -> 200
        req.set_header("X-Lyn-Rpc", "1");
        let res = reg.handle(&req);
        assert_eq!(res.status, 200);
        let parsed = Json::parse(&res.body_string()).unwrap();
        assert_eq!(parsed.get("result").and_then(Json::as_i64), Some(5));

        // Extra argument rejected (H-24) -> 400
        req.body = br#"{"fn":"add","args":[2,3,99]}"#.to_vec();
        assert_eq!(reg.handle(&req).status, 400);

        // Wrong type rejected (H-24) -> 400
        req.body = br#"{"fn":"add","args":["not-an-int",3]}"#.to_vec();
        assert_eq!(reg.handle(&req).status, 400);

        // Auth-guarded function fails closed without guard (H-13) -> 403
        req.body = br#"{"fn":"secret_op","args":[]}"#.to_vec();
        assert_eq!(reg.handle(&req).status, 403);
    }

    /// A call as the browser sends it.
    fn call(body: &str) -> Request {
        let mut r = Request::new("POST", "/_lyn/rpc");
        for (k, v) in [("Content-Type", "application/json"), ("Host", "127.0.0.1:8080"), ("X-Lyn-Rpc", "1")] {
            r.set_header(k, v);
        }
        r.body = body.as_bytes().to_vec();
        r
    }

    /// By place or by name: a function gets what it asks for, or isn't called.
    #[test]
    fn arguments_by_place_and_by_name() {
        let reg = ServerRegistry::default();
        fn all(a: &[Json]) -> Result<Json, RpcError> {
            Ok(Json::Array(a.to_vec()))
        }
        reg.register(RpcSpec::new("order", |_, a| all(a)).with_args(vec![
            ArgSpec::required("id", ArgType::Int),
            ArgSpec::optional("note", ArgType::String),
            ArgSpec::optional("price", ArgType::Float),
            ArgSpec::optional("paid", ArgType::Bool),
            ArgSpec::optional("tags", ArgType::Array),
            ArgSpec::optional("more", ArgType::Object),
            ArgSpec::optional("any", ArgType::Any),
        ]));
        reg.register(RpcSpec::new("note", |_, a| all(a)).with_args(vec![ArgSpec::optional("text", ArgType::String)]));
        reg.register_fn("free", |_, a| all(a));
        for (f, args, status, says) in [
            ("order", "[1]", 200, "[1,null,null,null,null,null,null]"),
            ("order", r#"[1,"é",2,true,[3],{"a":4},null]"#, 200, r#"[1,"é",2,true,[3],{"a":4},null]"#),
            ("order", r#"{"price":0.5,"id":7,"any":"x"}"#, 200, r#"[7,null,0.5,null,null,null,"x"]"#),
            ("note", "null", 200, "[null]"),
            ("free", "[1,2,3]", 200, "[1,2,3]"),
            ("free", "null", 200, "[]"),
            ("order", "[]", 400, "'order' missing required argument 'id'"),
            ("order", "null", 400, "'order' missing required arguments"),
            ("order", r#"{"note":"x"}"#, 400, "'order' missing required argument 'id'"),
            ("order", r#"{"id":1,"admin":true}"#, 400, "'order' received unknown argument 'admin'"),
            ("order", r#"{"id":"1"}"#, 400, "'order' argument 'id' expected Int"),
            ("order", "[1.5]", 400, "'order' argument 'id' expected Int"),
            ("order", "[1,2]", 400, "'order' argument 'note' expected String"),
            ("order", r#"[1,"",true]"#, 400, "'order' argument 'price' expected Float"),
            ("order", r#"[1,"",1,0]"#, 400, "'order' argument 'paid' expected Bool"),
            ("order", r#"[1,"",1,true,{}]"#, 400, "'order' argument 'tags' expected Array"),
            ("order", r#"[1,"",1,true,[],[]]"#, 400, "'order' argument 'more' expected Object"),
            ("order", r#"[1,"",1,true,[],{},0,8]"#, 400, "'order' expected at most 7 arguments, got 8"),
            ("order", "7", 400, "RPC 'args' must be a JSON array or object"),
            ("free", "{}", 400, "RPC 'args' must be a JSON array"),
            ("nothing", "[]", 404, "Unknown server function 'nothing'"),
        ] {
            let r = reg.handle(&call(&format!(r#"{{"fn":"{f}","args":{args}}}"#)));
            let j = Json::parse(&r.body_string()).unwrap();
            let said = if r.status == 200 { j["result"].to_json_string() } else { j["error"].as_str().unwrap().to_string() };
            assert_eq!((r.status, said.as_str()), (status, says), "{f} {args}");
        }
        assert_eq!(reg.list_names(), ["free", "note", "order"]);
        assert_eq!(reg.list_specs().iter().map(|s| s.args.as_ref().map_or(0, Vec::len)).collect::<Vec<_>>(), [0, 1, 7]);
    }

    /// What isn't a call is refused before a function is looked for, and of many calls each has an answer of its own.
    #[test]
    fn what_isnt_a_call() {
        let mut reg = ServerRegistry::new();
        reg.max_body_bytes = 5000;
        reg.register_fn("cookies", |_, _| {
            set_rpc_cookie("seen", "1", None);
            clear_rpc_cookie("old");
            Ok(Json::Bool(true))
        });
        reg.register_fn("breaks", |_, _| {
            set_rpc_cookie("half", "1", None);
            Err("the password is hunter2".to_string().into())
        });
        let (ok, mut breaks) = (r#"{"fn":"cookies"}"#, call(r#"{"fn":"breaks"}"#));
        let mut get = call(ok);
        get.method = "GET".into();
        let r = reg.handle(&get);
        assert_eq!((r.status, r.header("Allow")), (405, Some("POST")));
        for (name, value, status) in [("Content-Type", "text/plain", 415), ("X-Lyn-Rpc", "0", 403), ("Origin", "https://evil.example", 403), ("Origin", "null", 403), ("Sec-Fetch-Site", "cross-site", 403), ("Origin", "http://127.0.0.1:8080", 200)] {
            let mut r = call(ok);
            r.set_header(name, value);
            assert_eq!(reg.handle(&r).status, status, "{name}: {value}");
        }
        let said = |r: &Response| Json::parse(&r.body_string()).unwrap()["error"].as_str().unwrap_or("").to_string();
        for (body, status, says) in [("{", 400, "Invalid JSON: "), ("[]", 400, "Missing 'fn' string"), (r#"{"fn":7}"#, 400, "Missing 'fn' string"), (r#"{"batch":{}}"#, 400, "batch must be a JSON array"), (" ".repeat(5001).as_str(), 413, "RPC payload too large")] {
            let r = reg.handle(&call(body));
            assert!(r.status == status && said(&r).starts_with(says), "{body:.40}: {} {}", r.status, said(&r));
        }
        let many = |n: usize| reg.handle(&call(&format!(r#"{{"batch":[{}]}}"#, vec![ok; n].join(",")))).status;
        assert_eq!((many(0), many(100), many(101)), (200, 200, 413));

        let j = Json::parse(&reg.handle(&call(r#"{"batch":[{"fn":"cookies"},{"fn":"breaks"},{"fn":"gone"},7]}"#)).body_string()).unwrap();
        let of = |i: usize| (j["results"][i]["ok"].as_bool(), j["results"][i]["status"].as_i64(), j["results"][i]["error"].as_str());
        assert_eq!((of(0), of(1)), ((Some(true), None, None), (Some(false), Some(500), Some("Internal Server Error"))));
        assert_eq!((of(2).1, of(3).1, j["ok"].as_bool()), (Some(404), Some(400), Some(true)));

        // A call that failed leaves no cookie, and what went wrong is for who develops the app
        let r = reg.handle(&breaks);
        assert_eq!((r.status, said(&r).as_str(), r.header("Set-Cookie")), (500, "Internal Server Error", None));
        let r = reg.handle(&call(ok));
        let cookies: Vec<&str> = r.headers.iter().filter(|h| h.0 == "Set-Cookie").map(|h| h.1.as_str()).collect();
        assert_eq!(cookies, ["seen=1; Path=/; HttpOnly; SameSite=Lax", "old=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax"]);
        reg.debug = true;
        assert_eq!(said(&reg.handle(&breaks)), "Internal Server Error", "to somebody elsewhere");
        breaks.reads_errors = true;
        assert_eq!(said(&reg.handle(&breaks)), "the password is hunter2");
        reg.production = true;
        assert_eq!(said(&reg.handle(&breaks)), "Internal Server Error");
        assert!(reg.handle(&call(ok)).header("Set-Cookie").unwrap().contains("; Secure"));
    }

    #[test]
    fn guards_limits_and_services() {
        let reg = ServerRegistry::new();
        reg.register(RpcSpec::new("refund", |_, _| Ok(Json::from("done"))).require_permission("orders.refund"));
        reg.register(RpcSpec::new("ping", |_, _| Ok(Json::from("pong"))).with_rate_limit(2, 60));
        reg.register(RpcSpec::new("bill", |_, _| Ok(Json::from("here"))).in_service("billing"));
        let ask = |f: &str, who: Option<&str>, from: &str| {
            let mut r = call(&format!(r#"{{"fn":"{f}"}}"#));
            (r.user_id, r.remote_addr) = (who.map(str::to_string), from.to_string());
            let r = reg.handle(&r);
            (r.status, Json::parse(&r.body_string()).unwrap()["result"].as_str().unwrap_or("").to_string())
        };
        assert_eq!(ask("refund", Some("ann"), "").0, 403, "nobody says who may");
        reg.set_guard(Arc::new(|req, spec| match (spec.permission.as_deref(), req.user_id.as_deref()) {
            (None, _) | (Some("orders.refund"), Some("ann")) => Ok(()),
            (_, None) => Err(RpcError::unauthorized("Sign in first")),
            _ => Err(RpcError::forbidden("Not for you")),
        }));
        assert_eq!((ask("refund", None, "").0, ask("refund", Some("bob"), "").0, ask("refund", Some("ann"), "")), (401, 403, (200, "done".into())));
        assert_eq!([(); 3].map(|_| ask("ping", None, "192.0.2.1").0), [200, 200, 429]);
        assert_eq!(ask("ping", None, "192.0.2.2").0, 200, "every visitor has a count of their own");
        assert_eq!(ask("ping", None, "::ffff:192.0.2.1").0, 429, "the same address, written as a system with IPv6 does");
        assert_eq!(["2001:db8:1:2::1", "2001:db8:1:2:ffff::7", "2001:db8:1:2:3:4:5:6", "2001:db8:1:3::1"].map(|a| ask("ping", None, a).0), [200, 200, 429, 200], "one IPv6 visitor has a network of addresses");
        // A function of another service is called there, once somebody says how
        assert!(ask("bill", None, "").1 == "here" && !reg.has_service_forwarder());
        for (this, answer) in [("web", "bill at billing"), ("billing", "here")] {
            reg.set_service_forwarder(Some(this.into()), Arc::new(|to, f, _, _| Ok(Json::from(format!("{f} at {to}")))));
            assert_eq!(ask("bill", None, "").1, answer);
        }
        assert_eq!(reg.invoke_direct(&Request::new("GET", "/"), "ping", &[]).unwrap().as_str(), Some("pong"));
        assert_eq!(RpcError::from(std::io::Error::other("no disk")).to_string(), "RpcError(500): no disk");
    }
}
