//! HTTP Middleware Pipeline, default SecurityHeaders (H-05), CORS, CSRF verification (H-07),
//! and bounded in-memory / file-backed RateLimiter (H-14).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::crypto::sha256_hex;
use crate::http::request::Request;
use crate::http::response::Response;
use crate::sync::Held;

pub const MAX_MEMORY_BUCKETS: usize = 10_000;

/// Default security headers applied to every `App` response unless overridden or disabled (H-05).
#[derive(Debug, Clone)]
pub struct SecurityHeaders {
    pub headers: Vec<(String, String)>,
    pub hsts_max_age: Option<u64>,
}

impl Default for SecurityHeaders {
    fn default() -> Self {
        Self {
            headers: vec![
                ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
                ("X-Frame-Options".to_string(), "SAMEORIGIN".to_string()),
                (
                    "Referrer-Policy".to_string(),
                    "strict-origin-when-cross-origin".to_string(),
                ),
                (
                    "Cross-Origin-Opener-Policy".to_string(),
                    "same-origin".to_string(),
                ),
                (
                    "Permissions-Policy".to_string(),
                    "camera=(), microphone=(), geolocation=()".to_string(),
                ),
            ],
            hsts_max_age: Some(31_536_000),
        }
    }
}

impl SecurityHeaders {
    pub fn apply(&self, res: &mut Response, is_https: bool) {
        for (k, v) in &self.headers {
            if !v.is_empty() && res.header(k).is_none() {
                let _ = res.set_header(k, v);
            }
        }
        if is_https {
            if let Some(max_age) = self.hsts_max_age {
                if res.header("Strict-Transport-Security").is_none() {
                    let _ = res.set_header(
                        "Strict-Transport-Security",
                        &format!("max-age={}; includeSubDomains", max_age),
                    );
                }
            }
        }
    }

    pub fn with_override(mut self, name: &str, value: &str) -> Self {
        self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        if !value.is_empty() {
            self.headers.push((name.to_string(), value.to_string()));
        }
        self
    }
}

/// Configurable CORS middleware (NEVER applied to `/_lyn/studio`, `/_lyn/hmr`, or `/_lyn/admin` — H-01).
#[derive(Debug, Clone)]
pub struct Cors {
    pub allowed_origins: Vec<String>,
    pub allowed_methods: Vec<String>,
    pub allowed_headers: Vec<String>,
    pub allow_credentials: bool,
    pub max_age: u32,
}

impl Default for Cors {
    fn default() -> Self {
        Self {
            allowed_origins: Vec::new(),
            allowed_methods: vec![
                "GET".into(),
                "POST".into(),
                "PUT".into(),
                "PATCH".into(),
                "DELETE".into(),
                "OPTIONS".into(),
            ],
            allowed_headers: vec!["Content-Type".into(), "Authorization".into(), "X-Lyn-Rpc".into()],
            allow_credentials: false,
            max_age: 600,
        }
    }
}

impl Cors {
    pub fn apply(&self, req: &Request, res: &mut Response) {
        let everyone = self.allowed_origins.iter().any(|o| o == "*") && !self.allow_credentials;
        if !everyone && self.allowed_origins.iter().all(|o| o == "*") {
            return; // (nobody)
        }
        // What every site may read is the same answer for all of them, and for whoever names none: a cache gives it to the next
        let allow_origin = if everyone {
            Some("*".to_string())
        } else {
            vary_by_origin(res);
            req.header("origin").filter(|origin| self.allowed_origins.iter().any(|o| o.eq_ignore_ascii_case(origin))).map(String::from)
        };
        if let Some(ao) = allow_origin {
            let _ = res.set_header("Access-Control-Allow-Origin", &ao);
            let _ = res.set_header("Access-Control-Allow-Methods", &self.allowed_methods.join(", "));
            let _ = res.set_header("Access-Control-Allow-Headers", &self.allowed_headers.join(", "));
            if self.allow_credentials {
                let _ = res.set_header("Access-Control-Allow-Credentials", "true");
            }
        }
    }
}

/// Says that the answer isn't the same for every site, beside what the app says that it depends on. Also when the request names
/// no site: a cache would give its answer, which allows nobody, to the page of one that may read it.
fn vary_by_origin(res: &mut Response) {
    let mut on: Vec<String> = res.headers.iter().filter(|h| h.0.eq_ignore_ascii_case("vary")).flat_map(|h| h.1.split(',')).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).collect();
    if !on.iter().any(|v| v == "*" || v.eq_ignore_ascii_case("origin")) {
        on.push("Origin".into());
        let _ = res.set_header("Vary", &on.join(", "));
    }
}

