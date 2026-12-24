//! Where `AuthManager` has its users and sessions: in memory, or in the app's database, where they outlast a restart and
//! are the same for all processes of the app.

use std::collections::BTreeMap;
use std::sync::RwLock;

use super::{AuthUser, SessionData};
use crate::crypto::{random_hex, sha256_hex};
use crate::db::{Connection, Row, SqlValue};
use crate::http::middleware::now_unix;
use crate::json::Json;
use crate::sync::Held;

/// The app's users. One of your own is for users that are somewhere else.
pub trait UserStore: Send + Sync {
    fn find(&self, id: &str) -> Result<Option<AuthUser>, String>;
    /// By the address, in which small and capital letters are the same.
    fn find_by_email(&self, email: &str) -> Result<Option<AuthUser>, String>;
    /// The first thousand, by id.
    fn all(&self) -> Result<Vec<AuthUser>, String>;
    /// Up to a thousand with one of these roles (in small letters), whatever their place among all. A store of your own that
    /// has more than a thousand users should ask for them itself: this one looks through the first thousand.
    fn with_role(&self, roles: &[&str]) -> Result<Vec<AuthUser>, String> {
        Ok(self.all()?.into_iter().filter(|u| has_role(u, roles)).collect())
    }
    /// Adds a user with an id of the store's choice. An error when there is one with this address.
    fn add(&self, user: AuthUser) -> Result<AuthUser, String>;
    /// Adds a user, or changes the one that has the id.
    fn put(&self, user: AuthUser) -> Result<(), String>;
    fn set_password_hash(&self, id: &str, hash: &str) -> Result<(), String>;
}

pub trait SessionStore: Send + Sync {
    fn load(&self, id: &str) -> Result<Option<SessionData>, String>;
    /// Adds a session.
    fn save(&self, session: &SessionData) -> Result<(), String>;
    /// Changes a session, with nobody else in between. False when there is none that still counts.
    fn change(&self, id: &str, f: &mut dyn FnMut(&mut SessionData)) -> Result<bool, String>;
    /// Ends a session, and gives what was in it.
    fn remove(&self, id: &str) -> Result<Option<SessionData>, String>;
    /// Ends all sessions of a user but `keep`.
    fn remove_user(&self, user_id: &str, keep: Option<&str>) -> Result<(), String>;
}

fn has_role(u: &AuthUser, roles: &[&str]) -> bool {
    u.roles.iter().any(|r| roles.contains(&r.trim().to_ascii_lowercase().as_str()))
}

pub(super) const TAKEN: &str = "There is an account with this address already";

#[derive(Default)]
pub struct MemoryUsers(RwLock<BTreeMap<String, AuthUser>>);

