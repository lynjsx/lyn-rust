//! Signing in to the Admin Console, and its sessions.
//!
//! - Ten attempts in a minute from one address, and twenty in five minutes for one account from all addresses that it
//!   hasn't signed in from lately, so that many addresses can't guess one password between them (H-14).
//! - A name that isn't there takes as long as a wrong password (H-15).
//! - A session is a random token whose hash the server keeps (H-11). It remembers which password it was for: when that
//!   changes, or the account is no administrator's any more, it has ended.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::{only, refused, AdminPanel, ADMIN_ROLES};
use crate::auth::AuthUser;
use crate::crypto::{ct_eq, hex_encode, pbkdf2_hmac_sha256, random_hex, sha256_hex, verify_dummy_password, verify_password, DEFAULT_PBKDF2_ROUNDS};
use crate::db::{Connection, SqlValue};
use crate::dev::people::Person;
use crate::dev::port;
use crate::http::fields::Fields;
use crate::http::middleware::now_unix;
use crate::http::request::Request;
use crate::http::response::{CookieOptions, Response};
use crate::json::Json;

pub const ADMIN_SESSION_COOKIE: &str = "lyn_admin_session";
pub const ADMIN_SESSION_TTL_SECS: u64 = 8 * 3600;

const ADDRESS_ATTEMPTS: (u32, u64) = (10, 60);
const ACCOUNT_ATTEMPTS: (u32, u64) = (20, 300);
/// How long an address that signed in to an account isn't held up by what others try
const KNOWN_ADDRESS_SECS: u64 = 30 * 24 * 3600;
const TABLE: &str = "_lyn_admin_sessions";

/// How somebody signed in, which says when the session ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum How {
    /// With `LYN_ADMIN_PASSWORD`
    Password,
    /// As the app's own `admin_login` says
    App,
    /// With an account of `s.open_auth()`
    Account,
    /// Picked in development, without a password
    Picked,
}

impl How {
    const ALL: [(How, &'static str); 4] = [(How::Password, "password"), (How::App, "app"), (How::Account, "account"), (How::Picked, "picked")];

    fn name(self) -> &'static str {
        Self::ALL.iter().find(|h| h.0 == self).map_or("", |h| h.1)
    }
}

#[derive(Debug, Clone)]
pub(super) struct AdminSession {
    /// For the page: who it is
    pub id: String,
    pub name: String,
    pub email: String,
    pub role: String,
    /// The app's user that the Console's functions run for
    pub user: Option<String>,
    pub how: How,
    mark: String,
    expires_at: u64,
}

impl AdminSession {
    pub fn to_json(&self) -> Json {
        Person { id: self.id.clone(), name: self.name.clone(), email: self.email.clone(), role: self.role.clone() }.to_json()
    }
}

/// The sessions, by the hash of their token: in memory, or in a table of the app's database.
#[derive(Clone, Default)]
pub(super) struct Sessions {
    all: Arc<Mutex<BTreeMap<String, AdminSession>>>,
    db: Arc<Mutex<Option<Connection>>>,
}

impl Sessions {
    pub fn use_database(&self, db: &Connection) {
        *self.db.lock().unwrap() = Some(db.clone());
    }

    /// The database, once it has the table (made with the first session).
    fn table(&self, make: bool) -> Option<Connection> {
        let db = self.db.lock().unwrap().clone()?;
        if make {
            let sql = format!("CREATE TABLE IF NOT EXISTS {} (id TEXT PRIMARY KEY, data TEXT NOT NULL, expires_at INTEGER NOT NULL)", TABLE);
            return db.exec(&sql).ok().map(|_| db);
        }
        db.list_tables().ok()?.iter().any(|t| t == TABLE).then_some(db)
    }