/// Verifies same-origin / non-cross-site browser requests (H-07).
pub fn verify_same_origin(req: &Request, trusted_origins: &[String]) -> bool {
    if let Some(origin) = req.header("origin") {
        let o = origin.trim();
        if o.eq_ignore_ascii_case("null") {
            return false;
        }
        if trusted_origins.iter().any(|t| t.eq_ignore_ascii_case(o)) {
            return true;
        }
        if let Some(host) = req.header("host") {
            if let Some(pos) = o.find("://") {
                let ohost = o[pos + 3..].split('/').next().unwrap_or("");
                if !ohost.eq_ignore_ascii_case(host.trim()) {
                    return false;
                }
            } else {
                return false;
            }
        }
    }
    if let Some(sfs) = req.header("sec-fetch-site") {
        if sfs.trim().eq_ignore_ascii_case("cross-site") {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone)]
struct Bucket {
    count: u32,
    reset_at: u64,
}

#[derive(Debug, Clone)]
pub struct RateLimitResult {
    pub allowed: bool,
    pub remaining: u32,
    pub retry_after: u64,
}

/// Bounded in-memory (and optional file-backed 0700/0600) RateLimiter (H-14).
#[derive(Clone)]
pub struct RateLimiter {
    buckets: Arc<Mutex<BTreeMap<String, Bucket>>>,
    max_buckets: usize,
    dir: Option<PathBuf>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl RateLimiter {
    pub fn new() -> Self {
        Self {
            buckets: Arc::new(Mutex::new(BTreeMap::new())),
            max_buckets: MAX_MEMORY_BUCKETS,
            dir: None,
        }
    }

    pub fn with_max_buckets(max_buckets: usize) -> Self {
        Self {
            buckets: Arc::new(Mutex::new(BTreeMap::new())),
            max_buckets: max_buckets.max(1),
            dir: None,
        }
    }

    /// Configures a file-backed bucket directory created with mode `0700` on Unix (H-14, H-30).
    pub fn with_directory(mut self, dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let path = dir.into();
        fs::create_dir_all(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
        }
        self.dir = Some(path);
        Ok(self)
    }

    pub fn check(&self, key: &str, max_attempts: u32, decay_seconds: u64) -> RateLimitResult {
        let now = now_unix();
        if let Some(dir) = &self.dir {
            return self.check_file(dir, key, max_attempts, decay_seconds, now);
        }
        let mut map = self.buckets.lock().held();
        if let Some(b) = map.get_mut(key) {
            if now >= b.reset_at {
                b.count = 1;
                b.reset_at = in_secs(decay_seconds);
                return RateLimitResult {
                    allowed: true,
                    remaining: max_attempts.saturating_sub(1),
                    retry_after: 0,
                };
            }
            if b.count >= max_attempts {
                return RateLimitResult {
                    allowed: false,
                    remaining: 0,
                    retry_after: b.reset_at.saturating_sub(now),
                };
            }
            b.count += 1;
            return RateLimitResult {
                allowed: true,
                remaining: max_attempts.saturating_sub(b.count),
                retry_after: 0,
            };
        }

        // Evict expired entries first, then oldest reset_at if still at capacity (H-14)
        if map.len() >= self.max_buckets {
            map.retain(|_, b| now < b.reset_at);
            while map.len() >= self.max_buckets {
                if let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, b)| b.reset_at)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_key);
                } else {
                    break;
                }
            }
        }

        map.insert(
            key.to_string(),
            Bucket {
                count: 1,
                reset_at: in_secs(decay_seconds),
            },
        );
        RateLimitResult {
            allowed: true,
            remaining: max_attempts.saturating_sub(1),
            retry_after: 0,
        }
    }

    pub fn bucket_count(&self) -> usize {
        self.buckets.lock().held().len()
    }

    /// Whether something was counted for `key` that still counts.
    pub fn is_counted(&self, key: &str) -> bool {
        let now = now_unix();
        match &self.dir {
            Some(dir) => fs::read_to_string(bucket_file(dir, key)).ok().and_then(|t| t.trim().split_once(':')?.1.parse::<u64>().ok()).is_some_and(|until| now < until),
            None => self.buckets.lock().held().get(key).is_some_and(|b| now < b.reset_at),
        }
    }

    /// Starts to count again for `key`.
    pub fn forget(&self, key: &str) {
        match &self.dir {
            Some(dir) => drop(fs::remove_file(bucket_file(dir, key))),
            None => drop(self.buckets.lock().held().remove(key)),
        }
    }

    fn check_file(&self, dir: &PathBuf, key: &str, max_attempts: u32, decay_seconds: u64, now: u64) -> RateLimitResult {
        let path = bucket_file(dir, key);
        let (mut count, mut reset_at) = if let Ok(raw) = fs::read_to_string(&path) {
            let mut parts = raw.trim().split(':');
            let c = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let r = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            (c, r)
        } else {
            (0u32, 0u64)
        };
        if now >= reset_at {
            count = 0;
            reset_at = in_secs(decay_seconds);
        }
        if count >= max_attempts {
            return RateLimitResult {
                allowed: false,
                remaining: 0,
                retry_after: reset_at.saturating_sub(now),
            };
        }
        count += 1;
        let _ = fs::write(&path, format!("{}:{}", count, reset_at));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        RateLimitResult {
            allowed: true,
            remaining: max_attempts.saturating_sub(count),
            retry_after: 0,
        }
    }
}

