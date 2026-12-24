//! Microservices `--split` Mode & Service Mesh (`ServiceAuth`, `ReplayCache`, `Mesh`, `SplitPlan`).
//!
//! Security hardening (H-03, H-12, H-18, H-31):
//! - Requires >= 32 byte `INTERNAL_SERVICE_KEY` (refuses to sign/verify without one).
//! - HMAC-SHA256 service tokens cover target service, caller, HTTP method, path, body SHA-256, `exp` (max 60s + 30s leeway), and `jti`.
//! - Single-use `ReplayCache` is ON by default (memory + optional 0700/0600 file store): replayed tokens are rejected!
//! - Gateway signs every attempt (including retries/failover) with a fresh single-use token.
//! - `X-Lyn-Hops` header enforces HTTP `508 Loop Detected` when hop limit is exceeded.
//! - Visitor client IP propagated strictly inside the verified signed token (H-12).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::crypto::{base64url_decode, base64url_encode, ct_eq, hmac_sha256, random_hex, sha256_hex};
use crate::http::middleware::now_unix;
use crate::http::outbound::{never_arrived, OutboundClient, OutboundRequest};
use crate::http::request::Request;
use crate::http::rpc::RpcError;
use crate::http::security::require_secret;
use crate::json::Json;
use crate::sync::Held;

pub const SERVICE_TOKEN_TYPE: &str = "lyn-service";
pub const SERVICE_TOKEN_HEADER: &str = "X-Lyn-Service-Auth";
pub const SERVICE_HOPS_HEADER: &str = "X-Lyn-Hops";
pub const MAX_SERVICE_TTL_SECS: u64 = 60;
pub const SERVICE_LEEWAY_SECS: u64 = 30;
pub const MAX_MESH_HOPS: u32 = 8;

#[derive(Debug, Clone)]
pub struct VerifiedServiceCall {
    pub caller: String,
    pub target_service: String,
    pub client_ip: String,
    pub user_id: Option<String>,
    pub jti: String,
}

#[derive(Clone)]
pub struct ReplayCache {
    seen: Arc<Mutex<BTreeMap<String, u64>>>,
    dir: Option<PathBuf>,
    enabled: bool,
}

impl Default for ReplayCache {
    fn default() -> Self {
        Self::memory()
    }
}

impl ReplayCache {
    pub fn memory() -> Self {
        Self {
            seen: Arc::new(Mutex::new(BTreeMap::new())),
            dir: None,
            enabled: true,
        }
    }

    pub fn directory(dir: impl Into<PathBuf>) -> Result<Self, String> {
        let p = dir.into();
        fs::create_dir_all(&p).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o700));
        }
        Ok(Self {
            seen: Arc::new(Mutex::new(BTreeMap::new())),
            dir: Some(p),
            enabled: true,
        })
    }

    pub fn disabled() -> Self {
        Self {
            seen: Arc::new(Mutex::new(BTreeMap::new())),
            dir: None,
            enabled: false,
        }
    }

    /// Once a minute, removes the files of tokens that ended long ago.
    fn tidy(&self, dir: &std::path::Path, now: u64) {
        {
            let mut seen = self.seen.lock().held();
            if seen.get("").is_some_and(|&last| now < last + 60) {
                return;
            }
            seen.insert(String::new(), now);
        }
        let old = std::time::Duration::from_secs(MAX_SERVICE_TTL_SECS + 4 * SERVICE_LEEWAY_SECS);
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let ours = e.path().extension().is_some_and(|x| x == "jti");
            if ours && e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > old)) {
                let _ = fs::remove_file(e.path());
            }
        }
    }

    /// Records `jti` as used; returns `false` if already seen (replay detected!).
    pub fn check_and_record(&self, jti: &str, expires_at: u64) -> bool {
        if !self.enabled {
            return true;
        }
        let now = now_unix();
        if let Some(dir) = &self.dir {
            self.tidy(dir, now);
            // Only one process can make the file. When it can't be made at all, the token isn't taken either.
            let mut new = fs::OpenOptions::new();
            new.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                new.mode(0o600);
            }
            let made = new.open(dir.join(format!("{}.jti", &sha256_hex(jti.as_bytes())[..32])));
            if let Err(e) = &made {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    eprintln!("[lyn] {}: {}", dir.display(), e);
                }
            }
            return made.is_ok();
        }
        let mut map = self.seen.lock().held();
        map.retain(|_, &mut exp| exp + SERVICE_LEEWAY_SECS >= now);
        if map.contains_key(jti) {
            return false;
        }
        map.insert(jti.to_string(), expires_at);
        true
    }
}