    fn put(&self, token: &str, s: AdminSession) {
        let id = sha256_hex(token.as_bytes());
        if let Some(db) = self.table(true) {
            let text = |k: &str, v: &str| (k.to_string(), Json::from(v));
            let mut pairs = vec![text("id", &s.id), text("name", &s.name), text("email", &s.email), text("role", &s.role), text("how", s.how.name()), text("mark", &s.mark)];
            pairs.extend(s.user.as_ref().map(|u| text("user", u)));
            let data = Json::Object(pairs).to_json_string();
            let _ = db.execute(&format!("DELETE FROM {} WHERE expires_at <= ?", TABLE), &[SqlValue::Int(now_unix() as i64)]);
            match db.execute(&format!("INSERT INTO {} (id, data, expires_at) VALUES (?, ?, ?)", TABLE), &[id.as_str().into(), data.as_str().into(), SqlValue::Int(s.expires_at as i64)]) {
                Ok(_) => return,
                Err(e) => eprintln!("[lyn] the Console's session is in memory only: {}", e),
            }
        }
        let mut all = self.all.lock().unwrap();
        all.retain(|_, s| now_unix() < s.expires_at);
        all.insert(id, s);
    }

    fn get(&self, token: &str) -> Option<AdminSession> {
        let id = sha256_hex(token.as_bytes());
        if let Some(s) = self.all.lock().unwrap().get(&id) {
            return Some(s.clone());
        }
        let rows = self.table(false)?.query(&format!("SELECT data, expires_at FROM {} WHERE id = ?", TABLE), &[id.as_str().into()]).ok()?;
        let row = rows.first()?;
        let data = Json::parse(row.get("data")?.to_json().as_str()?).ok()?;
        let text = |k: &str| data.get(k).and_then(Json::as_str).unwrap_or("").to_string();
        Some(AdminSession {
            id: text("id"),
            name: text("name"),
            email: text("email"),
            role: text("role"),
            user: data.get("user").and_then(Json::as_str).map(str::to_string),
            how: How::ALL.iter().find(|h| h.1 == text("how"))?.0,
            mark: text("mark"),
            expires_at: row.get("expires_at")?.to_json().as_i64()? as u64,
        })
    }

    /// As sessions were before they had marks.
    #[cfg(test)]
    pub fn forget_marks(&self) {
        self.all.lock().unwrap().values_mut().for_each(|s| s.mark.clear());
    }

    fn end(&self, token: &str) {
        let id = sha256_hex(token.as_bytes());
        self.all.lock().unwrap().remove(&id);
        if let Some(db) = self.table(false) {
            let _ = db.execute(&format!("DELETE FROM {} WHERE id = ?", TABLE), &[id.as_str().into()]);
        }
    }
}

/// An address as attempts are counted: whoever has one IPv6 address has all of its network.
fn address_key(ip: &str) -> String {
    match ip.trim_matches(['[', ']']).parse::<std::net::IpAddr>().map(|a| a.to_canonical()) {
        Ok(std::net::IpAddr::V6(a)) => a.segments()[..4].iter().map(|s| format!("{:x}:", s)).collect::<String>() + ":/64",
        Ok(a) => a.to_string(),
        Err(_) => ip.to_string(),
    }
}

/// What the mark of a session that signed in with one click starts with.
const ONE_CLICK: &str = "one click:";

fn account_mark(u: &AuthUser) -> String {
    sha256_hex(format!("lyn-admin|{}", u.password_hash).as_bytes())[..32].to_string()
}

impl AdminPanel {
    /// The session of a request, if it still counts.
    pub(super) fn session(&self, req: &Request) -> Option<AdminSession> {
        let token = req.cookie(ADMIN_SESSION_COOKIE).filter(|t| !t.is_empty())?;
        let s = self.sessions.get(token)?;
        if now_unix() < s.expires_at && self.still_counts(&s, req) {
            return Some(s);
        }
        self.sessions.end(token);
        None
    }

    fn still_counts(&self, s: &AdminSession, req: &Request) -> bool {
        if !self.sign_in_counts() {
            return false;
        }
        match s.how {
            How::Password => self.has_password() && ct_eq(s.mark.as_bytes(), self.password_mark(s.mark.split(':').next().unwrap_or("")).as_bytes()),
            // (it has said itself that they may use the Console)
            How::App => self.own.read().unwrap().login.is_some(),
            How::Account => {
                let auth = self.people.read().unwrap().auth.clone();
                let user = auth.zip(s.user.as_ref()).and_then(|(a, id)| a.find_user(id));
                user.is_some_and(|u| ct_eq(s.mark.as_bytes(), account_mark(&u).as_bytes()) && self.may_sign_in(&u, req))
            }
            // (until the app asks for more than a click)
            How::Picked => self.is_one_click(req) && s.user.as_ref().is_some_and(|id| ct_eq(s.mark.as_bytes(), self.picked_mark(id).as_bytes()) && self.administrators().iter().any(|p| p.id == *id)),
        }
    }

