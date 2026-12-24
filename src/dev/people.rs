//! The app's accounts, for Studio's Account Impersonation, its Profiler and the Admin Console's quick sign-in; and the
//! cookie that lets a developer act as one of them.
//!
//! The cookie only counts in development, for requests of this computer (`http::security::dev_request_refusal`), and only
//! when this app signed it: `App` then puts the account's id in the request, before anything else asks who it is from.

use std::sync::Arc;

use crate::admin::ConsoleUser;
use crate::auth::{AuthManager, AuthUser, Permissions};
use crate::crypto::{base64url_decode, base64url_encode, ct_eq, hmac_sha256};
use crate::db::{Connection, SqlValue};
use crate::http::middleware::now_unix;
use crate::http::request::Request;
use crate::http::response::{CookieOptions, Response};
use crate::json::Json;

pub(crate) const COOKIE: &str = "lyn_studio_as";
const COOKIE_SECS: u64 = 8 * 3600;

pub type UserList = Arc<dyn Fn() -> Vec<ConsoleUser> + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub email: String,
    /// The names of their roles, with ", " between them
    pub role: String,
}

impl Person {
    pub fn to_json(&self) -> Json {
        let text = |s: &str| if s.is_empty() { Json::Null } else { Json::from(s) };
        Json::from_pairs([("id", Json::from(self.id.as_str())), ("name", text(&self.name)), ("email", text(&self.email)), ("role", text(&self.role))])
    }
}

/// Where the app has its accounts: what `s.users()` lists, or else those of `s.open_auth()`, or a table `users`.
#[derive(Clone, Default)]
pub struct People {
    pub(crate) list: Option<UserList>,
    pub(crate) auth: Option<AuthManager>,
    pub(crate) db: Option<Connection>,
    pub(crate) permissions: Option<Permissions>,
}

/// What a database without the table of accounts says is that there are none. Any other error says nothing about them, and
/// must not be taken for that.
pub(crate) fn none_without_table<T: Default>(found: Result<T, String>) -> Result<T, String> {
    found.or_else(|e| if e.contains("no such table") { Ok(T::default()) } else { Err(e) })
}

impl People {
    fn roles(&self, id: &str, own: &str) -> String {
        if !own.is_empty() {
            return own.into();
        }
        self.permissions.as_ref().map(|p| p.roles_for(id).into_iter().map(|r| r.slug).collect::<Vec<_>>().join(", ")).unwrap_or_default()
    }

    /// Up to `limit` accounts; none when they can't be asked.
    pub fn accounts(&self, limit: usize) -> Vec<Person> {
        self.list(limit).unwrap_or_default()
    }

    pub fn find(&self, id: &str) -> Option<Person> {
        self.look_up(id).unwrap_or_default()
    }

    /// Up to `limit` accounts, or why they can't be asked.
    pub(crate) fn list(&self, limit: usize) -> Result<Vec<Person>, String> {
        if let Some(f) = &self.list {
            return Ok(f().into_iter().take(limit).map(|u| Person { role: self.roles(&u.id, ""), id: u.id, name: u.name, email: u.email }).collect());
        }
        if let Some(a) = &self.auth {
            return Ok(none_without_table(a.all_users())?.into_iter().take(limit).map(|u| self.of_account(u)).collect());
        }
        self.db.as_ref().map_or(Ok(Vec::new()), |db| self.of_table(db, "id", &format!("ORDER BY id LIMIT {}", limit.min(1000)), &[]))
    }

    /// The account with this address, wherever it is among all.
    pub(crate) fn by_email(&self, email: &str) -> Result<Option<Person>, String> {
        if self.list.is_none() {
            if let Some(a) = &self.auth {
                return Ok(none_without_table(a.of_email(email))?.map(|u| self.of_account(u)));
            }
            if let Some(db) = &self.db {
                return Ok(self.of_table(db, "email", "WHERE lower(email) = lower(?) ORDER BY id LIMIT 1", &[email.into()])?.pop());
            }
        }
        Ok(self.list(usize::MAX)?.into_iter().find(|p| p.email.eq_ignore_ascii_case(email)))
    }

    /// Accounts that may have one of these roles, also behind the first thousand: `list` ends there.
    pub(crate) fn with_role(&self, roles: &[&str]) -> Result<Vec<Person>, String> {
        if self.list.is_some() {
            return self.list(usize::MAX);
        }
        if let Some(a) = &self.auth {
            return Ok(none_without_table(a.with_role(roles))?.into_iter().map(|u| self.of_account(u)).collect());
        }
        let args: Vec<SqlValue> = roles.iter().map(|r| (*r).into()).collect();
        let which = format!("WHERE {} ORDER BY id LIMIT 1000", vec!["instr(lower(role), ?) > 0"; roles.len()].join(" OR "));
        self.db.as_ref().map_or(Ok(Vec::new()), |db| self.of_table(db, "role", &which, &args))
    }

