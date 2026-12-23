//! Server Function RPC Registry (`POST /_lyn/rpc`) with full hardening:
//! - Max body 1 MiB (413), JSON depth 64 (H-06), batch size <= 100 (`MAX_BATCH`)
//! - JSON-only (`application/json`), `X-Lyn-Rpc: 1`, same-origin / Sec-Fetch-Site CSRF check (H-07)
//! - Fail-closed `auth`, `ability`, `permission`, `rate_limit` guards (H-13, H-14)
//! - Strict argument type validation & rejection of extra/unknown arguments (H-24)
//! - `RpcError` for user-facing messages; internal errors masked in production (H-02)
//! - Transparent `#[service("name")]` forwarding via `Mesh`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock};

use crate::http::middleware::{verify_same_origin, RateLimiter};
use crate::http::request::Request;
use crate::http::response::{CookieOptions, Response};
use crate::json::Json;
use crate::sync::Held;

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

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            status: 500,
            message: message.into(),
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
    fn from(message: String) -> Self {
        Self::internal(message)
    }
}

impl From<std::io::Error> for RpcError {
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
                match self.dispatch_single(req, call) {
                    Ok(val) => {
                        let mut item = Json::object();
                        item.insert("ok", Json::Bool(true));
                        item.insert("result", val);
                        results.push(item);
                    }
                    Err(e) => {
                        results.push(self.error_json(&e));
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
        match self.dispatch_single(req, &payload) {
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
                Response::json(e.status, &self.error_json(&e))
            }
        }
    }

    pub fn invoke_direct(&self, req: &Request, fn_name: &str, args: &[Json]) -> Result<Json, RpcError> {
        let mut call = Json::object();
        call.insert("fn", Json::from(fn_name));
        call.insert("args", Json::Array(args.to_vec()));
        self.dispatch_single(req, &call)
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
            let rl_key = format!("rpc:{}:{}", spec.name, ip);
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
                if let Some(fwd) = self.forwarder.read().held().clone() {
                    return fwd(target_svc, &spec.name, &args, req);
                }
            }
        }

        (spec.handler)(req, &args)
    }

    fn error_json(&self, err: &RpcError) -> Json {
        let mut obj = Json::object();
        obj.insert("ok", Json::Bool(false));
        obj.insert("status", Json::Int(err.status as i64));
        let msg = if err.user_facing || self.is_debug() {
            err.message.clone()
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
}