    fn picked_mark(&self, id: &str) -> String {
        let auth = self.people.read().unwrap().auth.clone();
        format!("{}{}", ONE_CLICK, auth.and_then(|a| a.find_user(id)).map(|u| account_mark(&u)).unwrap_or_default())
    }

    /// Tells one `LYN_ADMIN_PASSWORD` from another. With a salt and slow, as sessions can be in the database, and whoever
    /// reads them there must not be able to guess the password quickly.
    fn password_mark(&self, salt: &str) -> String {
        static LAST: Mutex<Option<(String, String)>> = Mutex::new(None); // a request asks several times
        let (name, password) = (self.password_name(), self.opts.admin_password_hash.clone().or_else(|| self.opts.admin_password.clone()).unwrap_or_default());
        let of = sha256_hex(format!("{}|{}|{}", salt, name, password).as_bytes());
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = last.as_ref().filter(|l| l.0 == of) {
            return l.1.clone();
        }
        let key = pbkdf2_hmac_sha256(format!("{}|{}", name, password).as_bytes(), salt.as_bytes(), 10_000);
        let mark = format!("{}:{}", salt, hex_encode(&key));
        *last = Some((of, mark.clone()));
        mark
    }

    /// Who signs in with `LYN_ADMIN_PASSWORD`.
    fn password_name(&self) -> String {
        self.own.read().unwrap().name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "admin".into())
    }

    /// The app's user who signed in to the Console, when the app says who that is.
    pub fn session_user(&self, req: &Request) -> Option<String> {
        req.cookie(ADMIN_SESSION_COOKIE)?;
        self.session(req)?.user
    }

    /// Whether an account is an administrator's: by its role, or by the permission `*`.
    pub(super) fn is_administrator(&self, id: &str, roles: &str) -> bool {
        roles.split(',').any(|r| ADMIN_ROLES.contains(&r.trim().to_ascii_lowercase().as_str())) || self.permissions.read().unwrap().effective_permissions(id).iter().any(|p| p == "*")
    }

    /// Up to 50 accounts whose role is an administrator's, for signing in with one click in development.
    pub(super) fn administrators(&self) -> Vec<Person> {
        let people = self.people.read().unwrap().clone();
        people.accounts(50).into_iter().filter(|p| self.is_administrator(&p.id, &p.role)).collect()
    }

    /// Having an account of the app isn't being an admin of it.
    fn may_sign_in(&self, u: &AuthUser, req: &Request) -> bool {
        match self.ability() {
            Some(a) => self.has_as(req, &u.id, &a),
            None => self.is_administrator(&u.id, &u.roles.join(",")),
        }
    }

    /// Whether there is something to sign in to the Console with.
    pub(super) fn can_sign_in(&self) -> bool {
        self.has_password() || self.own.read().unwrap().login.is_some() || self.has_accounts()
    }

