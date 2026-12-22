//! The requests that Studio's Profiler lists: the last ones, with their parameters, headers, payload, context, user, answer
//! and SQL. Only in development.
//!
//! Secrets are taken out before a request is kept (`redact.rs`): the headers that carry them, and values under keys such as
//! `password` or `token`, also in what can't be read as JSON. The arguments of a server function come by position, so they
//! are matched with its parameters' names first. What goes to such a column in the database is taken out too, and wherever
//! else a value is repeated that was taken out once: the address, a header, an error.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, RwLock};

use super::redact::{is_secret, Secrets, MASK};
use crate::db::QueryLogEntry;
use crate::http::app::RequestProfile;
use crate::http::request::parse_urlencoded;
use crate::json::Json;

const MAX_ENTRIES: usize = 80;
const MAX_BODY: usize = 4096;
const MAX_QUERIES: usize = 50;
const HEADERS: [&str; 6] = ["cookie", "set-cookie", "authorization", "x-csrf-token", "x-api-key", "proxy-authorization"];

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
        let mut secrets = Secrets::default();
        let text = |s: &str| Json::from(s);
        let query = strings(&parse_urlencoded(&r.query));
        let params = strings(&r.params);
        secrets.collect(&query, "");
        secrets.collect(&params, "");
        let mut body = body_of(&r, &mut secrets);
        let mut rpc = Json::Null;
        if body.get("fn").is_some() || body.get("batch").is_some() {
            self.redact_call(&mut body, &mut secrets);
            rpc = body.clone();
        }
        let clean = |v: &Json| sanitize(v, 0, &secrets);
        // (Referer and Location have addresses)
        let headers = |list: &[(String, String)]| Json::from_pairs(list.iter().map(|(k, v)| (k.as_str(), if HEADERS.contains(&k.to_ascii_lowercase().as_str()) || is_secret(k) { text(MASK) } else { Json::from(secrets.redact(v)) })));
        let user = if r.user.is_empty() { Json::Null } else {
            let who = self.who.read().unwrap().clone();
            who.map_or_else(|| Json::from_pairs([("id", text(&r.user))]), |f| f(&r.user))
        };
        let of = |name: &str| r.response_headers.iter().find(|h| h.0.eq_ignore_ascii_case(name)).map_or("", |h| h.1.as_str());
        let preview = preview(&r.response_body, r.response_size, of("content-type"), &secrets);
        let sql_ms: f64 = r.queries.iter().map(|q| q.duration_ms).sum();
        let route = r.route.as_ref().map_or(Json::Null, |(kind, pattern, handler)| {
            Json::from_pairs([("kind", text(kind)), ("pattern", text(pattern)), ("handler", text(handler)), ("params", clean(&params))])
        });
        Json::from_pairs([
            ("id", Json::from(crate::crypto::random_hex(4).unwrap_or_else(|_| format!("{:08x}", r.id)))),
            ("time", Json::from(clock(r.timestamp as i64))),
            ("timestamp", Json::Float(r.timestamp)),
            ("method", text(&r.method)),
            ("uri", Json::from(secrets.redact(&if r.query.is_empty() { r.path.clone() } else { format!("{}?{}", r.path, r.query) }))),
            ("path", Json::from(secrets.forget(&r.path))),
            ("ip", text(&r.remote_ip)),
            ("status", Json::Int(r.status as i64)),
            ("durationMs", Json::Float(hundredths(r.duration_ms))),
            ("memoryMb", Json::Float(hundredths(peak_memory() as f64 / 1_048_576.0))),
            ("route", route),
            ("params", Json::from_pairs([("query", clean(&query)), ("route", clean(&params)), ("body", body), ("rpc", rpc)])),
            ("headers", headers(&r.headers)),
            ("context", Json::from_pairs([
                ("user", user),
                ("isImpersonating", Json::Bool(r.impersonating)),
                ("values", clean(&Json::from_pairs(r.contexts.iter().map(|(k, v)| (k.as_str(), v.clone()))))),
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
            ("error", r.error.map_or(Json::Null, |e| Json::from(secrets.redact(&e)))),
        ])
        .for_a_page()
    }

    /// Takes the secrets out of `{"fn": ..., "args": [...]}`, and of each call of a batch.
    fn redact_call(&self, call: &mut Json, secrets: &mut Secrets) {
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
                secrets.collect(v, "secret");
                *v = Json::from(MASK);
            }
        }
    }
}

fn strings(m: &BTreeMap<String, String>) -> Json {
    Json::from_pairs(m.iter().map(|(k, v)| (k.as_str(), Json::from(v.as_str()))))
}