#[derive(Clone)]
pub struct ServiceAuth {
    secret: Vec<u8>,
    pub replay_cache: ReplayCache,
}

impl ServiceAuth {
    pub fn new(secret: &str) -> Result<Self, String> {
        require_secret(secret)?;
        Ok(Self {
            secret: secret.as_bytes().to_vec(),
            replay_cache: ReplayCache::memory(), // H-18: Replay protection ON by default!
        })
    }

    pub fn with_replay_cache(mut self, cache: ReplayCache) -> Self {
        self.replay_cache = cache;
        self
    }

    /// Mints a single-use HMAC-SHA256 service token bound to target, caller, method, path, body hash, and visitor IP (H-18).
    pub fn sign(
        &self,
        caller: &str,
        target_service: &str,
        method: &str,
        path: &str,
        body: &[u8],
        client_ip: &str,
        user_id: Option<&str>,
    ) -> Result<String, String> {
        let jti = random_hex(16).map_err(|e| e.to_string())?;
        let now = now_unix();
        let mut claims = Json::object();
        claims.insert("typ", Json::from(SERVICE_TOKEN_TYPE));
        claims.insert("iss", Json::from(caller));
        claims.insert("svc", Json::from(target_service));
        claims.insert("m", Json::from(method.to_ascii_uppercase()));
        claims.insert("p", Json::from(path));
        claims.insert("bh", Json::from(sha256_hex(body)));
        claims.insert("ip", Json::from(client_ip));
        if let Some(u) = user_id {
            claims.insert("uid", Json::from(u));
        }
        claims.insert("iat", Json::Int(now as i64));
        claims.insert("exp", Json::Int((now + MAX_SERVICE_TTL_SECS) as i64));
        claims.insert("jti", Json::from(jti));

        let payload_b64 = base64url_encode(claims.to_json_string().as_bytes());
        let sig_b64 = base64url_encode(&hmac_sha256(&self.secret, payload_b64.as_bytes()));
        Ok(format!("{}.{}", payload_b64, sig_b64))
    }