    pub(super) fn api_login(&self, req: &Request) -> Response {
        if req.method != "POST" {
            return only("POST");
        }
        let wait = |secs: u64| {
            let mut r = refused(429, format!("Too many login attempts. Try again in {}s.", secs.max(1)));
            let _ = r.set_header("Retry-After", &secs.max(1).to_string());
            r
        };
        let address = address_key(req.visitor());
        let r = self.login_limiter.check(&format!("address {}", address), ADDRESS_ATTEMPTS.0, ADDRESS_ATTEMPTS.1);
        if !r.allowed {
            return wait(r.retry_after);
        }
        let read = Fields::of(req).and_then(|f| Ok((f.text("email")?, f.text("username")?, f.raw("password")?)));
        let (email, username, password) = match read {
            Ok(r) => r,
            Err(e) => return e.into(),
        };
        let name = if email.is_empty() { username } else { email };
        if name.is_empty() || password.is_empty() {
            return refused(422, "Email/username and password are required.");
        }
        // An address that has signed in to the account isn't held up by the others, so they can't lock its owner out
        let account = sha256_hex(name.to_lowercase().as_bytes());
        let (of_account, known) = (format!("account {}", account), format!("known {} {}", account, address));
        if !self.login_limiter.is_counted(&known) {
            let r = self.login_limiter.check(&of_account, ACCOUNT_ATTEMPTS.0, ACCOUNT_ATTEMPTS.1);
            if !r.allowed {
                return wait(r.retry_after);
            }
        }

        let (own, people) = (self.own.read().unwrap().login.clone(), self.people.read().unwrap().clone());
        let mut found = None;
        if let Some(id) = own.as_ref().and_then(|f| f(&name, &password)) {
            let p = people.find(&id).unwrap_or_default();
            let or = |a: String, b: &str| if a.is_empty() { b.to_string() } else { a };
            found = Some(AdminSession { name: or(p.name, &name), email: or(p.email, &name), role: or(p.role, "admin"), user: Some(id.clone()), id, how: How::App, mark: String::new(), expires_at: 0 });
        } else if self.has_password() {
            let right = match &self.opts.admin_password_hash {
                Some(hash) if !hash.is_empty() => verify_password(&password, hash),
                _ => self.opts.admin_password.as_ref().is_some_and(|p| ct_eq(sha256_hex(password.as_bytes()).as_bytes(), sha256_hex(p.as_bytes()).as_bytes())),
            };
            let who = self.password_name();
            if right & ct_eq(sha256_hex(name.to_lowercase().as_bytes()).as_bytes(), sha256_hex(who.to_lowercase().as_bytes()).as_bytes()) {
                let mark = self.password_mark(&random_hex(8).unwrap_or_default());
                found = Some(AdminSession { id: "env-admin".into(), name: who.clone(), email: who, role: "admin".into(), user: None, how: How::Password, mark, expires_at: 0 });
            }
        } else if own.is_some() {
            // (it has answered)
        } else if let Some(auth) = &people.auth {
            if let Some(u) = auth.attempt(&name, &password) {
                if !self.may_sign_in(&u, req) {
                    return refused(403, match self.ability() {
                        Some(a) => format!("Account does not have the required '{}' permission.", a),
                        None => format!("This account isn't an administrator's (a role of {}). To let others in, name an ability with s.admin_ability(...).", ADMIN_ROLES.join(", ")),
                    });
                }
                let p = people.find(&u.id).unwrap_or_default();
                found = Some(AdminSession { id: u.id.clone(), name: u.name.clone(), email: u.email.clone(), role: p.role, user: Some(u.id.clone()), how: How::Account, mark: account_mark(&u), expires_at: 0 });
            }
        } else {
            verify_dummy_password(&password, DEFAULT_PBKDF2_ROUNDS.min(20_000));
            return refused(400, "No authentication backend configured. Set LYN_ADMIN_PASSWORD in .env, or call s.open_auth() or s.admin_login(...) in app/boot.rs.");
        }
        let Some(session) = found else {
            return refused(401, "Invalid email/username or password.");
        };
        // (the address's count stays: signing in to an account of your own must not buy more guesses at another)
        self.login_limiter.forget(&of_account);
        let _ = self.login_limiter.check(&known, u32::MAX, KNOWN_ADDRESS_SECS);
        self.begin(req, session)
    }

    pub(super) fn api_dev_login(&self, req: &Request) -> Response {
        if req.method != "POST" {
            return only("POST");
        }
        // H-01 / H-02: refused in production, to everyone but this computer, and where a password or a rule decides
        if !self.is_one_click(req) {
            return refused(403, "Quick admin picker is only available on localhost in development");
        }
        let id = match Fields::of(req).and_then(|f| f.id("id")) {
            Ok(Some(id)) => id,
            Ok(None) => return refused(422, "Specify an admin account id"),
            Err(e) => return e.into(),
        };
        match self.administrators().into_iter().find(|p| p.id == id) {
            Some(p) => self.begin(req, AdminSession { user: Some(p.id.clone()), mark: self.picked_mark(&p.id), id: p.id, name: p.name, email: p.email, role: p.role, how: How::Picked, expires_at: 0 }),
            None => refused(403, "Admin account not found or does not have an admin role"),
        }
    }