fn bucket_file(dir: &std::path::Path, key: &str) -> PathBuf {
    dir.join(format!("{}.rl", &sha256_hex(key.as_bytes())[..32]))
}

pub type MiddlewareFn = Arc<dyn Fn(&mut Request, &dyn Fn(&mut Request) -> Response) -> Response + Send + Sync>;

#[derive(Clone, Default)]
pub struct Pipeline {
    middlewares: Vec<(String, MiddlewareFn)>,
}

impl Pipeline {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, name: impl Into<String>, mw: MiddlewareFn) {
        self.middlewares.push((name.into(), mw));
    }

    pub fn names(&self) -> Vec<String> {
        self.middlewares.iter().map(|(n, _)| n.clone()).collect()
    }

    pub fn run(&self, req: &mut Request, final_handler: &dyn Fn(&mut Request) -> Response) -> Response {
        run_chain(&self.middlewares, req, final_handler)
    }
}

fn run_chain(
    mws: &[(String, MiddlewareFn)],
    req: &mut Request,
    final_handler: &dyn Fn(&mut Request) -> Response,
) -> Response {
    if let Some((_, first)) = mws.first() {
        let rest = &mws[1..];
        first(req, &|r| run_chain(rest, r, final_handler))
    } else {
        final_handler(req)
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The time in so many seconds. "For ever" (`u64::MAX`) is the last one that a database can keep, not one long ago.
pub(crate) fn in_secs(secs: u64) -> u64 {
    now_unix().saturating_add(secs).min(i64::MAX as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_bounds_memory_and_enforces_limits() {
        let rl = RateLimiter::with_max_buckets(5);
        for i in 0..12 {
            let res = rl.check(&format!("ip:{}", i), 2, 60);
            assert!(res.allowed);
        }
        assert!(rl.bucket_count() <= 5);
        assert!(rl.check("hot", 2, 60).allowed);
        assert!(rl.check("hot", 2, 60).allowed);
        assert!(!rl.check("hot", 2, 60).allowed);
    }

    /// In memory, and in files that several processes share.
    #[test]
    fn what_was_counted_can_be_asked_and_forgotten() {
        let temp = crate::temp::Temp::new("lyn_limits");
        let dir = temp.join("limits");
        let files = RateLimiter::new().with_directory(&dir).unwrap();
        for (rl, other) in [(RateLimiter::new(), None), (files.clone(), Some(RateLimiter::new().with_directory(&dir).unwrap()))] {
            let other = other.unwrap_or_else(|| rl.clone());
            let key = "account ../é🫖\0";
            assert!(!rl.is_counted(key));
            assert!(rl.check(key, 1, 60).allowed && other.is_counted(key) && !other.is_counted("another"));
            let r = other.check(key, 1, 60);
            assert!(!r.allowed && (59..=60).contains(&r.retry_after), "{}", r.retry_after);
            other.forget(key);
            assert!(!rl.is_counted(key) && rl.check(key, 1, 60).allowed);
            assert!(rl.check("over", 1, 0).allowed && !rl.is_counted("over") && rl.check("over", 1, 0).allowed, "its time is up at once");
        }
        // A file that says nothing counts nothing
        for f in fs::read_dir(&dir).unwrap().flatten() {
            fs::write(f.path(), "junk").unwrap();
        }
        assert!(!files.is_counted("account ../é🫖\0") && files.check("account ../é🫖\0", 1, 60).allowed);
    }

    #[test]
    fn security_headers_defaults_and_https_hsts() {
        let sh = SecurityHeaders::default();
        let mut res_http = Response::text(200, "ok");
        sh.apply(&mut res_http, false);
        assert_eq!(res_http.header("X-Frame-Options"), Some("SAMEORIGIN"));
        assert_eq!(res_http.header("Cross-Origin-Opener-Policy"), Some("same-origin"));
        assert!(res_http.header("Strict-Transport-Security").is_none());

        let mut res_https = Response::text(200, "ok");
        sh.apply(&mut res_https, true);
        assert!(res_https.header("Strict-Transport-Security").is_some());
    }

    /// "For ever" isn't over at once.
    #[test]
    fn a_time_without_an_end() {
        assert_eq!(in_secs(u64::MAX), i64::MAX as u64);
        assert!((60..=61).contains(&(in_secs(60) - now_unix())));
        let temp = crate::temp::Temp::new("lyn_for_ever");
        for rl in [RateLimiter::new(), RateLimiter::new().with_directory(temp.join("limits")).unwrap()] {
            assert!(rl.check("a", 1, 0).allowed && rl.check("a", 1, u64::MAX).allowed);
            let r = rl.check("a", 1, 60);
            assert!(!r.allowed && r.retry_after > 1 << 60, "{}", r.retry_after);
        }
    }

    /// Another site's page reads an answer only when the app names that site.
    #[test]
    fn sites_that_may_read_an_answer() {
        let answer = |cors: &Cors, origin: Option<&str>| {
            let mut req = Request::new("GET", "/");
            if let Some(o) = origin {
                req.set_header("Origin", o);
            }
            let mut res = Response::text(200, "ok");
            cors.apply(&req, &mut res);
            ["Access-Control-Allow-Origin", "Access-Control-Allow-Credentials", "Vary"].map(|h| res.header(h).unwrap_or("").to_string())
        };
        let cors = |origins: &[&str], signed_in: bool| Cors { allowed_origins: origins.iter().map(|o| o.to_string()).collect(), allow_credentials: signed_in, ..Default::default() };
        let (none, no, shop) = (["", "", ""], ["", "", "Origin"], "https://shop.example");
        assert_eq!([answer(&Cors::default(), Some(shop)), answer(&Cors::default(), None)], [none; 2]);
        // (a cache must not give this answer, which allows nobody, to the shop's page)
        assert_eq!(answer(&cors(&[shop], false), None), no);
        for other in ["https://shop.example.evil.example", "http://shop.example", "https://shop.example:444", "null", ""] {
            assert_eq!(answer(&cors(&[shop], true), Some(other)), no, "{other}");
        }
        assert_eq!(answer(&cors(&["https://a.example", shop], true), Some(shop)), [shop, "true", "Origin"]);
        // (one answer for all, also for a request that names no site: a cache may keep it for everybody)
        assert_eq!([answer(&cors(&["*"], false), Some(shop)), answer(&cors(&["*"], false), None)], [["*", "", ""]; 2]);
        assert_eq!(answer(&cors(&["*"], true), Some(shop)), none, "every site, signed in as the visitor: never");
        // What the app says that its answer depends on stays
        for (said, all) in [(&["Accept-Language"][..], "Accept-Language, Origin"), (&["Accept, origin"], "Accept, origin"), (&["*"], "*"), (&["Cookie", "Accept , "], "Cookie, Accept, Origin"), (&[""], "Origin")] {
            let mut res = Response::text(200, "ok");
            for v in said {
                res.append_header("Vary", v).unwrap();
            }
            cors(&[shop], false).apply(&Request::new("GET", "/"), &mut res);
            let vary: Vec<&str> = res.headers.iter().filter(|h| h.0 == "Vary").map(|h| h.1.as_str()).collect();
            assert_eq!(vary, [all], "{said:?}");
        }
    }

    #[test]
    fn a_change_comes_from_the_apps_own_pages() {
        let ok = |headers: &[(&str, &str)]| {
            let mut r = Request::new("POST", "/");
            r.set_header("Host", "app.test:8080");
            for (k, v) in headers {
                r.set_header(*k, *v);
            }
            verify_same_origin(&r, &["https://admin.example".into()])
        };
        for mine in [&[][..], &[("Origin", "http://app.test:8080")], &[("Origin", " HTTP://APP.test:8080 "), ("Sec-Fetch-Site", "same-origin")], &[("Origin", "https://admin.example"), ("Sec-Fetch-Site", "cross-site")]] {
            assert!(ok(mine), "{mine:?}");
        }
        for other in [("Origin", "null"), ("Origin", "http://app.test"), ("Origin", "http://app.test:8080.evil.example"), ("Origin", "app.test:8080"), ("Origin", "https://admin.example.evil.example"), ("Sec-Fetch-Site", " Cross-Site")] {
            assert!(!ok(&[other]), "{other:?}");
        }
    }

    #[test]
    fn headers_of_the_apps_own() {
        let sh = SecurityHeaders::default().with_override("x-frame-options", "DENY").with_override("Permissions-Policy", "");
        let mut res = Response::text(200, "ok");
        res.set_header("Referrer-Policy", "no-referrer").unwrap();
        sh.apply(&mut res, false);
        assert_eq!(["X-Frame-Options", "Permissions-Policy", "Referrer-Policy"].map(|h| res.header(h)), [Some("DENY"), None, Some("no-referrer")]);
    }
}