    /// Verifies a service token against target service, method, path, body hash, clock window, and replay cache (H-18).
    pub fn verify(
        &self,
        token: &str,
        expected_service: &str,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> Result<VerifiedServiceCall, String> {
        let Some((payload_b64, sig_b64)) = token.split_once('.') else {
            return Err("Malformed service token".to_string());
        };
        let expected_sig = base64url_encode(&hmac_sha256(&self.secret, payload_b64.as_bytes()));
        if !ct_eq(sig_b64.as_bytes(), expected_sig.as_bytes()) {
            return Err("Invalid service token signature".to_string());
        }
        let raw = base64url_decode(payload_b64).map_err(|_| "Invalid service token base64")?;
        let claims = Json::parse(&String::from_utf8_lossy(&raw)).map_err(|_| "Invalid service token JSON")?;

        if claims.get("typ").and_then(Json::as_str) != Some(SERVICE_TOKEN_TYPE) {
            return Err("Wrong token purpose for service mesh".to_string());
        }
        let svc = claims.get("svc").and_then(Json::as_str).unwrap_or("");
        if svc != expected_service {
            return Err(format!("Token service '{}' does not match '{}'", svc, expected_service));
        }
        if claims.get("m").and_then(Json::as_str) != Some(method.to_ascii_uppercase().as_str()) {
            return Err("Service token HTTP method mismatch".to_string());
        }
        if claims.get("p").and_then(Json::as_str) != Some(path) {
            return Err("Service token path mismatch".to_string());
        }
        let expected_bh = sha256_hex(body);
        if claims.get("bh").and_then(Json::as_str) != Some(expected_bh.as_str()) {
            return Err("Service token body hash mismatch".to_string());
        }

        let now = now_unix();
        let iat = claims.get("iat").and_then(Json::as_i64).unwrap_or(0) as u64;
        let exp = claims.get("exp").and_then(Json::as_i64).unwrap_or(0) as u64;
        if exp > iat + MAX_SERVICE_TTL_SECS + SERVICE_LEEWAY_SECS {
            return Err("Service token TTL exceeds maximum".to_string());
        }
        if now > exp + SERVICE_LEEWAY_SECS || iat > now + SERVICE_LEEWAY_SECS {
            return Err("Service token expired or not yet valid".to_string());
        }
        let jti = claims
            .get("jti")
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing jti in service token".to_string())?;
        if !self.replay_cache.check_and_record(jti, exp) {
            return Err("Replayed service token rejected (H-18)".to_string());
        }

        Ok(VerifiedServiceCall {
            caller: claims.get("iss").and_then(Json::as_str).unwrap_or("gateway").to_string(),
            target_service: svc.to_string(),
            client_ip: claims.get("ip").and_then(Json::as_str).unwrap_or("").to_string(),
            user_id: claims.get("uid").and_then(Json::as_str).map(ToString::to_string),
            jti: jti.to_string(),
        })
    }
}

#[derive(Clone)]
pub struct Mesh {
    pub self_name: String,
    pub auth: ServiceAuth,
    pub outbound: OutboundClient,
    services: BTreeMap<String, Vec<String>>, // service -> replica base URLs
    repeatable: BTreeSet<String>,
    rr_counters: Arc<Mutex<BTreeMap<String, Arc<AtomicUsize>>>>,
}

impl Mesh {
    pub fn new(self_name: impl Into<String>, secret: &str) -> Result<Self, String> {
        Ok(Self {
            self_name: self_name.into(),
            auth: ServiceAuth::new(secret)?,
            outbound: OutboundClient::new(),
            services: BTreeMap::new(),
            repeatable: BTreeSet::new(),
            rr_counters: Arc::new(Mutex::new(BTreeMap::new())),
        })
    }

    pub fn with_outbound(mut self, outbound: OutboundClient) -> Self {
        self.outbound = outbound;
        self
    }

    /// Names functions that may run twice, such as those that only read. When a copy of the service fails during such a
    /// call, or doesn't answer in time, another copy gets it. Other calls are only passed on when the first never got them.
    pub fn safe_to_repeat(&mut self, functions: &[&str]) {
        self.repeatable.extend(functions.iter().map(|f| f.to_string()));
    }

    pub fn add_service(&mut self, name: impl Into<String>, endpoints: Vec<String>) {
        let key = name.into();
        self.services.insert(key.clone(), endpoints);
        self.rr_counters
            .lock()
            .held()
            .insert(key, Arc::new(AtomicUsize::new(0)));
    }

    /// Parses `LYN_SPLIT_SERVICES` (format: `billing=http://127.0.0.1:8081,http://127.0.0.1:8082;analytics=http://127.0.0.1:8083`).
    pub fn load_split_env(&mut self, env_val: &str) {
        for group in env_val.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((svc, urls)) = group.split_once('=') {
                let list: Vec<String> = urls
                    .split(',')
                    .map(|u| u.trim().trim_end_matches('/').to_string())
                    .filter(|u| !u.is_empty())
                    .collect();
                if !list.is_empty() {
                    self.add_service(svc.trim(), list);
                }
            }
        }
    }

    /// How long a call to one copy of a service may take, in seconds.
    pub(crate) fn timeout_secs(&self) -> u64 {
        OutboundRequest::new("POST", "").timeout_ms / 1000
    }

    pub fn services(&self) -> &BTreeMap<String, Vec<String>> {
        &self.services
    }