    /// A new session, instead of the one there was.
    fn begin(&self, req: &Request, mut session: AdminSession) -> Response {
        let Ok(token) = random_hex(32) else {
            return refused(500, "There are no random numbers");
        };
        if let Some(old) = req.cookie(ADMIN_SESSION_COOKIE) {
            self.sessions.end(old);
        }
        session.expires_at = now_unix() + ADMIN_SESSION_TTL_SECS;
        let mut res = Response::json(200, &Json::from_pairs([("ok", Json::Bool(true)), ("user", session.to_json())]));
        let _ = res.set_cookie(ADMIN_SESSION_COOKIE, &token, &self.cookie(req, ADMIN_SESSION_TTL_SECS as i64));
        // They are signed in to the app too: its own endpoints and server functions ask for that
        let auth = self.people.read().unwrap().auth.clone();
        if let Some((a, id)) = auth.zip(session.user.as_ref()).filter(|(a, id)| a.find_user(id).is_some()) {
            if let Err(e) = a.login(id, req.is_https, &mut res) {
                eprintln!("[lyn] {} isn't signed in to the app: {}", id, e);
            }
        }
        self.sessions.put(&token, session);
        res
    }

    fn cookie(&self, req: &Request, max_age: i64) -> CookieOptions {
        CookieOptions { path: "/".to_string(), max_age: Some(max_age), http_only: true, secure: self.opts.production || req.is_https, same_site: "Lax".to_string() }
    }

