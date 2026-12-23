//! Granular RBAC & Permission Objects matching `Lyn\Permissions` in Lyn PHP.
//!
//! Persists to the 7 `lyn_*` SQL tables when a SQLite connection is attached, with seamless
//! in-memory fallback:
//!   1. `lyn_permission_objects`
//!   2. `lyn_roles`
//!   3. `lyn_role_permissions`
//!   4. `lyn_user_groups`
//!   5. `lyn_user_group_members`
//!   6. `lyn_group_roles`
//!   7. `lyn_user_roles`
//!
//! Supports wildcard grants (`*`, `prefix.*`, `prefix:*`), OR-lists (`a|b`), fail-closed `check()`,
//! and `<meta name="lyn-permissions">` JSON snapshots for identical SSR + browser enforcement!

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, RwLock};

use crate::db::{Connection, SqlValue};
use crate::json::Json;
use crate::sync::Held;

#[derive(Debug, Clone)]
pub struct PermissionObject {
    pub key: String,
    pub label: String,
    pub group: String,
    pub description: String,
    pub source_file: String,
}

#[derive(Debug, Clone)]
pub struct Role {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct UserGroup {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub members: Vec<String>,
    pub role_ids: Vec<i64>,
}

#[derive(Default)]
struct RbacInner {
    db: Option<Connection>,
    /// What the database said when this was read from it (see `Connection::access_version`)
    version: Option<(i64, u64)>,
    /// The database can't be read: nobody has a permission, as it may have been taken away
    lost: bool,
    /// Permissions that aren't in the database
    unsaved: BTreeSet<String>,
    /// Those that this process defined. They are there also when another file takes the place of the database
    defined: BTreeMap<String, PermissionObject>,
    next_role_id: i64,
    next_group_id: i64,
    objects: BTreeMap<String, PermissionObject>,
    roles: BTreeMap<i64, Role>,
    groups: BTreeMap<i64, UserGroup>,
    user_roles: BTreeMap<String, BTreeSet<i64>>,
}

#[derive(Clone, Default)]
pub struct Permissions {
    inner: Arc<RwLock<RbacInner>>,
    /// One change at a time
    changing: Arc<Mutex<()>>,
}

pub(crate) const LOST: &str = "Roles and permissions can't be read: the database can't be reached";

fn no_role(id: i64) -> String {
    format!("Role #{} not found.", id)
}

fn no_group(id: i64) -> String {
    format!("User group #{} not found.", id)
}

/// What is named twice is held once, as in the database.
fn once<T: Ord + Clone>(mut all: Vec<T>) -> Vec<T> {
    let mut seen = BTreeSet::new();
    all.retain(|x| seen.insert(x.clone()));
    all
}

/// The slug of a new role or group: the one that was given, or its name's. (A name without Latin letters has none.)
fn new_slug(given: &str, name: &str, kind: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let own = if given.is_empty() { slugify(name) } else { given.to_string() };
    if !own.is_empty() {
        return own;
    }
    (1..).map(|n| format!("{}-{}", kind, n)).find(|s| !taken(s)).unwrap_or_default()
}

/// Refuses a role that another process deleted: whatever gets its number later would be given instead.
fn there(db: &Connection, role_id: i64) -> Result<(), String> {
    if db.query("SELECT 1 FROM lyn_roles WHERE id = ?", &[SqlValue::Int(role_id)])?.is_empty() { Err(no_role(role_id)) } else { Ok(()) }
}

fn give_to_group(db: &Connection, group_id: i64, role_id: i64) -> Result<(), String> {
    there(db, role_id)?;
    db.execute("INSERT OR IGNORE INTO lyn_group_roles (group_id, role_id) VALUES (?, ?)", &[SqlValue::Int(group_id), SqlValue::Int(role_id)]).map(drop)
}

fn add_member(db: &Connection, group_id: i64, user_id: &str) -> Result<(), String> {
    db.execute("INSERT OR IGNORE INTO lyn_user_group_members (group_id, user_id) VALUES (?, ?)", &[SqlValue::Int(group_id), SqlValue::from(user_id)]).map(drop)
}

/// `orders.refund` as "Orders — Refund", when nothing says what a permission is called.
pub fn humanize_key(key: &str) -> String {
    if key == "*" {
        return "Full Access (All Permissions)".into();
    }
    key.split(['.', ':']).filter(|p| !p.is_empty()).map(crate::admin::humanize).collect::<Vec<_>>().join(" — ")
}

/// The group of `orders.refund` is "Orders", when nothing says another.
pub fn category_of(key: &str) -> String {
    match key.find(['.', ':']) {
        _ if key == "*" => "System".into(),
        Some(at) if at > 0 => crate::admin::humanize(&key[..at]),
        _ => "General".into(),
    }
}

impl Permissions {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(RbacInner {
                next_role_id: 1,
                next_group_id: 1,
                ..Default::default()
            })),
            changing: Arc::default(),
        }
    }

    /// Attaches SQLite persistence and creates the 7 `lyn_*` RBAC tables, loading any existing records.
    pub fn attach_db(&self, db: Connection) -> Result<(), String> {
        db.prepare("roles", |db| db.exec(
            r#"
            CREATE TABLE IF NOT EXISTS lyn_permission_objects (
                perm_key TEXT PRIMARY KEY,
                label TEXT NOT NULL DEFAULT '',
                grp TEXT NOT NULL DEFAULT 'General',
                description TEXT NOT NULL DEFAULT '',
                source_file TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS lyn_roles (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                slug TEXT NOT NULL UNIQUE,
                description TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS lyn_role_permissions (
                role_id INTEGER NOT NULL,
                perm_key TEXT NOT NULL,
                PRIMARY KEY (role_id, perm_key)
            );
            CREATE TABLE IF NOT EXISTS lyn_user_groups (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                slug TEXT NOT NULL UNIQUE,
                description TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS lyn_user_group_members (
                group_id INTEGER NOT NULL,
                user_id TEXT NOT NULL,
                PRIMARY KEY (group_id, user_id)
            );
            CREATE TABLE IF NOT EXISTS lyn_group_roles (
                group_id INTEGER NOT NULL,
                role_id INTEGER NOT NULL,
                PRIMARY KEY (group_id, role_id)
            );
            CREATE TABLE IF NOT EXISTS lyn_user_roles (
                user_id TEXT NOT NULL,
                role_id INTEGER NOT NULL,
                PRIMARY KEY (user_id, role_id)
            );
            "#,
        ))?;

        self.inner.write().held().db = Some(db.clone());
        self.reload_from_db(&db)
    }

    /// What is known, with what another process changed since: a role that is taken away in the console of one server counts
    /// at the next request of all of them. With the database down, `lost` says so.
    fn fresh(&self) -> std::sync::RwLockReadGuard<'_, RbacInner> {
        let (db, version) = {
            let g = self.state();
            (g.db.clone(), g.version.filter(|_| !g.lost))
        };
        if let Some(db) = db {
            let read = db.access_version(version).and_then(|v| if Some(v) == version { Ok(()) } else { self.reload_from_db(&db) });
            if let Err(e) = read {
                crate::sync::say_now_and_then(&format!("roles and permissions can't be read, so nobody has any: {}", crate::dev::mask::message(&e)));
                self.inner.write().held().lost = true;
            }
        }
        self.state()
    }

    fn reload_from_db(&self, db: &Connection) -> Result<(), String> {
        // (first, so that a change in between is found the next time; and nothing is held while the database is asked)
        let version = Some(db.access_version(None)?);
        let mut g = RbacInner { next_role_id: 1, next_group_id: 1, ..Default::default() };
        for r in db.query("SELECT perm_key, label, grp, description, source_file FROM lyn_permission_objects", &[])? {
            if let Some(SqlValue::Text(key)) = r.get("perm_key") {
                g.objects.insert(
                    key.clone(),
                    PermissionObject {
                        key: key.clone(),
                        label: get_text(&r, "label"),
                        group: get_text(&r, "grp"),
                        description: get_text(&r, "description"),
                        source_file: get_text(&r, "source_file"),
                    },
                );
            }
        }
        g.roles.clear();
        for r in db.query("SELECT id, name, slug, description FROM lyn_roles ORDER BY id", &[])? {
            if let Some(SqlValue::Int(id)) = r.get("id") {
                g.next_role_id = g.next_role_id.max(id + 1);
                g.roles.insert(
                    *id,
                    Role {
                        id: *id,
                        name: get_text(&r, "name"),
                        slug: get_text(&r, "slug"),
                        description: get_text(&r, "description"),
                        permissions: Vec::new(),
                    },
                );
            }
        }
        for r in db.query("SELECT role_id, perm_key FROM lyn_role_permissions", &[])? {
            if let (Some(SqlValue::Int(rid)), Some(SqlValue::Text(pk))) = (r.get("role_id"), r.get("perm_key")) {
                if let Some(role) = g.roles.get_mut(rid) {
                    if !role.permissions.contains(pk) {
                        role.permissions.push(pk.clone());
                    }
                }
            }
        }
        g.groups.clear();
        for r in db.query("SELECT id, name, slug, description FROM lyn_user_groups ORDER BY id", &[])? {
            if let Some(SqlValue::Int(id)) = r.get("id") {
                g.next_group_id = g.next_group_id.max(id + 1);
                g.groups.insert(
                    *id,
                    UserGroup {
                        id: *id,
                        name: get_text(&r, "name"),
                        slug: get_text(&r, "slug"),
                        description: get_text(&r, "description"),
                        members: Vec::new(),
                        role_ids: Vec::new(),
                    },
                );
            }
        }
        for r in db.query("SELECT group_id, user_id FROM lyn_user_group_members", &[])? {
            if let (Some(SqlValue::Int(gid)), Some(SqlValue::Text(uid))) = (r.get("group_id"), r.get("user_id")) {
                if let Some(grp) = g.groups.get_mut(gid) {
                    if !grp.members.contains(uid) {
                        grp.members.push(uid.clone());
                    }
                }
            }
        }
        for r in db.query("SELECT group_id, role_id FROM lyn_group_roles", &[])? {
            if let (Some(SqlValue::Int(gid)), Some(SqlValue::Int(rid))) = (r.get("group_id"), r.get("role_id")) {
                let there = g.roles.contains_key(rid); // (one that is gone gives nothing)
                if let Some(grp) = g.groups.get_mut(gid).filter(|_| there) {
                    if !grp.role_ids.contains(rid) {
                        grp.role_ids.push(*rid);
                    }
                }
            }
        }
        g.user_roles.clear();
        for r in db.query("SELECT user_id, role_id FROM lyn_user_roles", &[])? {
            if let (Some(SqlValue::Text(uid)), Some(SqlValue::Int(rid))) = (r.get("user_id"), r.get("role_id")) {
                if g.roles.contains_key(rid) {
                    g.user_roles.entry(uid.clone()).or_default().insert(*rid);
                }
            }
        }
        let mut here = self.inner.write().held();
        let old = std::mem::take(&mut *here);
        g.objects.extend(old.objects.into_iter().filter(|(k, _)| old.unsaved.contains(k)));
        for (k, o) in &old.defined {
            g.objects.entry(k.clone()).or_insert_with(|| o.clone());
        }
        (g.next_role_id, g.next_group_id) = (g.next_role_id.max(old.next_role_id), g.next_group_id.max(old.next_group_id));
        *here = RbacInner { db: old.db, version, unsaved: old.unsaved, defined: old.defined, ..g };
        Ok(())
    }

    pub fn define(&self, key: &str, label: &str, group: &str, description: &str, source_file: &str) {
        if let Err(e) = self.save_object(key, label, group, description, source_file) {
            eprintln!("[lyn] the permission {} isn't in the database: {}", key, crate::dev::mask::message(&e));
            let _ = self.put_object(None, key, label, group, description, source_file);
        }
        let mut g = self.inner.write().held();
        if let Some(o) = g.objects.get(key).cloned() {
            g.defined.insert(key.into(), o);
        }
    }

    /// Gives a user everything, with the role that has `*` or with a new one: also in another database that takes the place
    /// of this one, where nobody has a role yet.
    pub(crate) fn give_all(&self, user: &'static str) -> Result<(), String> {
        const NAME: &str = "Administrator";
        const ABOUT: &str = "Full access";
        let Some(db) = self.state().db.clone() else {
            let role = match self.role_with("*") {
                Some(r) => r.id,
                None => {
                    let r = self.create_role(NAME, if self.role_by_slug("admin").is_none() { "admin" } else { "administrator" }, ABOUT)?;
                    self.set_role_permissions(r.id, vec!["*".into()])?;
                    r.id
                }
            };
            return self.assign_role_to_user(user, role);
        };
        // (by itself, as whoever finds the other database may be changing a role just then)
        db.prepare("administrator", move |db| {
            db.transaction(true, |db| {
                let role = match db.query_one("SELECT r.id FROM lyn_roles r JOIN lyn_role_permissions p ON p.role_id = r.id WHERE p.perm_key = '*' ORDER BY r.id", &[])? {
                    Some(r) => r["id"].clone(),
                    None => {
                        let slug = if db.query("SELECT 1 FROM lyn_roles WHERE slug = 'admin'", &[])?.is_empty() { "admin" } else { "administrator" };
                        let id = db.execute("INSERT INTO lyn_roles (name, slug, description) VALUES (?, ?, ?)", &[NAME.into(), slug.into(), ABOUT.into()])?.1;
                        db.execute("INSERT OR IGNORE INTO lyn_role_permissions (role_id, perm_key) VALUES (?, '*')", &[id.into()])?;
                        id.into()
                    }
                };
                db.execute("INSERT OR IGNORE INTO lyn_user_roles (user_id, role_id) VALUES (?, ?)", &[user.into(), role]).map(drop)
            })
        })
    }

    /// Whether what is known now is what the database says: false while it can't be asked.
    pub(crate) fn is_readable(&self) -> bool {
        !self.fresh().lost
    }

    /// The same, or why the database doesn't have it.
    pub(crate) fn save_object(&self, key: &str, label: &str, group: &str, description: &str, source_file: &str) -> Result<(), String> {
        let _one = self.changing.lock().held();
        let db = self.state().db.clone();
        self.put_object(db, key, label, group, description, source_file)
    }

    fn put_object(&self, db: Option<Connection>, key: &str, label: &str, group: &str, description: &str, source_file: &str) -> Result<(), String> {
        let o = PermissionObject {
            key: key.into(),
            label: if label.is_empty() { humanize_key(key) } else { label.into() },
            group: if group.is_empty() { category_of(key) } else { group.into() },
            description: description.into(),
            source_file: source_file.into(),
        };
        let saved = db.is_some();
        if let Some(db) = db {
            let values = [&o.key, &o.label, &o.group, &o.description, &o.source_file].map(|v| SqlValue::from(v.as_str()));
            db.execute("INSERT INTO lyn_permission_objects (perm_key, label, grp, description, source_file) VALUES (?, ?, ?, ?, ?) ON CONFLICT(perm_key) DO UPDATE SET label=excluded.label, grp=excluded.grp, description=excluded.description", &values)?;
        }
        let mut g = self.inner.write().held();
        if saved { g.unsaved.remove(key); } else { g.unsaved.insert(key.into()); }
        g.objects.insert(key.into(), o);
        Ok(())
    }

    /// Forgets a permission that was defined by `source`.
    pub fn undefine(&self, key: &str, source: &str) -> Result<(), String> {
        let _one = self.changing.lock().held();
        match self.fresh().objects.get(key) {
            None => return Err(format!("There is no permission {:?}", key)),
            Some(o) if o.source_file != source => return Err(format!("{:?} comes from the app's code ({})", key, o.source_file)),
            Some(_) => {}
        }
        self.change(|db| db.execute("DELETE FROM lyn_permission_objects WHERE perm_key = ?", &[SqlValue::from(key)]).map(drop), |g, _| drop(g.objects.remove(key)))
    }

    /// Whether roles and groups are kept in a database.
    pub fn is_persistent(&self) -> bool {
        self.inner.read().held().db.is_some()
    }

    pub fn role_by_slug(&self, slug: &str) -> Option<Role> {
        self.fresh().roles.values().find(|r| r.slug == slug).cloned()
    }

    /// A role that has just this permission, such as `*`.
    pub fn role_with(&self, key: &str) -> Option<Role> {
        self.fresh().roles.values().find(|r| r.permissions.iter().any(|p| p == key)).cloned()
    }

    /// The roles a user has directly, not through a group.
    pub fn roles_of(&self, user_id: &str) -> Vec<i64> {
        let g = self.fresh();
        g.user_roles.get(user_id).filter(|_| !g.lost).map_or(Vec::new(), |r| r.iter().copied().collect())
    }

    /// The roles a user has, directly or through a group.
    pub fn roles_for(&self, user_id: &str) -> Vec<Role> {
        let g = self.fresh();
        if g.lost {
            return Vec::new();
        }
        let mut ids: BTreeSet<i64> = g.user_roles.get(user_id).cloned().unwrap_or_default();
        ids.extend(g.groups.values().filter(|x| x.members.iter().any(|m| m == user_id)).flat_map(|x| x.role_ids.iter().copied()));
        ids.iter().filter_map(|id| g.roles.get(id).cloned()).collect()
    }

    pub fn objects(&self) -> Vec<PermissionObject> {
        self.fresh().objects.values().cloned().collect()
    }

    pub fn roles(&self) -> Vec<Role> {
        self.fresh().roles.values().cloned().collect()
    }

    pub fn user_groups(&self) -> Vec<UserGroup> {
        self.fresh().groups.values().cloned().collect()
    }

    /// Every user who has a role or is in a group.
    pub fn known_users(&self) -> Vec<String> {
        let g = self.fresh();
        let mut all: BTreeSet<String> = g.user_roles.iter().filter(|(_, r)| !r.is_empty()).map(|(u, _)| u.clone()).collect();
        all.extend(g.groups.values().flat_map(|g| g.members.iter().cloned()));
        all.into_iter().collect()
    }

    /// The state now, for a change to be looked at before the database gets it.
    fn state(&self) -> std::sync::RwLockReadGuard<'_, RbacInner> {
        self.inner.read().held()
    }

    /// Makes a change in the database, all of it or nothing, and then here. Whoever only asks for a permission waits for
    /// neither: `inner` is locked when the database is done.
    fn change<T>(&self, store: impl FnOnce(&Connection) -> Result<T, String>, here: impl FnOnce(&mut RbacInner, Option<T>)) -> Result<(), String> {
        let db = self.state().db.clone();
        let made = db.map(|db| db.transaction(true, store)).transpose()?;
        here(&mut self.inner.write().held(), made);
        Ok(())
    }

    pub fn create_role(&self, name: &str, slug: &str, description: &str) -> Result<Role, String> {
        let id = self.save_role(None, name, slug, description, None)?;
        self.role(id)
    }

    fn role(&self, id: i64) -> Result<Role, String> {
        let g = self.fresh();
        if g.lost { return Err(LOST.into()) }
        g.roles.get(&id).cloned().ok_or_else(|| no_role(id))
    }

    fn group(&self, id: i64) -> Result<UserGroup, String> {
        let g = self.fresh();
        if g.lost { return Err(LOST.into()) }
        g.groups.get(&id).cloned().ok_or_else(|| no_group(id))
    }

    /// Changes what is given of a role.
    pub fn update_role(&self, role_id: i64, name: Option<&str>, slug: Option<&str>, description: Option<&str>) -> Result<(), String> {
        let _one = self.changing.lock().held();
        let old = self.role(role_id)?;
        self.put_role(Some(role_id), name.unwrap_or(&old.name), slug.unwrap_or(""), description.unwrap_or(&old.description), None).map(drop)
    }

    /// Makes a role, or changes the one with this id, in one step with its permissions. (`None`: they stay.)
    pub fn save_role(&self, id: Option<i64>, name: &str, slug: &str, description: &str, permissions: Option<Vec<String>>) -> Result<i64, String> {
        let _one = self.changing.lock().held();
        self.put_role(id, name, slug, description, permissions)
    }

    fn put_role(&self, id: Option<i64>, name: &str, slug: &str, description: &str, permissions: Option<Vec<String>>) -> Result<i64, String> {
        let old = id.map(|id| self.role(id)).transpose()?;
        if name.trim().is_empty() {
            return Err("A role needs a name".into());
        }
        let (mut role, next) = {
            let g = self.state();
            let taken = |s: &str| g.roles.values().any(|r| Some(r.id) != id && r.slug == s);
            let slug = match &old {
                Some(r) if slug.is_empty() => r.slug.clone(),
                _ => new_slug(slug, name, "role", &taken),
            };
            if taken(&slug) {
                return Err(format!("There is a role {:?} already", slug));
            }
            let permissions = permissions.map(once).or(old.map(|r| r.permissions)).unwrap_or_default();
            (Role { id: id.unwrap_or(0), name: name.into(), slug, description: description.into(), permissions }, g.next_role_id)
        };
        role.id = id.unwrap_or(next);
        let (saved, mut got) = (role.clone(), role.id);
        self.change(
            |db| {
                let values = [SqlValue::from(role.name.as_str()), SqlValue::from(role.slug.as_str()), SqlValue::from(role.description.as_str())];
                let id = match id {
                    None => db.execute("INSERT INTO lyn_roles (name, slug, description) VALUES (?, ?, ?)", &values)?.1,
                    // (another process may have deleted it)
                    Some(id) => {
                        let [name, slug, about] = values;
                        let (n, _) = db.execute("UPDATE lyn_roles SET name = ?, slug = ?, description = ? WHERE id = ?", &[name, slug, about, SqlValue::Int(id)])?;
                        if n == 0 { return Err(no_role(id)) } else { id }
                    }
                };
                db.execute("DELETE FROM lyn_role_permissions WHERE role_id = ?", &[SqlValue::Int(id)])?;
                for p in &role.permissions {
                    db.execute("INSERT INTO lyn_role_permissions (role_id, perm_key) VALUES (?, ?)", &[SqlValue::Int(id), SqlValue::from(p.as_str())])?;
                }
                Ok(id)
            },
            |g, made| {
                got = made.unwrap_or(got);
                g.next_role_id = g.next_role_id.max(got + 1);
                g.roles.insert(got, Role { id: got, ..saved });
            },
        )?;
        Ok(got)
    }

    pub fn delete_role(&self, role_id: i64) -> Result<(), String> {
        let _one = self.changing.lock().held();
        self.change(
            |db| {
                for of in ["lyn_role_permissions WHERE role_id", "lyn_group_roles WHERE role_id", "lyn_user_roles WHERE role_id", "lyn_roles WHERE id"] {
                    db.execute(&format!("DELETE FROM {} = ?", of), &[SqlValue::Int(role_id)])?;
                }
                Ok(())
            },
            |g, _| {
                g.roles.remove(&role_id);
                g.groups.values_mut().for_each(|x| x.role_ids.retain(|r| *r != role_id));
                g.user_roles.values_mut().for_each(|x| { x.remove(&role_id); });
            },
        )
    }

    pub fn set_role_permissions(&self, role_id: i64, perms: Vec<String>) -> Result<(), String> {
        let _one = self.changing.lock().held();
        let r = self.role(role_id)?;
        self.put_role(Some(role_id), &r.name, "", &r.description, Some(perms)).map(drop)
    }

    pub fn create_user_group(&self, name: &str, slug: &str, description: &str) -> Result<UserGroup, String> {
        let id = self.save_user_group(None, name, slug, description, None, None)?;
        self.group(id)
    }

    /// Changes what is given of a group.
    pub fn update_user_group(&self, group_id: i64, name: Option<&str>, description: Option<&str>) -> Result<(), String> {
        let _one = self.changing.lock().held();
        let old = self.group(group_id)?;
        self.put_group(Some(group_id), name.unwrap_or(&old.name), "", description.unwrap_or(&old.description), None, None).map(drop)
    }

    /// Makes a group, or changes the one with this id, in one step with its roles and members. (`None`: they stay.) A role
    /// that isn't there is refused, and nothing is changed then.
    pub fn save_user_group(&self, id: Option<i64>, name: &str, slug: &str, description: &str, role_ids: Option<&[i64]>, members: Option<&[String]>) -> Result<i64, String> {
        let _one = self.changing.lock().held();
        self.put_group(id, name, slug, description, role_ids, members)
    }

    fn put_group(&self, id: Option<i64>, name: &str, slug: &str, description: &str, role_ids: Option<&[i64]>, members: Option<&[String]>) -> Result<i64, String> {
        let old = id.map(|id| self.group(id)).transpose()?;
        if name.trim().is_empty() {
            return Err("A group needs a name".into());
        }
        let group = {
            let g = self.state();
            let taken = |s: &str| g.groups.values().any(|x| Some(x.id) != id && x.slug == s);
            let slug = match &old {
                Some(x) => x.slug.clone(), // (the address of a group stays)
                None => new_slug(slug, name, "group", &taken),
            };
            if taken(&slug) {
                return Err(format!("There is a user group {:?} already", slug));
            }
            if let Some(no) = role_ids.unwrap_or(&[]).iter().find(|r| !g.roles.contains_key(r)) {
                return Err(no_role(*no));
            }
            UserGroup {
                id: id.unwrap_or(g.next_group_id),
                name: name.into(),
                slug,
                description: description.into(),
                role_ids: role_ids.map(|r| once(r.to_vec())).or(old.as_ref().map(|x| x.role_ids.clone())).unwrap_or_default(),
                members: members.map(|m| once(m.to_vec())).or(old.map(|x| x.members)).unwrap_or_default(),
            }
        };
        let (saved, mut got) = (group.clone(), group.id);
        self.change(
            |db| {
                let (name, about) = (SqlValue::from(group.name.as_str()), SqlValue::from(group.description.as_str()));
                let id = match id {
                    None => db.execute("INSERT INTO lyn_user_groups (name, slug, description) VALUES (?, ?, ?)", &[name, SqlValue::from(group.slug.as_str()), about])?.1,
                    Some(id) => {
                        let (n, _) = db.execute("UPDATE lyn_user_groups SET name = ?, description = ? WHERE id = ?", &[name, about, SqlValue::Int(id)])?;
                        if n == 0 { return Err(no_group(id)) } else { id }
                    }
                };
                if role_ids.is_some() {
                    db.execute("DELETE FROM lyn_group_roles WHERE group_id = ?", &[SqlValue::Int(id)])?;
                    group.role_ids.iter().try_for_each(|r| give_to_group(db, id, *r))?;
                }
                if members.is_some() {
                    db.execute("DELETE FROM lyn_user_group_members WHERE group_id = ?", &[SqlValue::Int(id)])?;
                    group.members.iter().try_for_each(|u| add_member(db, id, u))?;
                }
                Ok(id)
            },
            |g, made| {
                got = made.unwrap_or(got);
                g.next_group_id = g.next_group_id.max(got + 1);
                g.groups.insert(got, UserGroup { id: got, ..saved });
            },
        )?;
        Ok(got)
    }

    /// The roles of a group, instead of those it has.
    pub fn set_group_roles(&self, group_id: i64, role_ids: &[i64]) -> Result<(), String> {
        let _one = self.changing.lock().held();
        let g = self.group(group_id)?;
        self.put_group(Some(group_id), &g.name, "", &g.description, Some(role_ids), None).map(drop)
    }

    /// The members of a group, instead of those it has.
    pub fn set_group_members(&self, group_id: i64, user_ids: &[String]) -> Result<(), String> {
        let _one = self.changing.lock().held();
        let g = self.group(group_id)?;
        self.put_group(Some(group_id), &g.name, "", &g.description, None, Some(user_ids)).map(drop)
    }

    pub fn delete_user_group(&self, group_id: i64) -> Result<(), String> {
        let _one = self.changing.lock().held();
        self.change(
            |db| {
                for of in ["lyn_user_group_members WHERE group_id", "lyn_group_roles WHERE group_id", "lyn_user_groups WHERE id"] {
                    db.execute(&format!("DELETE FROM {} = ?", of), &[SqlValue::Int(group_id)])?;
                }
                Ok(())
            },
            |g, _| drop(g.groups.remove(&group_id)),
        )
    }

    pub fn add_user_to_group(&self, group_id: i64, user_id: &str) -> Result<(), String> {
        let _one = self.changing.lock().held();
        self.group(group_id)?;
        self.change(|db| add_member(db, group_id, user_id), |g, _| {
            if let Some(x) = g.groups.get_mut(&group_id).filter(|x| !x.members.iter().any(|u| u == user_id)) {
                x.members.push(user_id.into());
            }
        })
    }

    pub fn remove_user_from_group(&self, group_id: i64, user_id: &str) -> Result<(), String> {
        let _one = self.changing.lock().held();
        self.change(|db| db.execute("DELETE FROM lyn_user_group_members WHERE group_id = ? AND user_id = ?", &[SqlValue::Int(group_id), SqlValue::from(user_id)]).map(drop), |g, _| {
            if let Some(x) = g.groups.get_mut(&group_id) {
                x.members.retain(|u| u != user_id);
            }
        })
    }

    pub fn assign_role_to_group(&self, group_id: i64, role_id: i64) -> Result<(), String> {
        let _one = self.changing.lock().held();
        self.role(role_id)?;
        self.group(group_id)?;
        self.change(|db| give_to_group(db, group_id, role_id), |g, _| {
            if let Some(x) = g.groups.get_mut(&group_id).filter(|x| !x.role_ids.contains(&role_id)) {
                x.role_ids.push(role_id);
            }
        })
    }

    pub fn assign_role_to_user(&self, user_id: &str, role_id: i64) -> Result<(), String> {
        let _one = self.changing.lock().held();
        self.role(role_id)?;
        self.change(
            |db| {
                there(db, role_id)?;
                db.execute("INSERT OR IGNORE INTO lyn_user_roles (user_id, role_id) VALUES (?, ?)", &[SqlValue::from(user_id), SqlValue::Int(role_id)]).map(drop)
            },
            |g, _| { g.user_roles.entry(user_id.into()).or_default().insert(role_id); },
        )
    }

    /// Computes all effective granted permission keys for `user_id` (direct roles + group roles).
    pub fn effective_permissions(&self, user_id: &str) -> Vec<String> {
        let g = self.fresh();
        if g.lost {
            return Vec::new();
        }
        let mut role_ids = BTreeSet::new();
        if let Some(direct) = g.user_roles.get(user_id) {
            role_ids.extend(direct.iter().copied());
        }
        for grp in g.groups.values() {
            if grp.members.iter().any(|m| m == user_id) {
                role_ids.extend(grp.role_ids.iter().copied());
            }
        }
        let mut grants = BTreeSet::new();
        for rid in role_ids {
            if let Some(role) = g.roles.get(&rid) {
                for p in &role.permissions {
                    grants.insert(p.clone());
                }
            }
        }
        grants.into_iter().collect()
    }

    /// Fail-closed permission check (H-13): supports `*`, `prefix.*`, `prefix:*`, and `a|b` expressions.
    pub fn check(&self, user_id: Option<&str>, expression: &str) -> bool {
        let Some(uid) = user_id else { return false };
        if uid.is_empty() {
            return false;
        }
        let grants = self.effective_permissions(uid);
        check_grants(&grants, expression)
    }

    pub fn summary(&self) -> (usize, usize, usize) {
        let g = self.fresh();
        (g.roles.len(), g.objects.len(), g.groups.len())
    }

    /// Serializes the full RBAC state for the Admin Console `#rbac` API.
    pub fn snapshot_json(&self) -> Json {
        let g = self.fresh();
        let objs: Vec<Json> = g
            .objects
            .values()
            .map(|o| {
                let mut m = Json::object();
                m.insert("key", Json::from(o.key.as_str()));
                m.insert("label", Json::from(o.label.as_str()));
                m.insert("group", Json::from(o.group.as_str()));
                m.insert("description", Json::from(o.description.as_str()));
                m.insert("source", Json::from(o.source_file.as_str()));
                m
            })
            .collect();

        let roles: Vec<Json> = g
            .roles
            .values()
            .map(|r| {
                let mut m = Json::object();
                m.insert("id", Json::Int(r.id));
                m.insert("name", Json::from(r.name.as_str()));
                m.insert("slug", Json::from(r.slug.as_str()));
                m.insert("description", Json::from(r.description.as_str()));
                m.insert(
                    "permissions",
                    Json::Array(r.permissions.iter().map(|p| Json::from(p.as_str())).collect()),
                );
                m
            })
            .collect();

        let groups: Vec<Json> = g
            .groups
            .values()
            .map(|grp| {
                let mut m = Json::object();
                m.insert("id", Json::Int(grp.id));
                m.insert("name", Json::from(grp.name.as_str()));
                m.insert("slug", Json::from(grp.slug.as_str()));
                m.insert("description", Json::from(grp.description.as_str()));
                m.insert(
                    "members",
                    Json::Array(grp.members.iter().map(|u| Json::from(u.as_str())).collect()),
                );
                m.insert(
                    "roleIds",
                    Json::Array(grp.role_ids.iter().map(|id| Json::Int(*id)).collect()),
                );
                m
            })
            .collect();

        let mut out = Json::object();
        out.insert("permissions", Json::Array(objs));
        out.insert("roles", Json::Array(roles));
        out.insert("groups", Json::Array(groups));
        out
    }

    /// Generates the `<meta name="lyn-permissions" content="...">` JSON string for browser hydration.
    pub fn meta_permissions_json(&self, user_id: Option<&str>) -> String {
        let list = match user_id {
            Some(uid) => self.effective_permissions(uid),
            None => Vec::new(),
        };
        Json::Array(list.into_iter().map(Json::Str).collect()).to_json_string()
    }
}