    pub(crate) fn look_up(&self, id: &str) -> Result<Option<Person>, String> {
        if self.list.is_none() {
            if let Some(a) = &self.auth {
                return Ok(none_without_table(a.look_up(id))?.map(|u| self.of_account(u)));
            }
            if let Some(db) = &self.db {
                return Ok(self.of_table(db, "id", "WHERE CAST(id AS TEXT) = ? LIMIT 1", &[id.into()])?.pop());
            }
        }
        Ok(self.list(usize::MAX)?.into_iter().find(|p| p.id == id))
    }

    fn of_account(&self, u: AuthUser) -> Person {
        Person { role: self.roles(&u.id, &u.roles.join(", ")), id: u.id, name: u.name, email: u.email }
    }

    /// Whether anybody can say which accounts there are.
    pub fn known(&self) -> bool {
        self.list.is_some() || self.auth.is_some()
    }

    /// Rows of a table `users`, with the columns of these that it has; none when it hasn't the one that `which` is about.
    fn of_table(&self, db: &Connection, about: &str, which: &str, args: &[SqlValue]) -> Result<Vec<Person>, String> {
        if !db.list_tables()?.iter().any(|t| t == "users") {
            return Ok(Vec::new());
        }
        let columns = db.columns("users")?;
        let has = |c: &&str| columns.iter().any(|x| x.get("name").and_then(Json::as_str) == Some(c));
        if !has(&"id") || !has(&about) {
            return Ok(Vec::new());
        }
        let cols: Vec<&str> = ["id", "name", "email", "role"].into_iter().filter(has).collect();
        let sql = format!("SELECT {} FROM users {}", cols.join(", "), which);
        Ok(db.query(&sql, args)?.iter().map(|r| {
            let text = |k: &str| r.get(k).map(|v| v.to_json().to_string_value()).unwrap_or_default();
            Person { id: text("id"), name: text("name"), email: text("email"), role: self.roles(&text("id"), &text("role")) }
        }).collect())
    }
}

fn mark(key: &[u8], text: &str) -> String {
    base64url_encode(&hmac_sha256(key, format!("lyn-studio-as:{}", text).as_bytes()))
}

/// The account that the developer of this computer acts as.
pub(crate) fn acting_as(key: &[u8], req: &Request) -> Option<String> {
    let (text, sig) = req.cookie(COOKIE)?.rsplit_once('.')?;
    if !ct_eq(sig.as_bytes(), mark(key, text).as_bytes()) {
        return None;
    }
    let (id, until) = text.split_once('.')?;
    if until.parse::<u64>().ok()? <= now_unix() {
        return None;
    }
    String::from_utf8(base64url_decode(id).ok()?).ok()
}

/// Has the browser act as this account from now on, or as itself again.
pub(crate) fn act_as(key: &[u8], id: Option<&str>, https: bool, res: &mut Response) {
    let value = id.map_or(String::new(), |id| {
        let text = format!("{}.{}", base64url_encode(id.as_bytes()), now_unix() + COOKIE_SECS);
        let sig = mark(key, &text);
        format!("{}.{}", text, sig)
    });
    let options = CookieOptions { path: "/".into(), max_age: Some(if id.is_some() { COOKIE_SECS as i64 } else { 0 }), http_only: true, secure: https, same_site: "Lax".into() };
    let _ = res.set_cookie(COOKIE, &value, &options);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_apps_cookie_counts() {
        let mut res = Response::text(200, "");
        act_as(b"key", Some("7.x"), false, &mut res);
        let cookie = res.header("Set-Cookie").unwrap().to_string();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"), "{cookie}");
        let value = cookie.split(';').next().unwrap();
        let of = |key: &[u8], cookie: &str| {
            let mut req = Request::new("GET", "/");
            req.set_header("Cookie", cookie);
            acting_as(key, &req)
        };
        assert_eq!(of(b"key", value).as_deref(), Some("7.x"));
        assert_eq!(of(b"another key", value), None);
        assert_eq!(of(b"key", &value.replacen('.', ".9", 1)), None, "another time");
        assert_eq!(of(b"key", "lyn_studio_as=Nw.99999999999."), None);
        let old = format!("{}.{}", base64url_encode(b"7"), now_unix() - 1);
        assert_eq!(of(b"key", &format!("lyn_studio_as={}.{}", old, mark(b"key", &old))), None);
    }
}