    /// Forwards an RPC call to `target_service` with round-robin balancing, fresh per-attempt single-use HMAC tokens
    /// (H-18), and `X-Lyn-Hops` loop detection (HTTP 508). Another copy gets the call when this one didn't: one that may
    /// have run isn't sent again, unless it is `safe_to_repeat`.
    pub fn forward_rpc(
        &self,
        target_service: &str,
        fn_name: &str,
        args: &[Json],
        incoming: &Request,
    ) -> Result<Json, RpcError> {
        let hops: u32 = incoming
            .header(SERVICE_HOPS_HEADER)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        if hops >= MAX_MESH_HOPS {
            return Err(RpcError::new(508, "Service mesh loop detected (max hops exceeded)"));
        }

        let Some(nodes) = self.services.get(target_service) else {
            eprintln!("[lyn] LYN_SPLIT_SERVICES has no addresses for service '{}'", target_service);
            return Err(RpcError::new(502, "This part of the site doesn't answer right now. Please try again"));
        };
        if nodes.is_empty() {
            eprintln!("[lyn] service '{}' has no addresses", target_service);
            return Err(RpcError::new(502, "This part of the site doesn't answer right now. Please try again"));
        }

        let start_idx = {
            let counters = self.rr_counters.lock().held();
            counters
                .get(target_service)
                .map(|c| c.fetch_add(1, Ordering::Relaxed) % nodes.len())
                .unwrap_or(0)
        };

        let mut payload = Json::object();
        payload.insert("fn", Json::from(fn_name));
        payload.insert("args", Json::Array(args.to_vec()));
        let body = payload.to_json_string().into_bytes();

        let mut last_err = String::new();
        let mut may_have_run = false;
        for offset in 0..nodes.len() {
            let base = &nodes[(start_idx + offset) % nodes.len()];
            let rpc_path = "/_lyn/rpc";
            // H-18: Fresh single-use token minted for EVERY attempt / retry!
            let token = self
                .auth
                .sign(
                    &self.self_name,
                    target_service,
                    "POST",
                    rpc_path,
                    &body,
                    incoming.visitor(),
                    incoming.user_id.as_deref(),
                )
                .map_err(|e| RpcError::internal(e))?;

            let req = OutboundRequest::new("POST", format!("{}{}", base, rpc_path))
                .header("Content-Type", "application/json")
                .header("X-Lyn-Rpc", "1")
                .header(SERVICE_TOKEN_HEADER, token)
                .header(SERVICE_HOPS_HEADER, (hops + 1).to_string())
                .body(body.clone());

            match self.outbound.send(&req) {
                Ok(res) if res.status >= 200 && res.status < 300 => {
                    let parsed = Json::parse(&res.body_string())
                        .map_err(|_| RpcError::new(502, "Invalid JSON from microservice"))?;
                    if parsed.get("ok") == Some(&Json::Bool(true)) {
                        return Ok(parsed.get("result").cloned().unwrap_or(Json::Null));
                    }
                    let err_msg = parsed
                        .get("error")
                        .and_then(Json::as_str)
                        .unwrap_or("Service RPC failed");
                    return Err(RpcError::new(res.status, err_msg));
                }
                Ok(res) if res.status >= 400 && res.status < 500 => {
                    let said = Json::parse(&res.body_string()).unwrap_or(Json::Null);
                    if let Some(msg) = said.get("error").and_then(Json::as_str) {
                        let mut err = RpcError::new(res.status, msg);
                        err.data = said.get("data").cloned();
                        return Err(err);
                    }
                    // (not the service: a proxy before it, or another program at its address. The visitor did nothing wrong)
                    last_err = format!("{} returned HTTP {}, and not as a service of this app does", base, res.status);
                }
                // (503 without an answer of the function: the server had no room for the request)
                Ok(res) => {
                    last_err = format!("{} returned HTTP {}", base, res.status);
                    may_have_run |= res.status != 503 || Json::parse(&res.body_string()).is_ok();
                }
                Err(e) => {
                    may_have_run |= !never_arrived(&e);
                    last_err = e;
                }
            }
            if may_have_run && !self.repeatable.contains(fn_name) {
                break;
            }
        }
        // (addresses and ports are for the log)
        eprintln!("[lyn] service '{}' gave no answer to {}(): {}", target_service, fn_name, last_err);
        Err(RpcError::new(502, if may_have_run {
            "This part of the site didn't answer. Please check whether it was done before you try again"
        } else {
            "This part of the site doesn't answer right now. Please try again"
        }))
    }
}

/// Which part of the app this process is: `LYN_SPLIT_SERVICES`, `LYN_SERVICE` and `INTERNAL_SERVICE_KEY`.
#[derive(Clone, Default)]
pub struct Split {
    /// The service that this process is, and what checks the calls it gets
    me: Option<(String, ServiceAuth)>,
    /// Where the other services are, for the process that visitors reach
    mesh: Option<Mesh>,
}