pub fn check_grants(grants: &[String], expression: &str) -> bool {
    let wanted: Vec<&str> = expression
        .split(|c| c == '|' || c == ',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if wanted.is_empty() || grants.is_empty() {
        return false;
    }
    for needle in wanted {
        for grant in grants {
            if perm_matches(grant, needle) {
                return true;
            }
        }
    }
    false
}

pub fn perm_matches(grant: &str, needle: &str) -> bool {
    if grant == "*" || grant == needle {
        return true;
    }
    if let Some(prefix) = grant.strip_suffix('*') {
        if prefix.ends_with('.') || prefix.ends_with(':') {
            return needle.starts_with(prefix);
        }
    }
    false
}

fn get_text(row: &crate::db::Row, key: &str) -> String {
    match row.get(key) {
        Some(SqlValue::Text(s)) => s.clone(),
        _ => String::new(),
    }
}

fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in s.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;

    #[test]
    fn rbac_7_tables_wildcards_and_fail_closed() {
        let db = Connection::open_memory().unwrap();
        let perms = Permissions::new();
        perms.attach_db(db.clone()).unwrap();
        perms.define("tasks.create", "Create Tasks", "Tasks", "Allows creating tasks", "index.lynrs");
        perms.define("tasks.delete", "Delete Tasks", "Tasks", "", "index.lynrs");

        let role = perms.create_role("Lead", "lead", "Team lead").unwrap();
        perms.set_role_permissions(role.id, vec!["tasks.*".into(), "a.b".into(), "tasks.*".into()]).unwrap();
        assert_eq!(perms.roles()[0].permissions, ["tasks.*", "a.b"], "one named twice is held once");
        perms.set_role_permissions(role.id, vec!["tasks.*".into()]).unwrap();
        let grp = perms.create_user_group("Engineering", "eng", "").unwrap();
        perms.assign_role_to_group(grp.id, role.id).unwrap();
        perms.add_user_to_group(grp.id, "alice").unwrap();

        assert!(perms.check(Some("alice"), "tasks.create"));
        assert!(perms.check(Some("alice"), "billing.read|tasks.delete"));
        assert!(!perms.check(Some("alice"), "billing.delete"));
        assert!(!perms.check(None, "tasks.create")); // fail closed
        assert!(!perms.check(Some("guest"), "tasks.create"));

        // Verify persistence across reload
        let perms2 = Permissions::new();
        perms2.attach_db(db).unwrap();
        assert!(perms2.check(Some("alice"), "tasks.create"));
    }

    /// Of a change that can't be made, nothing is made: neither in the database nor here.
    #[test]
    fn a_change_is_whole_or_not_at_all() {
        let db = Connection::open_memory().unwrap();
        let p = Permissions::new();
        p.attach_db(db.clone()).unwrap();
        let role = p.save_role(None, "Desk", "", "", Some(vec!["a.b".into()])).unwrap();
        let group = p.save_user_group(None, "Front", "", "x", Some(&[role]), Some(&["ann".into(), "ann".into(), "bo".into()])).unwrap();
        let all = || (p.snapshot_json().to_json_string(), { let q = Permissions::new(); q.attach_db(db.clone()).unwrap(); q.snapshot_json().to_json_string() });
        let before = all();
        assert_eq!(before.0, before.1, "the same in the database");
        assert!(p.check(Some("ann"), "a.b"));
        let no = |r: Result<i64, String>| r.unwrap_err();
        assert_eq!(no(p.save_user_group(Some(group), "New name", "", "", Some(&[role, 9]), Some(&[]))), "Role #9 not found.");
        assert_eq!(no(p.save_user_group(Some(7), "New name", "", "", None, None)), "User group #7 not found.");
        assert_eq!(no(p.save_role(Some(9), "New name", "", "", None)), "Role #9 not found.");
        assert_eq!(p.set_group_roles(group, &[9]).unwrap_err(), "Role #9 not found.");
        assert_eq!(p.assign_role_to_user("ann", 9).unwrap_err(), "Role #9 not found.");
        assert_eq!(p.add_user_to_group(9, "ann").unwrap_err(), "User group #9 not found.");
        assert_eq!(no(p.save_user_group(None, "Front", "", "", None, None)), "There is a user group \"front\" already");
        // Another process deleted the role: this one doesn't know yet, and still gives it to nobody
        db.exec("DELETE FROM lyn_roles").unwrap();
        for e in [p.set_group_roles(group, &[role]), p.assign_role_to_user("ann", role), p.assign_role_to_group(group, role), p.set_role_permissions(role, vec!["*".into()])] {
            assert_eq!(e.unwrap_err(), format!("Role #{role} not found."));
        }
        assert_eq!(db.scalar_int("SELECT COUNT(*) FROM lyn_user_roles", &[]).unwrap(), 0);
        db.execute("INSERT INTO lyn_roles (id, name, slug) VALUES (?, 'Desk', 'desk')", &[role.into()]).unwrap();
        // The database refuses the last of several steps
        db.exec("CREATE TRIGGER full BEFORE INSERT ON lyn_user_group_members WHEN NEW.user_id = 'cy' BEGIN SELECT RAISE(ABORT, 'full'); END").unwrap();
        assert!(no(p.save_user_group(Some(group), "New name", "", "", Some(&[]), Some(&["bo".into(), "cy".into()]))).contains("full"));
        db.exec("CREATE TRIGGER still BEFORE DELETE ON lyn_roles BEGIN SELECT RAISE(ABORT, 'still used'); END").unwrap();
        assert!(p.delete_role(role).unwrap_err().contains("still used"));
        assert_eq!(all(), before);
        // Names without Latin letters
        let slugs: Vec<String> = ["管理", "é", "R&D"].iter().map(|n| p.create_role(n, "", "").unwrap().slug).collect();
        assert_eq!(slugs, ["role-1", "role-2", "r-d"]);
        // What an earlier version left of a role that is gone gives nothing
        db.exec("INSERT INTO lyn_group_roles VALUES (1, 77), (88, 1); INSERT INTO lyn_user_roles VALUES ('dan', 77); INSERT INTO lyn_role_permissions VALUES (77, '*')").unwrap();
        let q = Permissions::new();
        q.attach_db(db.clone()).unwrap();
        assert!(!q.check(Some("ann"), "z") && q.user_groups()[0].role_ids == [role] && q.known_users() == ["ann", "bo"]);
        let new = q.create_role("New", "", "").unwrap();
        assert!(new.id > role && !q.check(Some("dan"), "*"));
    }

    /// A role that was given in a transaction, or in a part of one, is nobody's when that is taken back: by the app, by an
    /// error, or by SQLite.
    #[test]
    fn what_is_taken_back() {
        let db = Connection::open_memory().unwrap();
        let p = Permissions::new();
        p.attach_db(db.clone()).unwrap();
        let role = p.save_role(None, "Desk", "", "", Some(vec!["a.b".into()])).unwrap();
        db.exec("CREATE TABLE t (n INTEGER UNIQUE); INSERT INTO t VALUES (1); CREATE TRIGGER no BEFORE INSERT ON t WHEN NEW.n = 7 BEGIN SELECT RAISE(ROLLBACK, 'no'); END").unwrap();
        let give = |sql: &str| db.exec(sql);
        const GIVE: &str = "INSERT INTO lyn_user_roles VALUES ('ann', 1)";
        assert_eq!(role, 1);
        let has = || p.check(Some("ann"), "a.b");
        // A part of a transaction that goes on
        db.transaction(true, |_| {
            let inner: Result<(), String> = db.transaction(true, |_| {
                give(GIVE)?;
                assert!(has());
                Err("no".into())
            });
            assert!(inner.is_err() && !has());
            give(&format!("SAVEPOINT mine; {GIVE}"))?;
            assert!(has());
            give("ROLLBACK TO mine; RELEASE mine")
        })
        .unwrap();
        assert!(!has());
        // SQLite ends the whole transaction
        for end in ["INSERT OR ROLLBACK INTO t VALUES (1)", "INSERT INTO t VALUES (7)"] {
            let mut within = false;
            let e: Result<(), String> = db.transaction(true, |_| {
                give(GIVE)?;
                within = has();
                give(end)
            });
            assert!(e.is_err() && within && !has(), "{end}");
            give(&format!("BEGIN; {GIVE}")).unwrap();
            assert!(has());
            assert!(give(end).is_err() && !has(), "{end}");
        }
        give(GIVE).unwrap();
        assert!(has());
    }

    /// While another request has a transaction open, the pages of others go on with the roles that count until it ends.
    #[test]
    fn nobody_waits_for_a_transaction_to_know_their_roles() {
        let dir = crate::temp::Temp::new("lyn roles meanwhile");
        let file = dir.join("app.sqlite");
        let db = Connection::open_sqlite(file.to_str().unwrap(), true).unwrap();
        let p = Permissions::new();
        p.attach_db(db.clone()).unwrap();
        let role = p.save_role(None, "Desk", "", "", Some(vec!["a.b".into()])).unwrap();
        p.assign_role_to_user("ann", role).unwrap();
        assert!(p.check(Some("ann"), "a.b"));
        let elsewhere = |f: &(dyn Fn() -> bool + Sync)| std::thread::scope(|s| s.spawn(f).join().unwrap());
        db.transaction(true, |db| {
            let start = std::time::Instant::now();
            assert!(elsewhere(&|| p.check(Some("ann"), "a.b")));
            assert!(start.elapsed() < std::time::Duration::from_secs(2), "it waited");
            db.exec("DELETE FROM lyn_user_roles")?;
            assert!(elsewhere(&|| p.check(Some("ann"), "a.b")), "it isn't so yet");
            Ok(())
        })
        .unwrap();
        // (nobody asked in between: what is known is from before that transaction)
        db.transaction(true, |_| {
            assert!(!elsewhere(&|| p.check(Some("ann"), "a.b")));
            Ok(())
        })
        .unwrap();
        assert!(!p.check(Some("ann"), "a.b"));
        // Another process gives it again
        p.assign_role_to_user("bo", role).unwrap();
        assert!(p.check(Some("bo"), "a.b"));
        Connection::open_sqlite(file.to_str().unwrap(), true).unwrap().exec("DELETE FROM lyn_user_roles").unwrap();
        db.transaction(true, |_| {
            assert!(!elsewhere(&|| p.check(Some("bo"), "a.b")));
            Ok(())
        })
        .unwrap();
        assert!(!p.check(Some("bo"), "a.b"));
    }

    /// What the app's own code can change of roles and groups, with a database and without.
    #[test]
    fn what_the_app_changes() {
        for db in [Some(Connection::open_memory().unwrap()), None] {
            let p = Permissions::new();
            if let Some(db) = &db {
                // Made before the database was there: they aren't in it, and their numbers say nothing about its own
                for name in ["a", "b", "c"] {
                    p.create_role(name, "", "").unwrap();
                    p.create_user_group(name, "", "").unwrap();
                }
                p.attach_db(db.clone()).unwrap();
                assert!(p.roles().is_empty() && p.user_groups().is_empty());
            }
            let role = p.create_role("Desk", "", "At the door").unwrap();
            assert_eq!((role.id, role.slug.as_str(), p.role_by_slug("desk").map(|r| r.id)), (1, "desk", Some(1)));
            p.set_role_permissions(role.id, vec!["desk.*".into()]).unwrap();
            let roles = || p.roles().iter().map(|r| format!("{} {} {:?} {}", r.name, r.slug, r.description, r.permissions.join(","))).collect::<Vec<_>>();
            p.update_role(role.id, Some("Front"), None, None).unwrap();
            assert_eq!(roles(), ["Front desk \"At the door\" desk.*"]);
            p.update_role(role.id, None, Some("doors"), Some("")).unwrap();
            assert_eq!(roles(), ["Front doors \"\" desk.*"]);

            let group = p.create_user_group("Evening", "", "x").unwrap();
            p.set_group_roles(group.id, &[role.id]).unwrap();
            p.set_group_members(group.id, &["ann".into(), "bo".into(), "ann".into()]).unwrap();
            assert!(p.check(Some("ann"), "desk.open") && p.check(Some("bo"), "desk.open"));
            p.update_user_group(group.id, Some("Night"), None).unwrap();
            for (group, who) in [(group.id, "bo"), (group.id, "nobody"), (99, "ann")] {
                p.remove_user_from_group(group, who).unwrap();
            }
            let groups = || p.user_groups().iter().map(|g| format!("{} {} {} {:?} {:?} {}", g.id, g.name, g.slug, g.description, g.role_ids, g.members.join(","))).collect::<Vec<_>>();
            assert_eq!(groups(), ["1 Night evening \"x\" [1] ann"]);
            p.update_user_group(group.id, None, Some("")).unwrap();
            assert_eq!(groups(), ["1 Night evening \"\" [1] ann"]);
            assert!(p.check(Some("ann"), "desk.open") && !p.check(Some("bo"), "desk.open"));

            assert_eq!(p.create_role(" ", "x", "").unwrap_err(), "A role needs a name");
            assert_eq!(p.create_user_group("", "x", "").unwrap_err(), "A group needs a name");
            for e in [p.update_role(99, None, None, None), p.set_role_permissions(99, vec![]), p.assign_role_to_group(group.id, 99)] {
                assert_eq!(e.unwrap_err(), "Role #99 not found.");
            }
            for e in [p.update_user_group(99, None, None), p.set_group_roles(99, &[]), p.set_group_members(99, &[]), p.assign_role_to_group(99, role.id)] {
                assert_eq!(e.unwrap_err(), "User group #99 not found.");
            }
            // The database has the same, and nothing is left there of what is deleted
            let same = || {
                let Some(db) = &db else { return };
                let q = Permissions::new();
                q.attach_db(db.clone()).unwrap();
                assert_eq!(q.snapshot_json().to_json_string(), p.snapshot_json().to_json_string());
            };
            same();
            p.assign_role_to_user("cy", role.id).unwrap();
            p.delete_user_group(group.id).unwrap();
            assert!(!p.check(Some("ann"), "desk.open") && p.check(Some("cy"), "desk.open"));
            p.delete_role(role.id).unwrap();
            assert!(!p.check(Some("cy"), "desk.open") && p.roles().is_empty() && p.user_groups().is_empty());
            same();
            for t in ["lyn_roles", "lyn_role_permissions", "lyn_user_groups", "lyn_user_group_members", "lyn_group_roles", "lyn_user_roles"] {
                assert_eq!(db.as_ref().map_or(0, |db| db.scalar_int(&format!("SELECT COUNT(*) FROM {t}"), &[]).unwrap()), 0, "{t}");
            }
        }
    }

    /// What the code defines is there for this process, also when the database doesn't take it.
    #[test]
    fn a_permission_that_the_database_refuses() {
        let db = Connection::open_memory().unwrap();
        let p = Permissions::new();
        p.attach_db(db.clone()).unwrap();
        db.exec("CREATE TRIGGER full BEFORE INSERT ON lyn_permission_objects BEGIN SELECT RAISE(ABORT, 'full'); END").unwrap();
        p.define("stock.count", "", "", "", "index.lynrs");
        assert_eq!(p.objects().iter().map(|o| (o.key.as_str(), o.label.as_str(), o.group.as_str())).collect::<Vec<_>>(), [("stock.count", "Stock — Count", "Stock")]);
        assert!(p.save_object("stock.move", "", "", "", "").unwrap_err().contains("full"));
        assert_eq!(p.objects().len(), 1);
    }

    /// Two servers on one database: what one of them changes counts in the other at the next question.
    #[test]
    fn what_another_process_changes() {
        let temp = crate::temp::Temp::new("lyn roles");
        let open = || {
            let (p, db) = (Permissions::new(), Connection::open_sqlite(temp.join("app.sqlite").to_str().unwrap(), true).unwrap());
            p.attach_db(db.clone()).unwrap();
            (p, db)
        };
        let ((a, db), (b, _)) = (open(), open());
        a.define("desk.open", "", "", "", "index.lynrs");
        let role = a.save_role(None, "Desk", "", "", Some(vec!["desk.*".into()])).unwrap();
        a.assign_role_to_user("ann", role).unwrap();
        let group = a.save_user_group(None, "Evening", "", "", Some(&[role]), Some(&["bo".into()])).unwrap();
        assert!(b.check(Some("ann"), "desk.open") && b.check(Some("bo"), "desk.open"));
        assert_eq!(b.snapshot_json().to_json_string(), a.snapshot_json().to_json_string());
        b.save_role(Some(role), "Desk", "", "", Some(vec!["desk.close".into()])).unwrap();
        assert!(!a.check(Some("ann"), "desk.open") && a.check(Some("ann"), "desk.close"));
        b.delete_user_group(group).unwrap();
        assert!(!a.check(Some("bo"), "desk.close") && a.user_groups().is_empty() && a.roles_for("bo").is_empty());
        // Also what the app's own SQL changes, and not what it undoes
        let undone: Result<(), String> = db.transaction(true, |db| {
            db.exec("DELETE FROM lyn_user_roles")?;
            assert!(!a.check(Some("ann"), "desk.close"));
            Err("no".into())
        });
        assert!(undone.is_err() && a.check(Some("ann"), "desk.close"));
        db.exec("DELETE FROM lyn_user_roles").unwrap();
        assert!(!a.check(Some("ann"), "desk.close") && !b.check(Some("ann"), "desk.close"));
        // (nothing is read again when only other tables change)
        a.assign_role_to_user("ann", role).unwrap();
        a.roles();
        let before = a.state().version;
        db.exec("CREATE TABLE t (n INTEGER); INSERT INTO t VALUES (1)").unwrap();
        a.roles();
        assert_eq!(a.state().version, before);
        // What can't be read gives nobody a right, and comes back by itself
        db.exec("ALTER TABLE lyn_user_roles RENAME TO away").unwrap();
        assert!(!b.check(Some("ann"), "desk.close") && b.effective_permissions("ann").is_empty() && b.roles_of("ann").is_empty());
        assert_eq!(b.create_role("New", "", "").unwrap_err(), LOST);
        db.exec("ALTER TABLE away RENAME TO lyn_user_roles").unwrap();
        assert!(b.check(Some("ann"), "desk.close"));
    }
}
