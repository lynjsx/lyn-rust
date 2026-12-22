//! The requests that Studio's Profiler lists: the last ones, with their parameters, headers, payload, context, user, answer
//! and SQL. Only in development.
//!
//! Secrets are taken out before a request is kept: the headers that carry them, and values under keys such as `password` or
//! `token`. The arguments of a server function come by position, so they are matched with its parameters' names first. What
//! goes to such a column in the database is taken out too, and what looks like a password's hash, and what repeats a value
//! that was taken out of the request.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, RwLock};

use crate::db::QueryLogEntry;
use crate::http::app::RequestProfile;
use crate::http::request::parse_urlencoded;
use crate::json::Json;

const MAX_ENTRIES: usize = 80;
const MAX_BODY: usize = 4096;
const MAX_QUERIES: usize = 50;
const MASK: &str = "••••••••";
const HEADERS: [&str; 6] = ["cookie", "set-cookie", "authorization", "x-csrf-token", "x-api-key", "proxy-authorization"];
const KEYS: [&str; 10] = ["password", "passwd", "pwd", "passphrase", "secret", "token", "api_key", "apikey", "private_key", "credit_card"];
const SHORT_KEYS: [&str; 2] = ["cvv", "ssn"];

type Who = Arc<dyn Fn(&str) -> Json + Send + Sync>;

/// The last requests, for Studio.
#[derive(Clone, Default)]
pub struct Profiler {
    entries: Arc<Mutex<VecDeque<Json>>>,
    /// The parameters of each server function, as its arguments come without their names
    params: Arc<RwLock<BTreeMap<String, Vec<String>>>>,
    who: Arc<RwLock<Option<Who>>>,
}

impl Profiler {
    pub fn new() -> Self {
        Self::default()
    }

    /// The parameters of a server function, by which its arguments are looked at.
    pub fn know_function(&self, name: &str, params: &[&str]) {
        self.params.write().unwrap().insert(name.into(), params.iter().map(|p| p.to_string()).collect());
    }

    /// What Studio shows of a user, by their id: an object with `id`, `name` and `email`.
    pub fn know_users(&self, f: impl Fn(&str) -> Json + Send + Sync + 'static) {
        *self.who.write().unwrap() = Some(Arc::new(f));
    }

    pub fn record(&self, r: RequestProfile) {
        let entry = self.entry(r);
        let mut list = self.entries.lock().unwrap();
        list.push_front(entry);
        list.truncate(MAX_ENTRIES);
    }

    /// The requests as Studio's `profiler` gives them, the newest first.
    pub fn entries(&self) -> Vec<Json> {
        self.entries.lock().unwrap().iter().cloned().collect()
    }

    pub fn clear(&self) {
        self.entries.lock().unwrap().clear();
    }