impl Split {
    /// `seen` is the folder in which the copies of a service on this computer note the tokens they took.
    pub fn from_env(env: &crate::config::Env, seen: &std::path::Path) -> Result<Self, String> {
        let get = |k: &str| env.get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let (me, nodes) = (get("LYN_SERVICE"), get("LYN_SPLIT_SERVICES"));
        if me.is_none() && nodes.is_none() {
            return Ok(Self::default());
        }
        let key = get("INTERNAL_SERVICE_KEY").ok_or("a split app signs its calls with INTERNAL_SERVICE_KEY, which is missing: lynrs service:keygen makes one")?;
        if let Some(me) = me {
            let auth = ServiceAuth::new(&key).map_err(|e| format!("INTERNAL_SERVICE_KEY: {}", e))?;
            let cache = ReplayCache::directory(seen).map_err(|e| format!("{}: {}", seen.display(), e))?;
            return Ok(Self { me: Some((me, auth.with_replay_cache(cache))), mesh: None });
        }
        let mut mesh = Mesh::new("gateway", &key).map_err(|e| format!("INTERNAL_SERVICE_KEY: {}", e))?;
        let nodes = nodes.unwrap_or_default();
        mesh.load_split_env(&nodes);
        let wrong = mesh.services.values().flatten().find(|u| !u.starts_with("http://") && !u.starts_with("https://"));
        if wrong.is_some() || mesh.services.is_empty() {
            return Err("LYN_SPLIT_SERVICES looks like this: reports=http://127.0.0.1:8081,http://127.0.0.1:8082;mail=http://127.0.0.1:8083".into());
        }
        Ok(Self { me: None, mesh: Some(mesh) })
    }

    pub fn service(&self) -> Option<&str> {
        self.me.as_ref().map(|m| m.0.as_str())
    }

    pub(crate) fn mesh(&self) -> Option<&Mesh> {
        self.mesh.as_ref()
    }

    /// The mesh, if functions of this service run in another process.
    pub fn elsewhere(&self, service: &str) -> Option<&Mesh> {
        self.mesh.as_ref().filter(|m| m.services.contains_key(service))
    }

    /// The services that `LYN_SPLIT_SERVICES` names.
    pub fn named(&self) -> impl Iterator<Item = &str> {
        self.mesh.iter().flat_map(|m| m.services.keys().map(String::as_str))
    }

    pub(crate) fn safe_to_repeat(&mut self, functions: &[String]) {
        if let Some(m) = &mut self.mesh {
            m.repeatable.extend(functions.iter().cloned());
        }
    }

    /// What a service lets in: signed calls, once each. The user and the visitor's address are those that the signature
    /// covers, whatever the connection says.
    pub fn admit(&self, req: &mut Request, rpc_path: &str) -> Result<(), &'static str> {
        let Some((me, auth)) = &self.me else { return Ok(()) };
        if req.method != "POST" || req.path != rpc_path {
            return Err(UNSIGNED_REFUSED);
        }
        let token = req.header(SERVICE_TOKEN_HEADER).unwrap_or("").to_string();
        match auth.verify(&token, me, &req.method, &req.path, &req.body) {
            Ok(call) => {
                req.user_id = call.user_id;
                req.visitor_ip = call.client_ip;
                Ok(())
            }
            Err(e) => {
                eprintln!("[lyn] service '{}' refused a call: {}", me, e);
                Err(UNSIGNED_REFUSED)
            }
        }
    }
}

/// What a service answers whatever isn't a call signed for it
const UNSIGNED_REFUSED: &str = "This process answers signed calls only";

/// Whether who answers at `base` is the process of `service` with this key. It is asked, with a signed call, for a
/// function that there isn't, and then without one. Only that process takes the first and refuses the second: another
/// service, or a process of another key, refuses the first; any other Lyn app answers both alike.
pub(crate) fn is_worker(base: &str, service: &str, key: &str) -> Result<bool, String> {
    is_worker_with(&OutboundClient::new(), base, service, key)
}