    pub(super) fn api_logout(&self, req: &Request) -> Response {
        if req.method != "POST" {
            return only("POST");
        }
        if let Some(token) = req.cookie(ADMIN_SESSION_COOKIE) {
            self.sessions.end(token);
        }
        let mut res = Response::json_raw(200, r#"{"ok":true}"#);
        let _ = res.set_cookie(ADMIN_SESSION_COOKIE, "", &self.cookie(req, 0));
        if let Some(a) = self.people.read().unwrap().auth.as_ref() {
            a.logout(req, &mut res);
        }
        res
    }

    pub(super) fn login_page(&self, req: &Request) -> String {
        let accounts = if self.is_one_click(req) { self.administrators().iter().map(Person::to_json).collect() } else { Vec::new() };
        let mut login = Json::from_pairs([("studioUrl", Json::from(self.studio_url())), ("devAccounts", Json::Array(accounts))]);
        if self.is_at_another_name(req) {
            login.insert("openAtLocalhost", Json::Bool(true));
        }
        port::login_page(self.opts.prefix.trim_end_matches('/'), &self.opts.title, &login)
    }

    pub(super) fn studio_url(&self) -> Option<String> {
        self.opts.studio_url.clone().filter(|_| !self.opts.production)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::AdminOptions;
    use crate::auth::AuthManager;

    fn ask(p: &AdminPanel, method: &str, path: &str, body: &str, cookie: &str) -> Response {
        let mut r = Request::new(method, format!("/_lyn/admin{}", path));
        r.set_header("X-Lyn-Admin", "1");
        r.set_header("Host", "localhost:8080");
        if !cookie.is_empty() {
            r.set_header("Cookie", cookie);
        }
        r.body = body.as_bytes().to_vec();
        p.handle_http(&r)
    }

    fn login(p: &AdminPanel, name: &str, password: &str) -> (u16, String) {
        let r = ask(p, "POST", "/api/login", &format!(r#"{{"username":"{}","password":"{}"}}"#, name, password), "");
        let cookie = r.header("Set-Cookie").and_then(|c| c.split(';').next()).unwrap_or("").to_string();
        (r.status, cookie)
    }

    #[test]
    fn the_password_of_the_environment() {
        let mut p = AdminPanel::new(AdminOptions { production: true, admin_password: Some("open sesame".into()), ..Default::default() });
        assert_eq!((login(&p, "admin", "guess").0, login(&p, "somebody", "open sesame").0, login(&p, "admin", "").0), (401, 401, 422));
        let (status, cookie) = login(&p, "Admin", "open sesame");
        assert_eq!(status, 200);
        assert_eq!(ask(&p, "GET", "/api/schema", "", &cookie).status, 200);
        assert_eq!(ask(&p, "GET", "/api/schema", "", "").status, 401);
        // Another password ends the session
        p.opts.admin_password = Some("another".into());
        assert_eq!(ask(&p, "GET", "/api/schema", "", &cookie).status, 401);
        p.opts.admin_password = Some("open sesame".into());
        assert_eq!(ask(&p, "GET", "/api/schema", "", &cookie).status, 401, "it has ended");
        let (_, cookie) = login(&p, "admin", "open sesame");
        assert_eq!(ask(&p, "POST", "/api/logout", "", &cookie).status, 200);
        assert_eq!(ask(&p, "GET", "/api/schema", "", &cookie).status, 401);
        p.set_admin_name("ada@example.com");
        assert_eq!((login(&p, "admin", "open sesame").0, login(&p, "ada@example.com", "open sesame").0), (401, 200));
    }

    #[test]
    fn attempts_are_counted_by_address_and_by_account() {
        let p = AdminPanel::new(AdminOptions { production: true, admin_password: Some("open sesame".into()), ..Default::default() });
        let from = |ip: &str, name: &str, password: &str| {
            let mut r = Request::new("POST", "/_lyn/admin/api/login");
            r.set_header("X-Lyn-Admin", "1");
            r.visitor_ip = ip.into();
            r.body = format!(r#"{{"email":"{}","password":"{}"}}"#, name, password).into_bytes();
            let r = p.handle_http(&r);
            (r.status, r.header("Retry-After").is_some())
        };
        assert_eq!(from("9.9.9.9", "admin", "open sesame"), (200, false));
        for n in 0..10 {
            assert_eq!(from(&format!("2001:db8:1:1::{}", n), "a", "guess").0, 401);
        }
        assert_eq!(from("2001:db8:1:1::ff", "b", "guess"), (429, true), "one network is one address");
        for n in 0..20 {
            assert_eq!(from(&format!("10.0.0.{}", n), "admin", "guess").0, 401, "{n}");
        }
        assert_eq!(from("10.0.0.99", "admin", "open sesame"), (429, true), "of many addresses");
        assert_eq!(from("9.9.9.9", "admin", "open sesame").0, 200, "who signed in before isn't held up");
        assert_eq!(from("10.0.0.99", "admin", "open sesame").0, 200, "and has the account counted anew");
    }

    #[test]
    fn accounts_of_the_app() {
        let mut auth = AuthManager::new("0123456789abcdef0123456789abcdef", false).unwrap();
        auth.password_rounds = 10_000;
        for (id, name, role) in [("1", "ada", "Admin"), ("2", "bob", "member")] {
            auth.create_user_with_password(id, &format!("{}@example.com", name), name, "coffee and tea", vec![role.into()]).unwrap();
        }
        let p = AdminPanel::new(AdminOptions::default());
        assert_eq!(ask(&p, "GET", "/api/schema", "", "").status, 200, "this computer, while there are no accounts");
        p.attach_auth(auth.clone(), auth.permissions.clone());
        assert_eq!(ask(&p, "GET", "/api/schema", "", "").status, 401);
        assert!(p.login_page(&Request::new("GET", "/")).contains(r#""devAccounts":[{"id":"1","name":"ada","email":"ada@example.com","role":"Admin"}]"#));
        assert_eq!((login(&p, "bob@example.com", "coffee and tea").0, login(&p, "ada@example.com", "tea").0), (403, 401));
        let (status, cookie) = login(&p, "ada@example.com", "coffee and tea");
        assert_eq!((status, ask(&p, "GET", "/api/schema", "", &cookie).status), (200, 200));
        // Another password ends the session, and so does another role
        auth.set_password("1", "something else", None).unwrap();
        assert_eq!(ask(&p, "GET", "/api/schema", "", &cookie).status, 401);
        let (_, cookie) = login(&p, "ada@example.com", "something else");
        let mut ada = auth.find_user("1").unwrap();
        ada.roles = vec!["member".into()];
        auth.add_user(ada.clone());
        assert_eq!(ask(&p, "GET", "/api/schema", "", &cookie).status, 401);
        // One click in development, for administrators
        let pick = |id: &str| ask(&p, "POST", "/api/dev-login", &format!(r#"{{"id":{}}}"#, id), "").status;
        assert_eq!((pick("\"1\""), pick("\"\""), pick("9")), (403, 422, 403));
        ada.roles = vec!["owner".into()];
        auth.add_user(ada);
        assert_eq!((pick("\"1\""), pick("1"), pick("2")), (200, 200, 403));
        let mut p = p;
        p.opts.production = true;
        assert_eq!(ask(&p, "POST", "/api/dev-login", r#"{"id":"1"}"#, "").status, 403);
        assert!(p.login_page(&Request::new("GET", "/")).contains(r#""devAccounts":[]"#));
    }
}