    fn entry(&self, r: RequestProfile) -> Json {
        let mut secrets = BTreeSet::new();
        let text = |s: &str| Json::from(s);
        let mut body = body_of(&r, &mut secrets);
        let mut rpc = Json::Null;
        if body.get("fn").is_some() || body.get("batch").is_some() {
            self.redact_call(&mut body, &mut secrets);
            rpc = body.clone();
        }
        let query = parse_urlencoded(&r.query);
        let map = |m: &BTreeMap<String, String>| sanitize(&Json::from_pairs(m.iter().map(|(k, v)| (k.as_str(), Json::from(v.as_str())))), 0);
        let headers = |list: &[(String, String)]| Json::from_pairs(list.iter().map(|(k, v)| (k.as_str(), if HEADERS.contains(&k.to_ascii_lowercase().as_str()) { text(MASK) } else { text(v) })));
        let user = if r.user.is_empty() { Json::Null } else {
            let who = self.who.read().unwrap().clone();
            who.map_or_else(|| Json::from_pairs([("id", text(&r.user))]), |f| f(&r.user))
        };
        let of = |name: &str| r.response_headers.iter().find(|h| h.0.eq_ignore_ascii_case(name)).map_or("", |h| h.1.as_str());
        let preview = preview(&r.response_body, r.response_size, of("content-type"));
        let sql_ms: f64 = r.queries.iter().map(|q| q.duration_ms).sum();
        let route = r.route.as_ref().map_or(Json::Null, |(kind, pattern, handler)| {
            Json::from_pairs([("kind", text(kind)), ("pattern", text(pattern)), ("handler", text(handler)), ("params", map(&r.params))])
        });
        Json::from_pairs([
            ("id", Json::from(crate::crypto::random_hex(4).unwrap_or_else(|_| format!("{:08x}", r.id)))),
            ("time", Json::from(clock(r.timestamp as i64))),
            ("timestamp", Json::Float(r.timestamp)),
            ("method", text(&r.method)),
            ("uri", Json::from(address(&r.path, &r.query))),
            ("path", text(&r.path)),
            ("ip", text(&r.remote_ip)),
            ("status", Json::Int(r.status as i64)),
            ("durationMs", Json::Float(hundredths(r.duration_ms))),
            ("memoryMb", Json::Float(hundredths(peak_memory() as f64 / 1_048_576.0))),
            ("route", route),
            ("params", Json::from_pairs([("query", map(&query)), ("route", map(&r.params)), ("body", body), ("rpc", rpc)])),
            ("headers", headers(&r.headers)),
            ("context", Json::from_pairs([
                ("user", user),
                ("isImpersonating", Json::Bool(r.impersonating)),
                ("values", sanitize(&Json::from_pairs(r.contexts.iter().map(|(k, v)| (k.as_str(), v.clone()))), 0)),
            ])),
            ("response", Json::from_pairs([
                ("status", Json::Int(r.status as i64)),
                ("size", Json::from(r.response_size)),
                ("headers", headers(&r.response_headers)),
                ("preview", preview),
            ])),
            ("queryCount", Json::from(r.queries.len())),
            ("totalSqlMs", Json::Float(hundredths(sql_ms))),
            ("queries", Json::Array(r.queries.iter().take(MAX_QUERIES).map(|q| query_json(q, &secrets)).collect())),
            ("error", r.error.map_or(Json::Null, Json::from)),
        ])
    }

    /// Takes the secrets out of `{"fn": ..., "args": [...]}`, and of each call of a batch.
    fn redact_call(&self, call: &mut Json, secrets: &mut BTreeSet<String>) {
        if let Some(Json::Array(batch)) = call.get_mut("batch") {
            for c in batch {
                self.redact_call(c, secrets);
            }
            return;
        }
        let known = call.get("fn").and_then(Json::as_str).and_then(|f| self.params.read().unwrap().get(f).cloned());
        let Some(Json::Array(args)) = call.get_mut("args") else { return };
        for (i, v) in args.iter_mut().enumerate() {
            // (of a function that isn't there, nothing is kept that could be a secret)
            let secret = match &known {
                None => v.as_str().is_some(),
                Some(names) => names.get(i).or(names.last()).is_some_and(|n| is_secret(n)),
            };
            if secret {
                if let Some(s) = v.as_str() {
                    remember(s, secrets);
                }
                *v = Json::from(MASK);
            }
        }
    }
}

pub(crate) fn is_secret(key: &str) -> bool {
    let key = key.to_lowercase();
    KEYS.iter().chain(&SHORT_KEYS).any(|k| key.contains(k))
}

fn remember(v: &str, secrets: &mut BTreeSet<String>) {
    if !v.is_empty() && v != MASK {
        secrets.insert(v.into());
    }
}

fn collect(v: &Json, key: &str, depth: usize, secrets: &mut BTreeSet<String>) {
    match v {
        _ if depth > 6 => {}
        Json::Object(o) => o.iter().for_each(|(k, v)| collect(v, k, depth + 1, secrets)),
        Json::Array(a) => a.iter().for_each(|v| collect(v, key, depth + 1, secrets)),
        Json::Str(s) if is_secret(key) => remember(s, secrets),
        _ => {}
    }
}