impl UserStore for MemoryUsers {
    fn find(&self, id: &str) -> Result<Option<AuthUser>, String> {
        Ok(self.0.read().held().get(id).cloned())
    }
    fn find_by_email(&self, email: &str) -> Result<Option<AuthUser>, String> {
        Ok(self.0.read().held().values().find(|u| u.email.eq_ignore_ascii_case(email)).cloned())
    }
    fn all(&self) -> Result<Vec<AuthUser>, String> {
        Ok(self.0.read().held().values().take(1000).cloned().collect())
    }
    fn with_role(&self, roles: &[&str]) -> Result<Vec<AuthUser>, String> {
        Ok(self.0.read().held().values().filter(|u| has_role(u, roles)).take(1000).cloned().collect())
    }
    fn add(&self, mut user: AuthUser) -> Result<AuthUser, String> {
        let mut all = self.0.write().held();
        if all.values().any(|u| u.email.eq_ignore_ascii_case(&user.email)) {
            return Err(TAKEN.into());
        }
        user.id = (1..).map(|n: usize| n.to_string()).find(|n| !all.contains_key(n)).unwrap_or_default();
        all.insert(user.id.clone(), user.clone());
        Ok(user)
    }
    fn put(&self, user: AuthUser) -> Result<(), String> {
        self.0.write().held().insert(user.id.clone(), user);
        Ok(())
    }
    fn set_password_hash(&self, id: &str, hash: &str) -> Result<(), String> {
        if let Some(u) = self.0.write().held().get_mut(id) {
            u.password_hash = hash.into();
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct MemorySessions(RwLock<BTreeMap<String, SessionData>>);

impl SessionStore for MemorySessions {
    fn load(&self, id: &str) -> Result<Option<SessionData>, String> {
        Ok(self.0.read().held().get(id).filter(|s| s.expires_at > now_unix()).cloned())
    }
    fn save(&self, session: &SessionData) -> Result<(), String> {
        let (mut all, now) = (self.0.write().held(), now_unix());
        all.retain(|_, s| s.expires_at > now);
        all.insert(session.id.clone(), session.clone());
        Ok(())
    }
    fn change(&self, id: &str, f: &mut dyn FnMut(&mut SessionData)) -> Result<bool, String> {
        Ok(self.0.write().held().get_mut(id).filter(|s| s.expires_at > now_unix()).map(f).is_some())
    }
    fn remove(&self, id: &str) -> Result<Option<SessionData>, String> {
        Ok(self.0.write().held().remove(id))
    }
    fn remove_user(&self, user_id: &str, keep: Option<&str>) -> Result<(), String> {
        self.0.write().held().retain(|id, s| s.user_id.as_deref() != Some(user_id) || keep == Some(id));
        Ok(())
    }
}

/// Sessions in the table `_lyn_sessions`. It has the hash of each session's id, so who reads the table can't use them.
pub struct DatabaseSessions {
    db: Connection,
}

impl DatabaseSessions {
    pub fn new(db: &Connection) -> Result<Self, String> {
        db.prepare("sessions", |db| db.exec(
            "CREATE TABLE IF NOT EXISTS _lyn_sessions (id TEXT PRIMARY KEY, user_id TEXT, data TEXT NOT NULL, expires_at INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS _lyn_sessions_user ON _lyn_sessions (user_id);
             CREATE INDEX IF NOT EXISTS _lyn_sessions_end ON _lyn_sessions (expires_at);",
        ))?;
        Ok(Self { db: db.clone() })
    }

    fn key(id: &str) -> SqlValue {
        sha256_hex(id.as_bytes()).into()
    }

    fn read(db: &Connection, id: &str) -> Result<Option<SessionData>, String> {
        let row = db.query_one("SELECT data, expires_at FROM _lyn_sessions WHERE id = ? AND expires_at > ?", &[Self::key(id), SqlValue::Int(now_unix() as i64)])?;
        Ok(row.and_then(|r| {
            let j = Json::parse(r.get("data")?.as_str()?).ok()?;
            let text = |k: &str| j.get(k).and_then(Json::as_str).map(str::to_string);
            let pairs = |k: &str| j.get(k).and_then(Json::as_object).unwrap_or(&[]).to_vec();
            Some(SessionData {
                id: id.to_string(),
                user_id: text("user"),
                impersonator_id: text("impersonator"),
                csrf_token: text("csrf")?,
                flash: pairs("flash").into_iter().filter_map(|(k, v)| Some((k.to_string(), v.as_str()?.to_string()))).collect(),
                data: pairs("data").into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
                expires_at: r.get("expires_at")?.as_i64()? as u64,
            })
        }))
    }

    fn write(db: &Connection, s: &SessionData) -> Result<(), String> {
        let maybe = |t: &Option<String>| t.as_deref().map_or(Json::Null, Json::from);
        let (mut flash, mut data) = (Json::object(), Json::object());
        s.flash.iter().for_each(|(k, v)| flash.insert(k.as_str(), Json::from(v.as_str())));
        s.data.iter().for_each(|(k, v)| data.insert(k.as_str(), v.clone()));
        let all = Json::from_pairs([("user", maybe(&s.user_id)), ("impersonator", maybe(&s.impersonator_id)), ("csrf", Json::from(s.csrf_token.as_str())), ("flash", flash), ("data", data)]);
        db.execute(
            "INSERT INTO _lyn_sessions (id, user_id, data, expires_at) VALUES (?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET user_id = excluded.user_id, data = excluded.data, expires_at = excluded.expires_at",
            &[Self::key(&s.id), s.user_id.as_deref().map_or(SqlValue::Null, SqlValue::from), all.to_json_string().into(), SqlValue::Int(s.expires_at as i64)],
        )?;
        Ok(())
    }
}

impl SessionStore for DatabaseSessions {
    fn load(&self, id: &str) -> Result<Option<SessionData>, String> {
        Self::read(&self.db, id)
    }
    fn save(&self, session: &SessionData) -> Result<(), String> {
        self.db.execute("DELETE FROM _lyn_sessions WHERE expires_at <= ?", &[SqlValue::Int(now_unix() as i64)])?;
        Self::write(&self.db, session)
    }
    fn change(&self, id: &str, f: &mut dyn FnMut(&mut SessionData)) -> Result<bool, String> {
        self.db.transaction(true, |db| {
            let Some(mut s) = Self::read(db, id)? else { return Ok(false) };
            f(&mut s);
            s.id = id.to_string();
            Self::write(db, &s).map(|_| true)
        })
    }
    fn remove(&self, id: &str) -> Result<Option<SessionData>, String> {
        self.db.transaction(true, |db| {
            let s = Self::read(db, id)?;
            db.execute("DELETE FROM _lyn_sessions WHERE id = ?", &[Self::key(id)])?;
            Ok(s)
        })
    }
    fn remove_user(&self, user_id: &str, keep: Option<&str>) -> Result<(), String> {
        self.db.execute("DELETE FROM _lyn_sessions WHERE user_id = ? AND id <> ?", &[user_id.into(), Self::key(keep.unwrap_or(""))])?;
        Ok(())
    }
}

/// Users in a table of the app: `id`, `email`, `password_hash`, and `name` and `roles` (a JSON list) if it has them.
pub struct DatabaseUsers {
    db: Connection,
    table: String,
    has_name: bool,
    has_roles: bool,
}

impl DatabaseUsers {
    /// The table `users`, which is made when it isn't there.
    pub fn new(db: &Connection) -> Result<Self, String> {
        db.prepare("users", |db| db.exec("CREATE TABLE IF NOT EXISTS users (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT NOT NULL COLLATE NOCASE UNIQUE, name TEXT NOT NULL DEFAULT '', password_hash TEXT NOT NULL, roles TEXT NOT NULL DEFAULT '[]', created_at INTEGER NOT NULL DEFAULT (strftime('%s','now')))"))?;
        Self::table(db, "users")
    }

    /// A table that is there, with a name of your own.
    pub fn table(db: &Connection, table: &str) -> Result<Self, String> {
        crate::db::query::validate_ident(table)?;
        let columns: Vec<String> = db.query(&format!("PRAGMA table_info(\"{}\")", table), &[])?.iter().filter_map(|r| r.get("name")?.as_str().map(str::to_string)).collect();
        let has = |c: &str| columns.iter().any(|x| x == c);
        if let Some(c) = ["id", "email", "password_hash"].iter().find(|c| !has(c)) {
            return Err(format!("The table {} has no column {}, which sign-in needs (id, email, password_hash)", table, c));
        }
        Ok(Self { db: db.clone(), table: table.into(), has_name: has("name"), has_roles: has("roles") })
    }

    fn user(r: &Row) -> AuthUser {
        let text = |k: &str| match r.get(k) {
            Some(SqlValue::Text(s)) => s.clone(),
            Some(SqlValue::Int(n)) => n.to_string(),
            _ => String::new(),
        };
        let roles = Json::parse(&text("roles")).ok();
        AuthUser {
            id: text("id"),
            email: text("email"),
            name: text("name"),
            password_hash: text("password_hash"),
            roles: roles.as_ref().and_then(Json::as_array).unwrap_or(&[]).iter().filter_map(|r| r.as_str().map(str::to_string)).collect(),
        }
    }

    fn select(&self, end: &str, params: &[SqlValue]) -> Result<Vec<AuthUser>, String> {
        let (name, roles) = (if self.has_name { ", name" } else { "" }, if self.has_roles { ", roles" } else { "" });
        let sql = format!("SELECT id, email, password_hash{}{} FROM \"{}\" {}", name, roles, self.table, end);
        Ok(self.db.query(&sql, params)?.iter().map(Self::user).collect())
    }

    fn insert(&self, db: &Connection, u: &AuthUser, id: Option<&str>) -> Result<i64, String> {
        let mut columns = vec!["email", "password_hash"];
        let mut values: Vec<SqlValue> = vec![u.email.as_str().into(), u.password_hash.as_str().into()];
        if self.has_name {
            columns.push("name");
            values.push(u.name.as_str().into());
        }
        if self.has_roles {
            columns.push("roles");
            values.push(Json::Array(u.roles.iter().map(|r| Json::from(r.as_str())).collect()).to_json_string().into());
        }
        let update = columns.iter().map(|c| format!("{0} = excluded.{0}", c)).collect::<Vec<_>>().join(", ");
        let mut end = String::new();
        if let Some(id) = id {
            columns.push("id");
            values.push(id.into());
            end = format!(" ON CONFLICT(id) DO UPDATE SET {}", update);
        }
        let marks = vec!["?"; columns.len()].join(", ");
        Ok(db.execute(&format!("INSERT INTO \"{}\" ({}) VALUES ({}){}", self.table, columns.join(", "), marks, end), &values)?.1)
    }
}

impl UserStore for DatabaseUsers {
    fn find(&self, id: &str) -> Result<Option<AuthUser>, String> {
        Ok(self.select("WHERE id = ?", &[id.into()])?.pop())
    }
    fn find_by_email(&self, email: &str) -> Result<Option<AuthUser>, String> {
        Ok(self.select("WHERE lower(email) = lower(?) ORDER BY id LIMIT 1", &[email.into()])?.pop())
    }
    fn all(&self) -> Result<Vec<AuthUser>, String> {
        self.select("ORDER BY id LIMIT 1000", &[])
    }
    fn with_role(&self, roles: &[&str]) -> Result<Vec<AuthUser>, String> {
        if !self.has_roles || roles.is_empty() {
            return Ok(Vec::new());
        }
        let args: Vec<SqlValue> = roles.iter().map(|r| Json::from(*r).to_json_string().into()).collect();
        self.select(&format!("WHERE {} ORDER BY id LIMIT 1000", vec!["instr(lower(roles), ?) > 0"; roles.len()].join(" OR ")), &args)
    }
    fn add(&self, mut user: AuthUser) -> Result<AuthUser, String> {
        self.db.transaction(true, |db| {
            if self.find_by_email(&user.email)?.is_some() {
                return Err(TAKEN.into());
            }
            // (a table whose ids are texts gets one that can't be guessed)
            let kind = db.query_one(&format!("SELECT type FROM pragma_table_info('{}') WHERE name = 'id'", self.table), &[])?;
            let whole = kind.and_then(|r| r.get("type")?.as_str().map(|t| t.to_ascii_uppercase().contains("INT"))).unwrap_or(false);
            if whole {
                user.id = self.insert(db, &user, None)?.to_string();
            } else {
                user.id = random_hex(16).map_err(|e| e.to_string())?;
                self.insert(db, &user, Some(&user.id))?;
            }
            Ok(user)
        })
    }
    fn put(&self, user: AuthUser) -> Result<(), String> {
        self.insert(&self.db, &user, Some(&user.id)).map(|_| ())
    }
    fn set_password_hash(&self, id: &str, hash: &str) -> Result<(), String> {
        self.db.execute(&format!("UPDATE \"{}\" SET password_hash = ? WHERE id = ?", self.table), &[hash.into(), id.into()])?;
        Ok(())
    }
}