fn is_worker_with(client: &OutboundClient, base: &str, service: &str, key: &str) -> Result<bool, String> {
    let body = br#"{"fn":"","args":[]}"#;
    let token = ServiceAuth::new(key)?.sign("gateway", service, "POST", "/_lyn/rpc", body, "127.0.0.1", None)?;
    let req = OutboundRequest::new("POST", format!("{}/_lyn/rpc", base))
        .header("Content-Type", "application/json")
        .header("X-Lyn-Rpc", "1")
        .header(SERVICE_TOKEN_HEADER, token)
        .body(body.to_vec());
    let res = client.send(&req)?;
    if !((res.status == 404 || res.status == 400) && Json::parse(&res.body_string()).is_ok_and(|j| j.get("ok") == Some(&Json::Bool(false)))) {
        return Ok(false);
    }
    // (a GET: a service refuses it before it looks at a token, so its log says nothing)
    let res = client.send(&OutboundRequest::new("GET", format!("{}/_lyn/rpc", base)))?;
    Ok(res.status == 401 && Json::parse(&res.body_string()).is_ok_and(|j| j.get("error").and_then(Json::as_str) == Some(UNSIGNED_REFUSED)))
}

#[derive(Debug, Clone)]
pub struct SplitPlan {
    pub gateway_port: u16,
    pub replicas: usize,
    pub services: Vec<(String, Vec<u16>)>,
    pub split_env: String,
}