/// `v` without its secrets, and not longer than somebody reads.
fn sanitize(v: &Json, depth: usize) -> Json {
    const MOST: usize = 100;
    if depth > 6 {
        return Json::from("…");
    }
    match v {
        Json::Object(o) => {
            let mut out: Vec<(String, Json)> = o.iter().take(MOST).map(|(k, v)| (k.clone(), if is_secret(k) { Json::from(MASK) } else { sanitize(v, depth + 1) })).collect();
            if o.len() > MOST {
                out.push(("…".into(), Json::from(format!("({} more)", o.len() - MOST))));
            }
            Json::Object(out)
        }
        Json::Array(a) => {
            let mut out: Vec<Json> = a.iter().take(MOST).map(|v| sanitize(v, depth + 1)).collect();
            if a.len() > MOST {
                out.push(Json::from(format!("… ({} more)", a.len() - MOST)));
            }
            Json::Array(out)
        }
        Json::Str(s) if s.len() > 1024 => Json::from(format!("{}…", cut(s, 1024))),
        other => other.clone(),
    }
}

/// The first `n` bytes of `s`, or a little less.
fn cut(s: &str, mut n: usize) -> &str {
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

fn body_of(r: &RequestProfile, secrets: &mut BTreeSet<String>) -> Json {
    let kind = r.headers.iter().find(|h| h.0.eq_ignore_ascii_case("content-type")).map(|h| h.1.to_ascii_lowercase()).unwrap_or_default();
    if kind.starts_with("multipart/") {
        return if r.form.as_object().is_some_and(|f| f.is_empty()) { Json::from(format!("multipart, {} bytes", r.body_size)) } else {
            collect(&r.form, "", 0, secrets);
            sanitize(&r.form, 0)
        };
    }
    let text = String::from_utf8_lossy(&r.body);
    let text = text.trim();
    if text.is_empty() {
        return Json::Null;
    }
    let mut parsed = None;
    if kind.contains("json") || text.starts_with(['{', '[']) {
        parsed = Json::parse(text).ok().filter(|j| matches!(j, Json::Object(_) | Json::Array(_)));
    }
    if parsed.is_none() && kind.contains("application/x-www-form-urlencoded") {
        parsed = Some(Json::from_pairs(parse_urlencoded(text).into_iter().map(|(k, v)| (k, Json::from(v)))));
    }
    match parsed {
        Some(j) => {
            collect(&j, "", 0, secrets);
            sanitize(&j, 0)
        }
        // (JSON that is cut off, or wrong, can still have a secret in it)
        None if kind.contains("json") => Json::from(format!("JSON that can't be read, {} bytes", r.body_size)),
        None if text.len() > MAX_BODY || r.body_size > r.body.len() => Json::from(format!("{}… (truncated)", cut(text, text.len().min(MAX_BODY)))),
        None => Json::from(text),
    }
}

fn preview(body: &[u8], size: usize, kind: &str) -> Json {
    if body.is_empty() {
        return Json::Null;
    }
    if kind.contains("json") {
        return match std::str::from_utf8(body).ok().and_then(|t| Json::parse(t).ok()) {
            Some(j) => sanitize(&j, 0),
            None => Json::from(format!("JSON, {} bytes", size)),
        };
    }
    let Ok(text) = std::str::from_utf8(body).or_else(|e| if e.error_len().is_none() { std::str::from_utf8(&body[..e.valid_up_to()]) } else { Err(e) }) else {
        return Json::from(format!("{} bytes", size));
    };
    if text.len() > 512 || size > body.len() { Json::from(format!("{}…", cut(text, text.len().min(512)))) } else { Json::from(text) }
}

fn address(path: &str, query: &str) -> String {
    if query.is_empty() {
        return path.into();
    }
    let parts: Vec<String> = query.split('&').map(|p| match p.split_once('=') {
        Some((k, _)) if is_secret(&crate::http::security::percent_decode(k).unwrap_or_else(|| k.into())) => format!("{}={}", k, MASK),
        _ => p.to_string(),
    }).collect();
    format!("{}?{}", path, parts.join("&"))
}

fn query_json(q: &QueryLogEntry, secrets: &BTreeSet<String>) -> Json {
    let columns = columns_of(&q.sql);
    let bindings = q.bindings.iter().enumerate().map(|(i, v)| {
        let secret = columns.get(i).is_some_and(|c| is_secret(c))
            || v.as_str().is_some_and(|s| secrets.contains(s) || ["$2a$", "$2b$", "$2x$", "$2y$", "$argon2", "$pbkdf2"].iter().any(|h| s.starts_with(h)));
        if secret { Json::from(MASK) } else { sanitize(v, 0) }
    });
    Json::from_pairs([
        ("sql", Json::from(q.sql.as_str())),
        ("bindings", Json::Array(bindings.collect())),
        ("rows", Json::from(q.row_count)),
        ("durationMs", Json::Float((q.duration_ms * 1000.0).round() / 1000.0)),
    ])
}

/// The column that each `?` of `sql` is compared with or goes into ("" when it can't be told), in their order.
fn columns_of(sql: &str) -> Vec<String> {
    // Without what is in quotes, where a ? is only a letter
    let mut plain = String::with_capacity(sql.len());
    let mut inside = false;
    for c in sql.chars() {
        if c == '\'' {
            inside = !inside;
            plain.push(c);
        } else if !inside {
            plain.push(c);
        }
    }
    let upper = plain.to_ascii_uppercase();
    let name = |s: &str| s.trim().trim_matches(['"', '`', '[', ']']).trim().to_string();
    // INSERT INTO t (a, b) VALUES (?, ?), (?, ?)
    let values = upper.trim_start().starts_with("INSERT").then(|| upper.find("VALUES")).flatten().filter(|v| plain[..*v].contains('('));
    let into: Vec<String> = values.map_or(vec![], |v| plain[plain.find('(').unwrap_or(0) + 1..v].trim_end().trim_end_matches(')').split(',').map(name).collect());
    let end = values.and_then(|v| ["ON CONFLICT", "ON DUPLICATE", "RETURNING"].iter().filter_map(|w| upper[v..].find(w)).min().map(|n| v + n)).unwrap_or(plain.len());
    let mut out = Vec::new();
    for (at, _) in plain.match_indices('?') {
        let before = &plain[..at];
        out.push(match values {
            Some(v) if at > v && at < end => {
                let row = &before[before[v..].rfind('(').map_or(v, |n| v + n)..];
                into.get(row.matches('?').count()).cloned().unwrap_or_default()
            }
            _ => compared(before),
        });
    }
    out
}

/// The name before `= ?`, `LIKE ?`, `IN (?, ?`...
fn compared(before: &str) -> String {
    let mut s = before.trim_end();
    // (the others of a list)
    while let Some(rest) = s.strip_suffix(',').map(str::trim_end).and_then(|r| r.strip_suffix('?')) {
        s = rest.trim_end();
    }
    let upper = s.to_ascii_uppercase();
    if let Some(rest) = upper.strip_suffix('(').map(str::trim_end).and_then(|r| r.strip_suffix("IN")) {
        s = &s[..rest.len()];
    } else if upper.ends_with("LIKE") {
        s = &s[..s.len() - 4];
    } else {
        let cut = s.trim_end_matches(['=', '<', '>', '!']);
        if cut.len() == s.len() {
            return String::new();
        }
        s = cut;
    }
    let s = s.trim_end();
    let s = s.strip_suffix("NOT").or(s.strip_suffix("not")).unwrap_or(s).trim_end().trim_end_matches(['"', '`', ']']);
    let start = s.rfind(|c: char| !(c.is_alphanumeric() || c == '_')).map_or(0, |i| i + s[i..].chars().next().map_or(1, char::len_utf8));
    s[start..].to_string()
}

fn hundredths(n: f64) -> f64 {
    (n * 100.0).round() / 100.0
}

/// The time of day where this computer is, as 14:02:11.
pub(crate) fn clock(unix: i64) -> String {
    #[cfg(all(unix, target_pointer_width = "64"))]
    {
        // (struct tm: seconds, minutes and hours come first, and it is shorter than this everywhere)
        unsafe extern "C" {
            fn localtime_r(t: *const i64, out: *mut i32) -> *mut i32;
        }
        let mut tm = [0i64; 16];
        // SAFETY: `tm` is longer than a struct tm and aligned for it, and time_t has 64 bits here
        let done = unsafe { !localtime_r(&unix, tm.as_mut_ptr().cast()).is_null() };
        if done {
            let part = |i: usize| (tm[i / 2].to_ne_bytes(), i % 2 * 4);
            let int = |i: usize| {
                let (b, at) = part(i);
                i32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
            };
            return format!("{:02}:{:02}:{:02}", int(2), int(1), int(0));
        }
    }
    let s = unix.rem_euclid(86400);
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// The most memory that this process has had, in bytes (0 where that isn't known).
fn peak_memory() -> u64 {
    #[cfg(all(target_pointer_width = "64", any(target_os = "macos", target_os = "linux")))]
    {
        unsafe extern "C" {
            fn getrusage(who: i32, out: *mut i64) -> i32;
        }
        let mut usage = [0i64; 32];
        // SAFETY: a struct rusage is 144 bytes here; its fifth 8 bytes are ru_maxrss, after two struct timeval
        if unsafe { getrusage(0, usage.as_mut_ptr()) } == 0 {
            return usage[4].max(0) as u64 * if cfg!(target_os = "linux") { 1024 } else { 1 };
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(kind: &str, body: &str, sql: &[(&str, &[&str])]) -> Json {
        let p = Profiler::new();
        p.know_function("sign_in", &["email", "password"]);
        p.know_users(|id| Json::from_pairs([("id", Json::from(id)), ("name", Json::from("Ann"))]));
        p.record(RequestProfile {
            id: 1,
            method: "POST".into(),
            path: "/_lyn/rpc".into(),
            query: "a=1&reset_token=abc".into(),
            status: 200,
            user: "7".into(),
            timestamp: 1_797_000_000.5,
            headers: vec![("content-type".into(), kind.into()), ("cookie".into(), "lyn_session=s3".into())],
            body: body.into(),
            body_size: body.len(),
            response_headers: vec![("Content-Type".into(), "application/json".into()), ("Set-Cookie".into(), "a=b".into())],
            response_body: br#"{"ok":true,"token":"xyz"}"#.to_vec(),
            response_size: 25,
            queries: sql.iter().map(|(s, b)| QueryLogEntry { sql: s.to_string(), bindings: b.iter().map(|b| Json::from(*b)).collect(), duration_ms: 1.0, row_count: 1 }).collect(),
            ..Default::default()
        });
        p.entries().remove(0)
    }

    #[test]
    fn keeps_no_secrets() {
        let call = r#"{"batch":[{"fn":"sign_in","args":["ann@lyn.test","correct horse"]},{"fn":"other","args":["x",3]}]}"#;
        let e = asked("application/json", call, &[
            ("SELECT * FROM users WHERE email = ? AND api_key = ?", &["ann@lyn.test", "k1"]),
            ("INSERT INTO users (email, \"password_hash\") VALUES (?, ?), (?, ?)", &["a", "h1", "b", "h2"]),
            ("SELECT 1 WHERE note = '?' AND x IN (?, ?)", &["correct horse", "$pbkdf2-sha256$1"]),
        ]);
        let all = e.to_json_string();
        for secret in ["correct horse", "k1", "h1", "h2", "$pbkdf2", "s3", "a=b", "xyz", "reset_token=abc", "\"abc\"", "\"x\""] {
            assert!(!all.contains(secret), "{secret} in {all}");
        }
        for kept in ["ann@lyn.test", "\"a\"", "\"b\"", "\"name\":\"Ann\"", "\"queryCount\":3", "reset_token=••••••••"] {
            assert!(all.contains(kept), "no {kept} in {all}");
        }
        assert_eq!(e.get("params").unwrap().get("rpc"), e.get("params").unwrap().get("body"));
        assert_eq!(e.get("id").unwrap().as_str().unwrap().len(), 8);
        let e = asked("application/x-www-form-urlencoded", "name=Ann&password=secret1", &[("UPDATE a SET b = ?", &["secret1"])]);
        assert!(e.to_json_string().contains("\"name\":\"Ann\"") && !e.to_json_string().contains("secret1"));
    }

    /// Bodies of every kind, whole, cut off, and not what they say they are.
    #[test]
    fn a_body_of_any_kind() {
        let kept = |kind: &str, body: &[u8], size: usize| {
            let r = RequestProfile { headers: vec![("Content-Type".into(), kind.into())], body: body.to_vec(), body_size: size, form: Json::object(), ..Default::default() };
            body_of(&r, &mut BTreeSet::new()).to_json_string()
        };
        let whole = |kind: &str, body: &str| kept(kind, body.as_bytes(), body.len());
        assert_eq!((whole("text/plain", "  \n"), whole("text/plain", "é🫖\0")), ("null".into(), "\"é🫖\\u0000\"".into()));
        assert_eq!(kept("text/plain", b"tea", 9_000_000), "\"tea… (truncated)\"");
        assert_eq!(whole("text/plain", &"é".repeat(MAX_BODY)).chars().count(), MAX_BODY / 2 + "\"… (truncated)\"".chars().count());
        // (what can't be read could have a password in it)
        assert_eq!(whole("application/json", r#"{"password":"hun"#), r#""JSON that can't be read, 16 bytes""#);
        assert_eq!(whole("application/json", "7"), r#""JSON that can't be read, 1 bytes""#);
        assert_eq!(whole("", r#"{"password":"hunter2","n":9007199254740993}"#), format!(r#"{{"password":"{MASK}","n":9007199254740993}}"#));
        assert_eq!(whole("multipart/form-data; boundary=x", "--x"), r#""multipart, 3 bytes""#);
        let many = Json::Object((0..150).map(|i| (format!("k{i}"), Json::Int(i))).collect());
        let cut = sanitize(&many, 0);
        assert_eq!((cut.as_object().unwrap().len(), cut["…"].as_str()), (101, Some("(50 more)")));
        let deep = (0..20).fold(Json::Null, |v, _| Json::Array(vec![v]));
        assert_eq!(sanitize(&deep, 0).to_json_string(), r#"[[[[[[["…"]]]]]]]"#);

        let shown = |kind: &str, body: &[u8], size: usize| preview(body, size, kind).to_json_string();
        assert_eq!((shown("text/html", b"", 0), shown("application/json", b"{\"a\":", 5000), shown("image/png", &[0x89, 0xff, 0xfe, 1], 4)), ("null".into(), "\"JSON, 5000 bytes\"".into(), "\"4 bytes\"".into()));
        assert_eq!(shown("text/html", &"é".as_bytes()[..1], 5000), "\"…\"", "cut in the middle of a letter");
        assert_eq!(shown("text/html", "é".repeat(400).as_bytes(), 800), format!("\"{}…\"", "é".repeat(256)));
    }

    #[test]
    fn keeps_the_last_ones_and_cuts_what_is_long() {
        let p = Profiler::new();
        for i in 0..100 {
            p.record(RequestProfile { path: format!("/{i}"), ..Default::default() });
        }
        assert_eq!((p.entries().len(), p.entries()[0].get("path").and_then(Json::as_str)), (80, Some("/99")));
        p.clear();
        assert!(p.entries().is_empty());
        assert_eq!(sanitize(&Json::from("é".repeat(900)), 0).as_str().unwrap().len(), 1024 + "…".len());
        assert_eq!(sanitize(&Json::from(vec![1; 200]), 0).as_array().unwrap().len(), 101);
        assert_eq!(columns_of("SELECT a FROM b WHERE c LIKE ? OR [d] <> ? OR e NOT IN (?, ?) LIMIT ?"), ["c", "d", "e", "e", ""]);
        assert_eq!(clock(0).len(), 8);
        assert!(clock(1_797_000_059).ends_with(":59") && cfg!(not(any(target_os = "macos", target_os = "linux"))) | (peak_memory() > 1 << 20));
    }
}