/// `v` without its secrets, and not longer than somebody reads.
fn sanitize(v: &Json, depth: usize, secrets: &Secrets) -> Json {
    const MOST: usize = 100;
    if depth > 6 {
        return Json::from("…");
    }
    match v {
        Json::Object(o) => {
            let mut out: Vec<(String, Json)> = o.iter().take(MOST).map(|(k, v)| (k.clone(), if is_secret(k) { Json::from(MASK) } else { sanitize(v, depth + 1, secrets) })).collect();
            if o.len() > MOST {
                out.push(("…".into(), Json::from(format!("({} more)", o.len() - MOST))));
            }
            Json::Object(out)
        }
        Json::Array(a) => {
            let mut out: Vec<Json> = a.iter().take(MOST).map(|v| sanitize(v, depth + 1, secrets)).collect();
            if a.len() > MOST {
                out.push(Json::from(format!("… ({} more)", a.len() - MOST)));
            }
            Json::Array(out)
        }
        Json::Str(s) => {
            let s = secrets.forget(s);
            Json::from(if s.len() > 1024 { format!("{}…", cut(&s, 1024)) } else { s })
        }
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

fn body_of(r: &RequestProfile, secrets: &mut Secrets) -> Json {
    let kind = r.headers.iter().find(|h| h.0.eq_ignore_ascii_case("content-type")).map(|h| h.1.to_ascii_lowercase()).unwrap_or_default();
    if kind.starts_with("multipart/") {
        return if r.form.as_object().is_some_and(|f| f.is_empty()) { Json::from(format!("multipart, {} bytes", r.body_size)) } else {
            secrets.collect(&r.form, "");
            sanitize(&r.form, 0, secrets)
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
            secrets.collect(&j, "");
            sanitize(&j, 0, secrets)
        }
        None => {
            // (before the cut, which could leave half a secret)
            let shown = secrets.redact(text);
            let more = shown.len() > MAX_BODY || r.body_size > r.body.len();
            Json::from(if more { format!("{}… (truncated)", cut(&shown, shown.len().min(MAX_BODY))) } else { shown })
        }
    }
}

fn preview(body: &[u8], size: usize, kind: &str, secrets: &Secrets) -> Json {
    if body.is_empty() {
        return Json::Null;
    }
    if kind.contains("json") || body.trim_ascii_start().starts_with(b"{") || body.trim_ascii_start().starts_with(b"[") {
        if let Some(j) = std::str::from_utf8(body).ok().and_then(|t| Json::parse(t).ok()) {
            return sanitize(&j, 0, secrets);
        }
    }
    let Ok(text) = std::str::from_utf8(body).or_else(|e| if e.error_len().is_none() { std::str::from_utf8(&body[..e.valid_up_to()]) } else { Err(e) }) else {
        return Json::from(format!("{} bytes", size));
    };
    let shown = secrets.redact(text);
    Json::from(if shown.len() > 512 || size > body.len() { format!("{}…", cut(&shown, shown.len().min(512))) } else { shown })
}

fn query_json(q: &QueryLogEntry, secrets: &Secrets) -> Json {
    let columns = columns_of(&q.sql);
    let bindings = q.bindings.iter().enumerate().map(|(i, v)| {
        if columns.get(i).is_some_and(|c| is_secret(c)) || secrets.has(v) { Json::from(MASK) } else { sanitize(v, 0, secrets) }
    });
    Json::from_pairs([
        // (an app has one database, and no name for it)
        ("connection", Json::from("default")),
        ("sql", Json::from(secrets.forget(&q.sql))),
        ("bindings", Json::Array(bindings.collect())),
        ("rows", Json::from(q.row_count)),
        ("durationMs", Json::Float((q.duration_ms * 1000.0).round() / 1000.0)),
        ("time", Json::Float(q.at)),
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
            queries: sql.iter().map(|(s, b)| QueryLogEntry { sql: s.to_string(), bindings: b.iter().map(|b| Json::from(*b)).collect(), duration_ms: 1.0, row_count: 1, at: 1_797_000_000.25 }).collect(),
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

    /// Every place where a request can have one: the same value is nowhere in what is kept.
    #[test]
    fn a_secret_is_nowhere() {
        const SECRET: &str = "hunter2-Zoë \"x\"";
        let json = Json::from(SECRET).to_json_string();
        let encoded = crate::native::rt::url_encode(SECRET);
        let p = Profiler::new();
        p.know_function("sign_in", &["email", "password", "more"]);
        let keep = |r: RequestProfile| {
            p.record(r);
            let e = p.entries().remove(0);
            let all = e.to_json_string();
            assert!(!all.contains("hunter2") && !format!("{e:?}").contains("hunter2"), "{all}");
            e
        };
        let body = |kind: &str, body: &str| {
            let r = RequestProfile { headers: vec![("content-type".into(), kind.into())], body: body.as_bytes().to_vec(), body_size: body.len(), form: Json::object(), ..Default::default() };
            keep(r)["params"]["body"].clone()
        };
        for broken in [
            format!(r#"{{"email":"a@x.test","password":{json}"#),
            format!(r#"{{"email":"a@x.test","password":{}"#, &json[..json.len() - 3]),
            format!(r#"{{"email":"a@x.test","password" : {json},}}"#),
            format!(r#"{{"email":"a@x.test","user":{{"api-key":{json},"x":"#),
            format!(r#"{{"email":"a@x.test","tokens":["one",{json},"two"],"x":"#),
            format!(r#"{{"email":"a@x.test","token":{{"value":{json}}},"x":"#),
            format!(r#"{{"email":"a@x.test","fn":"sign_in","args":["me",{json}]"#),
            format!(r#"{{"email":"a@x.test","deep":{}{{"secret":{json}}}{}}}"#, "[".repeat(600), "]".repeat(600)),
        ] {
            for kind in ["application/json", "text/plain", ""] {
                assert!(body(kind, &broken).as_str().is_some_and(|b| b.contains("a@x.test")), "the rest is there to see: {broken}");
            }
        }
        // Cut off by the profiler itself, inside the value and just after it
        for at in [4060, 4080, 4090, 4096, 5000] {
            let b = body("application/json", &format!(r#"{{"note":"{}","password":{json}"#, "n".repeat(at - 26)));
            assert!(b.as_str().unwrap().len() < 4200);
        }
        assert_eq!(body("", &format!("email=a&api_key={encoded}&page=2")).as_str(), Some("email=a&api_key=••••••••&page=2"), "a form that doesn't say it is one");
        assert_eq!(body("application/x-www-form-urlencoded", &format!("email=a&user%5Bpassword%5D={encoded}")).to_json_string(), r#"{"email":"a","user[password]":"••••••••"}"#);

        // By position, in the address, headers, the database, the error, and where it is said again
        let call = format!(r#"{{"batch":[{{"fn":"sign_in","args":["a@x.test",{json},{{"apiKey":{json},"city":"Oslo"}}]}},{{"fn":"gone","args":[{json},7]}}]}}"#);
        let e = keep(RequestProfile {
            path: format!("/invite/{encoded}"),
            query: format!("token={encoded}&page=2"),
            params: [("token".to_string(), SECRET.to_string())].into(),
            route: Some(("page".into(), "/invite/{token}".into(), "Invite".into())),
            headers: vec![("referer".into(), format!("http://localhost/reset?token={encoded}&page=2")), ("x-session-token".into(), SECRET.into()), ("accept".into(), "text/html;q=0.9".into()), ("content-type".into(), "application/json".into())],
            body_size: call.len(),
            body: call.into_bytes(),
            contexts: vec![("greeting".into(), Json::from(format!("hello {SECRET}")))],
            response_headers: vec![("Location".into(), format!("/next?access_token={encoded}")), ("Set-Cookie".into(), SECRET.into())],
            response_body: format!("{}{SECRET}", ".".repeat(505)).into_bytes(),
            response_size: 520,
            queries: vec![QueryLogEntry { sql: format!("SELECT * FROM u WHERE x = ? /* {SECRET} */"), bindings: vec![Json::from(SECRET)], duration_ms: 0.1, row_count: 0, at: 1.5 }],
            error: Some(format!("no account a with {SECRET}")),
            ..Default::default()
        });
        assert_eq!((e["uri"].as_str(), e["path"].as_str(), e["error"].as_str()), (Some("/invite/••••••••?token=••••••••&page=2"), Some("/invite/••••••••"), Some("no account a with ••••••••")));
        assert_eq!((e["headers"]["referer"].as_str(), e["headers"]["accept"].as_str(), e["response"]["headers"]["Location"].as_str()), (Some("http://localhost/reset?token=••••••••&page=2"), Some("text/html;q=0.9"), Some("/next?access_token=••••••••")));
        assert_eq!(e["params"]["rpc"]["batch"].to_json_string(), r#"[{"fn":"sign_in","args":["a@x.test","••••••••",{"apiKey":"••••••••","city":"Oslo"}]},{"fn":"gone","args":["••••••••",7]}]"#);
        assert_eq!((e["route"]["params"]["token"].as_str(), e["queries"][0]["sql"].as_str(), e["context"]["values"]["greeting"].as_str()), (Some(MASK), Some("SELECT * FROM u WHERE x = ? /* •••••••• */"), Some("hello ••••••••")));
        assert_eq!(e["response"]["preview"].as_str(), Some(format!("{}••…", ".".repeat(505)).as_str()), "cut between two letters");

        // JSON under another type, and cut off
        for (kind, text, shown) in [("text/plain", format!(r#"{{"token":{json},"ok":true}}"#), r#"{"token":"••••••••","ok":true}"#), ("application/json", format!(r#"{{"token":{json},"ok"#), r#""{\"token\":\"••••••••\",\"ok""#)] {
            let r = RequestProfile { response_headers: vec![("content-type".into(), kind.into())], response_size: text.len(), response_body: text.into_bytes(), ..Default::default() };
            assert_eq!(keep(r)["response"]["preview"].to_json_string(), shown);
        }
    }

    #[test]
    fn what_is_no_secret_stays() {
        let e = asked("application/json", r#"{"className":"Card","page":7,"pwd":1,"note":"a password is needed","ssn":"123-45-6789","big":9007199254740993}"#, &[("SELECT 1 WHERE n = ?", &["1"])]);
        assert_eq!(e["params"]["body"].to_json_string(), r#"{"className":"Card","page":7,"pwd":"••••••••","note":"a password is needed","ssn":"••••••••","big":"9007199254740993"}"#);
        let q = &e["queries"][0];
        assert_eq!((q["bindings"].to_json_string().as_str(), q["connection"].as_str(), q["time"].as_f64()), (r#"["1"]"#, Some("default"), Some(1_797_000_000.25)), "a short one isn't looked for everywhere");
    }

    /// Bodies of every kind, whole, cut off, and not what they say they are.
    #[test]
    fn a_body_of_any_kind() {
        let kept = |kind: &str, body: &[u8], size: usize| {
            let r = RequestProfile { headers: vec![("Content-Type".into(), kind.into())], body: body.to_vec(), body_size: size, form: Json::object(), ..Default::default() };
            body_of(&r, &mut Secrets::default()).to_json_string()
        };
        let whole = |kind: &str, body: &str| kept(kind, body.as_bytes(), body.len());
        assert_eq!((whole("text/plain", "  \n"), whole("text/plain", "é🫖\0")), ("null".into(), "\"é🫖\\u0000\"".into()));
        assert_eq!(kept("text/plain", b"tea", 9_000_000), "\"tea… (truncated)\"");
        assert_eq!(whole("text/plain", &"é".repeat(MAX_BODY)).chars().count(), MAX_BODY / 2 + "\"… (truncated)\"".chars().count());
        // (what can't be read could have a password in it)
        assert_eq!(whole("application/json", r#"{"n":1,"password":"hun"#), format!(r#""{{\"n\":1,\"password\":\"{MASK}""#));
        assert_eq!(whole("application/json", "7"), "\"7\"");
        assert_eq!(whole("", r#"{"password":"hunter2","n":9007199254740993}"#), format!(r#"{{"password":"{MASK}","n":9007199254740993}}"#));
        assert_eq!(whole("multipart/form-data; boundary=x", "--x"), r#""multipart, 3 bytes""#);
        let many = Json::Object((0..150).map(|i| (format!("k{i}"), Json::Int(i))).collect());
        let none = Secrets::default();
        let cut = sanitize(&many, 0, &none);
        assert_eq!((cut.as_object().unwrap().len(), cut["…"].as_str()), (101, Some("(50 more)")));
        let deep = (0..20).fold(Json::Null, |v, _| Json::Array(vec![v]));
        assert_eq!(sanitize(&deep, 0, &none).to_json_string(), r#"[[[[[[["…"]]]]]]]"#);

        let shown = |kind: &str, body: &[u8], size: usize| preview(body, size, kind, &none).to_json_string();
        assert_eq!((shown("text/html", b"", 0), shown("application/json", b"{\"a\":", 5000), shown("image/png", &[0x89, 0xff, 0xfe, 1], 4)), ("null".into(), "\"{\\\"a\\\":…\"".into(), "\"4 bytes\"".into()));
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
        assert_eq!(sanitize(&Json::from("é".repeat(900)), 0, &Secrets::default()).as_str().unwrap().len(), 1024 + "…".len());
        assert_eq!(sanitize(&Json::from(vec![1; 200]), 0, &Secrets::default()).as_array().unwrap().len(), 101);
        assert_eq!(columns_of("SELECT a FROM b WHERE c LIKE ? OR [d] <> ? OR e NOT IN (?, ?) LIMIT ?"), ["c", "d", "e", "e", ""]);
        assert_eq!(clock(0).len(), 8);
        assert!(clock(1_797_000_059).ends_with(":59") && cfg!(not(any(target_os = "macos", target_os = "linux"))) | (peak_memory() > 1 << 20));
    }
}