impl SplitPlan {
    /// Ports for `replicas` processes of each service, after the app's own.
    pub fn build(service_names: &[String], base_port: u16, replicas: usize) -> Result<Self, String> {
        let reps = replicas.max(1);
        if reps.saturating_mul(service_names.len()) > (u16::MAX - base_port) as usize {
            return Err(format!("there aren't {} ports for each of {} services after {}", reps, service_names.len(), base_port));
        }
        let mut next_port = base_port as u32 + 1;
        let mut services = Vec::new();
        let mut env_parts = Vec::new();

        for name in service_names {
            let mut ports = Vec::new();
            let mut urls = Vec::new();
            for _ in 0..reps {
                ports.push(next_port as u16);
                urls.push(format!("http://127.0.0.1:{}", next_port));
                next_port += 1;
            }
            env_parts.push(format!("{}={}", name, urls.join(",")));
            services.push((name.clone(), ports));
        }

        Ok(Self {
            gateway_port: base_port,
            replicas: reps,
            services,
            split_env: env_parts.join(";"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::outbound::OutboundResponse;

    /// Only the process of the service with this key is taken for it: not another Lyn app that has come to listen on
    /// its port, nor another service, nor a process of another key
    #[test]
    fn a_worker_is_the_service_of_this_key_only() {
        let key = "0123456789abcdef0123456789abcdef";
        let ask = |answer: fn(&OutboundRequest) -> (u16, &'static str)| {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let s = seen.clone();
            let client = OutboundClient::with_mock(move |req| {
                s.lock().unwrap().push(format!("{} {}", req.method, req.url));
                let (status, body) = answer(req);
                Ok(OutboundResponse { status, headers: vec![], body: body.as_bytes().to_vec() })
            });
            let r = is_worker_with(&client, "http://127.0.0.1:9", "reports", key);
            let seen = seen.lock().unwrap().clone();
            (r, seen)
        };
        // the service, that checks the token: signed, no such function; unsigned, refused
        let (r, seen) = ask(|req| if req.method == "POST" && req.headers.iter().any(|(k, _)| k == SERVICE_TOKEN_HEADER) { (404, r#"{"ok":false,"error":"There is no function \"\""}"#) } else { (401, r#"{"ok":false,"error":"This process answers signed calls only"}"#) });
        assert_eq!(r, Ok(true));
        assert_eq!(seen, ["POST http://127.0.0.1:9/_lyn/rpc", "GET http://127.0.0.1:9/_lyn/rpc"]);
        // (also 400 for the call)
        assert_eq!(ask(|req| if req.method == "POST" { (400, r#"{"ok":false}"#) } else { (401, r#"{"ok":false,"error":"This process answers signed calls only"}"#) }).0, Ok(true));
        // another Lyn app, that reads no token: no such function, signed or not; its GET is a page, or not found
        assert_eq!(ask(|_| (404, r#"{"ok":false,"error":"There is no function \"\""}"#)).0, Ok(false));
        assert_eq!(ask(|req| if req.method == "POST" { (404, r#"{"ok":false}"#) } else { (405, "") }).0, Ok(false));
        assert_eq!(ask(|req| if req.method == "POST" { (404, r#"{"ok":false}"#) } else { (200, "<!doctype html>") }).0, Ok(false));
        assert_eq!(ask(|req| if req.method == "POST" { (404, r#"{"ok":false}"#) } else { (401, r#"{"ok":false,"error":"Sign in"}"#) }).0, Ok(false));
        assert_eq!(ask(|req| if req.method == "POST" { (404, r#"{"ok":false}"#) } else { (401, "not json") }).0, Ok(false));
        // another service, or this one with another key: the signed call is refused, and nothing more is asked
        let (r, seen) = ask(|_| (401, r#"{"ok":false,"error":"This process answers signed calls only"}"#));
        assert_eq!((r, seen.len()), (Ok(false), 1));
        // a function that answers, a server that isn't Lyn
        assert_eq!(ask(|_| (200, r#"{"ok":true,"result":1}"#)).0, Ok(false));
        assert_eq!(ask(|_| (404, "Not Found")).0, Ok(false));
        assert_eq!(ask(|_| (500, r#"{"ok":false}"#)).0, Ok(false));
        // nobody there yet
        let client = OutboundClient::with_mock(|_| Err("Outbound connect failed: Connection refused".into()));
        assert!(is_worker_with(&client, "http://127.0.0.1:9", "reports", key).is_err());
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let client = OutboundClient::with_mock(move |_| {
            if c.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(OutboundResponse { status: 404, headers: vec![], body: br#"{"ok":false}"#.to_vec() })
            } else {
                Err("Outbound connect failed: Connection refused".into())
            }
        });
        assert!(is_worker_with(&client, "http://127.0.0.1:9", "reports", key).is_err());
        // a key that can't sign
        assert!(is_worker_with(&OutboundClient::with_mock(|_| unreachable!()), "http://127.0.0.1:9", "reports", "short").is_err());
    }

    /// Copies of a service share the folder: what one of them took, no other takes.
    #[test]
    fn a_token_counts_once_for_all_copies_on_a_computer() {
        let temp = crate::temp::Temp::new("lyn-seen");
        let dir = temp.join("seen");
        let copies: Vec<ReplayCache> = (0..4).map(|_| ReplayCache::directory(&dir).unwrap()).collect();
        for n in 0..50 {
            let (jti, start) = (format!("token {n}"), std::sync::Barrier::new(copies.len()));
            let taken: usize = std::thread::scope(|s| {
                let all: Vec<_> = copies.iter().map(|c| s.spawn(|| { start.wait(); c.check_and_record(&jti, now_unix() + 60) as usize })).collect();
                all.into_iter().map(|t| t.join().unwrap()).sum()
            });
            assert_eq!(taken, 1, "{jti}");
        }
        fs::remove_dir_all(&dir).unwrap();
        // Without the folder nothing can be noted, so nothing is taken
        assert!(!copies[0].check_and_record("another", now_unix() + 60));
    }

    #[test]
    fn service_tokens_are_single_use_and_mesh_fails_over_with_fresh_tokens() {
        let secret = "0123456789abcdef0123456789abcdef";
        let auth = ServiceAuth::new(secret).unwrap();
        let tok = auth
            .sign("gateway", "billing", "POST", "/_lyn/rpc", b"{}", "203.0.113.5", Some("u1"))
            .unwrap();
        let ok = auth.verify(&tok, "billing", "POST", "/_lyn/rpc", b"{}").unwrap();
        assert_eq!(ok.client_ip, "203.0.113.5");
        // Replay rejected (H-18)
        assert!(auth.verify(&tok, "billing", "POST", "/_lyn/rpc", b"{}").is_err());

        // Loop protection -> 508
        let mut mesh = Mesh::new("gateway", secret).unwrap().with_outbound(OutboundClient::with_mock(|req| {
            if req.url.contains("8081") {
                Ok(OutboundResponse { status: 503, headers: vec![], body: vec![] })
            } else {
                Ok(OutboundResponse { status: 200, headers: vec![], body: br#"{"ok":true,"result":99}"#.to_vec() })
            }
        }));
        mesh.load_split_env("billing=http://127.0.0.1:8081,http://127.0.0.1:8082");

        let mut req = Request::new("POST", "/_lyn/rpc");
        let res = mesh.forward_rpc("billing", "charge", &[Json::Int(10)], &req).unwrap();
        assert_eq!(res, Json::Int(99));

        // A call that may have run isn't sent to another copy, unless that does no harm
        let calls = Arc::new(Mutex::new(0));
        for (first, status) in [(Err("Outbound read error: timed out".to_string()), 0), (Ok(()), 500), (Ok(()), 502), (Err("Outbound connect failed: refused".to_string()), 0)] {
            for safe in [false, true] {
                *calls.lock().unwrap() = 0;
                let (n, first) = (calls.clone(), first.clone());
                let arrived = !matches!(&first, Err(e) if never_arrived(e));
                let mut m = Mesh::new("gateway", secret).unwrap().with_outbound(OutboundClient::with_mock(move |_| {
                    *n.lock().unwrap() += 1;
                    if *n.lock().unwrap() == 1 {
                        first.clone()?;
                        return Ok(OutboundResponse { status, headers: vec![], body: br#"{"ok":false,"error":"Internal Server Error"}"#.to_vec() });
                    }
                    Ok(OutboundResponse { status: 200, headers: vec![], body: br#"{"ok":true,"result":1}"#.to_vec() })
                }));
                m.load_split_env("billing=http://127.0.0.1:8081,http://127.0.0.1:8082");
                if safe {
                    m.safe_to_repeat(&["charge"]);
                }
                let r = m.forward_rpc("billing", "charge", &[], &req);
                let again = safe || !arrived;
                assert_eq!((*calls.lock().unwrap(), r.is_ok()), (1 + again as i32, again), "{status} {safe} {arrived}");
            }
        }

        // What the function says to its caller is passed on. A page of a proxy says nothing of the call: the other copy gets it,
        // and when there is none, that is no fault of the visitor
        for (answer, says) in [(r#"{"ok":false,"status":404,"error":"No such order","data":{"id":7}}"#, Some("No such order")), ("<h1>404 Not Found</h1>", None), ("", None), ("\"no\"", None), (r#"{"message":"Forbidden"}"#, None), (r#"{"error":{"code":7}}"#, None)] {
            for copies in ["http://127.0.0.1:8081", "http://127.0.0.1:8081,http://127.0.0.1:8082"] {
                let mut m = Mesh::new("gateway", secret).unwrap().with_outbound(OutboundClient::with_mock(move |req| {
                    let (status, body) = if req.url.contains("8081") { (404, answer) } else { (200, r#"{"ok":true,"result":1}"#) };
                    Ok(OutboundResponse { status, headers: vec![], body: body.as_bytes().to_vec() })
                }));
                m.load_split_env(&format!("billing={copies}"));
                match (m.forward_rpc("billing", "charge", &[], &req), says) {
                    (Err(e), Some(says)) => assert_eq!((e.status, e.message.as_str(), e.data.map(|d| d["id"].as_i64())), (404, says, Some(Some(7)))),
                    (Err(e), None) => assert!(e.status == 502 && !copies.contains("8082") && e.message.ends_with("doesn't answer right now. Please try again"), "{answer}: {e:?}"),
                    (Ok(n), says) => assert!(says.is_none() && copies.contains("8082") && n == Json::Int(1), "{answer}"),
                }
            }
        }

        // Where the services are is not for visitors
        let mut down = Mesh::new("gateway", secret).unwrap().with_outbound(OutboundClient::with_mock(|req| Err(format!("no answer from {}", req.url))));
        down.load_split_env("billing=http://10.1.2.3:8081");
        let says = down.forward_rpc("billing", "charge", &[], &req).unwrap_err();
        assert!(says.status == 502 && !says.message.contains("10.1.2.3") && !says.message.contains("billing"), "{says:?}");

        req.set_header(SERVICE_HOPS_HEADER, "8");
        assert_eq!(mesh.forward_rpc("billing", "charge", &[], &req).unwrap_err().status, 508);
    }
}
